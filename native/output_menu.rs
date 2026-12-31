use super::*;
use runner::chain::mappings;

pub(super) struct Menu {
    position: Point<Pixels>,
    response: Arc<Response>,
    scope: String,
    pick: output_pick::Pick,
    name: Option<Entity<InputState>>,
    replace: Option<String>,
}

fn updated(source: &str, key: &str, path: &str) -> Result<(String, bool), String> {
    let rule = format!("{key} = {path}");
    if key.contains(['=', '\r', '\n']) || mappings(&rule)?.len() != 1 {
        return Err("Use a single variable name".into());
    }
    let mut lines = source.lines().map(str::to_owned).collect::<Vec<_>>();
    let replacing = if let Some(line) = lines.iter_mut().find(|s| {
        s.split_once('=')
            .is_some_and(|(name, _)| name.trim() == key)
    }) {
        *line = rule;
        true
    } else {
        lines.push(rule);
        false
    };
    let result = lines.join("\n");
    mappings(&result)?;
    Ok((result, replacing))
}

impl Client {
    pub(super) fn pick_response(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Right || !self.can_pick_output() {
            return;
        }
        let Some(response) = self.response.clone() else {
            return;
        };
        if !self.headers && (response.binary || !self.output().trim_start().starts_with(['{', '[']))
        {
            return;
        }
        let Some((_, _, editor)) = &self.response_editor else {
            return;
        };
        let editor = editor.clone();
        let position = event.position;
        let this = cx.weak_entity();
        editor.update(cx, |s, cx| s.unselect(window, cx));
        // Let the editor hit-test its own soft wraps, scroll position and UTF-8 boundaries.
        window.defer(cx, move |window, cx| {
            if !this.upgrade().is_some_and(|view| {
                view.read(cx)
                    .response_editor
                    .as_ref()
                    .is_some_and(|(_, _, current)| current == &editor)
            }) {
                return;
            }
            let byte = editor.update(cx, |s, cx| {
                let byte = s.cursor();
                s.set_cursor_position(s.cursor_position(), window, cx);
                byte
            });
            let _ = this.update(cx, |app, cx| app.pick_at(response, byte, position, cx));
        });
    }

    fn can_pick_output(&self) -> bool {
        matches!(self.ui.response_tab, None | Some("Raw" | "Header text"))
            && self.job.is_none()
            && !self.transcript
            && self.request_visible()
            && matches!(
                self.response_source,
                ResponseSource::Current | ResponseSource::Background
            )
            && matches!(self.data.editor_request().kind.as_str(), "HTTP" | "GraphQL")
    }

    pub(super) fn pick_at(
        &mut self,
        response: Arc<Response>,
        byte: usize,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if !self.can_pick_output() {
            return;
        }
        if !self
            .response
            .as_ref()
            .is_some_and(|r| Arc::ptr_eq(r, &response))
        {
            return;
        }
        let text = self.output();
        if !self.headers
            && text != response.body
            && response::format_body(&response.body, "").as_deref() != Ok(text)
        {
            self.message = "Open the full response before selecting an output".into();
        } else {
            match output_pick::pick(text, byte, self.headers) {
                Ok(pick) => {
                    self.output_menu = Some(Menu {
                        position,
                        response,
                        scope: self.data.environment_key(self.data.editor_request()),
                        pick,
                        name: None,
                        replace: None,
                    })
                }
                Err(e) => self.message = e,
            }
        }
        cx.notify();
    }

    pub(super) fn output_action(
        &mut self,
        action: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(menu) = self.output_menu.as_mut() else {
            return Ok(());
        };
        let request = self.data.editor_request();
        if self.data.environment_key(request) != menu.scope
            || self.job.is_some()
            || !self
                .response
                .as_ref()
                .is_some_and(|r| Arc::ptr_eq(r, &menu.response))
        {
            self.output_menu = None;
            return Err("Response changed. Select the value again.".into());
        }
        match action {
            "Copy value" => clipboard::copy(window, &menu.pick.value)?,
            "Copy JSONPath" | "Copy header name" => clipboard::copy(
                window,
                menu.pick
                    .path
                    .strip_prefix("header:")
                    .unwrap_or(&menu.pick.path),
            )?,
            "Save as variable…" | "Save variable" | "Replace variable" => {
                let Some(field) = menu.name.as_ref() else {
                    let field = cx.new(|cx| {
                        InputState::new(window, cx)
                            .default_value(menu.pick.name.clone())
                            .placeholder("Variable name")
                    });
                    field.update(cx, |field, cx| field.focus(window, cx));
                    menu.name = Some(field);
                    return Ok(());
                };
                let input = field.read(cx).value();
                let key = input.trim();
                let source = self.fields[OUTPUTS_FIELD].read(cx).value();
                let (next, replacing) = updated(&source, key, &menu.pick.path)?;
                if self.data.private_environment.lines().any(|line| {
                    line.split_once('=')
                        .is_some_and(|(name, _)| name.trim() == key)
                }) {
                    return Err("Choose a name that does not override a private variable".into());
                }
                let existing = self
                    .send_outputs
                    .get(&menu.scope)
                    .is_some_and(|c| c.0.contains_key(key))
                    || self.data.script_environment(request)?.contains_key(key)
                    || self
                        .data
                        .requests
                        .iter()
                        .filter(|r| r.collection == request.collection && r.id != request.id)
                        .any(|r| {
                            mappings(&r.outputs).is_ok_and(|m| m.iter().any(|(k, _)| *k == key))
                        });
                if (existing || replacing) && menu.replace.as_deref() != Some(key) {
                    menu.replace = Some(key.to_owned());
                    return Ok(());
                }
                let mut chain = self
                    .send_outputs
                    .get(&menu.scope)
                    .cloned()
                    .unwrap_or_default();
                chain.capture(&format!("{key} = {}", menu.pick.path), &menu.response)?;
                if chain.0.get(key) != Some(&menu.pick.value) {
                    return Err("Select the original response value".into());
                }
                self.send_outputs.insert(menu.scope.clone(), chain);
                self.fields[OUTPUTS_FIELD]
                    .update(cx, |s, cx| s.set_value(next.clone(), window, cx));
                self.data.requests[self.data.selected].outputs = next;
                self.panel = 8;
                self.row_mode = false;
                self.picker = None;
                self.ui.drawer = None;
                self.message = format!("Use {{{{{key}}}}} in the next request");
                self.schedule_save(cx);
            }
            _ => {}
        }
        self.output_menu = None;
        Ok(())
    }

    pub(super) fn output_overlay(
        &self,
        window: &Window,
        p: &theme::Palette,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let menu = self.output_menu.as_ref()?;
        let panel = v_flex()
            .id("response-variable-menu")
            .occlude()
            .rounded_lg()
            .shadow_lg()
            .p_2()
            .gap_1()
            .bg(p.editor)
            .border_1()
            .border_color(p.divider)
            .text_color(p.text)
            .on_mouse_down_out(cx.listener(|app, _, _, cx| {
                app.output_menu = None;
                cx.stop_propagation();
                cx.notify()
            }));
        let button = |name| self.button(name, 0, name, false, cx);
        let layer = div().absolute().inset_0().occlude();
        Some(if let Some(field) = &menu.name {
            let replace = menu.replace.as_deref() == Some(field.read(cx).value().trim());
            layer
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::black().opacity(0.24))
                .child(
                    panel
                        .w(px(400.))
                        .p_4()
                        .gap_3()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Save as variable"),
                        )
                        .child(div().text_color(p.muted).child("Variable name"))
                        .child(
                            self.accessibility
                                .field(68, field.read(cx).focus_handle(cx), "")
                                .child(Input::new(field)),
                        )
                        .child(div().text_color(p.muted).child("Source"))
                        .child(
                            div()
                                .font_family("Consolas")
                                .truncate()
                                .child(menu.pick.path.clone()),
                        )
                        .child(div().text_sm().child(if replace {
                            "Replace the existing variable and its rule in Scripts for this request?"
                        } else {
                            "Use immediately in this collection. The rule is saved in this request’s Scripts."
                        }))
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(button("Cancel variable"))
                                .child(button(if replace {
                                    "Replace variable"
                                } else {
                                    "Save variable"
                                })),
                        ),
                )
        } else {
            let size = window.viewport_size();
            let copy = if menu.pick.path.starts_with("header:") {
                "Copy header name"
            } else {
                "Copy JSONPath"
            };
            layer.child(
                panel
                    .absolute()
                    .w(px(204.))
                    .left(menu.position.x.min(size.width - px(212.)))
                    .top(menu.position.y.min(size.height - px(150.)))
                    .child(button("Copy value"))
                    .child(button(copy))
                    .child(div().h(px(1.)).bg(p.divider))
                    .child(button("Save as variable…")),
            )
        })
    }
}

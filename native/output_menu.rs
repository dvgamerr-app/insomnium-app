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
    pub(super) fn invalidate_changed_outputs(&mut self, cx: &App) {
        let Some(request) = self.data.requests.get(self.data.selected) else {
            return;
        };
        let source = self.fields[OUTPUTS_FIELD].read(cx).text();
        if self.send_outputs.is_empty() || source == &request.outputs {
            return;
        }
        let old = request
            .outputs
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(k, v)| (k.trim(), v.trim()));
        let next = source.to_string();
        let current = next
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(k, v)| (k.trim(), v.trim()))
            .collect::<Vec<_>>();
        for (name, path) in old {
            if !current.contains(&(name, path)) {
                for (scope, chain) in &mut self.send_outputs {
                    if scope
                        .strip_prefix(&request.collection)
                        .is_some_and(|s| s.starts_with('/'))
                    {
                        chain.0.remove(name);
                    }
                }
            }
        }
    }

    pub(super) fn manage_outputs(
        &mut self,
        action: &'static str,
        index: usize,
        confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use gpui_component::RopeExt;
        let field = &self.fields[OUTPUTS_FIELD];
        let text = field.read(cx).value();
        if matches!(action, "Add variable" | "Edit outputs") {
            if action == "Edit outputs" && self.ui.drawer == Some("Edit outputs") {
                mappings(&text)?;
                self.ui.drawer = None;
                return Ok(());
            }
            self.ui.drawer = Some("Edit outputs");
            field.update(cx, |s, cx| {
                let end = s.text().offset_to_position(s.text().len());
                s.set_cursor_position(end, window, cx);
                if action == "Add variable" && !text.is_empty() && !text.ends_with('\n') {
                    s.insert("\n".to_owned(), window, cx);
                }
            });
            return Ok(());
        }
        let mut rows = mappings(&text)?;
        let &(name, _) = rows.get(index).ok_or("Variable no longer exists")?;
        if action == "Copy output" {
            clipboard::copy(
                window,
                &format!("{{{{{}}}}}", output_completion::expression(name)),
            )?;
            self.message = "Variable reference copied".into();
        } else if !confirmed {
            self.confirm = Some(action);
            self.message =
                format!("Remove {name} and its saved rule? Click remove again to confirm.");
        } else {
            rows.remove(index);
            let next = rows
                .into_iter()
                .map(|(key, path)| format!("{key} = {path}"))
                .collect::<Vec<_>>()
                .join("\n");
            field.update(cx, |s, cx| s.set_value(next, window, cx));
            self.capture(cx);
            self.schedule_save(cx);
            self.message = "Variable removed".into();
        }
        Ok(())
    }

    pub(super) fn response_variables_view(
        &self,
        editor: Div,
        p: &theme::Palette,
        cx: &Context<Self>,
    ) -> Div {
        let source = self.fields[OUTPUTS_FIELD].read(cx).value();
        let rows = mappings(&source);
        let request = self.data.editor_request();
        let chain = self.send_outputs.get(&self.data.environment_key(request));
        let editing = self.ui.drawer == Some("Edit outputs") || rows.is_err();
        let mut pane = v_flex().p_3().gap_2().w_full().child(
            h_flex()
                .gap_1()
                .flex_wrap()
                .child(
                    self.button("Add variable", 0, "Add variable", false, cx)
                        .child(controls::icon("plus").ml_1()),
                )
                .child(
                    self.button(
                        "Edit outputs",
                        0,
                        if editing { "Done" } else { "Edit rules" },
                        editing,
                        cx,
                    )
                    .border_0(),
                )
                .child(div().flex_1())
                .when(chain.is_some_and(|c| !c.0.is_empty()), |d| {
                    d.child(
                        self.button("Clear outputs", 0, "Clear outputs", false, cx)
                            .text_xs()
                            .border_0(),
                    )
                }),
        );
        let hint = |text| {
            div()
                .text_xs()
                .text_color(p.muted)
                .whitespace_normal()
                .child(text)
        };
        if editing {
            pane = pane.child(hint("One rule per line. Use token = $.access_token, trace = header:X-Trace or code = status.")).child(editor);
        }
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => {
                return pane.child(
                    div()
                        .text_sm()
                        .whitespace_normal()
                        .text_color(theme::method("DELETE", self.data.preferences.light))
                        .child(error),
                );
            }
        };
        if rows.is_empty() {
            return pane.child(hint("Use + beside a JSON value or right-click a response header to save a variable. You can also add a rule above."));
        }
        for (i, (key, path)) in rows.into_iter().enumerate() {
            let ready = chain.is_some_and(|c| c.0.contains_key(key));
            let description = format!("{key} = {path}");
            let name = v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(key.to_owned()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(p.muted)
                        .truncate()
                        .child(path.to_owned()),
                )
                .id(("output-name", i))
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(description.clone()).build(window, cx)
                });
            let status = div()
                .text_xs()
                .text_color(p.muted)
                .when(ready, |d| {
                    d.text_color(theme::method("GET", self.data.preferences.light))
                })
                .child(if ready { "Ready" } else { "Send first" });
            let copy = self
                .button(
                    "Copy output",
                    i,
                    format!("Copy reference for {key}"),
                    false,
                    cx,
                )
                .border_0();
            let remove = self
                .button("Remove output", i, format!("Remove {key}"), false, cx)
                .border_0();
            pane = pane.child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .border_b_1()
                    .border_color(p.divider)
                    .py_2()
                    .child(name)
                    .child(status)
                    .child(copy)
                    .child(remove),
            );
        }
        pane.child(hint("Use {{name}} in another request. Clearing outputs keeps the rules and removes session values in this environment."))
    }

    pub(super) fn output_hover(&self, view: Div, cx: &Context<Self>) -> Div {
        if self.headers
            || !self.can_pick_output()
            || self.previous_method(cx).is_some()
            || self.output_menu.is_some()
            || self.ui.response_tab.is_some()
            || !self
                .response
                .as_ref()
                .is_some_and(|r| r.status.starts_with('2') && !r.binary)
            || !self.output().trim_start().starts_with(['{', '['])
            || self.output().len() > 2 * 1024 * 1024
            || !self.output().contains('\n')
        {
            return view;
        }
        let height = px((f32::from(self.data.preferences.editor_size()) * 1.45).round());
        view.relative()
            .on_mouse_move(cx.listener(move |app, event: &MouseMoveEvent, _, cx| {
                let bounds = app.response_scroll.bounds();
                let y = event.position.y - bounds.top() - px(8.);
                let top = px(8.) + height * (y / height).floor();
                let next =
                    (event.pressed_button.is_none() && y >= px(0.) && top < bounds.size.height)
                        .then_some(top);
                if app.ui.output_hover != next {
                    app.ui.output_hover = next;
                    cx.notify();
                }
            }))
            .when_some(self.ui.output_hover, |d, top| {
                d.child(
                    div()
                        .absolute()
                        .right(px(14.))
                        .top(top)
                        .size(height)
                        .id("save-json-variable")
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(theme::Palette::new(&self.data.preferences).hover)
                        .tooltip(|window, cx| {
                            gpui_component::tooltip::Tooltip::new("Save as variable")
                                .build(window, cx)
                        })
                        .child(controls::icon("plus")),
                )
            })
    }

    pub(super) fn pick_response(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let quick = event.button == MouseButton::Left
            && !self.headers
            && self.ui.response_tab.is_none()
            && self.ui.output_hover.is_some_and(|top| {
                let bounds = self.response_scroll.bounds();
                let size = px((f32::from(self.data.preferences.editor_size()) * 1.45).round());
                Bounds::new(
                    point(bounds.right() - px(14.) - size, bounds.top() + top),
                    gpui::size(size, size),
                )
                .contains(&event.position)
            });
        if (!quick && event.button != MouseButton::Right) || !self.can_pick_output() {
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
            let _ = this.update(cx, |app, cx| {
                let byte = if quick {
                    let Some(value) = app.output().get(..byte) else {
                        return;
                    };
                    let prefix = value.trim_end_matches([' ', ',', '\t']);
                    prefix.len().saturating_sub(1)
                } else {
                    byte
                };
                app.pick_at(response, byte, position, cx);
                if quick
                    && app.output_menu.is_some()
                    && let Err(e) = app.output_action("Save as variable…", window, cx)
                {
                    app.message = e;
                }
            });
        });
    }

    fn can_pick_output(&self) -> bool {
        (self.headers || self.response.as_ref().is_none_or(|r| r.large.is_none()))
            && matches!(self.ui.response_tab, None | Some("Raw" | "Header text"))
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
        if matches!(
            action,
            "Save as variable…" | "Save variable" | "Replace variable"
        ) && self.previous_method(cx).is_some()
        {
            self.output_menu = None;
            return Err("Send the changed request before saving a response variable.".into());
        }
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
                if !menu.response.status.starts_with('2') {
                    return Err("Send the request successfully before saving a variable.".into());
                }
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
            let size = window.viewport_size();
            let width = px(360.).min(size.width - px(16.));
            layer.child(panel.absolute().w(width).left(menu.position.x.min(size.width-width-px(8.))).top(menu.position.y.min((size.height-px(296.)).max(px(8.))))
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
                            "Replace the existing variable and its rule in Response variables?"
                        } else {
                            "Available immediately in this environment. Manage the rule in Response variables."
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
                    .when(
                        self.previous_method(cx).is_none() && menu.response.status.starts_with('2'),
                        |menu| {
                            menu.child(div().h(px(1.)).bg(p.divider))
                                .child(button("Save as variable…"))
                        },
                    ),
            )
        })
    }
}

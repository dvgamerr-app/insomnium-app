use super::*;
use gpui::EntityInputHandler;
use std::{collections::BTreeMap, ops::Range};

pub(super) struct Completion {
    editor: gpui::EntityId,
    panel: usize,
    scope: String,
    start: usize,
    query: String,
    selected: usize,
    scroll: ScrollHandle,
}

const EDITORS: [usize; 8] = [0, 1, 2, 3, 9, 33, 47, 56];

fn expression_start(text: &str, cursor: usize) -> Option<(usize, &str)> {
    let before = text.get(..cursor)?;
    let start = before.rfind("{{")?;
    let query = &before[start + 2..];
    (query.len() <= 128 && !query.contains(['{', '}', '\r', '\n', '|']))
        .then_some((start, query.trim()))
}

fn replacement_range(text: &str, cursor: usize, start: usize) -> Range<usize> {
    let tail = &text[cursor..];
    let spaces = tail.len() - tail.trim_start_matches([' ', '\t']).len();
    let end = if tail[spaces..].starts_with("}}") {
        cursor + spaces + 2
    } else {
        cursor
    };
    text[..start].encode_utf16().count()..text[..end].encode_utf16().count()
}

pub(super) fn expression(key: &str) -> String {
    if matches!(key, "true" | "false" | "null") || key.parse::<serde_json::Number>().is_ok() {
        format!("[\"{key}\"]")
    } else {
        key.to_owned()
    }
}

impl Client {
    pub(super) fn output_tag_options(&self) -> Vec<(String, String)> {
        let current = self.data.editor_request();
        let chain = self.send_outputs.get(&self.data.environment_key(current));
        let mut sources = BTreeMap::new();
        for request in self
            .data
            .requests
            .iter()
            .filter(|r| r.collection == current.collection && !r.outputs.is_empty())
        {
            if let Ok(rows) = runner::chain::mappings(&request.outputs) {
                for (key, _) in rows {
                    sources
                        .entry(key)
                        .and_modify(|owner| *owner = None)
                        .or_insert(Some(request));
                }
            }
        }
        sources
            .into_iter()
            .map(|(key, owner)| {
                let ready = chain.is_some_and(|c| c.0.contains_key(key));
                let source = match owner {
                    Some(request) if ready => {
                        format!("{} {}", request.request_badge(), request.name)
                    }
                    Some(request) => format!("Send {} first", request.name),
                    None if ready => "Multiple sources".to_owned(),
                    None => "Send a source first".to_owned(),
                };
                (format!("{key} · Output · {source}"), expression(key))
            })
            .collect()
    }

    pub(super) fn watch_output_completion(&self, window: &Window, cx: &mut Context<Self>) {
        for target in EDITORS {
            let Some(field) = self.fields.0[target].as_ref() else {
                continue;
            };
            cx.subscribe_in(field, window, move |app, input, event, window, cx| {
                if app.fields.0[target]
                    .as_ref()
                    .is_none_or(|field| field.entity_id() != input.entity_id())
                {
                    return;
                }
                match event {
                    InputEvent::Change => {
                        app.update_output_completion(target, input, window, cx);
                    }
                    InputEvent::Blur
                        if app.picker.as_ref().is_some_and(|picker| {
                            picker.target == target && picker.completion.is_some()
                        }) =>
                    {
                        app.picker = None;
                        cx.notify();
                    }
                    _ => {}
                }
            })
            .detach();
        }
    }

    fn update_output_completion(
        &mut self,
        target: usize,
        input: &Entity<InputState>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.completion.is_none())
        {
            return;
        }
        let editor = input.read(cx);
        let active = editor.focus_handle(cx).is_focused(window)
            && self.ui.active_tool != Some(Tool::Runner)
            && !self.git_ui.visible
            && self.collections.page.is_none()
            && (self.job.is_none() || self.message_tag_action("Pick tag", target));
        if !active {
            return;
        }
        let cursor = editor.cursor();
        let text = editor.text();
        if self.picker.is_none()
            && (cursor < 2 || text.byte(cursor - 1) != b'{' || text.byte(cursor - 2) != b'{')
        {
            return;
        }
        let offset = text.floor_char_boundary(cursor.saturating_sub(130));
        let prefix = text.slice(offset..cursor).to_string();
        let context =
            expression_start(&prefix, prefix.len()).map(|(start, query)| (start + offset, query));
        if let Some((start, query)) = context {
            if let Some(picker) = self.picker.as_mut()
                && let Some(completion) = picker.completion.as_mut()
                && completion.editor == input.entity_id()
                && completion.panel == self.panel
                && completion.start == start
            {
                completion.query = query.to_lowercase();
                completion.selected = 0;
                completion.scroll.scroll_to_top_of_item(0);
                cx.notify();
                return;
            }
            if query.is_empty() {
                let request = self.data.editor_request();
                let mut options: Vec<_> = self
                    .input_tags()
                    .into_iter()
                    .filter(|(_, expression)| !expression.starts_with("{%"))
                    .collect();
                options.sort_by_key(|(title, _)| category(title).0);
                self.picker = Some(TagPicker {
                    chosen: None,
                    error: None,
                    page: 0,
                    page_search: String::new(),
                    target,
                    options,
                    session: self.job.clone(),
                    completion: Some(Completion {
                        editor: input.entity_id(),
                        panel: self.panel,
                        scope: self.data.environment_key(request),
                        start,
                        query: String::new(),
                        selected: 0,
                        scroll: ScrollHandle::new(),
                    }),
                });
                cx.notify();
                return;
            }
        }
        if self.picker.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn intercept_output_completion(&self, cx: &mut Context<Self>) -> gpui::Subscription {
        let client = cx.weak_entity();
        cx.intercept_keystrokes(move |event, window, cx| {
            if !matches!(
                event.keystroke.key.as_str(),
                "enter" | "tab" | "escape" | "up" | "down" | "left" | "right" | "home" | "end"
            ) {
                return;
            }
            if let Some(client) = client.upgrade() {
                client.update(cx, |app, cx| {
                    if app.output_menu.is_some() {
                        match event.keystroke.key.as_str() {
                            "escape" => app.output_menu = None,
                            "enter" => app.dispatch("Save variable", 0, window, cx),
                            _ => return,
                        }
                        cx.stop_propagation();
                        window.prevent_default();
                        cx.notify();
                    } else {
                        app.output_completion_key(&event.keystroke, window, cx);
                    }
                });
            }
        })
    }

    fn output_completion_key(
        &mut self,
        stroke: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        let Some(completion) = picker.completion.as_mut() else {
            return;
        };
        let state = self.fields[picker.target].read(cx);
        if !state.focus_handle(cx).is_focused(window) {
            return;
        }
        if !expression_start(&state.value(), state.cursor()).is_some_and(|(start, query)| {
            start == completion.start && query.to_lowercase() == completion.query
        }) {
            self.picker = None;
            cx.notify();
            return;
        }
        if stroke.modifiers.control || stroke.modifiers.alt || stroke.modifiers.platform {
            return;
        }
        let selected = completion.selected;
        let matching = matching_options(&picker.options, &completion.query);
        match stroke.key.as_str() {
            "escape" => self.picker = None,
            "up" if !matching.is_empty() => {
                completion.selected = selected.saturating_sub(1);
                completion
                    .scroll
                    .scroll_to_item(completion.selected % review::PAGE_SIZE);
            }
            "down" if !matching.is_empty() => {
                completion.selected = (selected + 1).min(matching.len() - 1);
                completion
                    .scroll
                    .scroll_to_item(completion.selected % review::PAGE_SIZE);
            }
            "enter" | "tab" if !stroke.modifiers.shift => {
                let Some(&index) = matching.get(selected) else {
                    return;
                };
                self.dispatch("Choose tag", index, window, cx);
            }
            "left" | "right" | "home" | "end" => {
                self.picker = None;
                cx.notify();
                return;
            }
            _ => return,
        }
        cx.stop_propagation();
        window.prevent_default();
        cx.notify();
    }

    pub(super) fn accept_output_completion(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let picker = self.picker.take().ok_or("Type {{ to reopen suggestions")?;
        let completion = picker.completion.ok_or("Type {{ to reopen suggestions")?;
        let option = picker.options.get(index).ok_or("Choose a tag again")?;
        let field = &self.fields[picker.target];
        let state = field.read(cx);
        let text = state.value();
        let cursor = state.cursor();
        let request = self.data.editor_request();
        if completion.editor != field.entity_id()
            || completion.panel != self.panel
            || completion.scope != self.data.environment_key(request)
            || !expression_start(&text, cursor).is_some_and(|(start, query)| {
                start == completion.start && query.to_lowercase() == completion.query
            })
            || !self.input_tags().contains(option)
        {
            return Err("Template suggestions changed. Type {{ to reopen them.".into());
        }
        let range = replacement_range(&text, cursor, completion.start);
        let insertion = if option.0.contains(" · Output · ") {
            format!("{{{{{}}}}}", option.1)
        } else {
            format!("{{{{ {} }}}}", option.1)
        };
        field.update(cx, |state, cx| {
            state.replace_text_in_range(Some(range), &insertion, window, cx);
            state.focus(window, cx);
        });
        Ok(())
    }

    pub(super) fn completion_offset(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Point<Pixels> {
        use gpui_component::input::RopeExt;
        let Some(picker) = self.picker.as_ref().filter(|p| p.completion.is_some()) else {
            return Point::default();
        };
        self.fields[picker.target].update(cx, |input, cx| {
            let cursor = input.text().offset_to_offset_utf16(input.cursor());
            input
                .bounds_for_range(cursor..cursor, Bounds::default(), window, cx)
                .map(|bounds| bounds.bottom_left())
                .unwrap_or_default()
        })
    }

    pub(super) fn completion_popup(
        &self,
        target: usize,
        offset: Point<Pixels>,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let picker = self.picker.as_ref().filter(|p| p.target == target)?;
        let palette = theme::Palette::new(&self.data.preferences);
        let Some(completion) = picker.completion.as_ref() else {
            let menu = self.template_menu(picker, &palette, cx);
            return Some(if matches!(target, 0..=2 | 33 | 56) {
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size(px(0.))
                    .child(chrome::menu_anchor(menu, Corner::TopLeft))
            } else {
                chrome::menu_anchor(menu, Corner::TopLeft)
            });
        };
        let menu = chrome::popover_panel(&palette)
            .w(rems(24.))
            .p_1()
            .child(self.output_completion_view(picker, completion, cx))
            .child(
                div()
                    .border_t_1()
                    .border_color(palette.divider)
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(palette.muted)
                    .child("Enter or Tab to insert · Esc to close"),
            );
        Some(
            div()
                .absolute()
                .left_0()
                .size(px(0.))
                .when(matches!(target, 0..=2 | 33 | 56), |d| {
                    d.top(offset.y + px(6.))
                })
                .when(!matches!(target, 0..=2 | 33 | 56), |d| d.top(relative(1.)))
                .child(
                    deferred(
                        anchored()
                            .anchor(Corner::TopLeft)
                            .offset(point(offset.x + px(4.), px(4.)))
                            .snap_to_window_with_margin(px(8.))
                            .child(menu),
                    )
                    .with_priority(2),
                ),
        )
    }

    fn template_menu(
        &self,
        picker: &TagPicker,
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Div {
        let (matches, page) = picker.results(&self.fields[51].read(cx).value());
        let pages = matches.len().div_ceil(review::PAGE_SIZE);
        let search = &self.fields[51];
        let expression = &self.fields[52];
        let options = self
            .accessibility
            .pane(v_flex(), "tag-options", cx)
            .w_full()
            .max_h(rems(12.))
            .overflow_y_scroll()
            .when(matches.is_empty(), |d| {
                d.child(
                    div()
                        .p_2()
                        .text_color(palette.muted)
                        .child("No matches. Enter a custom expression below."),
                )
            })
            .children(
                matches
                    .into_iter()
                    .skip(page * review::PAGE_SIZE)
                    .take(review::PAGE_SIZE)
                    .map(|i| {
                        let title = &picker.options[i].0;
                        h_flex()
                            .w_full()
                            .flex_none()
                            .gap_1()
                            .child(div().flex_1().min_w_0().child(self.button(
                                "Choose tag",
                                i,
                                title.clone(),
                                picker.chosen == Some(i),
                                cx,
                            )))
                            .child(self.button("Edit tag", i, title.clone(), false, cx))
                    }),
            );
        chrome::popover_panel(palette)
            .w(rems(24.))
            .p_2()
            .gap_1()
            .text_xs()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div().min_w_0().flex_1().child(
                            self.accessibility
                                .field(51, search.read(cx).focus_handle(cx), "")
                                .child(
                                    Input::new(search)
                                        .prefix(controls::icon("search"))
                                        .cleanable(true),
                                ),
                        ),
                    )
                    .child(
                        self.button("Dismiss tags", 0, "Dismiss tags", false, cx)
                            .border_0()
                            .text_xs(),
                    ),
            )
            .child(options)
            .when(pages > 1, |d| {
                d.child(
                    h_flex()
                        .gap_2()
                        .justify_center()
                        .when(page > 0, |row| {
                            row.child(self.button("Tag page", page - 1, "Previous tags", false, cx))
                        })
                        .child(format!("{} / {pages}", page + 1))
                        .when(page + 1 < pages, |row| {
                            row.child(self.button("Tag page", page + 1, "Next tags", false, cx))
                        }),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .border_t_1()
                    .border_color(palette.divider)
                    .pt_2()
                    .child(
                        div().min_w_0().flex_1().child(
                            self.accessibility
                                .field(52, expression.read(cx).focus_handle(cx), "")
                                .child(Input::new(expression)),
                        ),
                    )
                    .child(
                        self.button("Insert expression", 0, "Insert expression", false, cx)
                            .text_xs(),
                    ),
            )
            .when_some(picker.error.clone(), |d, error| {
                d.child(
                    div()
                        .whitespace_normal()
                        .text_color(theme::method("DELETE", self.data.preferences.light))
                        .child(error),
                )
            })
    }

    fn output_completion_view(
        &self,
        picker: &TagPicker,
        completion: &Completion,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let matching = matching_options(&picker.options, &completion.query);
        let selected = completion.selected;
        let page = selected / review::PAGE_SIZE;
        let mut previous = None;
        self.accessibility
            .pane(v_flex(), "output-completion", cx)
            .items_start()
            .max_h(rems(12.))
            .overflow_y_scroll()
            .track_scroll(&completion.scroll)
            .when(matching.is_empty(), |d| {
                d.child(
                    div()
                        .p_2()
                        .text_sm()
                        .child("No matching variables or functions"),
                )
            })
            .children(
                matching
                    .into_iter()
                    .enumerate()
                    .skip(page * review::PAGE_SIZE)
                    .take(review::PAGE_SIZE)
                    .map(|(row, index)| {
                        let title = &picker.options[index].0;
                        let group = category(title).1;
                        let header = previous.replace(group) != Some(group);
                        v_flex()
                            .flex_none()
                            .w_full()
                            .when(header, |d| {
                                d.child(
                                    div()
                                        .px_2()
                                        .py_1()
                                        .text_xs()
                                        .text_color(
                                            theme::Palette::new(&self.data.preferences).muted,
                                        )
                                        .child(group),
                                )
                            })
                            .child(self.button(
                                "Choose tag",
                                index,
                                title.clone(),
                                row == selected,
                                cx,
                            ))
                    }),
            )
    }
}

fn category(title: &str) -> (u8, &'static str) {
    if title.contains(" · Output · ") {
        (0, "Request variables")
    } else if title.starts_with("Response · ") || title.starts_with("Request · ") {
        (2, "References")
    } else if title.contains(" · ") {
        (1, "Environment and session")
    } else {
        (3, "Built-in")
    }
}

fn matching_options(options: &[(String, String)], query: &str) -> Vec<usize> {
    options
        .iter()
        .enumerate()
        .filter(|(_, (title, expression))| {
            title.to_lowercase().starts_with(query) || expression.to_lowercase().starts_with(query)
        })
        .map(|(idx, _)| idx)
        .collect()
}

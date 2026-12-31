use super::*;
use gpui::EntityInputHandler;
use std::{collections::BTreeSet, ops::Range};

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

impl Client {
    pub(super) fn output_tag_options(&self) -> Vec<(String, String)> {
        let current = self.data.editor_request();
        let mut keys = BTreeSet::new();
        for request in self
            .data
            .requests
            .iter()
            .filter(|r| r.collection == current.collection)
        {
            if let Ok(mappings) = runner::chain::mappings(&request.outputs) {
                keys.extend(mappings.into_iter().map(|(key, _)| key));
            }
        }
        if let Some(chain) = self.send_outputs.get(&self.data.environment_key(current)) {
            keys.extend(chain.0.keys().map(String::as_str));
        }
        keys.into_iter()
            .map(|key| {
                let expression = if matches!(key, "true" | "false" | "null")
                    || key.parse::<serde_json::Number>().is_ok()
                {
                    format!("[\"{key}\"]")
                } else {
                    key.to_owned()
                };
                (format!("{key} · Output"), expression)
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
                options.sort_by_key(|(title, _)| !title.ends_with(" · Output"));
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
        let insertion = format!("{{{{ {} }}}}", option.1);
        field.update(cx, |state, cx| {
            state.replace_text_in_range(Some(range), &insertion, window, cx);
            state.focus(window, cx);
        });
        Ok(())
    }

    pub(super) fn output_completion_view(
        &self,
        picker: &TagPicker,
        completion: &Completion,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let matching = matching_options(&picker.options, &completion.query);
        let selected = completion.selected;
        let page = selected / review::PAGE_SIZE;
        self.accessibility
            .pane(v_flex(), "output-completion", cx)
            .items_start()
            .max_h(px(128.))
            .overflow_y_scroll()
            .track_scroll(&completion.scroll)
            .when(matching.is_empty(), |d| {
                d.child(div().text_xs().child("No matching tags"))
            })
            .children(
                matching
                    .into_iter()
                    .enumerate()
                    .skip(page * review::PAGE_SIZE)
                    .take(review::PAGE_SIZE)
                    .map(|(row, index)| {
                        self.button(
                            "Choose tag",
                            index,
                            picker.options[index].0.clone(),
                            row == selected,
                            cx,
                        )
                    }),
            )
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

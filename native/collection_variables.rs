use super::*;

#[derive(Default)]
pub(super) struct VariableEditor {
    owner: Option<(String, EntityId)>,
    search: Option<Entity<InputState>>,
    key: Option<Entity<InputState>>,
    value: Option<Entity<InputState>>,
    editing: Option<usize>,
    bulk: bool,
    menu: Option<usize>,
    detail: Option<usize>,
    deleting: bool,
    error: Option<String>,
    _blur: Vec<Subscription>,
}

const NEW: usize = usize::MAX;

fn assignment(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start();
    let (key, value) = line.split_once('=')?;
    let key = key.trim();
    (!key.is_empty() && !key.starts_with('#')).then_some((key, value))
}

pub(super) fn validate_source(source: &str) -> Result<(), String> {
    let mut keys = std::collections::HashSet::new();
    for (index, line) in source.lines().enumerate() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, _) = assignment(line)
            .ok_or_else(|| format!("Line {} needs a key and an equals sign.", index + 1))?;
        if !keys.insert(key) {
            return Err(format!("Line {} repeats the key “{key}”.", index + 1));
        }
    }
    Ok(())
}

fn replace_line(source: &str, index: usize, replacement: &str) -> String {
    let mut output = String::new();
    if index == NEW {
        output.push_str(source);
        if !source.is_empty() && !source.ends_with('\n') {
            output.push_str(if source.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            });
        }
        output.push_str(replacement);
    } else {
        for (line, text) in source.split_inclusive('\n').enumerate() {
            if line != index {
                output.push_str(text);
            } else if !replacement.is_empty() {
                output.push_str(replacement);
                if text.ends_with("\r\n") {
                    output.push_str("\r\n");
                } else if text.ends_with('\n') {
                    output.push('\n');
                }
            }
        }
    }
    output
}

impl Client {
    pub(super) fn prepare_variables(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = (self.edited_scope.clone(), self.fields[30].entity_id());
        if self.variables.owner.as_ref() == Some(&owner) {
            return;
        }
        let search = Self::editor(19, "", "Filter variables", window, cx);
        cx.subscribe(&search, |app, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                app.variables.menu = None;
                cx.notify();
            }
        })
        .detach();
        let key = Self::editor(19, "", "Key", window, cx);
        let value = Self::editor(19, "", "Value", window, cx);
        let mut blur = Vec::new();
        for input in [&key, &value] {
            blur.push(cx.on_blur(
                &input.read(cx).focus_handle(cx),
                window,
                |app, window, cx| {
                    if app.ui.active_tool == Some(Tool::Manage)
                        && app.ui.manage_section == 2
                        && app.variables.editing.is_some()
                        && ![&app.variables.key, &app.variables.value]
                            .into_iter()
                            .any(|input| {
                                input.as_ref().is_some_and(|input| {
                                    input.read(cx).focus_handle(cx).is_focused(window)
                                })
                            })
                    {
                        app.variables.error = app.apply_variable(window, cx).err();
                        cx.notify();
                    }
                },
            ));
        }
        self.variables = VariableEditor {
            owner: Some(owner),
            search: Some(search),
            key: Some(key),
            value: Some(value),
            _blur: blur,
            ..Default::default()
        };
    }

    fn write_variables(
        &mut self,
        source: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        validate_source(&source)?;
        self.fields[30].update(cx, |input, cx| input.set_value(source, window, cx));
        self.capture(cx);
        self.schedule_save(cx);
        Ok(())
    }

    pub(super) fn check_bulk_variables(&self, cx: &App) -> Result<(), String> {
        if self.variables.bulk {
            let value = self.fields[30].read(cx).value();
            let saved = self
                .data
                .preferences
                .scopes
                .get(&self.edited_scope)
                .map_or("", String::as_str);
            if value.as_str() != saved {
                validate_source(&value)?;
            }
        }
        Ok(())
    }
    pub(super) fn apply_variable(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(index) = self.variables.editing else {
            return Ok(());
        };
        let key = self.variables.key.as_ref().unwrap().read(cx).value();
        let value = self.variables.value.as_ref().unwrap().read(cx).value();
        let key = key.trim();
        if index == NEW && key.is_empty() && value.is_empty() {
            self.variables.editing = None;
            return Ok(());
        }
        if key.is_empty() || key.starts_with('#') || key.contains(['=', '\r', '\n']) {
            return Err("Enter a key without an equals sign or line break.".into());
        }
        if value.contains(['\r', '\n']) {
            return Err("Enter a single-line variable value.".into());
        }
        let source = self.fields[30].read(cx).value();
        let replacement = format!("{key}={value}");
        let updated = replace_line(&source, index, &replacement);
        if updated != source.as_str() {
            self.write_variables(updated, window, cx)?;
        }
        self.variables.editing = None;
        Ok(())
    }

    fn edit_variable(
        &mut self,
        index: usize,
        value_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.variables.editing != Some(index) {
            self.apply_variable(window, cx)?;
            let source = self.fields[30].read(cx).value();
            let (key, value) = if index == NEW {
                ("", "")
            } else {
                source
                    .lines()
                    .nth(index)
                    .and_then(assignment)
                    .ok_or("Variable changed.")?
            };
            for (input, text) in [
                (self.variables.key.as_ref().unwrap(), key),
                (self.variables.value.as_ref().unwrap(), value),
            ] {
                input.update(cx, |input, cx| input.set_value(text.to_owned(), window, cx));
            }
            self.variables.editing = Some(index);
        }
        let input = if value_focus {
            &self.variables.value
        } else {
            &self.variables.key
        };
        input
            .as_ref()
            .unwrap()
            .read(cx)
            .focus_handle(cx)
            .focus(window);
        Ok(())
    }

    pub(super) fn variable_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.prepare_variables(window, cx);
        self.variables.error = None;
        let result = self.handle_variable_action(action, index, window, cx);
        if let Err(error) = result {
            self.variables.error = Some(error);
        }
        cx.notify();
        Ok(())
    }

    fn handle_variable_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let menu = self.variables.menu;
        let deleting = self.variables.deleting;
        self.variables.menu = None;
        self.variables.deleting = false;
        let detail = self.variables.detail.take();
        match action {
            "Var:detail" => {
                self.apply_variable(window, cx)?;
                self.variables.detail = (detail != Some(index)).then_some(index);
            }
            "Var:revert" => {
                let original = self
                    .data
                    .preferences
                    .scopes
                    .get(&self.edited_scope)
                    .cloned()
                    .unwrap_or_default();
                self.fields[30].update(cx, |s, cx| s.set_value(original, window, cx));
            }
            "Var:focus" => self
                .variables
                .search
                .as_ref()
                .unwrap()
                .read(cx)
                .focus_handle(cx)
                .focus(window),
            "Var:table" => {
                validate_source(&self.fields[30].read(cx).value())?;
                self.variables.bulk = false;
            }
            "Var:bulk" => {
                self.apply_variable(window, cx)?;
                self.variables.bulk = true;
                self.fields[30].read(cx).focus_handle(cx).focus(window);
            }
            "Var:cancel" => self.variables.editing = None,
            "Var:apply" => self.apply_variable(window, cx)?,
            "Var:key" | "Var:value" => {
                self.edit_variable(index, action == "Var:value", window, cx)?;
            }
            "Var:paste" => {
                let clipboard = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .ok_or("Clipboard has no text.")?;
                let rows = clipboard
                    .lines()
                    .map(|line| {
                        line.split_once('\t')
                            .filter(|(key, _)| !key.contains('='))
                            .map_or_else(
                                || line.to_owned(),
                                |(key, value)| format!("{key}={value}"),
                            )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                validate_source(&rows)?;
                let source = self.fields[30].read(cx).value();
                let combined = replace_line(&source, NEW, &rows);
                validate_source(&combined)?;
                self.apply_variable(window, cx)?;
                let source = self.fields[30].read(cx).value();
                self.write_variables(replace_line(&source, NEW, &rows), window, cx)?;
            }
            "Var:menu" => {
                self.apply_variable(window, cx)?;
                self.variables.menu = (menu != Some(index)).then_some(index);
            }
            "Var:cancel-menu" => {}
            _ => {
                let source = self.fields[30].read(cx).value();
                let (key, value) = source
                    .lines()
                    .nth(index)
                    .and_then(assignment)
                    .ok_or("Variable changed.")?;
                match action {
                    "Var:copy-value" => clipboard::copy(window, value)?,
                    "Var:copy-reference" => {
                        let reference = if !matches!(key, "true" | "false" | "null")
                            && key.chars().enumerate().all(|(index, ch)| {
                                ch == '_'
                                    || ch.is_ascii_alphabetic()
                                    || (index > 0 && ch.is_ascii_digit())
                            }) {
                            format!("{{{{{key}}}}}")
                        } else {
                            format!("{{{{ [{}] }}}}", serde_json::Value::String(key.into()))
                        };
                        clipboard::copy(window, &reference)?;
                    }
                    "Var:duplicate" => {
                        let mut suffix = 1;
                        let key = loop {
                            let candidate = if suffix == 1 {
                                format!("{key}_copy")
                            } else {
                                format!("{key}_copy{suffix}")
                            };
                            if !source
                                .lines()
                                .filter_map(assignment)
                                .any(|(k, _)| k == candidate)
                            {
                                break candidate;
                            }
                            suffix += 1;
                        };
                        let new_index = source.lines().count();
                        self.write_variables(
                            replace_line(&source, NEW, &format!("{key}={value}")),
                            window,
                            cx,
                        )?;
                        self.edit_variable(new_index, false, window, cx)?;
                    }
                    "Var:delete" => {
                        self.variables.menu = Some(index);
                        self.variables.deleting = true;
                    }
                    "Var:confirm-delete" if menu == Some(index) && deleting => {
                        self.write_variables(replace_line(&source, index, ""), window, cx)?;
                    }
                    _ => return Err("Variable action is no longer available.".into()),
                }
            }
        }
        Ok(())
    }

    pub(super) fn variable_keys(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let state = &self.variables;
        if state.bulk {
            return false;
        }
        let focused = |input: &Option<Entity<InputState>>| {
            input
                .as_ref()
                .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window))
        };
        let key_focus = focused(&state.key);
        let value_focus = focused(&state.value);
        let action = if mods.control && key == "f" {
            ("Var:focus", 0)
        } else if mods.control
            && key == "v"
            && !focused(&state.search)
            && cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .is_some_and(|text| text.trim_end_matches(['\r', '\n']).contains(['\n', '\t']))
        {
            ("Var:paste", 0)
        } else if let Some(index) = state.editing.filter(|_| key_focus || value_focus) {
            match key {
                "escape" => ("Var:cancel", index),

                "tab" if key_focus && !mods.shift => ("Var:value", index),
                "tab" if value_focus && mods.shift => ("Var:key", index),
                "tab" | "enter" => {
                    let backwards = mods.shift && key == "tab";
                    let next = if backwards { "Var:value" } else { "Var:key" };
                    let filter = state
                        .search
                        .as_ref()
                        .unwrap()
                        .read(cx)
                        .value()
                        .to_lowercase();
                    let source = self.fields[30].read(cx).value();
                    let mut visible = source.lines().enumerate().filter_map(|(i, line)| {
                        assignment(line).and_then(|(k, v)| {
                            (k.to_lowercase().contains(&filter)
                                || v.to_lowercase().contains(&filter))
                            .then_some(i)
                        })
                    });
                    let target = if backwards {
                        visible.take_while(|&i| i < index).last()
                    } else {
                        Some(visible.find(|&i| i > index).unwrap_or(NEW)).filter(|_| index != NEW)
                    };
                    match target {
                        Some(target) => (next, target),
                        None => ("Var:apply", index),
                    }
                }
                _ => return false,
            }
        } else if key == "escape" && state.menu.is_some() {
            ("Var:cancel-menu", 0)
        } else {
            return false;
        };
        let _ = self.variable_action(action.0, action.1, window, cx);
        if self.variables.editing.is_none() && matches!(action.0, "Var:apply" | "Var:cancel") {
            self.variables
                .search
                .as_ref()
                .unwrap()
                .read(cx)
                .focus_handle(cx)
                .focus(window);
        }
        true
    }

    pub(super) fn variables_view(&self, cx: &Context<Self>) -> Div {
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs);
        let state = &self.variables;
        let source = self.fields[30].read(cx).value();
        let invalid = validate_source(&source).err();
        let invalid_bulk = state.bulk && invalid.is_some();
        let scope = if self.edited_scope.ends_with('/') {
            "Collection"
        } else {
            "Folder"
        };
        let text_cell = || div().flex_1().min_w_0();
        let status_cell = || div().w(rems(6.)).flex_shrink_0().truncate().text_xs();
        let actions_cell = || div().w(rems(2.5)).flex_shrink_0();

        let mut content = v_flex().w_full().min_w_0().gap_3().text_sm()
            .child(div().text_color(palette.muted).child(
                "These variables are shared in workspace files. Keep credentials in Private environment.",
            ))
            .child(
                h_flex().gap_2()
                    .child(self.button("Var:table", 0, "Table", !state.bulk, cx))
                    .child(self.button("Var:bulk", 0, "Bulk Edit", state.bulk, cx))
                    .when(!state.bulk, |d| {
                        d.child(self.button("Var:paste", 0, "Paste rows", false, cx))
                    }),
            )
            .when_some(state.error.clone(), |d, error| {
                d.child(div().text_color(theme::method("DELETE", self.data.preferences.light)).child(error))
            })
            .when_some(invalid, |d, error| {
                d.child(div().text_color(theme::method("DELETE", self.data.preferences.light)).child(error))
            });
        if state.bulk {
            return content
                .when(invalid_bulk, |d| {
                    d.child(self.button("Var:revert", 0, "Restore last valid edit", false, cx))
                })
                .child("One key=value per line, for example region=west")
                .child(
                    self.accessibility
                        .field(30, self.fields[30].read(cx).focus_handle(cx), "")
                        .child(Input::new(&self.fields[30]).h(rems(12.))),
                );
        }
        let Some(search) = state.search.as_ref() else {
            return content;
        };
        let filter = search.read(cx).value().to_lowercase();
        let collection = self.edited_scope.split('/').next().unwrap_or_default();
        let environment = self
            .data
            .preferences
            .selected_env
            .get(collection)
            .map_or("", String::as_str);
        let environment_key = format!("{collection}/{environment}");
        let named = if environment_key == self.context_key() {
            self.fields[29].read(cx).value()
        } else {
            self.data
                .preferences
                .environments
                .get(&environment_key)
                .map_or_else(SharedString::default, |text| {
                    SharedString::from(text.clone())
                })
        };
        let private = self.fields[20].read(cx).value();
        let private_keys: std::collections::HashSet<_> = private
            .lines()
            .filter_map(assignment)
            .map(|(k, _)| k)
            .collect();
        let named_keys: std::collections::HashSet<_> = named
            .lines()
            .filter_map(assignment)
            .map(|(k, _)| k)
            .collect();
        let cell = |field: &Entity<InputState>, index: usize, label: &str| {
            self.accessibility
                .environment_import_field(
                    12000 + index,
                    field.read(cx).focus_handle(cx),
                    label.into(),
                    false,
                )
                .child(Input::new(field))
        };
        content = content.child(cell(search, 0, "Search variables")).child(
            h_flex()
                .gap_2()
                .px_1()
                .text_color(palette.muted)
                .child(text_cell().child("Key"))
                .child(text_cell().child("Value"))
                .child(status_cell().child("Status"))
                .child(actions_cell()),
        );
        let mut matches = 0;
        for (index, (key, value)) in source
            .lines()
            .enumerate()
            .filter_map(|(i, line)| assignment(line).map(|row| (i, row)))
        {
            if state.editing != Some(index)
                && !key.to_lowercase().contains(&filter)
                && !value.to_lowercase().contains(&filter)
            {
                continue;
            }
            matches += 1;
            let (status, explanation) = if private_keys.contains(key) {
                (
                    "Overridden",
                    "Private environment takes precedence.".to_owned(),
                )
            } else if named_keys.contains(key) {
                (
                    "Overridden",
                    if environment.is_empty() {
                        "Base environment takes precedence.".to_owned()
                    } else {
                        format!("{environment} environment takes precedence.")
                    },
                )
            } else {
                (
                    "Active",
                    format!(
                        "Applies in this {}. Descendant folders can override it.",
                        scope.to_lowercase()
                    ),
                )
            };
            let edit_cell = |action, label: &str| {
                let tooltip = label.to_owned();
                self.button(action, index, label.to_owned(), false, cx)
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .border_0()
                    .bg(palette.editor)
                    .justify_start()
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                    })
            };
            let row = h_flex()
                .gap_2()
                .items_center()
                .px_1()
                .py_1()
                .border_b_1()
                .border_color(palette.divider)
                .child(text_cell().child(if state.editing == Some(index) {
                    div().child(cell(state.key.as_ref().unwrap(), 1, "Variable key"))
                } else {
                    div().child(edit_cell("Var:key", key))
                }))
                .child(text_cell().child(if state.editing == Some(index) {
                    div().child(cell(state.value.as_ref().unwrap(), 2, "Variable value"))
                } else {
                    div().child(edit_cell(
                        "Var:value",
                        if value.is_empty() { "Set value" } else { value },
                    ))
                }))
                .child(
                    status_cell()
                        .id(("variable-status", index))
                        .text_color(palette.muted)
                        .child(
                            self.button(
                                "Var:detail",
                                index,
                                status,
                                state.detail == Some(index),
                                cx,
                            )
                            .border_0()
                            .px_1()
                            .text_xs(),
                        )
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(explanation.clone())
                                .build(window, cx)
                        }),
                )
                .child(
                    actions_cell().child(
                        self.button("Var:menu", index, "⋯", state.menu == Some(index), cx)
                            .tooltip(|window, cx| {
                                gpui_component::tooltip::Tooltip::new("Variable actions")
                                    .build(window, cx)
                            }),
                    ),
                );
            content = content.child(row);
            if state.detail == Some(index) {
                let mut probe = Request::empty_editor();
                probe.collection = collection.to_owned();
                probe.folder = self
                    .edited_scope
                    .split_once('/')
                    .map_or("", |(_, path)| path)
                    .to_owned();
                let mut layers = Vec::new();
                for (label, values) in self.data.named_layers(&probe).into_iter().rev() {
                    if let Some((_, raw)) = values
                        .lines()
                        .rev()
                        .filter_map(assignment)
                        .find(|(k, _)| *k == key)
                    {
                        let value = if label == "Private" {
                            "••••••".to_owned()
                        } else {
                            raw.to_owned()
                        };
                        let active = layers.is_empty();
                        layers.push(
                            h_flex()
                                .gap_2()
                                .child(div().w(rems(8.)).truncate().child(label))
                                .child(div().flex_1().min_w_0().truncate().child(value))
                                .when(active, |d| d.child("Active")),
                        );
                    }
                }
                content = content.child(
                    v_flex()
                        .bg(palette.sidebar)
                        .rounded_md()
                        .p_3()
                        .gap_2()
                        .text_xs()
                        .child(format!(
                            "Resolution in {}",
                            self.edited_scope.trim_end_matches('/')
                        ))
                        .children(layers),
                );
            }
            if state.menu == Some(index) {
                let menu = h_flex().flex_wrap().gap_2().px_1();
                content = content.child(if state.deleting {
                    menu.child(format!("Delete variable “{key}”?"))
                        .child(self.button(
                            "Var:confirm-delete",
                            index,
                            "Delete variable",
                            false,
                            cx,
                        ))
                        .child(self.button("Var:cancel-menu", index, "Cancel", false, cx))
                } else {
                    menu.child(self.button("Var:copy-value", index, "Copy value", false, cx))
                        .child(self.button(
                            "Var:copy-reference",
                            index,
                            "Copy reference",
                            false,
                            cx,
                        ))
                        .child(self.button("Var:duplicate", index, "Duplicate", false, cx))
                        .child(self.button("Var:delete", index, "Delete…", false, cx))
                });
            }
        }
        if matches == 0 && !filter.is_empty() {
            content = content.child(
                div()
                    .text_color(palette.muted)
                    .child("No matching variables."),
            );
        }
        if state.editing == Some(NEW) {
            content = content.child(
                h_flex()
                    .gap_2()
                    .px_1()
                    .child(text_cell().child(cell(state.key.as_ref().unwrap(), 1, "Variable key")))
                    .child(text_cell().child(cell(
                        state.value.as_ref().unwrap(),
                        2,
                        "Variable value",
                    )))
                    .child(status_cell())
                    .child(actions_cell()),
            );
        } else {
            content = content.child(
                h_flex()
                    .gap_2()
                    .px_1()
                    .child(
                        text_cell().child(
                            self.button("Var:key", NEW, "+ Add variable", false, cx)
                                .w_full(),
                        ),
                    )
                    .child(
                        text_cell()
                            .child(self.button("Var:value", NEW, "Value", false, cx).w_full()),
                    )
                    .child(status_cell())
                    .child(actions_cell()),
            );
        }
        content.when(state.editing.is_some(), |d| {
            d.child(
                h_flex()
                    .gap_2()
                    .child(self.button("Var:apply", 0, "Apply edit", false, cx))
                    .child(self.button("Var:cancel", 0, "Cancel edit", false, cx)),
            )
        })
    }
}

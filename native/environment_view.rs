use super::*;

const DISABLED: &str = "# disabled: ";
const ROWS_PER_PAGE: usize = 24;

#[derive(Default)]
pub(super) struct EnvironmentEditor {
    owner: Option<EntityId>,
    search: Option<Entity<InputState>>,
    _search_subscription: Option<Subscription>,
    draft: Option<Draft>,
    deletion: Option<PrivateDeletion>,
    create: bool,
    bulk: bool,
    private_bulk: bool,
    page: usize,
    names_page: usize,
}

struct PrivateDeletion {
    line: usize,
    key: String,
    source: SharedString,
}

struct Draft {
    target: Option<(usize, usize)>,
    key: Entity<InputState>,
    value: Entity<InputState>,
    private: bool,
    enabled: bool,
}

struct Variable<'a> {
    field: usize,
    line: usize,
    key: &'a str,
    value: &'a str,
    enabled: bool,
}

fn variable(field: usize, line: usize, text: &str) -> Option<Variable<'_>> {
    let text = text.trim_start();
    let (enabled, assignment) = text
        .strip_prefix(DISABLED)
        .map_or((true, text), |assignment| (false, assignment.trim_start()));
    if assignment.starts_with('#') {
        return None;
    }
    let (key, value) = assignment.split_once('=')?;
    let key = key.trim();
    (!key.is_empty()).then_some(Variable {
        field,
        line,
        key,
        value,
        enabled,
    })
}

fn variables<'a>(public: &'a str, private: &'a str) -> impl Iterator<Item = Variable<'a>> {
    [(29, public), (20, private)]
        .into_iter()
        .flat_map(|(field, source)| {
            source
                .lines()
                .enumerate()
                .filter_map(move |(line, text)| variable(field, line, text))
        })
}

fn update_line(source: &str, index: Option<usize>, assignment: Option<&str>) -> String {
    let mut output = String::with_capacity(source.len());
    if let Some(index) = index {
        for (line, text) in source.split_inclusive('\n').enumerate() {
            if line != index {
                output.push_str(text);
            } else if let Some(assignment) = assignment {
                output.push_str(assignment);
                if text.ends_with("\r\n") {
                    output.push_str("\r\n");
                } else if text.ends_with('\n') {
                    output.push('\n');
                }
            }
        }
    } else if let Some(assignment) = assignment {
        let newline = if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        output.push_str(source);
        if !source.is_empty() && !source.ends_with('\n') {
            output.push_str(newline);
        }
        output.push_str(assignment);
        if source.ends_with('\n') {
            output.push_str(newline);
        }
    }
    output
}

impl Client {
    pub(super) fn context_collection(&self) -> &str {
        &self.ui.collection
    }
    pub(super) fn context_environment(&self) -> &str {
        self.data
            .preferences
            .selected_env
            .get(self.context_collection())
            .map_or("", String::as_str)
    }
    pub(super) fn context_key(&self) -> String {
        format!(
            "{}/{}",
            self.context_collection(),
            self.context_environment()
        )
    }
    pub(super) fn choose_environment_collection(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.check_environment_draft()?;
        self.check_auth_switch(cx)?;
        if self.ui.active_tool != Some(Tool::Environment) {
            self.navigate("Tab", 4, window, cx)?;
        }
        if self.ui.collection != name {
            self.capture(cx);
            self.ui.environment_collection = Some(name.clone());
            self.ui.collection = name;
            self.bind_environment(window, cx);
        }
        Ok(())
    }
    pub(super) fn bind_environment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let environment = self.context_environment().to_owned();
        let vars = self
            .data
            .preferences
            .environments
            .get(&self.context_key())
            .cloned()
            .unwrap_or_default();
        self.pending_fields.retain(|(_, i, _, _)| *i != 28);
        self.fields.0[28] = Some(Self::editor(
            28,
            &environment,
            "Named environment",
            window,
            cx,
        ));
        self.fields[29].update(cx, |s, cx| s.set_value(vars, window, cx));
        self.env_editor = Default::default();
        self.env_import_undo = None;
        self.env_review = None;
        self.ui.session_inputs_open = false;
    }

    pub(super) fn environment_prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui.active_tool != Some(Tool::Environment) {
            self.env_editor.private_bulk = false;
            self.env_editor.deletion = None;
            return;
        }
        let owner = self.fields[29].entity_id();
        if self.env_editor.owner == Some(owner) {
            return;
        }
        let search = Self::editor(28, "", "Search environments", window, cx);
        let search_subscription = cx.subscribe(&search, |app, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                app.env_editor.names_page = 0;
                cx.notify();
            }
        });
        self.env_editor = EnvironmentEditor {
            owner: Some(owner),
            search: Some(search),
            _search_subscription: Some(search_subscription),
            ..Default::default()
        };
    }

    pub(super) fn check_environment_draft(&self) -> Result<(), String> {
        if self.env_editor.draft.is_some() {
            return Err("Save or cancel your variable edit first.".into());
        }
        Ok(())
    }

    pub(super) fn environment_ui_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.ui.active_tool != Some(Tool::Environment) || !self.command_enabled(action, index) {
            return Err("Open Environments after the current operation finishes".into());
        }
        self.environment_prepare(window, cx);
        let values = || {
            [
                self.fields[29].read(cx).value(),
                self.fields[20].read(cx).value(),
            ]
        };
        if !matches!(action, "EnvUI:remove-row" | "EnvUI:confirm-delete") {
            self.env_editor.deletion = None;
        }

        match action {
            "EnvUI:new" => {
                self.check_environment_draft()?;
                self.env_editor.create = !self.env_editor.create;
                if self.env_editor.create {
                    self.fields[28].update(cx, |state, cx| state.set_value("", window, cx));
                    self.fields[28].read(cx).focus_handle(cx).focus(window);
                }
            }
            "EnvUI:create" => {
                self.check_environment_draft()?;
                let name = self.fields[28].read(cx).value();
                let name = name.trim();
                if name.is_empty()
                    || name.len() > 1024
                    || matches!(name, "." | "..")
                    || name.contains('/')
                    || name.chars().any(char::is_control)
                    || git::private_literal(name)
                {
                    return Err("Enter a valid environment name".into());
                }
                let destination = format!("{}/{name}", self.context_collection());
                if self
                    .data
                    .preferences
                    .environments
                    .contains_key(&destination)
                {
                    return Err("An environment with this name already exists".into());
                }
                self.navigate("Use env", 0, window, cx)?;
            }
            "EnvUI:remove" => {
                self.check_environment_draft()?;
                let name = self.context_environment().to_owned();
                if name.is_empty() {
                    return Err("Choose a named environment to remove".into());
                }
                if self.fields[28].read(cx).value().as_str() != name {
                    self.fields[28].update(cx, |state, cx| state.set_value(name, window, cx));
                }
                self.navigate("Remove env", 0, window, cx)?;
            }
            "EnvUI:bulk" => {
                self.check_environment_draft()?;
                self.env_editor.bulk = !self.env_editor.bulk;
                self.env_editor.private_bulk = false;
                self.env_editor.page = 0;
            }
            "EnvUI:private-bulk" => self.env_editor.private_bulk = !self.env_editor.private_bulk,
            "EnvUI:page" => self.env_editor.page = index,
            "EnvUI:names-page" => self.env_editor.names_page = index,
            "EnvUI:add" | "EnvUI:edit" => {
                self.check_environment_draft()?;
                let (target, key, value, private, enabled) = if action == "EnvUI:add" {
                    (None, String::new(), String::new(), false, true)
                } else {
                    let [public, private] = values();
                    let row = variables(&public, &private)
                        .nth(index)
                        .ok_or("Variable changed")?;
                    (
                        Some((row.field, row.line)),
                        row.key.to_owned(),
                        if row.field == 20 {
                            String::new()
                        } else {
                            row.value.to_owned()
                        },
                        row.field == 20,
                        row.enabled,
                    )
                };
                let key = Self::editor(28, &key, "Key", window, cx);
                let value = Self::editor(
                    if private { 50 } else { 28 },
                    &value,
                    if private {
                        "Leave empty to keep the saved value"
                    } else {
                        "Value"
                    },
                    window,
                    cx,
                );
                key.read(cx).focus_handle(cx).focus(window);
                self.env_editor.draft = Some(Draft {
                    target,
                    key,
                    value,
                    private,
                    enabled,
                });
            }
            "EnvUI:draft-private" => {
                let draft = self
                    .env_editor
                    .draft
                    .as_mut()
                    .ok_or("Open a variable to edit")?;
                draft.private = !draft.private;
                let value = if draft.private {
                    draft.value.read(cx).value().to_string()
                } else {
                    String::new()
                };
                draft.value = Self::editor(
                    if draft.private { 50 } else { 28 },
                    &value,
                    "Value",
                    window,
                    cx,
                );
                draft.value.read(cx).focus_handle(cx).focus(window);
            }
            "EnvUI:cancel" => self.env_editor.draft = None,
            "EnvUI:save-row" => {
                let draft = self
                    .env_editor
                    .draft
                    .as_ref()
                    .ok_or("Open a variable to edit")?;
                let key = draft.key.read(cx).value();
                let key = key.trim();
                let value = draft.value.read(cx).value();
                if key.is_empty()
                    || key.starts_with('#')
                    || key.contains('=')
                    || key.chars().any(char::is_control)
                    || value.contains(['\r', '\n'])
                {
                    return Err("Enter a key and a single-line value".into());
                }
                let [public, private] = values();
                let target = draft.target;
                let source = target.and_then(|(field, line)| {
                    let text = if field == 20 { &private } else { &public };
                    variable(field, line, text.lines().nth(line)?)
                });
                if target.is_some() && source.is_none() {
                    return Err("Variable changed. Cancel and reopen the edit.".into());
                }
                if !draft.private
                    && value.is_empty()
                    && source
                        .as_ref()
                        .is_some_and(|row| row.field == 20 && !row.value.is_empty())
                {
                    return Err("Enter a replacement before making this value public.".into());
                }
                let value = if draft.private && value.is_empty() {
                    source
                        .as_ref()
                        .filter(|row| row.field == 20)
                        .map_or("", |row| row.value)
                } else {
                    value.as_str()
                };
                let assignment = format!("{key}={value}");
                if !draft.private
                    && (git::private_literal(&assignment) || git::private_json_fields(value))
                {
                    return Err("Mark credentials and local paths private before saving".into());
                }
                let field = if draft.private { 20 } else { 29 };
                let line = match target {
                    Some((original, line)) if original == field => Some(line),
                    _ => None,
                };
                if source
                    .as_ref()
                    .is_none_or(|row| row.field != field || row.key != key)
                    && variables(&public, &private).any(|row| row.field == field && row.key == key)
                {
                    return Err("This key already exists in that scope".into());
                }
                let assignment = if draft.enabled {
                    assignment
                } else {
                    format!("{DISABLED}{assignment}")
                };
                if let Some((original, line)) = target.filter(|(original, _)| *original != field) {
                    self.environment_update_line(original, Some(line), None, window, cx);
                }
                self.environment_update_line(field, line, Some(&assignment), window, cx);
                self.capture(cx);
                self.schedule_save(cx);
                self.env_editor.draft = None;
            }
            "EnvUI:cancel-delete" => {}
            "EnvUI:toggle" | "EnvUI:remove-row" | "EnvUI:confirm-delete" => {
                self.check_environment_draft()?;
                let [public, private] = values();
                let mut rows = variables(&public, &private);
                let row = rows.nth(index).ok_or("Variable changed")?;
                if action == "EnvUI:remove-row" && row.field == 20 {
                    self.env_editor.deletion = Some(PrivateDeletion {
                        line: row.line,
                        key: row.key.to_owned(),
                        source: private.clone(),
                    });
                    return Ok(());
                }
                if action == "EnvUI:confirm-delete" {
                    let pending = self.env_editor.deletion.take();
                    if !pending.is_some_and(|draft| {
                        row.field == 20
                            && draft.line == row.line
                            && draft.key == row.key
                            && draft.source == private
                    }) {
                        return Err("Private variable changed. Select Delete again.".into());
                    }
                } else {
                    self.env_editor.deletion = None;
                }
                if action != "EnvUI:toggle" && index % ROWS_PER_PAGE == 0 && rows.next().is_none() {
                    self.env_editor.page = self.env_editor.page.saturating_sub(1);
                }
                if action == "EnvUI:toggle"
                    && !row.enabled
                    && row.field == 29
                    && (git::private_literal(&format!("{}={}", row.key, row.value))
                        || git::private_json_fields(row.value))
                {
                    return Err("Mark credentials and local paths private before enabling.".into());
                }
                let assignment = (action == "EnvUI:toggle").then(|| {
                    let prefix = if row.enabled { DISABLED } else { "" };
                    format!("{prefix}{}={}", row.key, row.value)
                });
                self.environment_update_line(
                    row.field,
                    Some(row.line),
                    assignment.as_deref(),
                    window,
                    cx,
                );
                self.capture(cx);
                self.schedule_save(cx);
            }
            _ => return Err("Unknown environment action".into()),
        }
        Ok(())
    }

    fn environment_update_line(
        &mut self,
        field: usize,
        line: Option<usize>,
        assignment: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = update_line(&self.fields[field].read(cx).value(), line, assignment);
        self.fields[field].update(cx, |state, cx| state.set_value(next, window, cx));
    }
}

impl Client {
    pub(super) fn environments_view(&self, cx: &Context<Self>) -> Div {
        let active = self.context_environment();
        let collection = self.context_collection();
        let prefix = format!("{collection}/");
        let palette = theme::Palette::new(&self.data.preferences);
        let state = &self.env_editor;
        let environment = if active.is_empty() { "Base" } else { active };
        let scope = format!("{collection} / {environment}");
        let query = state.search.as_ref().map_or_else(String::new, |search| {
            search.read(cx).value().trim().to_lowercase()
        });
        let names = self
            .data
            .preferences
            .environments
            .keys()
            .filter_map(|key| key.strip_prefix(&prefix))
            .filter(|name| !name.is_empty());
        let show_search = !query.is_empty() || names.clone().take(7).count() > 6;
        let key = |action, label| self.button(action, 0, label, false, cx);
        let list_item = |action, index, name: String, selected| {
            self.button(action, index, name, selected, cx)
                .w_full()
                .min_w_0()
                .truncate()
                .justify_start()
                .border_0()
                .bg(if selected {
                    palette.selected
                } else {
                    palette.response
                })
                .when(selected, |button| button.font_weight(FontWeight::SEMIBOLD))
        };
        let label = |text| {
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(text)
        };
        let detail = |text: &'static str| div().text_sm().text_color(palette.muted).child(text);
        let row = || h_flex().gap_2().items_center().flex_wrap();
        let field = |id, input: &Entity<InputState>, title: &str, masked| {
            self.accessibility
                .environment_import_field(id, input.read(cx).focus_handle(cx), title.into(), masked)
                .child(Input::new(input).disabled(self.job.is_some()))
        };
        let bulk = |id, index| {
            self.accessibility
                .pane(div().h(px(128.)), id, cx)
                .overflow_y_scroll()
                .child(self.tool_field(index, cx))
        };
        let base_matches = "base environment".contains(&query);
        let mut names = names
            .enumerate()
            .filter(|(_, name)| name.to_lowercase().contains(&query))
            .skip(state.names_page * ROWS_PER_PAGE);
        let visible_names: Vec<_> = names.by_ref().take(ROWS_PER_PAGE).collect();
        let more_names = names.next().is_some();
        let no_matches = !base_matches && visible_names.is_empty();
        let collections = self.collection_names();
        let collection_count = collections.len();
        let collection_picker = h_flex()
            .min_w_0()
            .gap_3()
            .child(div().flex_none().child(detail("Collection")))
            .when(
                collection_count == 1 && collections[0] == collection,
                |bar| bar.child(div().min_w_0().truncate().child(collection.to_owned())),
            )
            .when(
                collection_count > 1 || collection_count == 1 && collections[0] != collection,
                |bar| {
                    bar.child(
                        self.accessibility
                            .pane(
                                h_flex().flex_1().min_w_0().gap_1(),
                                "environment-collections",
                                cx,
                            )
                            .overflow_x_scroll()
                            .children(collections.into_iter().enumerate().map(|(i, name)| {
                                let selected = name == collection;
                                self.button("Env collection", i, name, selected, cx)
                                    .border_0()
                                    .bg(if selected {
                                        palette.selected
                                    } else {
                                        palette.editor
                                    })
                                    .when(selected, |button| {
                                        button.font_weight(FontWeight::SEMIBOLD)
                                    })
                            })),
                    )
                },
            );
        let list = v_flex()
            .gap_2()
            .child(label("Switch environment"))
            .when(show_search, |list| {
                list.when_some(state.search.as_ref(), |list, input| {
                    list.child(field(10_000, input, "Search environments", false))
                })
            })
            .child(
                self.accessibility
                    .pane(v_flex().max_h(px(240.)).gap_1(), "environment-list", cx)
                    .overflow_y_scroll()
                    .when(base_matches, |list| {
                        list.child(list_item(
                            "Base environment",
                            0,
                            "Base".into(),
                            active.is_empty(),
                        ))
                    })
                    .children(visible_names.into_iter().map(|(index, name)| {
                        list_item("Choose env", index, name.to_owned(), name == active)
                    }))
                    .when(no_matches, |list| {
                        list.child(detail("No matching environments."))
                    }),
            )
            .when(state.names_page > 0 || more_names, |list| {
                list.child(
                    row()
                        .when(state.names_page > 0, |row| {
                            row.child(self.button(
                                "EnvUI:names-page",
                                state.names_page - 1,
                                "Previous environments",
                                false,
                                cx,
                            ))
                        })
                        .when(more_names, |row| {
                            row.child(self.button(
                                "EnvUI:names-page",
                                state.names_page + 1,
                                "Next environments",
                                false,
                                cx,
                            ))
                        }),
                )
            })
            .child(
                key(
                    "EnvUI:new",
                    if state.create {
                        "Cancel new environment"
                    } else {
                        "New environment"
                    },
                )
                .w_full()
                .justify_start(),
            )
            .when(state.create, |list| {
                list.child(self.tool_field(28, cx))
                    .child(row().child(key("EnvUI:create", "Create")))
            });

        let [public, private] = if !state.bulk && state.draft.is_none() {
            [
                self.fields[29].read(cx).value(),
                self.fields[20].read(cx).value(),
            ]
        } else {
            [SharedString::default(), SharedString::default()]
        };
        let page = state.page;
        let mut rows = variables(&public, &private)
            .enumerate()
            .skip(page * ROWS_PER_PAGE);
        let visible_rows: Vec<_> = rows.by_ref().take(ROWS_PER_PAGE).collect();
        let more_rows = rows.next().is_some();
        let has_rows = !visible_rows.is_empty();
        let status_cell = || div().w(rems(6.)).flex_none();
        let text_cell = || div().min_w_0().flex_1().truncate();
        let visibility_cell = || div().w(rems(6.)).flex_none();
        let actions_cell = || h_flex().w(rems(8.5)).flex_none().gap_1().justify_end();
        let rows = visible_rows.into_iter().map(|(index, variable)| {
            let is_private = variable.field == 20;
            let confirming = is_private
                && state.deletion.as_ref().is_some_and(|draft| {
                    draft.line == variable.line
                        && draft.key == variable.key
                        && draft.source == private
                });
            let cells = h_flex()
                .gap_2()
                .items_center()
                .text_sm()
                .when(!variable.enabled, |row| row.text_color(palette.muted))
                .border_b_1()
                .border_color(palette.divider)
                .py_2()
                .child(status_cell().child(self.button(
                    "EnvUI:toggle",
                    index,
                    if variable.enabled {
                        "Enabled"
                    } else {
                        "Disabled"
                    },
                    variable.enabled,
                    cx,
                )))
                .child(text_cell().child(variable.key.to_owned()))
                .child(text_cell().child(if is_private {
                    "••••••".to_owned()
                } else {
                    variable.value.to_owned()
                }))
                .child(
                    visibility_cell()
                        .text_color(palette.muted)
                        .child(if is_private { "🔒 Private" } else { "Public" }),
                )
                .child(
                    actions_cell()
                        .child(self.button("EnvUI:edit", index, "Edit", false, cx))
                        .when(!confirming, |cell| {
                            let scope = if is_private { "private" } else { "public" };
                            cell.child(
                                self.button(
                                    "EnvUI:remove-row",
                                    index,
                                    format!("Delete {scope} variable “{}”", variable.key),
                                    false,
                                    cx,
                                )
                                .min_w_0()
                                .truncate()
                                .border_0()
                                .bg(palette.editor)
                                .text_color(palette.muted),
                            )
                        }),
                );
            v_flex().child(cells).when(confirming, |row| {
                row.child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette.muted)
                                .child(format!("Delete private variable “{}”?", variable.key)),
                        )
                        .child(self.button(
                            "EnvUI:confirm-delete",
                            index,
                            format!("Confirm delete “{}”", variable.key),
                            false,
                            cx,
                        ))
                        .child(self.button(
                            "EnvUI:cancel-delete",
                            index,
                            "Cancel deletion",
                            false,
                            cx,
                        )),
                )
            })
        });
        let table = v_flex()
            .min_w(rems(31.))
            .when(!has_rows && page == 0, |table| {
                table.child(detail("No variables. Add a variable or use Bulk Edit."))
            })
            .when(has_rows, |table| {
                table
                    .child(
                        h_flex()
                            .gap_2()
                            .border_b_1()
                            .border_color(palette.divider)
                            .py_2()
                            .text_xs()
                            .text_color(palette.muted)
                            .child(status_cell().child("Status"))
                            .child(text_cell().child("Key"))
                            .child(text_cell().child("Value"))
                            .child(visibility_cell().child("Visibility"))
                            .child(actions_cell()),
                    )
                    .children(rows)
            })
            .when(page > 0 || more_rows, |table| {
                table.child(
                    row()
                        .when(page > 0, |row| {
                            row.child(self.button(
                                "EnvUI:page",
                                page - 1,
                                "Previous variables",
                                false,
                                cx,
                            ))
                        })
                        .when(more_rows, |row| {
                            row.child(self.button(
                                "EnvUI:page",
                                page + 1,
                                "Next variables",
                                false,
                                cx,
                            ))
                        }),
                )
            });
        let editor = v_flex()
            .min_w_0()
            .flex_grow()
            .flex_basis(rems(25.))
            .gap_2()
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(scope.clone()))
            .children(self.environment_import_undo(cx))
            .child(
                row()
                    .child(div().flex_1().child(label("Variables")))
                    .when(!state.bulk && state.draft.is_none(), |row| {
                        row.child(
                            key("EnvUI:add", "Add variable")
                                .border_0()
                                .bg(palette.selected)
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                    })
                    .child(key(
                        "EnvUI:bulk",
                        if state.bulk {
                            "Table Editor"
                        } else {
                            "Bulk Edit"
                        },
                    )),
            )
            .when(!state.bulk && state.draft.is_none(), |editor| {
                editor.child(
                    self.accessibility
                        .pane(div().w_full().min_w_0(), "environment-variables", cx)
                        .overflow_x_scroll()
                        .child(table),
                )
            })
            .when_some(state.draft.as_ref(), |editor, draft| {
                editor.child(
                    v_flex()
                        .gap_2()
                        .p_2()
                        .bg(palette.response)
                        .child(field(10_001, &draft.key, "Variable key", false))
                        .child(field(10_002, &draft.value, "Variable value", draft.private))
                        .child(
                            row()
                                .child(self.button(
                                    "EnvUI:draft-private",
                                    0,
                                    if draft.private {
                                        "🔒 Private · Make public"
                                    } else {
                                        "Public · Make private"
                                    },
                                    draft.private,
                                    cx,
                                ))
                                .child(key("EnvUI:save-row", "Save variable"))
                                .child(key("EnvUI:cancel", "Cancel edit")),
                        ),
                )
            })
            .when(state.bulk, |editor| {
                editor
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(format!("Environment overrides · {scope}")))
                    .child(bulk("env-override", 29))
                    .child(label("Global variables"))
                    .child(detail("Shared by all collections and environments in this workspace."))
                    .child(bulk("global-variables", 4))
                    .child(row().child(key(
                        "EnvUI:private-bulk",
                        if state.private_bulk {
                            "Hide private variables"
                        } else {
                            "Show private variables"
                        },
                    )))
                    .when(state.private_bulk, |editor| {
                        editor
                            .child(label("Private variables visible"))
                            .child(detail("Encrypted on this device. Shared across environments. Hide before sharing your screen."))
                            .child(bulk("private", 20))
                    })
            })
            .when(!active.is_empty(), |editor| {
                editor.child(
                    row().child(
                        key("EnvUI:remove", "Remove environment")
                            .border_0()
                            .bg(palette.editor)
                            .text_color(palette.muted),
                    ),
                )
            });
        self.tool_view(
            "environment-view",
            "Environments",
            v_flex()
                .gap_3()
                .when(collection_count > 0, |page| {
                    page.child(
                        collection_picker
                            .border_b_1()
                            .border_color(palette.divider)
                            .pb_2(),
                    )
                })
                .child(
                    h_flex()
                        .gap_5()
                        .flex_wrap()
                        .items_start()
                        .child(div().w(rems(10.5)).flex_none().child(list))
                        .child(editor),
                ),
            cx,
        )
    }

    pub(super) fn request_session_inputs(&self, cx: &Context<Self>) -> Div {
        let open = self.ui.session_inputs_open;
        let palette = theme::Palette::new(&self.data.preferences);
        let key = |name| self.button(name, 0, name, false, cx);
        let row = || h_flex().gap_2().flex_wrap();
        v_flex()
            .gap_2()
            .child(
                row()
                    .child(self.button(
                        "Session inputs",
                        0,
                        if open {
                            "Hide session inputs"
                        } else {
                            "Session inputs"
                        },
                        open,
                        cx,
                    ))
                    .child(div().text_sm().text_color(palette.muted).child(
                        if self.inputs.values.is_empty() {
                            "Bind a prompt, OS value, cookie or file."
                        } else {
                            "Inputs bound to this request."
                        },
                    )),
            )
            .when(open, |d| {
                let request = self.data.editor_request();
                let destination = self.data.input_destination(request).ok()
                    .and_then(|url| url::Url::parse(&url).ok())
                    .map_or_else(|| "Set a valid request URL".into(), |url| url.origin().ascii_serialization());
                d.child(div().text_sm().child(format!(
                    "Destination · {destination} · {}",
                    request.name,
                )))
                .child(div().text_sm().text_color(palette.muted).child(
                    "Values stay in memory for this request and its exact URL until cleared or the workspace closes.",
                ))
                .child(
                    row()
                        .child(
                            div()
                                .min_w(px(144.))
                                .flex_1()
                                .child(self.tool_field(49, cx)),
                        )
                        .child(
                            div()
                                .min_w(px(144.))
                                .flex_1()
                                .child(self.tool_field(50, cx)),
                        ),
                )
                .child(
                    div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Bind session data")
                )
                .child(
                    row()
                        .child(key("Bind prompt"))
                        .child(key("Read OS"))
                        .child(key("OS info"))
                        .child(key("Bind cookie"))
                        .child(key("Text file"))
                        .child(key("Base64 file")),
                )
                .child(
                    row().border_t_1().border_color(palette.divider).pt_2()
                        .child(key("Clear inputs"))
                        .child(div().text_sm().text_color(palette.muted).child("Remove all bound session inputs.")),
                )
            })
    }
}

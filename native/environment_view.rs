use super::*;

const ROWS_PER_PAGE: usize = 24;

#[derive(Default)]
pub(super) struct EnvironmentEditor {
    owner: Option<EntityId>,
    search: Option<Entity<InputState>>,
    _search_subscription: Option<Subscription>,
    pub(super) create: bool,
    preview: Option<EnvironmentPreview>,
    private_bulk: bool,
    names_page: usize,
}

struct EnvironmentPreview {
    collection: String,
    name: String,
    input: Entity<InputState>,
    _subscription: Subscription,
}

impl Client {
    pub(super) fn context_collection(&self) -> &str {
        &self.ui.collection
    }
    fn editing_environment(&self) -> &str {
        self.env_editor
            .preview
            .as_ref()
            .map_or_else(|| self.context_environment(), |preview| &preview.name)
    }

    fn environment_input(&self, index: usize) -> &Entity<InputState> {
        if index == 29
            && let Some(preview) = &self.env_editor.preview
        {
            return &preview.input;
        }
        &self.fields[index]
    }

    pub(super) fn clear_environment_preview(&mut self) {
        self.env_editor.preview = None;
    }

    fn preview_environment(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let collection = self.context_collection().to_owned();
        self.env_editor.preview = if name == self.context_environment() {
            None
        } else {
            let key = format!("{collection}/{name}");
            let vars = self
                .data
                .preferences
                .environments
                .get(&key)
                .map_or("", String::as_str);
            let input = Self::editor(29, vars, "Environment overrides", window, cx);
            let subscription = cx.subscribe(&input, move |app, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change)
                    && app
                        .env_editor
                        .preview
                        .as_ref()
                        .is_some_and(|p| p.input == input)
                {
                    app.store_environment_preview(cx);
                    app.schedule_save(cx);
                }
            });
            Some(EnvironmentPreview {
                collection,
                name,
                input,
                _subscription: subscription,
            })
        };
        self.env_editor.create = false;
        self.env_editor.private_bulk = false;
    }

    fn store_environment_preview(&mut self, cx: &App) {
        if let Some(preview) = &self.env_editor.preview {
            let key = format!("{}/{}", preview.collection, preview.name);
            let value = preview.input.read(cx).value();
            if !value.is_empty() || self.data.preferences.environments.contains_key(&key) {
                self.data
                    .preferences
                    .environments
                    .insert(key, value.to_string());
            }
        }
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
        if self
            .env_editor
            .preview
            .as_ref()
            .is_some_and(|preview| preview.collection != self.ui.collection)
        {
            self.clear_environment_preview();
        }
        self.env_editor.owner = None;
        self.env_editor.names_page = 0;
        self.env_import_undo = None;
        self.env_review = None;
        self.ui.session_inputs_open = false;
    }

    pub(super) fn environment_prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui.active_tool != Some(Tool::Environment) {
            self.env_editor.private_bulk = false;
            return;
        }
        let owner = self.fields[29].entity_id();
        if self.env_editor.owner == Some(owner) {
            return;
        }
        let previous = self
            .env_editor
            .preview
            .take()
            .filter(|p| p.collection == self.context_collection())
            .map(|p| p.name);
        let search = self
            .env_editor
            .search
            .take()
            .unwrap_or_else(|| Self::editor(28, "", "Search environments", window, cx));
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
            names_page: self.env_editor.names_page,
            ..Default::default()
        };
        if let Some(name) = previous
            && (name.is_empty()
                || self
                    .data
                    .preferences
                    .environments
                    .contains_key(&format!("{}/{name}", self.context_collection())))
        {
            self.preview_environment(name, window, cx);
        }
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
        match action {
            "EnvUI:base" | "EnvUI:select" => {
                let name = if action == "EnvUI:base" {
                    String::new()
                } else {
                    self.environment_names(self.context_collection())
                        .nth(index)
                        .ok_or("Environment missing")?
                        .to_owned()
                };
                self.capture(cx);
                self.preview_environment(name, window, cx);
            }
            "EnvUI:use" => {
                self.check_auth_switch(cx)?;
                let name = self.editing_environment().to_owned();
                self.fields[28].update(cx, |state, cx| state.set_value(name, window, cx));
                self.navigate("Use env", 0, window, cx)?;
            }
            "EnvUI:new" => {
                self.env_editor.create = !self.env_editor.create;
                if self.env_editor.create {
                    self.fields[28].update(cx, |state, cx| state.set_value("", window, cx));
                    self.fields[28].read(cx).focus_handle(cx).focus(window);
                }
            }
            "EnvUI:create" => {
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
                self.data
                    .preferences
                    .environments
                    .insert(destination, String::new());
                self.invalidate_palette();
                self.preview_environment(name.to_owned(), window, cx);
                self.schedule_save(cx);
            }
            "EnvUI:remove" => {
                let name = self.editing_environment().to_owned();
                if name.is_empty() {
                    return Err("Choose a named environment to remove".into());
                }
                if self.fields[28].read(cx).value().as_str() != name {
                    self.fields[28].update(cx, |state, cx| state.set_value(name, window, cx));
                }
                self.navigate("Remove env", 0, window, cx)?;
            }
            "EnvUI:private-bulk" => self.env_editor.private_bulk = !self.env_editor.private_bulk,
            "EnvUI:names-page" => self.env_editor.names_page = index,
            _ => return Err("Unknown environment action".into()),
        }
        Ok(())
    }

    pub(super) fn environment_sidebar(&self, cx: &Context<Self>) -> Div {
        let collection = self.context_collection();
        let state = &self.env_editor;
        let palette = theme::Palette::new(&self.data.preferences);
        let row = || h_flex().gap_2().items_center().flex_wrap();
        let key = |action, label| self.button(action, 0, label, false, cx);
        let list_item = |action, index, name: &str| {
            self.sidebar_item(
                action,
                index,
                name.to_owned(),
                name == self.editing_environment(),
                name == self.context_environment(),
                cx,
            )
        };
        let query = state.search.as_ref().map_or_else(String::new, |search| {
            search.read(cx).value().trim().to_lowercase()
        });
        let names = self.environment_names(collection);
        let base_matches = "base environment".contains(&query);
        let mut names = names
            .enumerate()
            .filter(|(_, name)| name.to_lowercase().contains(&query))
            .skip(state.names_page * ROWS_PER_PAGE);
        let visible_names: Vec<_> = names.by_ref().take(ROWS_PER_PAGE).collect();
        let more_names = names.next().is_some();
        let no_matches = !base_matches && visible_names.is_empty();

        let collections = self.collection_names();
        self.list_sidebar(
            "Environments",
            key(
                "EnvUI:new",
                if state.create {
                    "Cancel new environment"
                } else {
                    "New environment"
                },
            ),
            cx,
        )
        .when(collections.len() > 1, |bar| {
            bar.child(
                self.accessibility
                    .pane(
                        v_flex().max_h(rems(6.)).gap_1(),
                        "environment-collections",
                        cx,
                    )
                    .overflow_y_scroll()
                    .children(collections.into_iter().enumerate().map(|(i, name)| {
                        let selected = name == collection;
                        self.button("Env collection", i, name, selected, cx)
                            .justify_start()
                            .truncate()
                            .border_0()
                    })),
            )
        })
        .when_some(state.search.as_ref(), |bar, input| {
            bar.child(
                div().px_2().child(
                    self.accessibility
                        .environment_import_field(
                            10_000,
                            input.read(cx).focus_handle(cx),
                            "Search environments".into(),
                            false,
                        )
                        .child(
                            Input::new(input)
                                .prefix(controls::icon("search"))
                                .cleanable(true),
                        ),
                ),
            )
        })
        .when(state.create, |bar| {
            bar.child(self.tool_field(28, cx))
                .child(key("EnvUI:create", "Create"))
        })
        .child(
            self.accessibility
                .pane(v_flex().flex_1().min_h_0().gap_1(), "environment-list", cx)
                .overflow_y_scroll()
                .when(base_matches, |list| {
                    list.child(self.sidebar_item(
                        "EnvUI:base",
                        0,
                        "Base".into(),
                        self.editing_environment().is_empty(),
                        self.context_environment().is_empty(),
                        cx,
                    ))
                })
                .children(
                    visible_names
                        .into_iter()
                        .map(|(index, name)| list_item("EnvUI:select", index, name)),
                )
                .when(no_matches, |list| {
                    list.child(
                        div()
                            .px_2()
                            .text_sm()
                            .text_color(palette.muted)
                            .child("No matching environments."),
                    )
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
    }

    pub(super) fn environments_view(&self, cx: &Context<Self>) -> Div {
        let active = self.editing_environment();
        let collection = self.context_collection();
        let palette = theme::Palette::new(&self.data.preferences);
        let state = &self.env_editor;
        let environment = if active.is_empty() { "Base" } else { active };
        let scope = format!("{collection} / {environment}");
        let key = |action, label| self.button(action, 0, label, false, cx);
        let label = |text| {
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(text)
        };
        let detail = |text: &'static str| div().text_sm().text_color(palette.muted).child(text);
        let row = || h_flex().gap_2().items_center().flex_wrap();
        let bulk = |index| {
            let input = self.environment_input(index);
            self.accessibility
                .field(
                    index,
                    input.read(cx).focus_handle(cx),
                    &self.data.editor_request().kind,
                )
                .h(rems(12.))
                .flex_none()
                .min_w_0()
                .overflow_hidden()
                .border_1()
                .border_color(palette.divider)
                .rounded_md()
                .child(code_editor::view(
                    input,
                    false,
                    true,
                    self.data.preferences.editor_size(),
                    cx,
                ))
        };
        let editor = v_flex()
            .min_w_0()
            .w_full()
            .gap_2()
            .child(row().child(div().flex_1().min_w_0().text_sm().font_weight(FontWeight::SEMIBOLD).child(scope))
                .when(active != self.context_environment(), |d| d.child(key("EnvUI:use", "Use")))
                .when(active == self.context_environment(), |d| d.child(detail("In use"))))
            .when(active == self.context_environment(), |d| d.children(self.environment_import_undo(cx)))
            .child(label("Environment overrides"))
            .child(bulk(29))
            .child(label("Global variables"))
            .child(detail("Shared by all collections and environments in this workspace."))
            .child(bulk(4))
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
                    .child(bulk(20))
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
        self.tool_view("environment-view", "Environments", editor, cx)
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

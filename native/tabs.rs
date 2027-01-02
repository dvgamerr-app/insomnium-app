use super::*;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Visit {
    Request(String),
    Tool(Tool, String),
}

#[derive(Clone)]
pub(super) struct OpenTool {
    pub tool: Tool,
    pub name: String,
    pub section: usize,
    pub scope: Option<String>,
}
impl OpenTool {
    pub fn label(&self) -> &str {
        if self.tool == Tool::Manage {
            self.scope
                .as_deref()
                .unwrap_or(&self.name)
                .trim_end_matches('/')
        } else {
            self.tool.title()
        }
    }
}
impl Client {
    pub(super) fn selected_tab_open(&self) -> bool {
        self.data
            .preferences
            .tabs
            .contains(&self.data.editor_request().id)
    }

    pub(super) fn begin_rename(
        &mut self,
        source: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self
            .tree
            .rename_id
            .as_ref()
            .and_then(|id| self.data.requests.iter().find(|r| &r.id == id))
            .map(|r| r.name.clone())
            .unwrap_or_else(|| self.fields[6].read(cx).value().to_string());
        let draft = Self::editor(6, &name, "Request name", window, cx);
        self.ui.drawer = None;
        self.ui.renaming = Some((source, draft.clone()));
        cx.subscribe_in(&draft, window, |app, field, event, window, cx| {
            if matches!(event, InputEvent::Blur)
                && app
                    .ui
                    .renaming
                    .as_ref()
                    .is_some_and(|(_, current)| current == field)
            {
                app.finish_rename(true, window, cx);
            }
        })
        .detach();
        let handle = draft.read(cx).focus_handle(cx);
        // Dispatch after the new input has joined the window's focus tree.
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| {
                handle.focus(window);
                handle.dispatch_action(&gpui_component::input::SelectAll, window, cx);
            });
            window.refresh();
        });
        cx.notify();
    }

    pub(super) fn finish_rename(
        &mut self,
        save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, draft)) = self.ui.renaming.take() else {
            return;
        };
        let target = self.tree.rename_id.take();
        if save {
            let text = draft.read(cx).value();
            let name = text.trim();
            if let Err(error) = collection::valid_name(name) {
                self.message = error;
            } else if let Some(id) = target
                && id != self.data.editor_request().id
            {
                if let Some(r) = self.data.requests.iter_mut().find(|r| r.id == id) {
                    r.name = name.into();
                    self.invalidate_palette();
                    self.sidebar.invalidate();
                    self.schedule_save(cx);
                }
            } else if name != self.fields[6].read(cx).value().as_str() {
                self.fields[6].update(cx, |s, cx| s.set_value(name.to_owned(), window, cx));
                self.capture(cx);
                self.schedule_save(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn request_visible(&self) -> bool {
        self.ui.active_tool.is_none() && self.selected_tab_open()
    }

    pub(super) fn ensure_request_tab(&mut self) {
        if !self.data.requests.is_empty() && !self.selected_tab_open() {
            self.data
                .preferences
                .tabs
                .push(self.data.editor_request().id.clone());
        }
    }

    pub(super) fn tool_index(&self) -> Option<usize> {
        let active = self.ui.active_tool?;
        self.ui.tools.iter().position(|t| {
            t.tool == active && (active != Tool::Manage || t.name == self.ui.collection)
        })
    }

    pub(super) fn track_tab(&mut self) {
        if self.ui.active_tool == Some(Tool::Home) {
            return;
        }
        let selected = self.data.editor_request();
        let active = if let Some(i) = self.tool_index() {
            let t = &mut self.ui.tools[i];
            if t.tool == Tool::Manage {
                t.section = self.ui.manage_section;
                if t.scope.as_deref() != Some(self.edited_scope.as_str()) {
                    t.scope = Some(self.edited_scope.clone());
                }
            }
            if matches!(self.ui.visited.last(),Some(Visit::Tool(tool,name)) if *tool==t.tool&&name==&t.name)
            {
                return;
            }
            Visit::Tool(t.tool, t.name.clone())
        } else {
            if !self.selected_tab_open() {
                return;
            }
            if matches!(self.ui.visited.last(),Some(Visit::Request(id)) if id==&selected.id) {
                return;
            }
            Visit::Request(selected.id.clone())
        };
        self.ui.visited.retain(|v| {
            v != &active
                && match v {
                    Visit::Request(id) => self.data.preferences.tabs.contains(id),
                    Visit::Tool(tool, name) => self
                        .ui
                        .tools
                        .iter()
                        .any(|t| t.tool == *tool && t.name == *name),
                }
        });
        self.ui.visited.push(active);
    }

    pub(super) fn resume_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.ui.visited.pop();
        while let Some(tab) = self.ui.visited.last() {
            match tab {
                Visit::Tool(tool, name) => {
                    if let Some(i) = self
                        .ui
                        .tools
                        .iter()
                        .position(|t| t.tool == *tool && t.name == *name)
                    {
                        return self.navigate("Tool", i, window, cx);
                    }
                }
                Visit::Request(id) => {
                    if self.data.preferences.tabs.contains(id)
                        && let Some(index) = self.data.requests.iter().position(|r| &r.id == id)
                    {
                        if self.data.selected != index {
                            return self.navigate("SelectTab", index, window, cx);
                        }
                        return Ok(());
                    }
                }
            }
            self.ui.visited.pop();
        }
        if !self.selected_tab_open()
            && let Some(id) = self.data.preferences.tabs.last()
            && let Some(index) = self.data.requests.iter().position(|r| &r.id == id)
        {
            return self.navigate("SelectTab", index, window, cx);
        }
        Ok(())
    }

    pub(super) fn tab_action(
        &mut self,
        action: &str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let index = if action == "Close tab" {
            self.tool_index().ok_or("No active tab")?
        } else {
            index
        };
        let t = self
            .ui
            .tools
            .get(index)
            .ok_or("Tab is no longer open")?
            .clone();
        let current = self.tool_index() == Some(index);
        let return_home = self.home.return_from == Some(t.tool);
        self.ui.drawer = None;
        if action == "Tool" {
            if current {
                return Ok(());
            }
            if t.tool == Tool::Environment
                && let Some(name) = self.ui.environment_collection.clone()
            {
                return self.choose_environment_collection(name, window, cx);
            }
            if t.tool == Tool::Settings {
                return self.navigate("Settings section", self.ui.settings_section, window, cx);
            }
            if t.tool == Tool::Manage {
                let folder = t
                    .scope
                    .as_deref()
                    .filter(|s| !s.ends_with('/') && self.data.group_target(s).is_ok());
                return self.manage_collection(&t.name, t.section, folder, window, cx);
            }
            if t.tool == Tool::Workspace {
                return self.resume_workspace(window, cx);
            }
            let (cmd, i) = t.tool.action();
            return self.navigate(cmd, i, window, cx);
        }
        if t.tool == Tool::Settings && self.settings_pending(cx) {
            if !current {
                self.navigate("Tool", index, window, cx)?;
            }
            self.settings_confirm_close();
            return Ok(());
        }
        if t.tool == Tool::Runner && self.ui.runner_action.is_some() {
            return Err("Finish or cancel the run first".into());
        }
        if current {
            if self.job.is_some() {
                return Err("Finish or cancel the active operation first".into());
            }
            self.check_auth_switch(cx)?;
            self.capture(cx);
            if matches!(t.tool, Tool::Workspace | Tool::Collections | Tool::Manage) {
                self.collection_action("Collection:close", 0, window, cx)?;
            }
            if t.tool == Tool::Sync && self.git_ui.visible {
                self.git_action("Git:done", 0, window, cx)?;
            }
            self.return_to_request();
            self.confirm = None;
        }
        self.ui.tools.remove(index);
        if t.tool == Tool::Environment {
            self.ui.environment_collection = None;
            self.clear_environment_preview();
        }
        if t.tool == Tool::Workspace {
            self.forget_workspace_draft();
        }
        if current && return_home {
            return self.show_home(window, cx);
        }
        if current {
            self.resume_tab(window, cx)?;
        }
        Ok(())
    }
    pub(super) fn manage_collection(
        &mut self,
        name: &str,
        section: usize,
        scope: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.check_auth_switch(cx)?;
        self.capture(cx);
        let path = scope
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{name}/"));
        self.data.group_target(&path)?;
        if !self.data.library.empty_collections.contains(name)
            && self.data.editor_request().collection != name
        {
            self.collection_switch(name, window, cx)?;
        }
        if let Some(scope) = scope
            && self.data.requests.iter().any(|r| {
                let path = Workspace::scope(r);
                path == scope || path.strip_prefix(scope).is_some_and(|s| s.starts_with('/'))
            })
        {
            self.target_group(scope, window, cx)?;
        }
        if self.ui.collection != name {
            self.ui.collection = name.into();
            self.bind_environment(window, cx);
        }
        self.edit_scope(path, window, cx);
        self.auth_ui = Default::default();
        self.ui.manage_section = if scope.is_some() && !matches!(section, 0 | 2) {
            2
        } else {
            section
        };
        self.show_tool(Tool::Manage);
        if self.ui.manage_section == 1 {
            self.open_auth_editor(window, cx)?;
        }
        Ok(())
    }
    pub(super) fn tab_strip(&self, palette: &theme::Palette, cx: &Context<Self>) -> Div {
        let requests = &self.data.preferences.tabs;
        let active = self.tool_index();
        let request_view = self.request_visible();
        let selected = active.map(|i| requests.len() + i).or_else(|| {
            request_view
                .then(|| {
                    requests
                        .iter()
                        .position(|id| id == &self.data.editor_request().id)
                })
                .flatten()
        });
        let tab = |action, close, i, title: &str, on| {
            let unsaved = action == "SelectTab" && self.request_unsaved(i);
            let input = if action == "Tool" {
                (on && self.ui.active_tool == Some(Tool::Manage)
                    && self.tree.header_edit
                    && self
                        .tree
                        .edit
                        .as_ref()
                        .is_some_and(|(_, path)| path == &self.edited_scope))
                .then(|| self.rename_input(31, &self.fields[31], cx))
            } else {
                self.request_rename_input(action, i, cx)
            };
            if let Some(input) = input {
                return h_flex().flex_none().w(rems(13.)).px_1().child(input);
            }
            let hover = palette.hover;
            let text = palette.text;
            let close_hover = palette.selected;
            h_flex()
                .group("open-tab")
                .relative()
                .flex_none()
                .when(on, |tab| tab.bg(hover))
                .when(!on, |tab| {
                    tab.hover(move |style| style.bg(Hsla::from(hover).opacity(0.65)))
                })
                .when(on, |tab| {
                    tab.child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .h(rems(0.15))
                            .bg(palette.accent),
                    )
                })
                .child(self.button(action, i, title.to_owned(), on, cx).pr_1())
                .when(action == "SelectTab", |d| {
                    d.child(div().w(rems(0.5)).flex_none().when(unsaved, |slot| {
                        slot.child(div().size(rems(0.45)).rounded_full().bg(palette.accent))
                    }))
                })
                .child(
                    self.button(
                        close,
                        i,
                        if unsaved {
                            format!("Close {title} · Unsaved changes")
                        } else {
                            format!("Close {title}")
                        },
                        on,
                        cx,
                    )
                    .size(rems(1.55))
                    .min_w_0()
                    .mx_1()
                    .px_0()
                    .rounded_sm()
                    .text_color(palette.secondary_text)
                    .hover(move |style| style.bg(close_hover).text_color(text))
                    .when(!on, |b| {
                        b.opacity(0.)
                            .group_hover("open-tab", |s| s.opacity(1.))
                            .in_focus(|s| s.opacity(1.))
                    }),
                )
        };
        let tabs = self
            .accessibility
            .tabs(h_flex().h(rems(2.5)), selected, cx)
            .overflow_x_scroll()
            .children(
                requests
                    .iter()
                    .filter_map(|id| {
                        self.data
                            .requests
                            .iter()
                            .enumerate()
                            .find(|(_, r)| &r.id == id)
                    })
                    .map(|(i, r)| {
                        tab(
                            "SelectTab",
                            "Close request",
                            i,
                            &r.name,
                            request_view && i == self.data.selected,
                        )
                    }),
            )
            .children(
                self.ui
                    .tools
                    .iter()
                    .enumerate()
                    .map(|(i, t)| tab("Tool", "Close tool", i, t.label(), active == Some(i))),
            );

        h_flex()
            .w_full()
            .flex_none()
            .h(rems(2.5))
            .border_b_1()
            .border_color(palette.divider)
            .child(tabs.flex_shrink().min_w_0())
            .child(
                self.button("New", 1, "New", false, cx)
                    .size(rems(1.85))
                    .px_0()
                    .mx_2(),
            )
            .child(div().flex_1())
            .when(self.accessibility.tabs_overflow(), |d| {
                let expanded = self.ui.drawer == Some("Tab list");
                d.child(self.button("Tab list", 0, "Open tabs", expanded, cx).when(
                    expanded,
                    |button| {
                        button.child(super::chrome::menu_anchor(
                            self.tab_list_panel(palette, cx),
                            Corner::TopRight,
                        ))
                    },
                ))
            })
    }
    fn tab_list_panel(&self, p: &theme::Palette, cx: &Context<Self>) -> Div {
        let active = self.tool_index();
        let items = v_flex()
            .id("tab-list")
            .max_h(rems(20.))
            .overflow_y_scroll()
            .children(
                self.data
                    .preferences
                    .tabs
                    .iter()
                    .filter_map(|id| {
                        self.data
                            .requests
                            .iter()
                            .enumerate()
                            .find(|(_, r)| &r.id == id)
                    })
                    .map(|(i, r)| {
                        self.button(
                            "Switch request",
                            i,
                            format!(
                                "{}  {} · {}",
                                r.request_badge(),
                                r.name,
                                Workspace::scope(r)
                            ),
                            self.request_visible() && i == self.data.selected,
                            cx,
                        )
                        .w_full()
                        .justify_start()
                    }),
            )
            .children(self.ui.tools.iter().enumerate().map(|(i, t)| {
                self.button(
                    "Switch tool",
                    i,
                    t.label().to_owned(),
                    active == Some(i),
                    cx,
                )
                .w_full()
                .justify_start()
            }));
        v_flex()
            .occlude()
            .w(rems(24.))
            .bg(p.workspace)
            .rounded_md()
            .border_1()
            .border_color(p.divider)
            .shadow_lg()
            .p_1()
            .child(items)
    }
    pub(super) fn tab_menu(&self, cx: &Context<Self>) -> Option<Div> {
        (self.ui.drawer == Some("Tab list") && self.accessibility.tabs_overflow())
            .then(|| self.floating_layer(cx))
    }
    pub(super) fn floating_layer(&self, cx: &Context<Self>) -> Div {
        div()
            .absolute()
            .inset_0()
            .child(div().absolute().inset_0().occlude().on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _, window, cx| app.dispatch("Dismiss panel", 0, window, cx)),
            ))
    }
}

use super::*;

#[derive(Default)]
pub(super) struct TreeUi {
    pub popup: Option<(&'static str, Point<Pixels>, String)>,
    pub target: String,
    pub edit: Option<(&'static str, String)>,
    pub toast: Option<String>,
    pub timer: Option<Task<()>>,
}
#[derive(Clone)]
pub(super) struct GroupDrag(pub String);
impl Render for GroupDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .p_2()
            .rounded_md()
            .bg(rgb(0x342650))
            .text_color(rgb(0xffffff))
            .child(self.0.trim_end_matches('/').to_owned())
    }
}
impl Client {
    pub(super) fn notify_saved(&mut self, cx: &mut Context<Self>) {
        self.tree.toast = Some(self.message.clone());
        self.tree.timer = Some(cx.spawn(async move |this, cx| {
            Timer::after(std::time::Duration::from_secs(2)).await;
            let _ = this.update(cx, |app, cx| {
                app.tree.toast = None;
                cx.notify();
            });
        }));
    }
    pub(super) fn delete_prompt(&self) -> Option<&'static str> {
        self.confirm.filter(|a| {
            matches!(
                *a,
                "Delete"
                    | "Collection:reload"
                    | "Delete collection"
                    | "Delete folder"
                    | "Remove env"
                    | "Auth clear"
                    | "Clear history"
                    | "Remove cookie"
                    | "Clear cookies"
                    | "Export collection"
                    | "Export YAML"
            )
        })
    }
    pub(super) fn dialog_layer(&self, p: &theme::Palette, cx: &Context<Self>) -> Option<Div> {
        let Some(action) = self.delete_prompt() else {
            return self
                .tree
                .toast
                .as_ref()
                .filter(|msg| *msg == &self.message)
                .map(|msg| {
                    div()
                        .absolute()
                        .right_4()
                        .bottom_12()
                        .rounded_md()
                        .px_4()
                        .py_2()
                        .shadow_md()
                        .bg(p.selected)
                        .child(format!("✓  {msg}"))
                });
        };
        let export = action.starts_with("Export");
        let request = self.data.editor_request();
        let heading = match action {
            "Collection:reload" => format!("Reload {} from disk?", request.collection),
            "Delete" => format!("Delete {}?", request.name),
            "Delete collection" => format!(
                "Delete collection {}?",
                self.tree.target.trim_end_matches('/')
            ),
            "Delete folder" => format!("Delete folder {}?", self.tree.target),
            "Remove env" => "Delete environment?".into(),
            "Auth clear" => "Remove collection authentication?".into(),
            "Export collection" => format!("Export {}?", request.collection),
            "Export YAML" => "Export all collections?".into(),
            _ => format!("{action}?"),
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x00000088))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    v_flex()
                        .w(rems(26.))
                        .p_5()
                        .gap_3()
                        .shadow_lg()
                        .rounded_lg()
                        .bg(p.workspace)
                        .border_1()
                        .border_color(p.divider)
                        .child(
                            div()
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(heading),
                        )
                        .child(
                            div()
                                .text_sm()
                                .whitespace_normal()
                                .child(self.message.clone()),
                        )
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(self.button("Cancel", 2, "Cancel", false, cx))
                                .child(
                                    self.button(
                                        "Confirm action",
                                        0,
                                        if export {
                                            "Copy YAML"
                                        } else if action == "Collection:reload" {
                                            "Reload from disk"
                                        } else {
                                            "Delete"
                                        },
                                        false,
                                        cx,
                                    )
                                    .bg(if export { p.primary } else { rgb(0xb33548) })
                                    .text_color(rgb(0xffffff)),
                                ),
                        ),
                ),
        )
    }
    pub(super) fn target_group(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (collection, folder) = path.split_once('/').ok_or("Invalid group")?;
        let belongs = |r: &Request| {
            r.collection == collection
                && (folder.is_empty()
                    || model::canonical_folder(&r.folder)
                        .strip_prefix(folder)
                        .is_some_and(|tail| tail.is_empty() || tail.starts_with('/')))
        };
        self.check_auth_switch(cx)?;
        self.capture(cx);
        if !belongs(self.data.editor_request()) {
            let i = self
                .data
                .requests
                .iter()
                .position(belongs)
                .ok_or("This group has changed")?;
            self.load_editor(i, window, cx);
            if !belongs(self.data.editor_request()) {
                return Err("Unable to open the selected group".into());
            }
        }
        self.edit_scope(path.to_owned(), window, cx);
        Ok(())
    }
    pub(super) fn move_group(
        &mut self,
        source: &str,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if source == target {
            return Ok(());
        }
        if self.job.is_some() || self.confirm.is_some() {
            return Err("Finish the active operation first".into());
        }
        self.check_environment_draft()?;
        self.check_auth_switch(cx)?;
        let (collection, folder) = source.split_once('/').ok_or("Invalid group")?;
        let (to, to_folder) = target.split_once('/').ok_or("Invalid destination")?;
        if folder.is_empty() && !to_folder.is_empty() || !folder.is_empty() && collection != to {
            return Err("Move folders within their collection".into());
        }
        let (parent, name) = folder.rsplit_once('/').unwrap_or(("", folder));
        let (dest_parent, dest_name) = to_folder.rsplit_once('/').unwrap_or(("", to_folder));
        if !folder.is_empty() && (to_folder.is_empty() || parent != dest_parent) {
            let new_path = if to_folder.is_empty() {
                name.to_owned()
            } else {
                format!("{to_folder}/{name}")
            };
            if new_path == folder {
                return Ok(());
            }
            self.tree.target = source.into();
            self.group_input(&new_path, window, cx);
            return self.navigate("Move folder", 0, window, cx);
        }
        self.data
            .reorder_group(source, if folder.is_empty() { to } else { dest_name })?;
        self.sidebar.invalidate();
        self.schedule_save(cx);
        Ok(())
    }
    fn group_input(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_fields.retain(|(_, i, _, _)| *i != 31);
        self.fields.0[31] = Some(Self::editor(31, name, "Name", window, cx));
    }
    pub(super) fn tree_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match action {
            "Tree:cancel" => {
                self.tree.edit = None;
                cx.notify();
                return Ok(());
            }
            "Tree:apply" => {
                let (command, path) = self.tree.edit.clone().ok_or("Editor closed")?;
                let mut value = self.fields[31].read(cx).value().trim().to_owned();
                if value.is_empty() {
                    return Err("Enter a name".into());
                }
                if command == "New folder"
                    && let Some((_, folder)) = path.split_once('/')
                    && !folder.is_empty()
                {
                    value = format!("{folder}/{value}");
                }
                self.tree.target = path;
                self.group_input(&value, window, cx);
                let result = self.navigate(command, 0, window, cx);
                if result.is_ok() {
                    self.tree.edit = None;
                } else if command == "New folder" {
                    self.group_input(value.rsplit('/').next().unwrap_or_default(), window, cx);
                }
                return result;
            }
            "Tree:add" | "Tree:menu" | "Tree:create" => {
                let path = if action == "Tree:create" {
                    String::new()
                } else {
                    self.sidebar
                        .fold_paths
                        .get(index)
                        .ok_or("Group closed")?
                        .clone()
                };
                self.tree.popup = Some((action, window.mouse_position(), path));
                self.ui.drawer = None;
                self.menu_open = false;
                return Ok(());
            }
            _ => {}
        }
        let (_, _, path) = self.tree.popup.take().ok_or("Choose a group first")?;
        let (name, folder) = path.split_once('/').ok_or("Group closed")?;
        let is_folder = !folder.is_empty();
        if action == "Tree:request"
            && self.data.library.empty_collections.contains(name)
            && !self
                .data
                .requests
                .iter()
                .any(|request| request.collection == name)
        {
            self.check_auth_switch(cx)?;
            self.capture(cx);
            self.data.requests.push(Request {
                collection: name.into(),
                ..Request::new()
            });
            self.data.preferences.collapsed.retain(|p| p != &path);
            self.sidebar.invalidate();
            self.open(self.data.requests.len() - 1, window, cx);
            self.return_to_request();
            self.schedule_save(cx);
            return Ok(());
        }
        if matches!(
            action,
            "Tree:manage" | "Tree:authentication" | "Tree:variables"
        ) {
            let section = match action {
                "Tree:authentication" => 1,
                "Tree:variables" => 2,
                _ => 0,
            };
            return self.manage_collection(name, section, is_folder.then_some(&path), window, cx);
        }
        self.tree.target.clone_from(&path);
        if matches!(action, "Tree:request" | "Tree:run" | "Tree:export") {
            self.target_group(&path, window, cx)?;
        }
        match action {
            "Tree:request" => {
                self.navigate("New", 0, window, cx)?;
                if !folder.is_empty() {
                    self.fields[7].update(cx, |s, cx| s.set_value(folder.to_owned(), window, cx));
                    self.capture(cx);
                }
                self.data.preferences.collapsed.retain(|p| p != &path);
                self.sidebar.invalidate();
                self.panel = 0;
            }
            "Tree:run" => {
                self.navigate("Runner", 0, window, cx)?;
                self.run_ui.replay = None;
                self.navigate("Pick collection", self.data.selected, window, cx)?;
            }
            "Tree:export" => return self.navigate("Export collection", 0, window, cx),
            "Tree:delete" => {
                return self.navigate(
                    if is_folder {
                        "Delete folder"
                    } else {
                        "Delete collection"
                    },
                    0,
                    window,
                    cx,
                );
            }
            "Tree:up" | "Tree:down" => {
                return self.navigate(
                    match (is_folder, action == "Tree:up") {
                        (true, true) => "Folder up",
                        (true, false) => "Folder down",
                        (false, true) => "Collection up",
                        _ => "Collection down",
                    },
                    0,
                    window,
                    cx,
                );
            }
            _ => {
                let (command, value) = match action {
                    "Tree:rename" => (
                        if is_folder {
                            "Rename folder"
                        } else {
                            "Rename collection"
                        },
                        path.trim_end_matches('/')
                            .rsplit('/')
                            .next()
                            .unwrap_or_default()
                            .to_owned(),
                    ),
                    "Tree:duplicate" => (
                        if is_folder {
                            "Copy folder"
                        } else {
                            "Copy collection"
                        },
                        format!(
                            "{} copy",
                            path.trim_end_matches('/')
                                .rsplit('/')
                                .next()
                                .unwrap_or_default()
                        ),
                    ),
                    "Tree:move" => ("Move folder", folder.to_owned()),
                    "Tree:folder" => ("New folder", String::new()),
                    _ => return Err("Unknown collection command".into()),
                };
                if action == "Tree:rename" || action == "Tree:move" {
                    self.pending_fields.retain(|(_, i, _, _)| *i != 31);
                    self.fields.0[31] =
                        Some(cx.new(|cx| InputState::new(window, cx).placeholder(value)));
                } else {
                    self.group_input(&value, window, cx);
                }
                self.tree.edit = Some((command, path));
                self.fields[31].read(cx).focus_handle(cx).focus(window);
            }
        }
        Ok(())
    }

    pub(super) fn tree_overlay(
        &self,
        p: &theme::Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let (mode, point, path) = self.tree.popup.as_ref()?;
        let root = path.ends_with('/');
        let menu = |action, label| {
            self.button(action, 0, label, false, cx)
                .w_full()
                .justify_start()
                .border_0()
                .bg(transparent_black())
                .h_8()
        };
        let mut choices = v_flex().id("tree-menu").overflow_y_scroll().p_1();
        if *mode == "Tree:create" {
            choices = choices
                .child(menu("Collection:create", "New collection"))
                .child(menu("Collection:open", "Open folder"))
                .child(menu("Collection:import", "Import"));
            if self.collection_root().is_some() {
                choices = choices.child(menu("Collection:reload", "Reload from disk"))
            }
            if !self.recovering {
                choices = choices.child(menu("Restore backup", "Restore backup"))
            }
        } else if path.strip_suffix('/').is_some_and(|name| {
            self.data.library.empty_collections.contains(name)
                && !self.data.requests.iter().any(|r| r.collection == name)
        }) {
            choices = choices.child(menu("Tree:request", "New request"));
        } else if *mode == "Tree:add" {
            choices = choices
                .child(menu("Tree:request", "New request"))
                .child(menu("Tree:folder", "New folder"));
        } else {
            if root {
                choices = choices
                    .child(menu("Tree:manage", "Collection settings"))
                    .child(menu("Tree:authentication", "Authentication"))
                    .child(menu("Tree:variables", "Variables"))
                    .child(menu("Tree:run", "Run collection"))
                    .child(menu("Tree:export", "Export"));
            } else {
                choices = choices
                    .child(menu("Tree:variables", "Variables"))
                    .child(menu("Tree:move", "Move folder"));
            }
            choices = choices
                .child(menu("Tree:rename", "Rename"))
                .child(menu("Tree:duplicate", "Duplicate"))
                .child(menu("Tree:up", "Move up"))
                .child(menu("Tree:down", "Move down"))
                .child(menu("Tree:delete", "Delete"));
        }
        let size = window.viewport_size();
        let height = (window.rem_size()
            * if *mode == "Tree:add" {
                4.8
            } else if *mode == "Tree:create" {
                11.
            } else if root {
                21.
            } else {
                15.
            })
        .min(size.height - px(16.));
        let width = window.rem_size() * 13.;
        Some(
            self.floating_layer(cx).child(
                v_flex()
                    .absolute()
                    .left(point.x.max(px(8.)).min(size.width - width - px(8.)))
                    .top(point.y.max(px(8.)).min(size.height - height - px(8.)))
                    .w(width)
                    .max_h(height)
                    .occlude()
                    .rounded_md()
                    .shadow_lg()
                    .border_1()
                    .border_color(p.divider)
                    .bg(p.workspace)
                    .child(choices),
            ),
        )
    }
}

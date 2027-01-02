use super::*;

type Restore = Box<dyn FnOnce(&mut Client, &mut Window, &mut Context<Client>)>;

#[derive(Clone)]
pub(super) struct RequestDrag(pub String, pub String);
impl Render for RequestDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .p_2()
            .rounded_md()
            .bg(rgb(0x342650))
            .text_color(rgb(0xffffff))
            .child(self.1.clone())
    }
}

impl Client {
    pub(super) fn remove_request(
        &mut self,
        i: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.check_auth_switch(cx)?;
        self.data.hydrate(i)?;
        let request = self.data.requests.remove(i);
        self.invalidate_palette();
        let id = request.id.clone();
        let rank = self
            .data
            .preferences
            .sidebar_order
            .iter()
            .position(|s| s == &id);
        self.data.preferences.sidebar_order.retain(|s| s != &id);
        let tab = self.data.preferences.tabs.iter().position(|s| s == &id);
        self.data.preferences.tabs.retain(|s| s != &id);
        let attached = self
            .data
            .history
            .iter()
            .filter(|h| !h.detached && h.request.id == id)
            .map(|h| Arc::downgrade(&h.response))
            .collect::<Vec<_>>();
        self.data.detach_history(|s| s == id);
        self.schema_cache.remove(&id);
        self.grpc_session.retire(&id);
        let token = self.data.tokens.remove(&id);
        let messages = self.data.preferences.socket_messages.remove(&id);
        let bodies = self.data.preferences.body_drafts.remove(&id);
        let labels = self.data.preferences.socket_message_names.remove(&id);
        let scripts = self.request_scripts.remove(&id);
        let signing = self.signing.remove(&id);
        let network = self.network.requests.remove(&id);
        if !request.folder.is_empty() {
            self.data
                .preferences
                .scopes
                .entry(Workspace::scope(&request))
                .or_default();
        }
        self.data.keep_empty(&request.collection);
        self.sidebar.invalidate();
        if self.data.selected == i {
            self.load_surviving_editor(i, window, cx);
        } else if self.data.selected > i {
            self.data.selected -= 1;
        }
        self.message = "Request deleted".into();
        self.offer_undo(
            request.name.clone(),
            Box::new(move |app, window, cx| {
                if app.data.requests.iter().any(|r| r.id == id) {
                    app.message = "This request already exists".into();
                    return;
                }
                let i = i.min(app.data.requests.len());
                app.data
                    .library
                    .empty_collections
                    .remove(&request.collection);
                app.data.requests.insert(i, request);
                if let Some(pos) = rank {
                    let order = &mut app.data.preferences.sidebar_order;
                    order.insert(pos.min(order.len()), id.clone());
                }
                if let Some(t) = tab {
                    let tabs = &mut app.data.preferences.tabs;
                    tabs.insert(t.min(tabs.len()), id.clone());
                }
                for h in &mut app.data.history {
                    if h.request.id == id
                        && attached
                            .iter()
                            .any(|p| std::ptr::eq(p.as_ptr(), Arc::as_ptr(&h.response)))
                    {
                        h.detached = false;
                    }
                }
                if let Some(v) = token {
                    app.data.tokens.insert(id.clone(), v);
                }
                if let Some(v) = messages {
                    app.data.preferences.socket_messages.insert(id.clone(), v);
                }
                if let Some(v) = bodies {
                    app.data.preferences.body_drafts.insert(id.clone(), v);
                }
                if let Some(v) = labels {
                    app.data
                        .preferences
                        .socket_message_names
                        .insert(id.clone(), v);
                }
                if let Some(v) = scripts {
                    app.request_scripts.insert(id.clone(), v);
                }
                if let Some(v) = signing {
                    app.signing.insert(id.clone(), v);
                }
                if let Some(v) = network {
                    app.network.requests.insert(id, v);
                }
                app.invalidate_palette();
                app.open(i, window, cx);
                app.return_to_request();
                app.message = "Request restored".into();
            }),
            cx,
        );
        Ok(())
    }

    fn offer_undo(&mut self, name: String, restore: Restore, cx: &mut Context<Self>) {
        self.tree.undo = Some((name, restore));
        self.tree.undo_timer = Some(cx.spawn(async move |this, cx| {
            Timer::after(std::time::Duration::from_secs(10)).await;
            let _ = this.update(cx, |app, cx| {
                app.tree.undo = None;
                cx.notify();
            });
        }));
    }

    pub(super) fn start_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let r = self.data.editor_request();
        let scope = Workspace::scope(r);
        self.data.preferences.collapsed.retain(|p| {
            !scope
                .strip_prefix(p.trim_end_matches('/'))
                .is_some_and(|s| s.is_empty() || s.starts_with('/'))
        });
        self.fields[19].update(cx, |s, cx| s.set_value("", window, cx));
        self.sidebar.invalidate();
        self.tree.reveal = true;
        self.begin_rename("Select", window, cx);
    }

    pub(super) fn row_command(
        &mut self,
        action: &'static str,
        i: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.dialog
            || self.job.is_some()
            || self.confirm.is_some()
            || self.collections.page.is_some()
        {
            return Err("Finish the current action first".into());
        }
        if action == "Row:undo" {
            self.check_auth_switch(cx)?;
            self.capture(cx);
            let (_, restore) = self.tree.undo.take().ok_or("Undo expired")?;
            restore(self, window, cx);
            self.sidebar.invalidate();
            self.schedule_save(cx);
            return Ok(());
        }
        if action == "Row:menu" {
            self.tree.popup = Some((
                action,
                window.mouse_position(),
                self.data
                    .requests
                    .get(i)
                    .ok_or("Request changed")?
                    .id
                    .clone(),
            ));
            self.ui.drawer = None;
            self.menu_open = false;
            return Ok(());
        }
        let choice = i;
        let (_, point, id) = self.tree.popup.take().ok_or("Choose a request")?;
        let i = self
            .data
            .requests
            .iter()
            .position(|r| r.id == id)
            .ok_or("Request changed")?;
        if action == "Row:move" {
            self.tree.popup = Some(("Row:move", point, id));
            self.group_input("", window, cx);
            self.fields[31].update(cx, |s, cx| {
                s.set_placeholder("Search destinations", window, cx)
            });
            let field = self.fields[31].clone();
            cx.observe(&field, |_, _, cx| cx.notify()).detach();
            field.read(cx).focus_handle(cx).focus(window);
            return Ok(());
        }
        if action == "Row:destination" {
            let to = self
                .destinations(cx)
                .get(choice)
                .cloned()
                .ok_or("Destination changed")?;
            if Workspace::scope(&self.data.requests[i]) == to {
                return Ok(());
            }
            return self.drop_request(&id, &to, None, false, window, cx);
        }
        if action == "Row:confirm" {
            let (path, before) = self.tree.transfer.take().ok_or("Destination changed")?;
            return self.drop_request(&id, &path, before, true, window, cx);
        }
        self.capture(cx);
        if action == "Row:delete" {
            self.remove_request(i, window, cx)?;
            self.schedule_save(cx);
            return Ok(());
        }
        if action == "Row:pin" {
            self.data.hydrate(i)?;
            self.data.requests[i].pinned = !self.data.requests[i].pinned;
            self.sidebar.invalidate();
            self.schedule_save(cx);
            return Ok(());
        }
        if action == "Row:rename" {
            self.data.hydrate(i)?;
            self.tree.rename_id = Some(id);
            self.begin_rename("Select", window, cx);
            return Ok(());
        }
        if self.data.selected != i || !self.request_visible() {
            self.navigate("Select", i, window, cx)?;
        }
        if self.data.editor_request().id != id {
            return Err("Request changed".into());
        }
        match action {
            "Row:duplicate" => self.navigate("Duplicate", 0, window, cx)?,
            "Row:up" | "Row:down" => {
                self.navigate(
                    if action == "Row:up" { "Up" } else { "Down" },
                    0,
                    window,
                    cx,
                )?;
                self.tree.reveal = true;
            }
            _ => return Err("Unknown request action".into()),
        }
        Ok(())
    }

    fn destinations(&self, cx: &App) -> Vec<String> {
        let search = self.fields[31].read(cx).value().to_lowercase();
        let mut paths = std::collections::BTreeSet::new();
        for name in &self.data.library.empty_collections {
            paths.insert(format!("{name}/"));
        }
        for r in &self.data.requests {
            let mut path = format!("{}/", r.collection);
            paths.insert(path.clone());
            for part in r.folder.split('/').filter(|s| !s.is_empty()) {
                if !path.ends_with('/') {
                    path.push('/')
                }
                path.push_str(part);
                paths.insert(path.clone());
            }
        }
        for scope in self.data.preferences.scopes.keys() {
            if let Some((name, _)) = scope.split_once('/')
                && paths.contains(&format!("{name}/"))
            {
                paths.insert(scope.clone());
            }
        }
        paths
            .into_iter()
            .filter(|p| p.to_lowercase().contains(&search))
            .collect()
    }

    pub(super) fn leave_collection(&mut self, id: &str, old: &str) {
        self.grpc_session.retire(id);
        self.schema_cache.remove(id);
        self.data.detach_history(|owner| owner == id);
        self.data.tokens.remove(id);
        self.request_scripts.remove(id);
        self.signing.remove(id);
        self.network.requests.remove(id);
        self.data.keep_empty(old);
    }

    pub(super) fn drop_request(
        &mut self,
        id: &str,
        path: &str,
        before: Option<(String, bool)>,
        confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.job.is_some()
            || self.dialog
            || self.confirm.is_some()
            || self.collections.page.is_some()
        {
            return Err("Finish the current action first".into());
        }
        self.check_auth_switch(cx)?;
        self.capture(cx);
        let (name, folder) = self.data.group_target(path)?;
        let i = self
            .data
            .requests
            .iter()
            .position(|r| r.id == id)
            .ok_or("Request changed")?;
        let r = &self.data.requests[i];
        let cross = r.collection != name;
        if let Some((target, _)) = before.as_ref() {
            if target == id {
                return Ok(());
            }
            let other = self
                .data
                .requests
                .iter()
                .find(|r| &r.id == target)
                .ok_or("Destination changed")?;
            if Workspace::scope(other) != path || other.pinned != r.pinned {
                return Err("Choose a request in the same favorite group".into());
            }
        }
        if cross && !confirmed {
            self.tree.transfer = Some((path.into(), before));
            self.tree.popup = Some(("Row:confirm", window.mouse_position(), id.into()));
            return Ok(());
        }
        self.data.hydrate(i)?;
        let selected = self.data.selected == i;
        let changed = Workspace::scope(&self.data.requests[i]) != path;
        let mut r = self.data.requests.remove(i);
        if !r.folder.is_empty() {
            self.data
                .preferences
                .scopes
                .entry(Workspace::scope(&r))
                .or_default();
        }
        if cross {
            self.leave_collection(id, &r.collection);
            r.file_cookies.clear();
            r.collection = name.into();
        } else {
            for h in &mut self.data.history {
                if !h.detached && h.request.id == id {
                    h.request.folder = folder.into();
                }
            }
        }
        self.data.library.empty_collections.remove(name);
        r.folder = folder.into();
        self.data.requests.insert(i, r);
        self.data
            .place_request(id, before.as_ref().map(|(s, after)| (s.as_str(), *after)));
        if selected && changed {
            self.load_editor(i, window, cx);
        }
        self.data.preferences.collapsed.retain(|p| {
            !path
                .strip_prefix(p.trim_end_matches('/'))
                .is_some_and(|s| s.is_empty() || s.starts_with('/'))
        });
        self.sidebar.invalidate();
        self.schedule_save(cx);
        self.message = format!("Moved to {}", path.trim_end_matches('/'));
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct TreeUi {
    undo: Option<(String, Restore)>,
    undo_timer: Option<Task<()>>,
    pub reveal: bool,
    pub header_edit: bool,
    pub rename_id: Option<String>,
    transfer: Option<(String, Option<(String, bool)>)>,
    pub insert_after: bool,
    pub hover_path: Option<String>,
    pub hover_timer: Option<Task<()>>,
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
    pub(super) fn sidebar_search_status(&self, p: &theme::Palette, cx: &Context<Self>) -> Div {
        let collection = &self.data.editor_request().collection;
        let searching = self.sidebar.searching();
        let empty = if self.only_collection {
            !self
                .data
                .requests
                .iter()
                .any(|r| r.collection == *collection)
        } else {
            self.data.requests.is_empty()
        };
        let scope = if self.only_collection {
            format!("Search in {collection}")
        } else {
            "Search all collections".into()
        };
        v_flex()
            .px_2()
            .gap_1()
            .text_xs()
            .text_color(p.secondary_text)
            .child(scope)
            .when(searching || self.only_collection, |d| {
                d.child(self.button("Tree:clear-filter", 0, "Clear filters", false, cx))
            })
            .when(empty, |d| d.child("No requests yet"))
            .when(
                !empty && searching && !self.sidebar.rows.iter().any(|r| r.action == "Select"),
                |d| d.child("No matching requests"),
            )
    }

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
                    | "Move"
                    | "Collection:reload"
                    | "Restore backup"
                    | "Repair"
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
            if let Some((name, _)) = &self.tree.undo {
                return Some(
                    h_flex()
                        .absolute()
                        .right_4()
                        .bottom_12()
                        .gap_3()
                        .rounded_md()
                        .px_4()
                        .py_2()
                        .shadow_md()
                        .bg(p.selected)
                        .occlude()
                        .child(
                            div()
                                .max_w(rems(16.))
                                .truncate()
                                .child(format!("Deleted · {name}")),
                        )
                        .child(self.button("Row:undo", 0, "Undo", false, cx)),
                );
            }
            return self
                .tree
                .toast
                .as_ref()
                .filter(|msg| self.ui.active_tool != Some(Tool::Settings) && *msg == &self.message)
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
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(controls::icon("check"))
                        .child(msg.clone())
                });
        };
        let export = action.starts_with("Export");
        let request = self.data.editor_request();
        let heading = match action {
            "Collection:reload" => format!("Reload {} from disk?", request.collection),
            "Move" => format!("Move {}?", request.name),
            "Delete" => format!("Delete {}?", request.name),
            "Delete collection" => format!(
                "Delete collection {}?",
                self.tree.target.trim_end_matches('/')
            ),
            "Delete folder" => format!(
                "Delete folder {}?",
                self.tree.target.rsplit('/').next().unwrap_or_default()
            ),
            "Remove env" => "Delete environment?".into(),
            "Auth clear" => "Remove collection authentication?".into(),
            "Export collection" => format!("Export {}?", request.collection),
            "Export YAML" => "Export all collections?".into(),
            _ => format!("{action}?"),
        };
        let context = match action {
            "Delete" => Some(format!("Parent: {}", Workspace::scope(request).trim_end_matches('/'))),
            "Delete folder" => self.tree.target.rsplit_once('/').map(|(parent, _)| format!("Parent: {parent}")),
            "Collection:reload" => self.collection_root().map(|root| format!("Source: {root}")),
            "Restore backup" => Some("Source: the local profile backup. Recovery replaces the open profile state, including requests and history.".into()),
            "Export collection" => Some(format!("{} requests → clipboard as YAML. Current edits are included and stay open.", request.collection)),
            "Export YAML" => Some("All workspace requests → clipboard as YAML. Current edits are included and stay open.".into()),
            _ => None,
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
                        .when_some(context, |d, context| {
                            d.child(div().text_sm().text_color(p.secondary_text).child(context))
                        })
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
                                        } else if action == "Move" {
                                            "Move"
                                        } else if action == "Collection:reload" {
                                            "Reload from disk"
                                        } else if action == "Repair" {
                                            "Repair profile"
                                        } else if action == "Restore backup" {
                                            "Restore backup"
                                        } else {
                                            "Delete"
                                        },
                                        false,
                                        cx,
                                    )
                                    .bg(if export || action == "Move" {
                                        p.primary
                                    } else {
                                        rgb(0xb33548)
                                    })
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
    pub(super) fn hover_folder(
        &mut self,
        path: &str,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree.hover_path.as_deref() == Some(path) {
            return;
        }
        self.tree.hover_timer = None;
        if !self.data.preferences.collapsed.iter().any(|p| p == path) {
            self.tree.hover_path = None;
            return;
        }
        self.tree.hover_path = Some(path.into());
        let path = path.to_owned();
        self.tree.hover_timer = Some(cx.spawn_in(window, async move |this, cx| {
            Timer::after(std::time::Duration::from_millis(550)).await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.tree.hover_path = None;
                if cx.has_active_drag() && bounds.contains(&window.mouse_position()) {
                    app.data.preferences.collapsed.retain(|p| p != &path);
                    app.sidebar.invalidate();
                    cx.notify();
                }
            });
        }));
    }
    pub(super) fn clear_undo(&mut self) {
        self.tree.undo = None;
        self.tree.undo_timer = None;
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
            "Tree:clear-filter" => {
                self.only_collection = false;
                self.fields[19].update(cx, |input, cx| input.set_value("", window, cx));
                self.fields[19].read(cx).focus_handle(cx).focus(window);
                self.sidebar.invalidate();
                return Ok(());
            }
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
                if command.starts_with("Rename")
                    && path.trim_end_matches('/').rsplit('/').next() == Some(value.as_str())
                {
                    self.tree.edit = None;
                    return Ok(());
                }
                if command == "New folder"
                    && let Some((_, folder)) = path.split_once('/')
                    && !folder.is_empty()
                {
                    value = format!("{folder}/{value}");
                }
                let editing =
                    self.ui.active_tool == Some(Tool::Manage) && self.edited_scope == path;
                let next = if command == "Rename collection" {
                    format!("{value}/")
                } else if command == "Rename folder" {
                    format!("{}/{}", path.rsplit_once('/').unwrap().0, value)
                } else {
                    path.clone()
                };
                self.tree.target = path;
                self.group_input(&value, window, cx);
                let result = self.navigate(command, 0, window, cx);
                if result.is_ok() {
                    if editing && command.starts_with("Rename") {
                        self.edit_scope(next, window, cx);
                    }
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
            && !self.data.requests.iter().any(|request| {
                request.collection == name
                    && (folder.is_empty() || model::canonical_folder(&request.folder) == folder)
            })
        {
            self.data.group_target(&path)?;
            self.check_auth_switch(cx)?;
            self.capture(cx);
            self.data.library.empty_collections.remove(name);
            self.data.requests.push(Request {
                folder: folder.into(),
                collection: name.into(),
                ..Request::new()
            });
            self.data.preferences.collapsed.retain(|p| p != &path);
            self.sidebar.invalidate();
            self.open(self.data.requests.len() - 1, window, cx);
            self.return_to_request();
            self.schedule_save(cx);
            self.start_name(window, cx);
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
                if is_folder
                    && self.data.preferences.scopes.contains_key(&path)
                    && !self
                        .data
                        .preferences
                        .scopes
                        .keys()
                        .any(|p| p.strip_prefix(&path).is_some_and(|s| s.starts_with('/')))
                    && !self.data.requests.iter().any(|r| {
                        Workspace::scope(r)
                            .strip_prefix(&path)
                            .is_some_and(|s| s.is_empty() || s.starts_with('/'))
                    })
                {
                    self.capture(cx);
                    let scope = self
                        .data
                        .preferences
                        .scopes
                        .remove(&path)
                        .unwrap_or_default();
                    self.sidebar.invalidate();
                    self.schedule_save(cx);
                    if self.ui.active_tool == Some(Tool::Manage) && self.edited_scope == path {
                        self.edit_scope(format!("{name}/"), window, cx);
                        self.ui.manage_section = 2;
                        self.show_tool(Tool::Manage);
                    }
                    self.message = "Folder deleted".into();
                    self.offer_undo(
                        folder.to_owned(),
                        Box::new(move |app, _, _| {
                            app.data.preferences.scopes.insert(path, scope);
                            app.message = "Folder restored".into();
                        }),
                        cx,
                    );
                    return Ok(());
                }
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
                if action == "Tree:move" {
                    self.pending_fields.retain(|(_, i, _, _)| *i != 31);
                    self.fields.0[31] =
                        Some(cx.new(|cx| InputState::new(window, cx).placeholder(value)));
                } else {
                    self.group_input(&value, window, cx);
                }
                self.tree.header_edit = false;
                self.tree.edit = Some((command, path));
                if action == "Tree:rename" {
                    let draft = self.fields[31].clone();
                    cx.subscribe_in(&draft, window, |app, field, event, window, cx| {
                        if matches!(event, InputEvent::Blur)
                            && app.tree.edit.is_some()
                            && &app.fields[31] == field
                        {
                            app.dispatch("Tree:apply", 0, window, cx);
                        }
                    })
                    .detach();
                }
                let focus = self.fields[31].read(cx).focus_handle(cx);
                window.on_next_frame(move |window, _| {
                    window.on_next_frame(move |window, cx| {
                        focus.focus(window);
                        focus.dispatch_action(&gpui_component::input::SelectAll, window, cx);
                    })
                });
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
        let section = |label: &'static str| {
            div()
                .mt_1()
                .px_2()
                .pt_1()
                .text_xs()
                .border_t_1()
                .border_color(p.divider)
                .text_color(p.muted)
                .child(label)
        };
        let mut choices = v_flex().id("tree-menu").overflow_y_scroll().p_1();
        if *mode == "Row:menu" {
            let request = self.data.requests.iter().find(|r| r.id == *path)?;
            choices = choices
                .child(
                    menu("Row:rename", "Rename")
                        .child(div().ml_auto().text_xs().text_color(p.muted).child("F2")),
                )
                .child(
                    menu("Row:duplicate", "Duplicate").child(
                        div()
                            .ml_auto()
                            .text_xs()
                            .text_color(p.muted)
                            .child("Ctrl+D"),
                    ),
                )
                .child(menu("Row:move", "Move to…"))
                .child(menu(
                    "Row:pin",
                    if request.pinned {
                        "Remove favorite"
                    } else {
                        "Favorite"
                    },
                ))
                .child(div().h_px().bg(p.divider))
                .child(
                    menu("Row:delete", "Delete")
                        .text_color(rgb(0xe36177))
                        .child(div().ml_auto().text_xs().child("Del")),
                );
        } else if *mode == "Row:move" {
            let request = self.data.requests.iter().find(|r| r.id == *path)?;
            let targets = self.destinations(cx);
            choices = choices
                .child(Input::new(&self.fields[31]))
                .child(section("Move to"));
            if targets.is_empty() {
                choices = choices.child(div().p_2().child("No destinations"))
            }
            for (i, target) in targets.into_iter().enumerate() {
                let current = target == Workspace::scope(request);
                choices = choices.child(
                    self.button(
                        "Row:destination",
                        i,
                        target.trim_end_matches('/').to_string(),
                        current,
                        cx,
                    )
                    .w_full()
                    .justify_start()
                    .when(current, |d| {
                        d.child(div().ml_auto().text_xs().child("Current"))
                    })
                    .truncate()
                    .border_0()
                    .h_8(),
                );
            }
        } else if *mode == "Row:confirm" {
            let request = self.data.requests.iter().find(|r| r.id == *path)?;
            let dest = &self.tree.transfer.as_ref()?.0;
            choices=choices.p_3().gap_3().child(format!("Move {} to {}?",request.name,dest.trim_end_matches('/')))
                .child(div().text_sm().whitespace_normal().child("Inherited authentication and variables will change. Session credentials will be cleared."))
                .child(h_flex().gap_2().justify_end().child(self.button("Dismiss panel",0,"Cancel",false,cx)).child(self.button("Row:confirm",0,"Move",false,cx).bg(p.primary)));
        } else if *mode == "Tree:create" {
            choices = choices
                .child(menu("Collection:create", "New collection"))
                .child(section("Open existing"))
                .child(menu("Collection:open", "Open folder"))
                .child(menu("Collection:import", "Import"));
            if self.collection_root().is_some() {
                choices = choices.child(menu("Collection:reload", "Reload from disk"))
            }
            if !self.recovering {
                choices = choices.child(menu("Restore backup", "Restore backup"))
            }
        } else if *mode != "Tree:add"
            && path.strip_suffix('/').is_some_and(|name| {
                self.data.library.empty_collections.contains(name)
                    && !self.data.requests.iter().any(|r| r.collection == name)
            })
        {
            choices = choices
                .child(menu("Tree:request", "New request"))
                .child(menu("Tree:folder", "New folder"))
                .child(menu("Tree:rename", "Rename"))
                .child(menu("Tree:delete", "Delete").text_color(rgb(0xe36177)));
        } else if *mode == "Tree:add" {
            choices = choices
                .child(menu("Tree:request", "New request"))
                .child(menu("Tree:folder", "New folder"));
        } else {
            choices = choices
                .child(menu("Tree:request", "New request"))
                .child(menu("Tree:folder", "New folder"))
                .child(menu("Tree:rename", "Rename"))
                .child(menu("Tree:duplicate", "Duplicate"));
            if self.ui.active_tool == Some(Tool::Manage) && path == &self.edited_scope && root {
                choices = choices
                    .child(menu("Manage:path", "Open folder"))
                    .child(menu("Manage:copy", "Copy path"));
            }
            if root {
                choices = choices
                    .child(menu("Tree:manage", "Collection settings"))
                    .child(menu("Tree:run", "Run collection"))
                    .child(menu("Tree:export", "Export"));
            } else {
                choices = choices.child(menu("Tree:variables", "Variables"));
            }
            choices = choices
                .child(div().h_px().bg(p.divider))
                .when(!root, |d| d.child(menu("Tree:move", "Move folder")))
                .child(menu("Tree:up", "Move up"))
                .child(menu("Tree:down", "Move down"))
                .child(div().h_px().bg(p.divider))
                .child(menu("Tree:delete", "Delete").text_color(rgb(0xe36177)));
        }
        let size = window.viewport_size();
        let height = (window.rem_size()
            * if *mode == "Row:menu" {
                11.5
            } else if *mode == "Row:move" {
                19.
            } else if *mode == "Row:confirm" {
                15.
            } else if *mode == "Tree:add" {
                4.8
            } else if *mode == "Tree:create" {
                13.
            } else if root {
                26.
            } else {
                20.
            })
        .min(size.height - px(16.));
        let width = window.rem_size()
            * if matches!(*mode, "Row:move" | "Row:confirm") {
                21.
            } else {
                13.
            };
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

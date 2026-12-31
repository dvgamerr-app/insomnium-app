use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub(super) enum Item {
    Request(usize),
    Menu(usize),
    Pinned,
}

#[derive(Default)]
pub(super) struct Home {
    pub items: Vec<Item>,
    pub scroll: UniformListScrollHandle,
    pub loading: Option<Task<()>>,
    pub rows: Vec<home_index::HomeRow>,
    pub filter: Option<Entity<InputState>>,
    pub curl: Option<Entity<InputState>>,
    pub menu: Option<usize>,
    pub resizing: bool,
    pub return_from: Option<Tool>,
    pub last_used: BTreeMap<String, u64>,
    pub startup_ready: bool,
    pub skip_index: bool,
    pub skip_startup: bool,
}

impl Home {
    pub(super) fn take_menu(&mut self) -> Option<usize> {
        let menu = self.menu.take()?;
        self.items.retain(|item| !matches!(item, Item::Menu(_)));
        Some(menu)
    }
}

impl Client {
    pub(super) fn save_sidebar_width(&mut self) {
        if !self.home.startup_ready {
            self.message="Sidebar width is temporary. Choose a startup mode in Settings to recover startup.yaml.".into();
        } else if let Err(error) = self.startup.save() {
            self.message = error;
        }
    }

    pub(super) fn startup_view(
        &mut self,
        previous_error: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.recovering {
            return Ok(());
        }
        let mut args = std::env::args_os().skip(1).peekable();
        if args.peek().is_some_and(|a| a == "--portable") {
            args.next();
        }
        if let Some(arg) = args.next() {
            let path = std::path::absolute(arg).map_err(|error| error.to_string())?;
            let folder = if path.is_dir() {
                path.as_path()
            } else if path.is_file()
                && path.file_name().and_then(|s| s.to_str()).is_some_and(|s| {
                    s.eq_ignore_ascii_case("collection.yaml")
                        || s.eq_ignore_ascii_case(workspace_git::FILE)
                })
            {
                path.parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(std::path::Path::new("."))
            } else {
                return Err(
                    "Open a workspace or collection folder, workspace.yaml or collection.yaml."
                        .into(),
                );
            };
            if let Some(error) = previous_error {
                self.open_folder(folder, true, window, cx)?;
                self.message = format!(
                    "{} Previous workspace could not load: {error}",
                    self.message
                );
                return Ok(());
            }
            return self.open_home_folder(folder, window, cx);
        }
        if previous_error.is_some() || !self.home.startup_ready {
            return Ok(());
        }
        match self.startup.mode {
            startup::Mode::NewRequest => self.navigate("New", 0, window, cx),
            startup::Mode::Home => self.show_home(window, cx),
            startup::Mode::Continue
                if self.startup.last_home
                    || self.data.base.is_none()
                        && self.data.requests.is_empty()
                        && self.data.library.binding.is_none() =>
            {
                self.show_home(window, cx)
            }
            startup::Mode::Continue => Ok(()),
        }
    }

    pub(super) fn open_home_folder(
        &mut self,
        folder: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.open_folder(folder, false, window, cx)
    }
    fn open_folder(
        &mut self,
        folder: &std::path::Path,
        recover: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let folder = collection::check_root(folder)?;
        let switch = |app: &mut Client,
                      root: &std::path::Path,
                      window: &mut Window,
                      cx: &mut Context<Client>| {
            if recover {
                app.activate_workspace(Workspace::open_after_failure(root)?, window, cx)
            } else {
                app.switch_workspace(Some(root), window, cx)
            }
        };
        if folder
            .join(workspace_git::FILE)
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            return switch(self, &folder, window, cx);
        }
        if !folder.join("collection.yaml").is_file() {
            return Err("Choose a folder containing workspace.yaml or collection.yaml.".into());
        }
        if let Some(parent) = folder.parent()
            && parent
                .join(workspace_git::FILE)
                .try_exists()
                .map_err(|e| e.to_string())?
        {
            let binding = workspace_git::Binding::open(parent)?;
            if !binding
                .folders
                .iter()
                .any(|name| binding.root.join(name) == folder)
            {
                return Err("This folder is not listed in its parent workspace.".into());
            }
            if self
                .data
                .library
                .binding
                .as_ref()
                .is_none_or(|b| b.root != binding.root)
            {
                switch(self, &binding.root, window, cx)?;
            }
        } else if recover || self.data.library.binding.is_some() {
            return self.launch_standalone(&folder, recover, window, cx);
        }
        self.open_collection(&folder, window, cx)?;
        self.return_to_request();
        Ok(())
    }

    pub(super) fn note_request(&mut self) {
        if let Some(r) = self.data.requests.get(self.data.selected) {
            self.home.last_used.insert(
                r.id.clone(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
            );
        }
    }
    pub(super) fn save_home_index(&self) -> Result<(), String> {
        if self.recovering || (self.data.base.is_none() && self.data.requests.is_empty()) {
            return Ok(());
        }
        home_index::save(&self.data, &self.home.last_used)
    }
    pub(super) fn show_home(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.check_auth_switch(cx)?;
        self.check_environment_draft()?;
        if self.job.is_some() || self.dialog || self.confirm.is_some() {
            return Err("Finish the current operation before opening Home.".into());
        }
        self.capture(cx);
        self.tree.popup = None;
        self.home.return_from = None;
        if let Some(filter) = &self.home.filter {
            filter.update(cx, |input, cx| input.set_value("", window, cx));
        }
        if self.home.filter.is_none() {
            let filter = Self::editor(19, "", "Filter recent requests", window, cx);
            cx.subscribe(&filter, |app, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    app.home.menu = None;
                    app.filter_home(cx);
                    app.home
                        .scroll
                        .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
                    cx.notify();
                }
            })
            .detach();
            self.home.filter = Some(filter);
            self.home.curl = Some(Self::editor(33, "", "Paste a cURL command", window, cx));
        }
        self.show_tool(Tool::Home);
        self.reload_home(cx);
        Ok(())
    }

    pub(super) fn reload_home(&mut self, cx: &mut Context<Self>) {
        self.home.loading = None;
        self.home.menu = None;
        self.load_workspace_list();
        self.home.rows.clear();
        self.home.items.clear();
        self.home.scroll = Default::default();
        let recent = self.collections.recent.clone();
        let task = cx
            .background_executor()
            .spawn(async move { home_index::load(&recent) });
        self.home.loading = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                app.home.loading = None;
                if app.ui.active_tool != Some(Tool::Home) {
                    return;
                }
                match result {
                    Ok(loaded) => {
                        for (id, time) in loaded.used {
                            let used = app.home.last_used.entry(id).or_default();
                            *used = (*used).max(time);
                        }
                        app.home.rows = loaded.rows;
                        if !loaded.warnings.is_empty() {
                            app.message = format!(
                                "Some recent requests unavailable · {}",
                                loaded.warnings.join(" · ")
                            );
                        }
                    }
                    Err(error) => app.message = format!("Recent workspaces unavailable: {error}"),
                }
                app.refresh_home_rows(cx);
                cx.notify();
            });
        }));
    }

    pub(super) fn refresh_visible_home(&mut self, cx: &App) {
        if self.ui.active_tool == Some(Tool::Home) {
            self.home.menu = None;
            self.refresh_home_rows(cx);
        }
    }
    fn refresh_home_rows(&mut self, cx: &App) {
        self.home.rows.retain(|r| r.workspace != 0);
        self.home
            .rows
            .extend(home_index::current_rows(&self.data, &self.home.last_used));
        self.home.rows.sort_by_key(|r| std::cmp::Reverse(r.used));
        self.filter_home(cx);
    }

    fn filter_home(&mut self, cx: &App) {
        let query = self.home.filter.as_ref().map_or_else(String::new, |input| {
            input.read(cx).value().trim().to_lowercase()
        });
        let items = &mut self.home.items;
        items.clear();
        let mut pinned = Vec::new();
        for (i, row) in self.home.rows.iter().enumerate() {
            let Some(workspace) = self.collections.recent.get(row.workspace) else {
                continue;
            };
            if !query.is_empty()
                && ![&row.name, &row.method, &row.kind, &workspace.name]
                    .iter()
                    .any(|v| v.to_lowercase().contains(&query))
            {
                continue;
            }
            let target = if row.pinned { &mut pinned } else { &mut *items };
            target.push(Item::Request(i));
            if self.home.menu == Some(i) {
                target.push(Item::Menu(i));
            }
        }
        if !pinned.is_empty() {
            items.push(Item::Pinned);
            items.extend(pinned);
        }
    }

    pub(super) fn remove_stale_recent(
        &mut self,
        path: Option<&std::path::Path>,
        id: &str,
        cx: &App,
    ) -> Result<(), String> {
        self.home.rows.retain(|row| {
            row.id != id || self.collections.recent[row.workspace].root.as_deref() != path
        });
        self.filter_home(cx);
        home_index::forget(path, id)
    }

    fn home_workspace(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if index == 0 {
            self.return_to_request();
            return Ok(());
        }
        let path = self
            .collections
            .recent
            .get(index)
            .ok_or("Workspace is unavailable")?
            .root
            .clone();
        self.switch_workspace(path.as_deref(), window, cx)
    }
    pub(super) fn home_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if action == "Home" {
            return self.show_home(window, cx);
        }
        if action == "Home:import" {
            return self.navigate("Import / Spec", 0, window, cx);
        }
        if self.ui.active_tool != Some(Tool::Home) {
            return Err("Open Home first.".into());
        }
        let menu = self.home.take_menu();
        match action {
            "Home:menu" => {
                self.home.menu = (menu != Some(index)).then_some(index);
                self.filter_home(cx);
                if let Some(i) = self
                    .home
                    .items
                    .iter()
                    .position(|item| matches!(item, Item::Menu(_)))
                {
                    self.home
                        .scroll
                        .scroll_to_item(i, gpui::ScrollStrategy::Bottom);
                }
            }
            "Home:workspace" | "Home:menu-workspace" => self.home_workspace(index, window, cx)?,
            "Home:new" => return self.navigate("New", 0, window, cx),
            "Home:settings" => return self.navigate("Settings", 0, window, cx),

            "Home:open" | "Home:menu-open" | "Home:pin" => {
                let row = self
                    .home
                    .rows
                    .get(index)
                    .ok_or("Request is no longer available.")?;
                let (workspace, id) = (row.workspace, row.id.clone());
                if workspace != 0 {
                    if action == "Home:pin" {
                        return Err("Open this workspace before pinning the request.".into());
                    }
                    let path = self
                        .collections
                        .recent
                        .get(workspace)
                        .ok_or("Workspace is unavailable")?
                        .root
                        .clone();
                    return self.switch_to_request(path.as_deref(), Some(&id), window, cx);
                }
                let target = self
                    .data
                    .requests
                    .iter()
                    .position(|r| r.id == id)
                    .ok_or("Request no longer exists in this workspace.")?;
                if action != "Home:pin" {
                    self.navigate("Select", target, window, cx)?;
                } else {
                    let pinned = !self.data.requests[target].pinned;
                    self.data.requests[target].pinned = pinned;
                    self.refresh_home_rows(cx);
                    self.sidebar.invalidate();
                    self.schedule_save(cx);
                }
            }
            "Home:curl" => {
                let source = self
                    .home
                    .curl
                    .as_ref()
                    .ok_or("Paste a cURL command.")?
                    .read(cx)
                    .value();
                let source = source.trim();
                if !matches!(source.split_whitespace().next(), Some("curl" | "curl.exe"))
                    || source.len() > 32 * 1024 * 1024
                {
                    return Err("Paste a cURL command of up to 32 MiB.".into());
                }
                if !self.fields[5].read(cx).value().trim().is_empty()
                    && self.fields[5].read(cx).value().trim() != source
                {
                    return Err(
                        "Import has another source. Clear it before using Home to import.".into(),
                    );
                }
                self.navigate("Import / Spec", 0, window, cx)?;
                self.ui.import_section = 0;
                self.pending = None;
                self.fields[5].update(cx, |f, cx| f.set_value(source.to_owned(), window, cx));
                self.home
                    .curl
                    .as_ref()
                    .unwrap()
                    .update(cx, |f, cx| f.set_value("", window, cx));
                self.navigate("Import", 0, window, cx)?;
            }
            _ => return Err("Unknown Home action.".into()),
        }
        Ok(())
    }
}

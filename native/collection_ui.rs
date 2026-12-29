use super::*;
use crate::collection::Collection;
use notify::{RecursiveMode, Watcher};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

fn default_workspace_folder(name: &str, cloning: bool) -> Result<PathBuf, String> {
    let profile = model::workspace_path()?;
    let profile = profile.parent().ok_or("Cannot locate the profile folder")?;
    crate::collection::check_root(profile.parent().ok_or("Cannot locate the profile folder")?)?;
    match fs::create_dir(profile) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(format!("Cannot create the profile folder: {error}")),
    }
    let profile = crate::collection::check_root(profile)?;
    let root = profile.join("workspaces");
    match fs::create_dir(&root) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(format!("Cannot create the workspaces folder: {error}")),
    }
    let root = crate::collection::check_root(&root)?;
    let mut name: String = name
        .chars()
        .take(64)
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            ch if ch.is_control() => '-',
            ch => ch,
        })
        .collect();
    name = name
        .trim_matches(|ch: char| ch == '.' || ch.is_whitespace())
        .into();
    if !crate::files::safe_filename(&name) {
        name = "Workspace".into();
    }
    for index in 1..=1000 {
        let path = if index == 1 {
            root.join(&name)
        } else {
            root.join(format!("{name} ({index})"))
        };
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if cloning {
                    return Err("A folder for this repository already exists. Open the existing workspace or choose a different folder.".into());
                }
            }
            Err(error) => return Err(format!("Cannot create the workspace folder: {error}")),
        }
    }
    Err("Choose a different workspace name or folder".into())
}

fn clone_folder_name(url: &str) -> Result<String, String> {
    let name = if Path::new(url).is_absolute() {
        let source = crate::collection::check_root(Path::new(url))?;
        source
            .file_name()
            .and_then(|part| part.to_str())
            .map(str::to_owned)
    } else {
        let source = url::Url::parse(url)
            .map_err(|_| "Enter an HTTPS Git URL or an absolute local repository folder")?;
        if source.scheme() != "https"
            || !source.username().is_empty()
            || source.password().is_some()
            || source.query().is_some()
            || source.fragment().is_some()
        {
            return Err(
                "Enter a credential-free HTTPS Git URL or an absolute local repository folder"
                    .into(),
            );
        }
        source
            .path()
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .map(str::to_owned)
    }
    .filter(|name| !name.is_empty())
    .ok_or("Cannot identify a folder name from the Git URL. Choose a different folder.")?;
    Ok(name.strip_suffix(".git").unwrap_or(&name).to_owned())
}

fn watched_path(path: &Path) -> bool {
    !path
        .components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
        && !path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        && (path.extension().is_none()
            || path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("yaml")))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Collections,
    Manage,
    Workspace,
}

#[derive(Default)]
pub(super) struct State {
    pub page: Option<Page>,
    pub window: Option<AnyWindowHandle>,
    pub(super) mode: &'static str,
    connect_root: Option<String>,
    recent: Vec<model::RecentWorkspace>,
    search_subscription: Option<Subscription>,
    workspace_options: bool,
    new_git: bool,
    roots: Vec<PathBuf>,
    watcher: Option<notify::RecommendedWatcher>,
    timer: Option<Task<()>>,
    dirty: bool,
    pub saving: bool,
    pub history_page: usize,
}

impl Client {
    pub(super) fn collection_root(&self) -> Option<String> {
        self.data
            .library
            .items
            .get(&self.data.requests[self.data.selected].collection)?
            .root
            .to_str()
            .map(str::to_owned)
    }

    pub(super) fn workspace_root(&self) -> Option<String> {
        self.data
            .library
            .binding
            .as_ref()?
            .root
            .to_str()
            .map(str::to_owned)
    }

    pub(super) fn workspace_request(&self, path: &str) -> Option<&Request> {
        let (folder, relative) = path.split_once('/')?;
        let root = self.data.library.binding.as_ref()?.root.join(folder);
        let c = self.data.library.items.values().find(|c| c.root == root)?;
        self.data
            .requests
            .iter()
            .find(|r| r.collection == c.name && c.request_path(&r.id) == Some(Path::new(relative)))
    }

    pub(super) fn collection_names(&self) -> Vec<String> {
        self.data
            .requests
            .iter()
            .map(|r| r.collection.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(super) fn collection_switch(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let index = self
            .data
            .requests
            .iter()
            .position(|r| r.collection == name)
            .ok_or("Collection closed")?;
        self.capture(cx);
        self.open(index, window, cx);
        Ok(())
    }

    pub(super) fn watch_collections(&mut self, cx: &mut Context<Self>) {
        let roots = self.data.library.roots();
        if self.collections.roots == roots {
            return;
        }
        self.collections.watcher = None;
        self.collections.roots.clear();
        if roots.is_empty() {
            return;
        }
        let (tx, mut rx) = tokio::sync::mpsc::channel(256);
        let overflow = Arc::new(AtomicBool::new(false));
        let lost = overflow.clone();
        let mut watcher =
            match notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if event.as_ref().is_ok_and(|event| {
                    event.kind.is_access()
                        || (!event.need_rescan() && !event.paths.iter().any(|p| watched_path(p)))
                }) {
                    return;
                }
                if tx.try_send(event).is_err() {
                    lost.store(true, Ordering::Release);
                }
            }) {
                Ok(w) => w,
                Err(e) => {
                    self.message = format!("Cannot watch collections: {e}");
                    return;
                }
            };
        for root in &roots {
            if let Err(e) = watcher.watch(root, RecursiveMode::Recursive) {
                self.message = format!("Cannot watch {}: {e}", root.display());
                return;
            }
        }
        self.collections.watcher = Some(watcher);
        self.collections.roots = roots;
        let win = self.collections.window;
        cx.spawn(async move |this,cx| {
            let Some(win)=win else{return};
            while let Some(first)=rx.recv().await {
                Timer::after(Duration::from_millis(210)).await;
                let mut paths=std::collections::BTreeSet::new();
                let mut error=None;
                let mut all=overflow.swap(false,Ordering::AcqRel);
                for event in std::iter::once(first).chain(std::iter::from_fn(||rx.try_recv().ok()).take(255)) {
                    match event {
                        Ok(event) => {
                            all |= event.need_rescan();
                            paths.extend(event.paths.into_iter().filter(|p|watched_path(p)));
                        }
                        Err(e)=> {error=Some(e.to_string());all=true;}
                    }
                }
                loop {
                    let Ok(snapshot)=this.update(cx,|app,_| {
                        (!app.collections.saving && !app.git_ui.busy() && app.job.is_none()).then(|| {
                            let mut items = app.data.library.items.clone();
                            // Git writes conflict markers into YAML. Resolution reloads the workspace.
                            if app.git_ui.merging {
                                let conflicts = app.git_ui.changes.iter()
                                    .filter(|change| change.status == '!')
                                    .filter_map(|change| change.path.split_once('/').map(|(folder, _)| folder))
                                    .collect::<std::collections::HashSet<_>>();
                                items.retain(|_, item| !item.root.file_name().and_then(|n| n.to_str()).is_some_and(|n| conflicts.contains(n)));
                            }
                            items
                        })
                    }) else {return};
                    let Some(snapshot)=snapshot else {Timer::after(Duration::from_millis(200)).await;continue};
                    let mut work=Vec::new();
                    for (name,c) in snapshot {
                        let affected:Vec<_>=paths.iter().filter(|p|p.starts_with(&c.root)).cloned().collect();
                        if all || !affected.is_empty() {
                            work.push((name,c,if all {Vec::new()} else {affected}));
                        }
                    }
                    let changes=cx.background_executor().spawn(async move {
                        work.into_iter().filter_map(|(name,old,affected)|{
                            let mut next=(*old).clone();
                            match next.reload_paths(&affected) {
                                Ok(None)=>None,
                                result=>Some((name,old,result.map(|data|(next,data.unwrap()))))
                            }
                        }).collect::<Vec<_>>()
                    }).await;
                    if changes.is_empty() && error.is_none(){break}
                    let mut retry=false;
                    let _=win.update(cx,|_,window,cx| {
                        let _=this.update(cx,|app,cx| {
                            if let Some(e)=&error {app.message=format!("Collection watcher: {e}");}
                            for (name,old,result) in changes {
                                let Some(current)=app.data.library.items.get(&name) else {continue};
                                if !Arc::ptr_eq(current,&old) || app.collections.saving || app.git_ui.busy() || app.job.is_some() {
                                    retry=true;continue;
                                }
                                if app.collections.dirty {
                                    app.message="Files changed while editing. Review the changes before reloading.".into();
                                    continue;
                                }
                                if let Err(e)=result.and_then(|(next,data)|app.install_reload(&name,next,data,window,cx)){
                                    app.message=format!("Kept last valid collection: {e}");
                                }
                            }
                            cx.notify();
                        });
                    });
                    if !retry {break}
                }
            }
        }).detach();
    }

    pub(super) fn schedule_save(&mut self, cx: &mut Context<Self>) {
        if self.recovering {
            return;
        }
        self.collections.dirty = true;
        self.collections.timer = Some(cx.spawn(async move |this, cx| {
            Timer::after(Duration::from_millis(500)).await;
            let _ = this.update(cx, |app, cx| app.auto_save(cx));
        }));
    }
    fn auto_save(&mut self, cx: &mut Context<Self>) {
        if !self.collections.dirty || self.collections.saving || self.recovering {
            return;
        }
        if self.git_ui.busy() {
            self.schedule_save(cx);
            return;
        }
        self.capture(cx);
        let saved = fingerprint(&self.data);
        if self.saved == saved {
            self.collections.dirty = false;
            return;
        }
        let previous_message = self.message.clone();
        let mut draft = self.data.clone();
        self.collections.saving = true;
        self.collections.dirty = false;
        let task = cx.background_executor().spawn(async move {
            let result = draft.save_snapshot();
            (result, draft.library, draft.base)
        });
        cx.spawn(async move |this, cx| {
            let (result, library, base) = task.await;
            let _ = this.update(cx, |app, cx| {
                app.collections.saving = false;
                app.data.library = library;
                app.data.base = base;
                match result {
                    Ok(()) => {
                        app.saved = if !app.collections.dirty
                            && app.data.history.len() > history_db::PAGE
                            && fingerprint(&app.data) == saved
                            && app.data.compact_saved_history()
                        {
                            fingerprint(&app.data)
                        } else {
                            saved
                        };
                        app.watch_collections(cx);
                        if app.collections.dirty {
                            app.schedule_save(cx)
                        } else {
                            if app.message == previous_message
                                && app.job.is_none()
                                && app.confirm.is_none()
                            {
                                app.message = "Changes saved".into();
                            }
                            app.git_refresh(cx)
                        }
                    }
                    Err(error) => {
                        app.message = format!("Not saved · {error}");
                        app.collections.dirty = true
                    }
                }
                cx.notify()
            });
        })
        .detach();
    }

    pub(super) fn after_action(
        &mut self,
        action: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if action == "Save" {
            self.collections.dirty = self.saved != fingerprint(&self.data);
        } else if matches!(
            action,
            "New"
                | "New folder"
                | "Duplicate"
                | "Delete"
                | "Rename collection"
                | "Rename folder"
                | "Delete collection"
                | "Delete folder"
                | "Copy collection"
                | "Copy folder"
                | "Move folder"
                | "Move"
                | "Pin"
                | "Up"
                | "Down"
                | "Add row"
                | "Remove row"
                | "Apply row"
                | "Body type"
                | "Choose method"
                | "Protocol"
                | "Choose env"
                | "Use env"
                | "Remove env"
                | "Import env"
                | "Base environment"
                | "Import"
                | "HAR + history"
                | "Collection variables"
                | "Apply variables"
                | "Group up"
                | "Group down"
        ) && self.confirm.is_none()
            && self.job.is_none()
        {
            self.schedule_save(cx)
        }
        if matches!(
            action,
            "Select" | "SelectTab" | "New" | "Duplicate" | "History"
        ) {
            self.git_ui.show_diff = false;
        }
        self.collections.window = Some(window.window_handle());
    }

    pub(super) fn flush_collection(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if self.collections.saving {
            return Err("Saving collection. Retry when it finishes.".into());
        }
        self.capture(cx);
        if self.collections.dirty || self.data.library.items.is_empty() {
            self.data.save()?;
            self.collections.dirty = false;
            self.saved = fingerprint(&self.data);
            self.watch_collections(cx);
        }
        Ok(())
    }

    pub(super) fn reload_git_paths(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.collections.dirty || self.collections.saving {
            return Err("Finish saving before reloading the workspace.".into());
        }
        let binding = self
            .data
            .library
            .binding
            .as_ref()
            .ok_or("Open a workspace first")?;
        let binding = workspace_git::Binding::open(&binding.root)?;
        self.data.reload_workspace(binding, paths)?;
        self.sidebar = Default::default();
        self.open(self.data.selected, window, cx);
        self.saved = fingerprint(&self.data);
        Ok(())
    }

    fn install_reload(
        &mut self,
        name: &str,
        collection: Collection,
        data: collection::Data,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let active = self.data.requests[self.data.selected].collection == name;
        self.data.apply_reload(name, collection, data)?;
        if active {
            self.open(self.data.selected, window, cx);
        }
        self.git_refresh(cx);
        self.sidebar = Default::default();
        self.saved = fingerprint(&self.data);
        self.message = "Reloaded collection from YAML".into();
        Ok(())
    }
    pub(super) fn review_reload(
        &mut self,
        confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.collections.saving || self.git_ui.busy() || self.job.is_some() {
            return Err("Wait for the active operation before reloading".into());
        }
        if !confirmed {
            self.confirm = Some("Collection:reload");
            self.message = "Click Reload from disk again to discard unsaved request and variable edits in this collection.".into();
            return Ok(());
        }
        let dirty = std::mem::take(&mut self.collections.dirty);
        let saved = self.saved;
        let result = self.reload_collection(window, cx);
        if dirty || result.is_err() {
            self.saved = saved;
            self.collections.dirty = dirty;
        }
        result?;
        if dirty {
            self.schedule_save(cx);
        }
        self.collections.page = None;
        Ok(())
    }

    pub(super) fn reload_collection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.collections.dirty || self.collections.saving {
            return Err("Finish saving before reloading.".into());
        }
        let name = self.data.requests[self.data.selected].collection.clone();
        let mut next = (**self
            .data
            .library
            .items
            .get(&name)
            .ok_or("Collection closed")?)
        .clone();
        let data = next.reload_index()?;
        self.install_reload(&name, next, data, window, cx)
    }

    fn prepare_workspace_switch(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if self.collections.saving
            || self.git_ui.busy()
            || self.git_ui.checking
            || self.job.is_some()
            || self.recovering
        {
            return Err("Finish the active operation before switching workspaces".into());
        }
        self.capture(cx);
        if self.collections.dirty || fingerprint(&self.data) != self.saved {
            cookies::snapshot(&mut self.data.preferences.saved_cookies)?;
            self.data.save()?;
            self.saved = fingerprint(&self.data);
        }
        Ok(())
    }

    fn switch_workspace(
        &mut self,
        path: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.prepare_workspace_switch(cx)?;
        let next = match path {
            Some(path) => Workspace::open_workspace(path)?,
            None => Workspace::local_workspace()?,
        };
        cookies::restore(&next.preferences.saved_cookies)?;
        if let Err(e) = next.remember_workspace() {
            cookies::restore(&self.data.preferences.saved_cookies)?;
            return Err(e);
        }
        let recents = self
            .data
            .remember_recent(self.git_ui.branch.as_deref())
            .and_then(|_| next.remember_recent(None));
        let mut fresh = Self::new(Ok(next), window, cx, self.accessibility.clone());
        fresh.stream_job = self.stream_job.clone();
        fresh.message = recents.err().unwrap_or_else(|| "Workspace opened".into());
        *self = fresh;
        Ok(())
    }

    fn check_collection_location(&self, path: &Path) -> Result<(), String> {
        if let Some(binding) = &self.data.library.binding {
            let absolute = crate::collection::check_root(path)?;
            if absolute.parent() != Some(binding.root.as_path())
                || !absolute
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| binding.child(n).is_ok())
            {
                return Err(format!(
                    "Choose a direct collection folder inside {}",
                    binding.root.display()
                ));
            }
            if absolute
                .to_str()
                .is_some_and(|p| git::repository_root(p).is_ok())
            {
                return Err("A workspace cannot include a nested repository".into());
            }
        }
        Ok(())
    }

    pub(super) fn open_collection(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.collections.saving {
            return Err("Wait for the collection save before opening another folder".into());
        }
        if path
            .join(workspace_git::FILE)
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            return self.switch_workspace(Some(path), window, cx);
        }
        self.check_collection_location(path)?;
        let absolute = path.canonicalize().map_err(|e| e.to_string())?;
        if let Some(c) = self
            .data
            .library
            .items
            .values()
            .find(|c| c.root == absolute)
        {
            let name = c.name.clone();
            self.collection_switch(&name, window, cx)?;
            self.collections.page = None;
            return Ok(());
        }
        self.capture(cx);
        if self.collections.dirty {
            self.flush_collection(cx)?
        }
        let (c, data) = Collection::open_index(&absolute)?;
        let blank = self.data.library.items.is_empty()
            && self.data.requests.len() == 1
            && self.saved == fingerprint(&self.data)
            && self.data.requests[0].url.is_empty()
            && self.data.base.is_none();
        let mut next = self.data.clone();
        if blank {
            next.requests.clear();
            next.preferences.tabs.clear()
        }
        let index = next.attach(c, data)?;
        next.hydrate(index)?;
        next.selected = index;
        self.data = next;
        self.open(index, window, cx);
        self.collections.page = None;
        self.git_ui.visible = false;
        self.git_ui.show_diff = false;
        self.collections.mode = "";
        self.data.save()?;
        self.saved = fingerprint(&self.data);
        self.watch_collections(cx);
        self.git_refresh(cx);
        self.message = "Collection opened".into();
        Ok(())
    }

    pub(super) fn collection_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match action {
            "Collection:close" | "Collection:menu" => {
                self.collections.search_subscription = None;
                self.collections.page = (action == "Collection:menu"
                    && self.collections.page != Some(Page::Collections))
                .then_some(Page::Collections);
                self.ui.drawer = None;
                self.git_ui.show_diff = false;
                self.collections.mode = "";
                self.clone_chooser.reset(window, cx);
            }
            "Collection:tools" => {
                let name = self
                    .sidebar
                    .fold_paths
                    .get(index)
                    .ok_or("Collection closed")?
                    .trim_end_matches('/')
                    .to_owned();
                if name != self.data.requests[self.data.selected].collection {
                    self.collection_switch(&name, window, cx)?;
                    if self.data.requests[self.data.selected].collection != name {
                        return Err("Could not switch collection".into());
                    }
                }
                return self.collection_action("Collection:manage", 0, window, cx);
            }
            "Collection:manage" => {
                self.ui.drawer = None;
                self.git_ui.show_diff = false;
                self.collections.page = Some(Page::Manage);
                self.edit_scope(
                    format!("{}/", self.data.requests[self.data.selected].collection),
                    window,
                    cx,
                );
            }
            "Collection:select" => {
                let name = self
                    .collection_names()
                    .get(index)
                    .cloned()
                    .ok_or("Collection closed")?;
                self.collection_switch(&name, window, cx)?;
                self.collections.page = None;
            }
            "Collection:import" => {
                self.collections.page = None;
                self.row_mode = false;
                self.panel = 5;
            }
            "Workspace:menu" => {
                if self.collections.page == Some(Page::Workspace) && self.collections.mode == action
                {
                    return self.collection_action("Collection:close", 0, window, cx);
                }
                let active = self.data.recent_workspace(self.git_ui.branch.as_deref());
                let mut recent = match Workspace::recent_workspaces() {
                    Ok(recent) => {
                        self.message.clear();
                        recent
                    }
                    Err(error) => {
                        self.message = error;
                        Vec::new()
                    }
                };
                recent.retain(|item| item.root != active.root);
                if active.root.is_some() && recent.iter().all(|item| item.root.is_some()) {
                    recent.push(Workspace::default().recent_workspace(None));
                }
                recent.insert(0, active);
                self.collections.recent = recent;
                let search = self.clone_chooser.workspace_search.clone();
                search.update(cx, |input, cx| input.set_value("", window, cx));
                self.collections.search_subscription =
                    Some(cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) {
                            cx.notify();
                        }
                    }));
                search.read(cx).focus_handle(cx).focus(window);
                self.collections.page = Some(Page::Workspace);
                self.collections.mode = action;
                self.ui.drawer = None;
                self.git_ui.visible = false;
                self.git_ui.show_diff = false;
            }
            "Workspace:recent" => {
                if self.collections.mode != "Workspace:menu" {
                    return Err("Reopen the workspace switcher".into());
                }
                let path = self
                    .collections
                    .recent
                    .get(index)
                    .ok_or("Workspace is unavailable")?
                    .root
                    .clone();
                if path == self.data.recent_workspace(None).root {
                    return self.collection_action("Collection:close", 0, window, cx);
                }
                return self.switch_workspace(path.as_deref(), window, cx);
            }
            "Workspace:new-options" if self.collections.mode == "Workspace:new" => {
                self.collections.workspace_options = !self.collections.workspace_options;
            }
            "Workspace:clone-options"
                if matches!(self.collections.mode, "Workspace:clone" | "Collection:url") =>
            {
                self.collections.workspace_options = !self.collections.workspace_options;
            }
            "Workspace:new-git" => {
                if self.collections.mode == "Workspace:new" {
                    self.collections.new_git = !self.collections.new_git;
                }
            }
            "Workspace:local" => return self.switch_workspace(None, window, cx),
            "Workspace:open" | "Collection:open" | "Collection:browse" => {
                let choose = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(
                        if action.starts_with("Workspace:")
                            || self.collections.page == Some(Page::Workspace)
                        {
                            "Choose workspace folder"
                        } else {
                            "Choose collection folder"
                        }
                        .into(),
                    ),
                });
                let win = window.window_handle();
                let stop = Arc::new(AtomicBool::new(false));
                self.job = Some(stop.clone());
                self.dialog = true;
                cx.spawn(async move |this, cx| {
                    let result = choose
                        .await
                        .map_err(|_| "Folder picker closed".to_string())
                        .and_then(|r| r.map_err(|e| e.to_string()));
                    let _ = win.update(cx, |_, window, cx| {
                        let _ = this.update(cx, |app, cx| {
                            if app.finish_job(&stop) != Some(false) {
                                cx.notify();
                                return;
                            }
                            match result {
                                Ok(Some(paths)) => {
                                    if let Some(path) = paths.first() {
                                        if action == "Workspace:open" {
                                            if let Err(e) =
                                                app.switch_workspace(Some(path), window, cx)
                                            {
                                                app.message = e
                                            }
                                        } else if action == "Collection:open" {
                                            if let Err(e) = app.open_collection(path, window, cx) {
                                                app.message = e
                                            }
                                        } else if let Some(s) = path.to_str() {
                                            app.fields[12].update(cx, |i, cx| {
                                                i.set_value(s.to_owned(), window, cx)
                                            });
                                        } else {
                                            app.message = "Choose a Unicode folder path".into()
                                        }
                                    }
                                }
                                Err(e) => app.message = e,
                                _ => {}
                            }
                            cx.notify();
                        });
                    });
                })
                .detach();
            }
            "Collection:create" | "Workspace:new" | "Workspace:clone" | "Workspace:connect"
            | "Collection:url" => {
                self.collections.page = Some(if action == "Collection:create" {
                    Page::Collections
                } else {
                    Page::Workspace
                });
                self.git_ui.visible = false;
                self.ui.drawer = None;
                self.git_ui.show_diff = false;
                self.collections.mode = action;
                if action != "Collection:url" {
                    self.clone_chooser.reset(window, cx);
                    self.collections.workspace_options = false;
                }
                if action == "Workspace:connect" {
                    self.flush_collection(cx)?;
                    self.collections.connect_root = self.workspace_root();
                }
                if action != "Collection:url" {
                    self.fields[12].update(cx, |s, cx| s.set_value("", window, cx));
                    self.fields[25].update(cx, |s, cx| s.set_value("", window, cx));
                }
                if action != "Collection:create" {
                    self.message.clear();
                }
                if action == "Workspace:new" {
                    self.collections.new_git = false;
                    self.clone_chooser.workspace_name.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                    });
                    self.clone_chooser
                        .workspace_name
                        .read(cx)
                        .focus_handle(cx)
                        .focus(window);
                }
                if action == "Collection:url" {
                    self.fields[25].read(cx).focus_handle(cx).focus(window);
                }
            }
            "Collection:github"
            | "Collection:gitlab"
            | "Collection:account"
            | "Collection:another"
            | "Collection:search"
            | "Collection:page"
            | "Collection:repository" => {
                return self.clone_chooser_action(action, index, window, cx);
            }
            "Collection:submit" => {
                let path = PathBuf::from(self.fields[12].read(cx).value().trim());
                let url = self.fields[25].read(cx).value().trim().to_owned();
                match self.collections.mode {
                    "Workspace:new" => {
                        self.prepare_workspace_switch(cx)?;
                        let name = self
                            .clone_chooser
                            .workspace_name
                            .read(cx)
                            .value()
                            .trim()
                            .to_owned();
                        if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control)
                        {
                            return Err("Enter a workspace name of 1–256 bytes".into());
                        }
                        let path = if path.as_os_str().is_empty() {
                            default_workspace_folder(&name, false)?
                        } else if path.is_absolute() {
                            path
                        } else {
                            return Err("Choose an absolute local folder".into());
                        };
                        let binding = workspace_git::Binding::create(&path, &name)?;
                        if self.collections.new_git {
                            self.start_repository(binding.root, String::new(), false, window, cx)?;
                        } else {
                            self.switch_workspace(Some(&binding.root), window, cx)?;
                        }
                    }
                    "Collection:create" => {
                        let name = self.fields[40].read(cx).value().trim().to_owned();
                        if self.collection_names().contains(&name) {
                            return Err("Choose a unique collection name".into());
                        }
                        let path = if let Some(binding) = &self.data.library.binding {
                            if path.as_os_str().is_empty() {
                                let path = binding.child(&name)?;
                                std::fs::create_dir(&path).map_err(|e| {
                                    format!("Cannot create collection directory: {e}")
                                })?;
                                path
                            } else {
                                path
                            }
                        } else {
                            path
                        };
                        self.check_collection_location(&path)?;
                        Collection::create(&path, &name)?;
                        self.open_collection(&path, window, cx)?;
                    }
                    "Workspace:connect" => {
                        if self.collections.connect_root != self.workspace_root() {
                            return Err("Workspace changed. Open Connect again.".into());
                        }
                        let path = if let Some(root) = self.workspace_root() {
                            PathBuf::from(root)
                        } else {
                            self.flush_collection(cx)?;
                            let binding = workspace_git::Binding::new(&path)?;
                            if self
                                .data
                                .library
                                .items
                                .values()
                                .any(|item| binding.root.starts_with(&item.root))
                            {
                                return Err(
                                    "Choose a workspace folder outside existing collections".into(),
                                );
                            }
                            let mut draft = self.data.clone();
                            draft.hydrate_all()?;
                            draft.library.items.clear();
                            draft.library.binding = Some(binding.clone());
                            draft.save()?;
                            self.data = draft;
                            self.open(self.data.selected, window, cx);
                            self.saved = fingerprint(&self.data);
                            binding.root
                        };
                        self.start_repository(path, url, false, window, cx)?;
                    }
                    "Workspace:clone" | "Collection:url" => {
                        self.prepare_workspace_switch(cx)?;
                        if url.is_empty() {
                            return Err("Select a repository or enter its Git URL".into());
                        }
                        self.start_repository(path, url, true, window, cx)?;
                    }
                    _ => return Err("Choose a collection action".into()),
                }
            }
            _ => return Err("Unknown collection action".into()),
        }
        Ok(())
    }
    fn start_repository(
        &mut self,
        path: PathBuf,
        url: String,
        clone: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use git_ops::Action;
        let path = if clone {
            let path = if path.as_os_str().is_empty() {
                default_workspace_folder(&clone_folder_name(&url)?, true)?
            } else {
                path
            };
            workspace_git::Binding::new(&path)?.root
        } else {
            crate::collection::check_root(&path)?
        };
        let folder = path.to_str().ok_or("Invalid workspace folder")?.to_owned();
        let account = if self.collections.mode == "Workspace:clone" {
            self.clone_chooser_account(&url)
        } else {
            None
        };
        let creating = self.collections.mode == "Workspace:new";
        let initialize = creating || self.git_ui.branch.is_none();
        if !initialize && !clone && url.is_empty() {
            return Err("Enter the new remote URL".into());
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.job = Some(stop.clone());
        self.message = if clone {
            "Cloning workspace…"
        } else {
            "Connecting workspace…"
        }
        .into();
        let cancel = stop.clone();
        let task = cx.background_executor().spawn(async move {
            let run = |action| git_ops::run(&folder, "origin", action, &cancel);
            if clone {
                git_ops::clone_for_account(&folder, url, account, &cancel)?;
            } else {
                if initialize {
                    run(Action::Init)?;
                }
                if !url.is_empty() {
                    run(Action::SetRemote(url))?;
                }
            }
            Ok::<_, String>(path)
        });
        let win = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = win.update(cx, |_, window, cx| {
                let _ = this.update(cx, |app, cx| {
                    let Some(cancelled) = app.finish_job(&stop) else {
                        return;
                    };
                    match result {
                        _ if cancelled => app.message = "Cancelled".into(),
                        Err(e) => app.message = e,
                        Ok(path) => {
                            if clone || creating {
                                if let Err(e) = app.switch_workspace(Some(&path), window, cx) {
                                    app.message = format!("Could not open workspace: {e}")
                                }
                            } else {
                                app.collections.page = None;
                                app.git_ui.visible = true;
                                app.git_ui.settings = false;
                                app.git_ui.menu = "";
                                app.message = "Git connected".into();
                            }
                        }
                    }
                    app.git_refresh(cx);
                    cx.notify()
                });
            });
        })
        .detach();
        Ok(())
    }

    pub(super) fn workspace_overlay(&self, cx: &Context<Self>) -> Option<Div> {
        let state = &self.collections;
        if state.page != Some(Page::Workspace) {
            return None;
        }
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs.light, prefs.nocturne);
        let busy = self.job.is_some();
        let close_action = if busy { "Cancel" } else { "Collection:close" };
        let key = |action, label: &'static str, active| self.button(action, 0, label, active, cx);
        let field = |i: usize, input: &Entity<InputState>| {
            self.accessibility
                .field(i, input.read(cx).focus_handle(cx), "Workspace")
                .child(Input::new(input).disabled(busy))
        };
        let panel = || {
            v_flex()
                .occlude()
                .rounded_lg()
                .border_1()
                .border_color(palette.divider)
                .bg(palette.workspace)
                .text_color(palette.text)
                .shadow_lg()
        };
        let root = div().absolute().inset_0();
        if state.mode == "Workspace:menu" {
            let query = self
                .clone_chooser
                .workspace_search
                .read(cx)
                .value()
                .trim()
                .to_lowercase();
            let recent =
                v_flex()
                    .id("workspace-recent")
                    .max_h(rems(13.))
                    .overflow_y_scroll()
                    .children(
                        state
                            .recent
                            .iter()
                            .enumerate()
                            .filter(|(_, item)| {
                                item.name.to_lowercase().contains(&query)
                                    || item.root.as_ref().is_some_and(|path| {
                                        path.to_string_lossy().to_lowercase().contains(&query)
                                    })
                            })
                            .map(|(i, item)| {
                                self.button("Workspace:recent", i, item.name.clone(), i == 0, cx)
                                    .w_full()
                                    .h_8()
                                    .justify_between()
                                    .gap_2()
                                    .child(div().pr_2().text_xs().text_color(palette.muted).child(
                                        item.branch.clone().unwrap_or_else(|| "Local".into()),
                                    ))
                            }),
                    );
            let row = |action, title: &'static str| key(action, title, false).w_full().h_8();
            return Some(
                root.child(div().absolute().inset_0().occlude().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|app, _, window, cx| {
                        app.dispatch("Collection:close", 0, window, cx);
                    }),
                ))
                .child(
                    panel()
                        .absolute()
                        .left(rems(11.5))
                        .top(rems(2.5))
                        .w(rems(21.))
                        .p_2()
                        .gap_2()
                        .child(field(65, &self.clone_chooser.workspace_search))
                        .child(
                            div()
                                .pt_1()
                                .px_2()
                                .text_xs()
                                .text_color(palette.muted)
                                .child("RECENT"),
                        )
                        .child(recent)
                        .child(
                            v_flex()
                                .border_t_1()
                                .border_color(palette.divider)
                                .pt_1()
                                .child(row("Workspace:new", "New workspace"))
                                .child(row("Workspace:open", "Open folder"))
                                .child(row("Workspace:clone", "Open from Git")),
                        )
                        .child(
                            div()
                                .border_t_1()
                                .border_color(palette.divider)
                                .pt_1()
                                .child(row("Workspace:settings", "Workspace settings")),
                        )
                        .when(
                            !self.message.is_empty() && self.message != "Workspace opened",
                            |d| {
                                d.child(
                                    div()
                                        .px_2()
                                        .text_xs()
                                        .text_color(palette.muted)
                                        .child(self.message.clone()),
                                )
                            },
                        ),
                ),
            );
        }
        let folder = || {
            v_flex()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Local folder"),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().min_w_0().flex_1().child(field(12, &self.fields[12])))
                        .child(
                            key("Collection:browse", "Browse", false)
                                .border_1()
                                .border_color(palette.divider),
                        ),
                )
        };
        let provider = self.clone_provider();
        let welcome = state.mode == "Workspace:clone" && provider.is_none();
        let provider_button = |action, label, active| {
            key(action, label, active).when(welcome, |b| {
                b.w_full().h_10().font_weight(FontWeight::SEMIBOLD)
            })
        };
        let (title, body, submit) = match state.mode {
            "Workspace:new" => (
                "New workspace",
                v_flex()
                    .gap_4()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Workspace name"),
                            )
                            .child(field(64, &self.clone_chooser.workspace_name)),
                    )
                    .child(div().text_xs().text_color(palette.muted).child(
                        if state.new_git { "Save versions on this computer. Connect a team repository later in workspace settings." } else { "Saved on this computer. You can connect Git in workspace settings." },
                    ))
                    .child(key(
                        "Workspace:new-options",
                        "Advanced options",
                        state.workspace_options,
                    ))
                    .when(state.workspace_options, |body| {
                        body.child(key("Workspace:new-git", "Initialize Git", state.new_git))
                            .child(folder())
                    }),
                "Create workspace",
            ),
            "Workspace:connect" => (
                "Connect workspace",
                v_flex()
                    .gap_2()
                    .child(if self.git_ui.branch.is_some() { "Paste the team repository URL" } else { "Team repository URL (optional). Leave blank to save versions on this device." })
                    .child(field(25, &self.fields[25]))
                    .when(self.workspace_root().is_none(), |d| {
                        d.child("Copies public collection YAML into an empty folder.")
                            .child(folder())
                    }),
                if self.git_ui.branch.is_some() {
                    "Connect team repository"
                } else {
                    "Connect workspace"
                },
            ),
            _ => (
                "Open from Git",
                v_flex()
                    .gap_3()
                    .when(welcome, |body| body.child(
                        div().text_sm().text_color(palette.secondary_text)
                            .child("Choose where your team keeps its workspace, or use a repository URL.")
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .when(welcome, |d| d.flex_col().w_full())
                            .when(!welcome, |d| d.flex_wrap().pb_2().border_b_1().border_color(palette.divider))
                            .child(provider_button(
                                "Collection:github",
                                "Sign in with GitHub",
                                state.mode == "Workspace:clone" && provider == Some(false),
                            ))
                            .child(provider_button(
                                "Collection:gitlab",
                                "Sign in with GitLab",
                                state.mode == "Workspace:clone" && provider == Some(true),
                            ))
                            .child(provider_button(
                                "Collection:url",
                                "Git URL",
                                state.mode == "Collection:url",
                            )),
                    )
                    .when(state.mode == "Workspace:clone" && provider.is_some(), |d| {
                        d.child(self.clone_chooser_panel(cx))
                    })
                    .when(state.mode == "Collection:url", |d| {
                        d.child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Repository URL"),
                        )
                        .child(field(25, &self.fields[25]))
                    })
                    .when(state.mode == "Collection:url" || provider.is_some(), |body| {
                        body.child(key(
                            "Workspace:clone-options",
                            if state.workspace_options { "Hide folder" } else if !self.fields[12].read(cx).value().is_empty() { "Change selected folder" } else { "Choose a different folder" },
                            state.workspace_options,
                        ))
                    })
                    .when(state.workspace_options, |body| body.child(folder())),
                if state.mode == "Workspace:clone" { "Open workspace" } else { "Clone and open" },
            ),
        };
        Some(
            root.occlude()
                .flex()
                .items_center()
                .justify_center()
                .px_4()
                .bg(rgba(0x00000085))
                .child(
                    panel()
                        .id("workspace-dialog")
                        .w_full()
                        .max_w(rems(36.))
                        .max_h(relative(0.92))
                        .overflow_y_scroll()
                        .p_6()
                        .gap_4()
                        .child(
                            h_flex()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xl()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(title),
                                )
                                .child(self.button(close_action, 1, "×", false, cx)),
                        )
                        .child(body)
                        .when(!self.message.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(palette.secondary_text)
                                    .child(self.message.clone()),
                            )
                        })
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    key(close_action, "Cancel", false)
                                        .border_1()
                                        .border_color(palette.divider),
                                )
                                .when(
                                    state.mode != "Workspace:clone"
                                        || !self.fields[25].read(cx).value().is_empty(),
                                    |d| d.child(key("Collection:submit", submit, false)),
                                ),
                        ),
                ),
        )
    }

    pub(super) fn collection_page(&self, page: Page, cx: &Context<Self>) -> impl IntoElement {
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs.light, prefs.nocturne);
        let r = &self.data.requests[self.data.selected];
        let title = match page {
            Page::Workspace => "Workspaces".to_owned(),
            Page::Collections => "Collections".to_owned(),
            Page::Manage => format!("Manage collection  /  {}", r.collection),
        };
        let pane = v_flex().flex_1().min_w_0().h_full().bg(palette.editor);
        self.accessibility
            .pane(pane, "collection-page", cx)
            .overflow_y_scroll()
            .child(
                h_flex()
                    .px_5()
                    .py_3()
                    .justify_between()
                    .border_b_1()
                    .border_color(palette.divider)
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(if self.job.is_some() || self.confirm.is_some() {
                        self.button("Cancel", 1, "Cancel", false, cx)
                    } else {
                        self.button("Collection:close", 0, "Close", false, cx)
                    }),
            )
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(800.))
                    .p_5()
                    .gap_3()
                    .child(match page {
                        Page::Collections => self.collection_panel(cx),
                        Page::Manage => self.collection_settings(cx),
                        Page::Workspace => div(),
                    }),
            )
    }

    fn collection_settings(&self, cx: &Context<Self>) -> Div {
        let r = &self.data.requests[self.data.selected];
        let key = |action: &'static str| self.button(action, 0, action, false, cx);
        let field = |i: usize| {
            self.accessibility
                .field(i, self.fields[i].read(cx).focus_handle(cx), "")
                .child(Input::new(&self.fields[i]))
        };
        let row = || h_flex().gap_2().flex_wrap();
        let folder = model::canonical_folder(&r.folder);
        let selected = self
            .edited_scope
            .split_once('/')
            .map_or("", |(_, path)| path);
        v_flex()
            .w_full()
            .gap_3()
            .text_sm()
            .child(
                row()
                    .child(key("Collection up"))
                    .child(key("Collection down")),
            )
            .child("Collection name or folder path")
            .child(field(31))
            .child(
                row()
                    .child(key("Rename collection"))
                    .child(key("Copy collection"))
                    .child(key("Delete collection"))
                    .child(key("New folder")),
            )
            .when(!folder.is_empty(), |d| {
                let mut path = String::new();
                d.child("Folder")
                    .child(
                        row()
                            .child(self.button(
                                "Collection variables",
                                0,
                                "Collection variables",
                                selected.is_empty(),
                                cx,
                            ))
                            .children(folder.split('/').enumerate().map(|(i, part)| {
                                if i > 0 {
                                    path.push('/');
                                }
                                path.push_str(part);
                                self.button(
                                    "Target folder",
                                    i,
                                    part.to_string(),
                                    path == selected,
                                    cx,
                                )
                            })),
                    )
                    .when(!selected.is_empty(), |d| {
                        d.child(
                            row()
                                .child(key("Rename folder"))
                                .child(key("Copy folder"))
                                .child(key("Move folder"))
                                .child(key("Delete folder")),
                        )
                        .child(row().child(key("Folder up")).child(key("Folder down")))
                        .child("Move folder uses a full path in this collection")
                    })
            })
            .child(format!("Variables for {}", self.edited_scope))
            .child(field(30))
            .child(row().child(key("Save")))
    }

    fn collection_panel(&self, cx: &Context<Self>) -> Div {
        let state = &self.collections;
        let row = || h_flex().gap_1().w_full().flex_wrap();
        let key =
            |action, label: &'static str| self.button(action, 0, label, state.mode == action, cx);
        let field = |i: usize| {
            self.accessibility
                .field(i, self.fields[i].read(cx).focus_handle(cx), "")
                .child(Input::new(&self.fields[i]).disabled(self.job.is_some()))
        };
        let mut d =
            v_flex()
                .w_full()
                .gap_2()
                .text_sm()
                .when(state.page == Some(Page::Collections), |d| {
                    d.child(
                        row()
                            .child(key("Collection:create", "New collection"))
                            .child(key("Collection:open", "Open folder"))
                            .child(key("Collection:import", "Import")),
                    )
                });
        if state.mode.is_empty() {
            d =
                d.child("Open collections").child(
                    row().children(self.collection_names().into_iter().enumerate().map(
                        |(i, n)| {
                            self.button(
                                "Collection:select",
                                i,
                                n.clone(),
                                n == self.data.requests[self.data.selected].collection,
                                cx,
                            )
                        },
                    )),
                );
            if self.collection_root().is_some() {
                d = d.child(key("Collection:reload", "Reload from disk"));
            }
            if !self.recovering {
                d = d.child(self.button("Restore backup", 0, "Restore backup", false, cx));
            }
            return d;
        }
        if let Some(binding) = &self.data.library.binding {
            d = d.child(format!(
                "Workspace: {} · leave the folder blank to create it here",
                binding.root.display()
            ));
        }
        d.child(field(40))
            .child(
                row()
                    .child("Empty destination folder")
                    .child(key("Collection:browse", "Browse…")),
            )
            .child(field(12))
            .child(row().child(key("Collection:submit", "Create")))
    }
}

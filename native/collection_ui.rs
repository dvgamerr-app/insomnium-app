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
    let name = workspace_folder_name(name);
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

fn workspace_folder_name(name: &str) -> String {
    let name: String = name
        .chars()
        .take(64)
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            ch if ch.is_control() => '-',
            ch => ch,
        })
        .collect();
    let name = name.trim_matches(|ch: char| ch == '.' || ch.is_whitespace());
    if crate::files::safe_filename(name) {
        name.into()
    } else {
        "Workspace".into()
    }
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

enum RepositoryAction {
    Create,
    Clone,
    Connect(Option<Box<Workspace>>),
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
    pub(super) connect_root: Option<String>,
    pub(super) recent: Vec<model::RecentWorkspace>,
    search_subscription: Option<Subscription>,
    preview_inputs: Vec<(EntityId, Subscription)>,
    workspace_options: bool,
    new_git: bool,
    workspace_draft: Option<WorkspaceDraft>,
    roots: Vec<PathBuf>,
    watcher: Option<notify::RecommendedWatcher>,
    timer: Option<Task<()>>,
    dirty: bool,
    pub saving: bool,
    pub history_page: usize,
}

struct WorkspaceDraft {
    root: Option<String>,
    mode: &'static str,
    options: bool,
    git_menu: Option<&'static str>,
}

impl Client {
    pub(super) fn prepare_collection_preview(&mut self, cx: &mut Context<Self>) {
        let inputs = match self.collections.page {
            Some(Page::Collections) if self.collections.mode == "Collection:create" => {
                vec![&self.fields[12], &self.fields[40]]
            }
            Some(Page::Manage) if self.ui.manage_section == 2 => vec![&self.fields[30]],
            Some(Page::Workspace) if self.collections.mode != "Workspace:menu" => {
                vec![
                    &self.clone_chooser.workspace_folder,
                    &self.fields[25],
                    &self.clone_chooser.workspace_name,
                ]
            }
            _ => vec![],
        };
        if self
            .collections
            .preview_inputs
            .iter()
            .map(|(id, _)| *id)
            .eq(inputs.iter().map(|input| input.entity_id()))
        {
            return;
        }
        self.collections.preview_inputs = inputs
            .into_iter()
            .map(|input| {
                (
                    input.entity_id(),
                    cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) {
                            cx.notify();
                        }
                    }),
                )
            })
            .collect();
    }

    pub(super) fn save_workspace_draft(&mut self) {
        if self.ui.active_tool == Some(Tool::Workspace)
            && self.collections.page == Some(Page::Workspace)
        {
            self.collections.workspace_draft = Some(WorkspaceDraft {
                root: self.workspace_root(),
                mode: self.collections.mode,
                options: self.collections.workspace_options,
                git_menu: self.git_ui.settings.then_some(self.git_ui.menu),
            });
        }
    }

    pub(super) fn forget_workspace_draft(&mut self) {
        self.collections.workspace_draft = None;
    }

    pub(super) fn resume_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.job.is_some() || self.dialog {
            return Err("Finish the active operation first".into());
        }
        self.check_auth_switch(cx)?;
        model::validate_folder_depth(&self.fields[7].read(cx).value())?;
        let Some(draft) = self
            .collections
            .workspace_draft
            .take()
            .filter(|draft| draft.root == self.workspace_root())
        else {
            return self.navigate("Workspace:menu", 0, window, cx);
        };
        self.capture(cx);
        self.show_tool(Tool::Workspace);
        self.collections.mode = draft.mode;
        self.collections.workspace_options = draft.options;
        self.git_ui.settings = draft.git_menu.is_some();
        self.git_ui.show_diff = false;
        if let Some(menu) = draft.git_menu {
            self.git_ui.menu = menu;
        }
        Ok(())
    }

    pub(super) fn collection_root(&self) -> Option<String> {
        self.data
            .library
            .items
            .get(&self.data.editor_request().collection)?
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
            .ok_or_else(|| {
                if self.data.library.items.contains_key(name) {
                    "This collection has no requests"
                } else {
                    "Collection closed"
                }
            })?;
        self.capture(cx);
        self.load_editor(index, window, cx);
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
        if self.message == "Changes saved" || self.message == "Saved locally" {
            self.message = "Saving changes…".into();
            cx.notify();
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
            if self.message == "Saving changes…" {
                self.message = "Changes saved".into();
                cx.notify();
            }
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
                let empty = std::mem::take(&mut app.data.library.empty_collections);
                app.data.library = library;
                if app.collections.dirty {
                    app.data.library.empty_collections = empty;
                }
                app.data.base = base;
                match result {
                    Ok(()) => {
                        app.storage_settings = Default::default();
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
                                && (app.ui.active_tool != Some(Tool::Settings)
                                    || app.message.is_empty()
                                    || app.message == "Saving changes…")
                                && app.job.is_none()
                                && app.confirm.is_none()
                            {
                                app.message = "Changes saved".into();
                                app.notify_saved(cx);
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
                | "Replace row"
                | "Toggle row"
                | "Earlier"
                | "Later"
                | "Extract query"
                | "Body type"
                | "Choose method"
                | "Choose protocol"
                | "Choose env"
                | "Use env"
                | "Remove env"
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
        self.refresh_visible_home(cx);
        self.sidebar = Default::default();
        self.invalidate_palette();
        self.load_editor(self.data.selected, window, cx);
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
        let active = self
            .data
            .requests
            .get(self.data.selected)
            .is_none_or(|r| r.collection == name);
        self.data.apply_reload(name, collection, data)?;
        self.refresh_visible_home(cx);
        if active {
            self.load_editor(self.data.selected, window, cx);
        }
        self.git_refresh(cx);
        self.sidebar = Default::default();
        self.invalidate_palette();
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
            self.message =
                "This will discard unsaved request and variable edits in this collection.".into();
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
        let name = self.data.editor_request().collection.clone();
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

    fn check_network_draft(&self, cx: &App) -> Result<(), String> {
        if self.settings_pending(cx) {
            return Err(
                "Apply or discard Network changes in Settings before switching workspaces.".into(),
            );
        }
        Ok(())
    }

    fn prepare_workspace_switch(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        self.check_network_draft(cx)?;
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

    pub(super) fn switch_workspace(
        &mut self,
        path: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.switch_to_request(path, None, window, cx)
    }

    pub(super) fn switch_to_request(
        &mut self,
        path: Option<&Path>,
        request: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.prepare_workspace_switch(cx)?;
        let mut next = match path {
            Some(path) => Workspace::open_workspace(path)?,
            None => Workspace::local_workspace()?,
        };
        if let Some(id) = request {
            let Some(index) = next.requests.iter().position(|r| r.id == id) else {
                self.remove_stale_recent(path, id, cx)?;
                return Err("Request no longer exists. Removed it from Home.".into());
            };
            next.hydrate(index)?;
            let open = next.preferences.tabs.iter().any(|tab| tab == id);
            if next.selected != index || !open {
                next.selected = index;
                if !open {
                    next.preferences.tabs.push(id.to_owned());
                }
                next.save()?;
            }
        }
        self.activate_workspace(next, window, cx)?;
        if request.is_some() {
            self.note_request();
        }
        Ok(())
    }

    pub(super) fn launch_standalone(
        &mut self,
        path: &Path,
        recover: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.prepare_workspace_switch(cx)?;
        let mut next = match Workspace::local_workspace() {
            Err(error) if recover => {
                Workspace::standalone_after_failure(path).map_err(|e| format!("{error}. {e}"))?
            }
            result => result?,
        };
        let absolute = path.canonicalize().map_err(|e| e.to_string())?;
        let existing = next
            .library
            .items
            .values()
            .find(|c| c.root == absolute)
            .map(|c| c.name.clone());
        let name = if let Some(name) = existing {
            name
        } else {
            let (collection, data) = Collection::open_index(&absolute)?;
            let name = collection.name.clone();
            next.attach(collection, data)?;
            name
        };
        if let Some(index) = next.requests.iter().position(|r| r.collection == name) {
            next.hydrate(index)?;
            next.selected = index;
            let id = &next.requests[index].id;
            if !next.preferences.tabs.contains(id) {
                next.preferences.tabs.push(id.clone());
            }
        }
        next.save()?;
        self.activate_workspace(next, window, cx)?;
        if self.data.requests.is_empty() {
            self.ui.collection = name;
            self.bind_environment(window, cx);
        }
        Ok(())
    }

    pub(super) fn activate_workspace(
        &mut self,
        next: Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let index_error = self.save_home_index().err();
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
        fresh.message = recents
            .err()
            .or(index_error)
            .unwrap_or_else(|| "Workspace opened".into());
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
            if self.data.requests.iter().any(|r| r.collection == name) {
                self.collection_switch(&name, window, cx)?;
                self.ensure_request_tab();
            } else if self.data.requests.is_empty() {
                self.capture(cx);
                self.ui.collection = name;
                self.bind_environment(window, cx);
            }
            self.collections.page = None;
            return Ok(());
        }
        self.capture(cx);
        if self.collections.dirty {
            self.flush_collection(cx)?
        }
        let (c, data) = Collection::open_index(&absolute)?;
        let mut next = self.data.clone();
        let name = c.name.clone();
        let index = next.attach(c, data)?;
        let has_requests = index < next.requests.len();
        if has_requests {
            next.hydrate(index)?;
        }
        self.data = next;
        self.storage_settings = Default::default();
        self.sidebar.invalidate();
        if has_requests {
            self.open(index, window, cx);
        } else if self.data.requests.is_empty() {
            self.ui.collection = name;
            self.bind_environment(window, cx);
        }
        self.collections.page = None;
        self.git_ui.visible = false;
        self.git_ui.show_diff = false;
        self.collections.mode = "";
        self.data.save()?;
        self.saved = fingerprint(&self.data);
        self.watch_collections(cx);
        self.git_refresh(cx);
        self.message = "Collection opened".into();
        self.notify_saved(cx);
        Ok(())
    }

    pub(super) fn load_workspace_list(&mut self) {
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
        // Keep the disambiguation local to the UI, never persist a decorated name.
        let original = recent.clone();
        for (i, item) in recent.iter_mut().enumerate() {
            let others = original
                .iter()
                .enumerate()
                .filter(|(j, other)| *j != i && other.name.eq_ignore_ascii_case(&original[i].name));
            if others.clone().next().is_none() {
                continue;
            }
            let location = item.root.as_ref().map_or_else(
                || "Local profile".into(),
                |path| {
                    let suffix = path
                        .ancestors()
                        .skip(1)
                        .filter_map(|base| path.strip_prefix(base).ok())
                        .find(|tail| {
                            !others.clone().any(|(_, other)| {
                                other.root.as_ref().is_some_and(|root| root.ends_with(tail))
                            })
                        })
                        .unwrap_or(path);
                    suffix.display().to_string()
                },
            );
            item.name = format!("{} · {location}", item.name);
        }
        self.collections.recent = recent;
    }
    pub(super) fn collection_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match action {
            "Collection:close" => {
                if self.collections.page == Some(Page::Workspace) {
                    self.collections.search_subscription = None;
                    self.clone_chooser.workspace.reset(window, cx);
                }
                self.collections.page = None;
                self.ui.drawer = None;
                self.git_ui.show_diff = false;
                self.collections.mode = "";
            }
            "Collection:manage" => {
                let collection = self
                    .data
                    .requests
                    .get(self.data.selected)
                    .ok_or("Select a request to manage its collection")?
                    .collection
                    .clone();
                self.ui.drawer = None;
                self.git_ui.show_diff = false;
                self.collections.page = Some(Page::Manage);
                self.edit_scope(format!("{collection}/"), window, cx);
            }
            "Collection:select" => {
                let name = self
                    .collection_names()
                    .get(index)
                    .cloned()
                    .ok_or("Collection closed")?;
                self.collection_switch(&name, window, cx)?;
                self.ensure_request_tab();
                self.collections.page = None;
            }
            "Collection:import" => {
                self.collections.page = None;
                self.row_mode = false;
                self.show_tool(Tool::Import);
            }
            "Workspace:menu" => {
                if self.collections.page == Some(Page::Workspace) && self.collections.mode == action
                {
                    self.clone_chooser
                        .workspace_search
                        .read(cx)
                        .focus_handle(cx)
                        .focus(window);
                    return Ok(());
                }
                self.clone_chooser.workspace.reset(window, cx);
                self.load_workspace_list();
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
                self.git_ui.settings = false;
                self.git_ui.visible = false;
                self.git_ui.show_diff = false;
            }
            "Workspace:clear-search" => {
                let search = &self.clone_chooser.workspace_search;
                search.update(cx, |input, cx| input.set_value("", window, cx));
                search.read(cx).focus_handle(cx).focus(window);
            }
            "Workspace:recent" => {
                let path = self
                    .collections
                    .recent
                    .get(index)
                    .ok_or("Workspace is unavailable")?
                    .root
                    .clone();
                if path == self.data.recent_workspace(None).root {
                    return Ok(());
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
                let destination = if !self.git_ui.dock.is_empty() {
                    self.clone_chooser.git_folder.clone()
                } else if self.collections.page == Some(Page::Workspace) {
                    self.clone_chooser.workspace_folder.clone()
                } else {
                    self.fields[12].clone()
                };
                let from_home =
                    action == "Workspace:open" && self.ui.active_tool == Some(Tool::Home);
                let choose = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(
                        if from_home {
                            "Choose workspace or collection folder"
                        } else if action.starts_with("Workspace:")
                            || !self.git_ui.dock.is_empty()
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
                                        if from_home {
                                            if let Err(e) = app.open_home_folder(path, window, cx) {
                                                app.message = e;
                                            }
                                        } else if action == "Workspace:open" {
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
                                            destination.update(cx, |i, cx| {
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
            "Collection:create" | "Workspace:new" | "Workspace:clone" | "Collection:url" => {
                self.collections.page = Some(if action == "Collection:create" {
                    Page::Collections
                } else {
                    Page::Workspace
                });
                self.git_ui.visible = false;
                self.git_ui.settings = false;
                self.ui.drawer = None;
                self.git_ui.show_diff = false;
                self.collections.mode = action;
                if action != "Collection:create" {
                    self.clone_chooser.workspace.reset(window, cx);
                    self.collections.workspace_options = false;
                }
                if matches!(action, "Workspace:new" | "Workspace:clone") {
                    self.clone_chooser
                        .workspace_folder
                        .update(cx, |s, cx| s.set_value("", window, cx));
                    self.fields[25].update(cx, |s, cx| s.set_value("", window, cx));
                } else if action == "Collection:create"
                    && !self.ui.tools.iter().any(|t| t.tool == Tool::Collections)
                {
                    self.fields[12].update(cx, |s, cx| s.set_value("", window, cx));
                    if let Some(name) = &self.fields.0[40] {
                        name.update(cx, |s, cx| s.set_value("", window, cx));
                    }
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
                let destination = if self.collections.mode == "Collection:create" {
                    &self.fields[12]
                } else {
                    &self.clone_chooser.workspace_folder
                };
                let path = PathBuf::from(destination.read(cx).value().trim());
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
                            self.start_repository(
                                binding.root,
                                String::new(),
                                RepositoryAction::Create,
                                window,
                                cx,
                            )?;
                        } else {
                            self.switch_workspace(Some(&binding.root), window, cx)?;
                        }
                    }
                    "Collection:create" => {
                        let name = self.fields[40].read(cx).value().trim().to_owned();
                        if self.data.library.items.contains_key(&name)
                            || self.collection_names().contains(&name)
                        {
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
                        self.ui.tools.retain(|t| t.tool != Tool::Collections);
                        self.return_to_request();
                    }
                    "Workspace:clone" | "Collection:url" => {
                        self.prepare_workspace_switch(cx)?;
                        if url.is_empty() {
                            return Err("Select a repository or enter its Git URL".into());
                        }
                        self.start_repository(path, url, RepositoryAction::Clone, window, cx)?;
                    }
                    _ => return Err("Choose a collection action".into()),
                }
            }
            _ => return Err("Unknown collection action".into()),
        }
        Ok(())
    }
    pub(super) fn connect_workspace(
        &mut self,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.workspace_root().is_none() {
            self.check_network_draft(cx)?;
        }
        let path = PathBuf::from(self.clone_chooser.git_folder.read(cx).value().trim());
        self.flush_collection(cx)?;
        if self.collections.connect_root != self.workspace_root() {
            return Err("Workspace changed. Open Connect again.".into());
        }
        let (path, draft) = if let Some(root) = self.workspace_root() {
            (PathBuf::from(root), None)
        } else {
            let binding = workspace_git::Binding::new(&path)?;
            if self
                .data
                .library
                .items
                .values()
                .any(|item| binding.root.starts_with(&item.root))
            {
                return Err("Choose a workspace folder outside existing collections".into());
            }
            self.save_home_index()?;
            let draft = self.data.copy_to_workspace(binding.clone())?;
            (binding.root, Some(Box::new(draft)))
        };
        self.start_repository(path, url, RepositoryAction::Connect(draft), window, cx)?;

        Ok(())
    }
    fn install_connected_workspace(
        &mut self,
        draft: Workspace,
        original: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.capture(cx);
        self.check_network_draft(cx)?;
        if fingerprint(&self.data) != original {
            return Err("Local workspace changed. Open the prepared folder to continue.".into());
        }
        draft.remember_workspace()?;
        self.clear_undo();
        self.data = draft;
        self.storage_settings = Default::default();
        self.home.last_used.clear();
        if self.ui.active_tool == Some(Tool::Home) {
            self.reload_home(cx);
        }
        self.watch_collections(cx);
        self.sidebar.invalidate();
        self.load_editor(self.data.selected, window, cx);
        self.saved = fingerprint(&self.data);
        Ok(())
    }

    fn start_repository(
        &mut self,
        path: PathBuf,
        url: String,
        action: RepositoryAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use git_ops::Action;
        let clone = matches!(action, RepositoryAction::Clone);
        let connecting = matches!(action, RepositoryAction::Connect(_));
        let creating = matches!(action, RepositoryAction::Create);
        let account = if clone && self.collections.mode == "Workspace:clone" {
            self.clone_chooser.workspace.selected_account(&url)?
        } else if connecting && !url.is_empty() {
            self.clone_chooser.dock.selected_account(&url)?
        } else {
            None
        };
        let original = fingerprint(&self.data);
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
        let branch = self
            .git_ui
            .probe
            .as_ref()
            .and_then(|p| p.selected().map(str::to_owned));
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
                    git_ops::connect_remote(
                        &folder,
                        &url,
                        account.as_deref(),
                        branch.as_deref(),
                        &cancel,
                    )?;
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
                    if connecting {
                        app.git_ui.invalidate_remote();
                        app.git_ui.remote = None;
                        app.git_ui.repository = None;
                        app.close_git_dock();
                    }
                    match result {
                        _ if cancelled => app.message = "Cancelled".into(),
                        Err(e) => app.message = e,
                        Ok(path) => {
                            if clone || creating {
                                if let Err(e) = app.switch_workspace(Some(&path), window, cx) {
                                    app.message = format!("Could not open workspace: {e}")
                                }
                            } else {
                                if let RepositoryAction::Connect(Some(draft)) = action
                                    && let Err(e) = app
                                        .install_connected_workspace(*draft, original, window, cx)
                                {
                                    app.message = e;
                                    cx.notify();
                                    return;
                                }
                                app.git_ui.menu = "";
                                app.git_ui.output.clear();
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

    pub(super) fn workspace_view(&self, cx: &Context<Self>) -> Div {
        let state = &self.collections;
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs);
        let busy = self.job.is_some();
        let key = |action, label: &'static str, active| self.button(action, 0, label, active, cx);
        let field = |i: usize, input: &Entity<InputState>| {
            self.accessibility
                .field(i, input.read(cx).focus_handle(cx), "Workspace")
                .child(Input::new(input).disabled(busy))
        };
        let root = div()
            .flex()
            .size_full()
            .min_h_0()
            .bg(palette.editor)
            .text_color(palette.text);
        let panel = || {
            v_flex()
                .id("workspace-page")
                .size_full()
                .max_w(px(800.))
                .overflow_y_scroll()
                .p_5()
                .gap_3()
        };
        if state.mode == "Workspace:menu" {
            let query = self
                .clone_chooser
                .workspace_search
                .read(cx)
                .value()
                .trim()
                .to_lowercase();
            let matches = state.recent.iter().enumerate().filter(|(_, item)| {
                item.name.to_lowercase().contains(&query)
                    || item
                        .root
                        .as_ref()
                        .is_some_and(|path| path.to_string_lossy().to_lowercase().contains(&query))
            });
            let recent = v_flex()
                .id("workspace-recent")
                .when(matches.clone().next().is_none(), |d| {
                    d.child(div().px_2().text_sm().text_color(palette.muted).child(
                        if query.is_empty() {
                            "No recent workspaces."
                        } else {
                            "No workspaces match your search."
                        },
                    ))
                })
                .children(matches.map(|(i, item)| {
                    self.button("Workspace:recent", i, item.name.clone(), i == 0, cx)
                        .w_full()
                        .min_h_8()
                        .whitespace_normal()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .pr_2()
                                .text_xs()
                                .text_color(palette.muted)
                                .child(item.branch.clone().unwrap_or_else(|| "Local".into())),
                        )
                }));
            return root.child(
                panel()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Workspace"),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .child(key("Workspace:new", "New workspace", false))
                            .child(key("Workspace:settings", "Workspace settings", false))
                            .when(busy, |d| d.child(key("Cancel", "Cancel", false))),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(palette.secondary_text)
                                    .child("Open existing"),
                            )
                            .child(key("Workspace:open", "Open folder", false))
                            .child(key("Workspace:clone", "Open from Git", false)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .child(field(65, &self.clone_chooser.workspace_search)),
                            )
                            .when(
                                !self
                                    .clone_chooser
                                    .workspace_search
                                    .read(cx)
                                    .value()
                                    .is_empty(),
                                |row| {
                                    row.child(key("Workspace:clear-search", "Clear search", false))
                                },
                            ),
                    )
                    .child(
                        div()
                            .pt_1()
                            .px_2()
                            .text_xs()
                            .text_color(palette.muted)
                            .child("Recent workspaces"),
                    )
                    .child(recent)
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
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(field(12, &self.clone_chooser.workspace_folder)),
                        )
                        .child(
                            key("Collection:browse", "Browse", false)
                                .border_1()
                                .border_color(palette.divider),
                        ),
                )
        };
        let provider = self.clone_chooser.workspace.provider();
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
                            if state.workspace_options { "Hide folder" } else if !self.clone_chooser.workspace_folder.read(cx).value().is_empty() { "Change selected folder" } else { "Choose a different folder" },
                            state.workspace_options,
                        ))
                    })
                    .when(state.workspace_options, |body| body.child(folder())),
                if state.mode == "Workspace:clone" { "Open workspace" } else { "Clone and open" },
            ),
        };
        let destination = self.clone_chooser.workspace_folder.read(cx).value();
        let remote = self.fields[25].read(cx).value();
        let direction = match state.mode {
            "Workspace:new" => Some(if destination.trim().is_empty() {
                let name = self.clone_chooser.workspace_name.read(cx).value();
                model::workspace_path().ok()
                    .and_then(|path| Some(path.parent()?.join("workspaces")))
                    .map_or_else(
                        || "Creates a folder in your local workspaces.".into(),
                        |root| {
                            if name.trim().is_empty() {
                                format!("Creates a named workspace folder under {}.", root.display())
                            } else {
                                let path = root.join(workspace_folder_name(name.trim()));
                                format!("Creates a workspace in {}. A numeric suffix is added if the folder exists.", path.display())
                            }
                        },
                    )
            } else {
                format!("Creates a workspace in {}.", destination.trim())
            }),
            "Collection:url" | "Workspace:clone" if !welcome => {
                let source = if state.mode == "Workspace:clone" {
                    if provider == Some(true) {
                        "Selected GitLab repository"
                    } else {
                        "Selected GitHub repository"
                    }
                } else if Path::new(remote.trim()).is_absolute() {
                    "Local Git repository"
                } else {
                    "HTTPS Git repository"
                };
                let folder = if destination.trim().is_empty() {
                    "new folder in your local workspaces"
                } else {
                    destination.trim()
                };
                Some(format!(
                    "{source} → {folder}. Choose an empty folder when using a custom destination."
                ))
            }
            _ => None,
        };
        root.child(
            panel()
                .child(div().child(key("Workspace:menu", "Back to workspaces", false)))
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(body)
                .when_some(direction, |d, direction| {
                    d.child(
                        div()
                            .text_sm()
                            .text_color(palette.secondary_text)
                            .child(direction),
                    )
                })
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
                        .when(busy, |d| {
                            d.child(
                                key("Cancel", "Cancel", false)
                                    .border_1()
                                    .border_color(palette.divider),
                            )
                        })
                        .when(
                            state.mode != "Workspace:clone"
                                || !self.fields[25].read(cx).value().is_empty(),
                            |d| d.child(key("Collection:submit", submit, false)),
                        ),
                ),
        )
    }

    pub(super) fn collection_page(&self, page: Page, cx: &Context<Self>) -> impl IntoElement {
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs);
        let title = match page {
            Page::Workspace => "Workspaces",
            Page::Collections => "New collection",
            Page::Manage => match self.ui.manage_section {
                1 => "Authentication",
                2 => "Variables",
                3 => "Cookies",
                _ => "General",
            },
        };
        let pane = v_flex().flex_1().min_w_0().h_full().bg(palette.editor);
        self.accessibility
            .pane(pane, "collection-page", cx)
            .overflow_y_scroll()
            .when(page != Page::Manage, |d| {
                d.child(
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
                        .when(self.job.is_some() || self.confirm.is_some(), |d| {
                            d.child(self.button("Cancel", 1, "Cancel", false, cx))
                        }),
                )
            })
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

    pub(super) fn manage_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.job.is_some() || self.dialog {
            return Err("Finish the current operation first".into());
        }
        if action == "Manage:auth" {
            let owner = self.data.editor_request().collection.clone();
            return self.manage_collection(&owner, 1, None, window, cx);
        }
        if action == "Manage:open" {
            let scope = self
                .sidebar
                .fold_paths
                .get(index)
                .ok_or("Group changed")?
                .clone();
            let (name, folder) = self.data.group_target(&scope)?;
            if self.ui.active_tool == Some(Tool::Manage) && self.edited_scope == scope {
                return Ok(());
            }
            let section = self
                .ui
                .tools
                .iter()
                .find(|t| {
                    t.tool == Tool::Manage && t.name == name && t.scope.as_ref() == Some(&scope)
                })
                .map_or(2, |t| t.section);
            return self.manage_collection(
                name,
                section,
                (!folder.is_empty()).then_some(scope.as_str()),
                window,
                cx,
            );
        }
        if self.ui.active_tool != Some(Tool::Manage) {
            return Err("Open collection settings first".into());
        }
        if action == "Manage:usage" {
            self.auth_ui.usage_page = index;
            return Ok(());
        }
        if action == "Manage:request" {
            if self
                .data
                .requests
                .get(index)
                .is_none_or(|r| r.collection != self.ui.collection)
            {
                return Err("Request changed".into());
            }
            return self.navigate("Select", index, window, cx);
        }
        if matches!(action, "Manage:path" | "Manage:copy") {
            let path = self
                .data
                .library
                .items
                .get(&self.ui.collection)
                .ok_or("No linked folder")?
                .root
                .clone();
            if action == "Manage:copy" {
                clipboard::copy(window, path.to_str().ok_or("Invalid folder path")?)?;
                self.message = "Copied collection path".into();
            } else {
                if !path.is_dir() {
                    return Err("Collection folder is unavailable".into());
                }
                cx.open_with_system(&path);
            }
            return Ok(());
        }
        self.check_auth_switch(cx)?;
        let scope = self.edited_scope.clone();
        self.tree.popup = Some(("Tree:menu", window.mouse_position(), scope));
        self.ui.drawer = None;
        match action {
            "Manage:menu" => Ok(()),
            "Manage:rename" => {
                self.tree_action("Tree:rename", 0, window, cx)?;
                self.tree.header_edit = true;
                Ok(())
            }
            "Manage:delete" => self.tree_action("Tree:delete", 0, window, cx),
            _ => Err("Unknown collection command".into()),
        }
    }
    pub(super) fn manage_header(&self, p: &theme::Palette, cx: &Context<Self>) -> Div {
        let path = &self.edited_scope;
        let title = path.trim_end_matches('/');
        let folder = !path.ends_with('/');
        let mut count = 0;
        let mut folders = std::collections::HashSet::new();
        let prefix = format!("{title}/");
        for r in self
            .data
            .requests
            .iter()
            .filter(|r| r.collection == self.ui.collection)
        {
            let scope = Workspace::scope(r);
            if !folder || scope == *path || scope.starts_with(&prefix) {
                count += 1;
            }
            let mut child = scope.as_str();
            while let Some((parent, leaf)) = child.rsplit_once('/') {
                if child.starts_with(&prefix) && !leaf.is_empty() {
                    folders.insert(child.to_owned());
                }
                child = parent;
            }
        }
        folders.extend(
            self.data
                .preferences
                .scopes
                .keys()
                .filter(|s| s.starts_with(&prefix) && s.len() > prefix.len())
                .cloned(),
        );
        let editing =
            self.tree.header_edit && self.tree.edit.as_ref().is_some_and(|(_, s)| s == path);
        let name = if editing {
            let field = &self.fields[31];
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    self.accessibility
                        .field(31, field.read(cx).focus_handle(cx), "")
                        .flex_1()
                        .child(Input::new(field)),
                )
                .child(self.button("Tree:apply", 0, "Apply", false, cx))
                .child(self.button("Tree:cancel", 0, "Cancel", false, cx))
        } else {
            h_flex().flex_1().min_w_0().child(
                self.button("Manage:rename", 0, title.replace('/', "  /  "), false, cx)
                    .border_0()
                    .bg(transparent_black())
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .flex_shrink(),
            )
        };
        v_flex()
            .px_4()
            .pt_2()
            .gap_1()
            .flex_none()
            .border_b_1()
            .border_color(p.divider)
            .child(
                h_flex()
                    .gap_2()
                    .child(controls::icon("folder"))
                    .child(name)
                    .child(div().text_xs().text_color(p.muted).child(format!(
                        "{count} request{} · {} folder{}",
                        if count == 1 { "" } else { "s" },
                        folders.len(),
                        if folders.len() == 1 { "" } else { "s" }
                    )))
                    .child(self.button("Manage:menu", 0, "Collection actions", false, cx)),
            )
            .child(
                h_flex().gap_1().flex_wrap().children(
                    [
                        (2, "Variables"),
                        (1, "Authentication"),
                        (3, "Cookies"),
                        (0, "Settings"),
                    ]
                    .into_iter()
                    .filter(|(i, _)| !folder || matches!(i, 0 | 2))
                    .map(|(i, label)| {
                        let active = self.ui.manage_section == i;
                        let count = match i {
                            2 => Some(
                                self.fields[30]
                                    .read(cx)
                                    .value()
                                    .lines()
                                    .filter(|s| !s.trim_start().starts_with('#') && s.contains('='))
                                    .count(),
                            ),
                            3 => Some(cookies::entries(&self.ui.collection).len()),
                            _ => None,
                        };
                        self.button("Manage section", i, label, active, cx)
                            .border_0()
                            .rounded_none()
                            .bg(transparent_black())
                            .gap_1()
                            .when_some(count, |d, n| {
                                d.child(div().text_xs().text_color(p.muted).child(n.to_string()))
                            })
                            .when(
                                i == 1
                                    && self.data.collection_auth.contains_key(&self.ui.collection),
                                |d| d.child(div().text_color(p.primary).child("●")),
                            )
                            .when(active, |d| d.border_b_2().border_color(p.primary))
                    }),
                ),
            )
    }
    fn collection_settings(&self, cx: &Context<Self>) -> Div {
        if self.ui.manage_section == 2 {
            return self.variables_view(cx);
        }
        if self.ui.manage_section == 3 {
            return self.cookie_view(cx);
        }
        let folder = !self.edited_scope.ends_with('/');
        let name = &self.ui.collection;
        let root = self.data.library.items.get(name);
        let remember = self.data.preferences.saved_cookies.contains_key(name);
        let palette = theme::Palette::new(&self.data.preferences);
        let line = || h_flex().gap_2().flex_wrap();
        v_flex()
            .gap_3()
            .text_sm()
            .child(
                line()
                    .child(if folder {
                        "Folder name"
                    } else {
                        "Collection name"
                    })
                    .child(
                        div().font_weight(FontWeight::SEMIBOLD).child(
                            self.edited_scope
                                .trim_end_matches('/')
                                .rsplit('/')
                                .next()
                                .unwrap_or_default()
                                .to_owned(),
                        ),
                    )
                    .child(self.button("Manage:rename", 1, "Rename", false, cx)),
            )
            .when(!folder, |d| {
                d.child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Collection folder"),
                )
                .child(div().whitespace_normal().child(root.map_or_else(
                    || "No linked folder".into(),
                    |r| r.root.display().to_string(),
                )))
                .when(root.is_some(), |d| {
                    d.child(
                        line()
                            .child(self.button("Manage:path", 0, "Open folder", false, cx))
                            .child(self.button("Manage:copy", 0, "Copy path", false, cx)),
                    )
                })
                .child(
                    div()
                        .border_t_1()
                        .border_color(palette.divider)
                        .pt_3()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Cookie storage"),
                )
                .child(if remember {
                    "Persistent cookies are saved encrypted on this device."
                } else {
                    "Cookies are kept for this session only."
                })
                .child(line().child(if remember {
                    self.button("Session only", 0, "Use session only", false, cx)
                } else {
                    self.button(
                        "Remember cookies",
                        0,
                        if self.confirm == Some("Remember cookies") {
                            "Confirm remember cookies"
                        } else {
                            "Remember cookies"
                        },
                        false,
                        cx,
                    )
                }))
            })
            .child(
                div()
                    .border_t_1()
                    .border_color(palette.divider)
                    .pt_3()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Danger zone"),
            )
            .child(
                line()
                    .when(!folder, |d| {
                        d.child(self.button("Clear cookies", 0, "Clear cookies", false, cx))
                    })
                    .child(
                        self.button(
                            "Manage:delete",
                            0,
                            if folder {
                                "Delete folder"
                            } else {
                                "Delete collection"
                            },
                            false,
                            cx,
                        )
                        .text_color(rgb(0xe36177)),
                    ),
            )
    }

    fn collection_panel(&self, cx: &Context<Self>) -> Div {
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs);
        let label = |text: &'static str| div().font_weight(FontWeight::SEMIBOLD).child(text);
        let field = |i: usize| {
            self.accessibility
                .field(i, self.fields[i].read(cx).focus_handle(cx), "")
                .child(Input::new(&self.fields[i]).disabled(self.job.is_some()))
        };
        let selected = self.fields[12].read(cx).value();
        let name = self.fields[40].read(cx).value();
        let destination = if selected.trim().is_empty() {
            self.data.library.binding.as_ref().map_or_else(
                || "Choose an empty folder to create the collection.".into(),
                |binding| {
                    if name.trim().is_empty() {
                        format!(
                            "A folder with the collection name will be created in {}.",
                            binding.root.display()
                        )
                    } else {
                        binding.child(name.trim()).map_or_else(
                            |error| error,
                            |path| format!("Creates a collection in {}.", path.display()),
                        )
                    }
                },
            )
        } else {
            format!("Creates a collection in {}.", selected.trim())
        };
        v_flex()
            .w_full()
            .gap_3()
            .text_sm()
            .child(label("Collection name"))
            .child(field(40))
            .child(label("Empty destination folder"))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().min_w_0().flex_1().child(field(12)))
                    .child(self.button("Collection:browse", 0, "Browse…", false, cx)),
            )
            .child(div().text_xs().text_color(palette.muted).child(destination))
            .child(h_flex().child(self.button("Collection:submit", 0, "Create", false, cx)))
    }
}

use super::*;
use crate::collection::Collection;
use notify::{RecursiveMode, Watcher};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) fn workspace_location(root: Option<&Path>) -> String {
    let Some(root) = root else {
        return "Built-in profile on this device".into();
    };
    let path = root.to_string_lossy();
    if let Some(share) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }
    path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned()
}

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

pub(super) fn workspace_folder_name(name: &str) -> String {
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

pub(super) fn clone_folder_name(url: &str) -> Result<String, String> {
    let name = if let Some(path) = git_ops::ssh_path(url) {
        path.rsplit('/').next().map(str::to_owned)
    } else if Path::new(url).is_absolute() {
        let source = Path::new(url);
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

enum WorkspaceEdit {
    Rename(Entity<InputState>),
    Remove,
    Delete(crate::file_identity::FileIdentity, usize),
}

struct NewWorkspace {
    name: Entity<InputState>,
    folder: Entity<InputState>,
    advanced: bool,
    git: bool,
    previous_focus: Option<FocusHandle>,
}

#[derive(Default)]
pub(super) struct State {
    pub page: Option<Page>,
    pub window: Option<AnyWindowHandle>,
    pub(super) mode: &'static str,
    pub(super) connect_root: Option<String>,
    pub(super) recent: Vec<model::RecentWorkspace>,
    pub(super) workspace_actions: usize,
    pub(super) workspace_index: usize,
    preview_inputs: Vec<(EntityId, Subscription)>,
    new_workspace: Option<NewWorkspace>,
    workspace_draft: Option<WorkspaceDraft>,
    roots: Vec<PathBuf>,
    git_summaries: std::collections::HashMap<PathBuf, String>,
    workspace_edit: Option<(PathBuf, WorkspaceEdit)>,
    watch_task: Option<Task<()>>,
    watcher: Option<notify::RecommendedWatcher>,
    pub(super) timer: Option<Task<()>>,
    pub(super) dirty: bool,
    pub saving: bool,
    pub history_page: usize,
}

struct WorkspaceDraft {
    root: Option<String>,
    mode: &'static str,
    git_menu: Option<&'static str>,
}

impl Client {
    pub(super) fn prepare_collection_preview(&mut self, cx: &mut Context<Self>) {
        let inputs = if let Some(form) = &self.collections.new_workspace {
            vec![&form.name, &form.folder]
        } else {
            match self.collections.page {
                Some(Page::Collections) if self.collections.mode == "Collection:create" => {
                    vec![&self.fields[12], &self.fields[40]]
                }
                Some(Page::Manage) if self.ui.manage_section == 2 => vec![&self.fields[30]],
                _ => vec![],
            }
        };
        let mut inputs = inputs;
        if matches!(self.git_ui.dock, "url" | "choose") {
            inputs.push(&self.clone_chooser.git_url);
        }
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
                git_menu: self.git_ui.settings.then_some(self.git_ui.menu),
            });
        }
    }

    pub(super) fn forget_workspace_draft(&mut self) {
        self.clone_chooser.workspace.clear_repositories();
        self.collections.workspace_edit = None;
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
        self.collections.watch_task = None;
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
        self.collections.watch_task = Some(cx.spawn(async move |this,cx| {
            let Some(win)=win else{return};
            while let Some(first)=rx.recv().await {
                Timer::after(Duration::from_millis(400)).await;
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
        }));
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
        if self.exit_prompt.is_some() {
            return;
        }
        self.collections.timer = Some(cx.spawn(async move |this, cx| {
            Timer::after(Duration::from_millis(500)).await;
            let _ = this.update(cx, |app, cx| app.auto_save(cx));
        }));
    }
    fn auto_save(&mut self, cx: &mut Context<Self>) {
        if self.exit_prompt.is_some()
            || !self.collections.dirty
            || self.collections.saving
            || self.recovering
        {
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
            cx.notify();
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
                if std::mem::take(&mut app.close_after_save)
                    && let Some(handle) = app.collections.window
                {
                    match handle.update(cx, |_, window, _| window_menu::request_close(window)) {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => app.message = error,
                        Err(error) => app.message = error.to_string(),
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
        fresh.collections.git_summaries = std::mem::take(&mut self.collections.git_summaries);
        if let Some(binding) = &self.data.library.binding
            && let Some(branch) = &self.git_ui.branch
            && !self.data.preferences.git_disconnected
        {
            let tracking = self
                .git_ui
                .tracking
                .map(|(ahead, behind)| format!(" · {ahead} ahead · {behind} behind"))
                .unwrap_or_default();
            fresh.collections.git_summaries.insert(
                binding.root.clone(),
                format!(
                    "{branch}{tracking} · {} local changes",
                    self.git_ui.changes.len()
                ),
            );
        }
        self.git_ui.cancel_refresh();
        self.collections.watch_task = None;
        self.collections.watcher = None;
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
        self.clone_chooser.workspace.clear_repositories();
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
        self.collections.workspace_edit = None;
        self.collections.workspace_index = self
            .collections
            .recent
            .get(self.collections.workspace_index)
            .and_then(|previous| recent.iter().position(|item| item.root == previous.root))
            .unwrap_or_default();
        self.collections
            .git_summaries
            .retain(|path, _| recent.iter().skip(1).any(|w| w.root.as_ref() == Some(path)));
        self.collections.recent = recent;
    }
    pub(super) fn workspace_edit_key(
        &self,
        key: &str,
        window: &Window,
        cx: &App,
    ) -> Option<&'static str> {
        if self.ui.active_tool != Some(Tool::Workspace) || self.collections.mode != "Workspace:menu"
        {
            return None;
        }
        match (key, &self.collections.workspace_edit) {
            ("escape", Some(_)) => Some("Workspace:cancel-edit"),
            ("enter", Some((_, WorkspaceEdit::Rename(input))))
                if input.read(cx).focus_handle(cx).is_focused(window) =>
            {
                Some("Workspace:apply-edit")
            }
            ("f2", None)
                if self
                    .collections
                    .recent
                    .get(self.collections.workspace_index)?
                    .root
                    .is_some() =>
            {
                Some("Workspace:rename")
            }
            _ => None,
        }
    }

    fn review_workspace_delete(
        &self,
        path: &Path,
    ) -> Result<(crate::file_identity::FileIdentity, usize), String> {
        let binding = workspace_git::Binding::open(path)?;
        if binding.root != path
            || path.parent().is_none()
            || model::workspace_path()?
                .parent()
                .ok_or("Missing profile directory")?
                .canonicalize()
                .map_err(|e| e.to_string())?
                .starts_with(path)
            || self
                .collections
                .recent
                .iter()
                .filter_map(|w| w.root.as_deref())
                .any(|other| other != path && other.starts_with(path))
            || self.data.library.items.values().any(|item| {
                item.root.starts_with(path)
                    && self
                        .data
                        .library
                        .binding
                        .as_ref()
                        .is_none_or(|b| b.root != path)
            })
        {
            return Err(
                "Cannot delete a profile, shared directory or parent of another workspace.".into(),
            );
        }
        Ok((git_ops::directory_identity(path)?, binding.folders.len()))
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
                    self.collections.workspace_index = 0;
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
            "Workspace:new" => {
                self.ui.drawer = None;
                self.message.clear();
                let form = NewWorkspace {
                    name: Self::editor(64, "", "Workspace name", window, cx),
                    folder: Self::editor(12, "", "Workspace folder", window, cx),
                    advanced: false,
                    git: false,
                    previous_focus: window.focused(cx),
                };
                form.name.read(cx).focus_handle(cx).focus(window);
                self.collections.new_workspace = Some(form);
            }
            "Workspace:cancel" => {
                if let Some(form) = self.collections.new_workspace.take()
                    && let Some(focus) = form.previous_focus
                {
                    focus.focus(window);
                }
                self.message.clear();
            }
            "Workspace:new-options" | "Workspace:new-git" => {
                let form = self
                    .collections
                    .new_workspace
                    .as_mut()
                    .ok_or("Open New workspace first")?;
                if action == "Workspace:new-options" {
                    form.advanced = !form.advanced;
                } else {
                    form.git = !form.git;
                }
            }
            "Workspace:create" => {
                let form = self
                    .collections
                    .new_workspace
                    .as_ref()
                    .ok_or("Open New workspace first")?;
                let name = form.name.read(cx).value().trim().to_owned();
                let path = PathBuf::from(form.folder.read(cx).value().trim());
                let git = form.git;
                if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
                    form.name.read(cx).focus_handle(cx).focus(window);
                    return Err("Enter a workspace name of 1–256 bytes".into());
                }
                self.prepare_workspace_switch(cx)?;
                let path = if path.as_os_str().is_empty() {
                    default_workspace_folder(&name, false)?
                } else if path.is_absolute() {
                    path
                } else {
                    return Err("Choose an absolute local folder".into());
                };
                let binding = workspace_git::Binding::create(&path, &name)?;
                if git {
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
            "Workspace:cancel-edit" => self.collections.workspace_edit = None,
            "Workspace:rename" | "Workspace:remove" | "Workspace:delete" => {
                let path = self
                    .collections
                    .recent
                    .get(index)
                    .and_then(|w| w.root.clone())
                    .ok_or("Choose a folder workspace")?;
                let edit = match action {
                    "Workspace:rename" => {
                        let name = self.collections.recent[index].name.clone();
                        let input = Self::editor(64, &name, "Workspace name", window, cx);
                        input.read(cx).focus_handle(cx).focus(window);
                        WorkspaceEdit::Rename(input)
                    }
                    "Workspace:delete" => {
                        let (identity, count) = self.review_workspace_delete(&path)?;
                        WorkspaceEdit::Delete(identity, count)
                    }
                    _ => WorkspaceEdit::Remove,
                };
                self.collections.workspace_index = index;
                self.collections.mode = "Workspace:menu";
                self.git_ui.settings = false;
                self.collections.workspace_edit = Some((path, edit));
            }
            "Workspace:apply-edit" => {
                let (path, edit) = self
                    .collections
                    .workspace_edit
                    .as_ref()
                    .ok_or("Review the workspace first")?;
                if self.collections.workspace_index != index
                    || self
                        .collections
                        .recent
                        .get(index)
                        .and_then(|w| w.root.as_ref())
                        != Some(path)
                {
                    return Err("Workspace selection changed. Review it again.".into());
                }
                let path = path.clone();
                let active = self
                    .data
                    .library
                    .binding
                    .as_ref()
                    .is_some_and(|b| b.root == path);
                if let WorkspaceEdit::Rename(input) = edit {
                    let name = input.read(cx).value().trim().to_owned();
                    self.prepare_workspace_switch(cx)?;
                    if active {
                        self.data
                            .library
                            .binding
                            .as_mut()
                            .ok_or("Workspace closed")?
                            .rename(&name)?;
                        self.data.remember_recent(self.git_ui.branch.as_deref())?;
                        self.git_refresh(cx);
                    } else {
                        workspace_git::Binding::open(&path)?.rename(&name)?;
                        Workspace::update_recent(&path, Some(&name))?;
                        self.collections.git_summaries.remove(&path);
                    }
                    self.load_workspace_list();
                    self.message = "Workspace renamed".into();
                    return Ok(());
                }
                let deletion = match edit {
                    WorkspaceEdit::Delete(id, count) => Some((*id, *count)),
                    _ => None,
                };
                if active {
                    self.check_auth_switch(cx)?;
                    self.git_ui.cancel_refresh();
                    self.switch_workspace(None, window, cx)?;
                }
                if let Some(expected) = deletion {
                    if self.review_workspace_delete(&path)? != expected {
                        return Err("Workspace changed. Review the folder again.".into());
                    }
                    fs::remove_dir_all(&path).map_err(|e| {
                        format!(
                            "Deletion incomplete. Check {} before retrying: {e}",
                            path.display()
                        )
                    })?;
                }
                Workspace::update_recent(&path, None)?;
                self.show_tool(Tool::Workspace);
                self.collections.mode = "Workspace:menu";
                self.collections.workspace_index = 0;
                self.load_workspace_list();
                self.message = if deletion.is_some() {
                    "Local workspace files deleted"
                } else {
                    "Workspace removed. Local files kept."
                }
                .into();
            }
            "Workspace:preview" | "Workspace:general" => {
                self.collections.workspace_edit = None;
                if index >= self.collections.recent.len() {
                    return Err("Workspace is unavailable".into());
                }
                self.clone_chooser.workspace.reset(window, cx);
                self.collections.workspace_index = index;
                self.collections.mode = "Workspace:menu";
                self.git_ui.settings = false;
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
                search.read(cx).focus_handle(cx).focus(window);
                self.collections.page = Some(Page::Workspace);
                self.collections.mode = action;
                self.ui.drawer = None;
                self.git_ui.settings = false;
                self.git_ui.visible = false;
                self.git_ui.show_diff = false;
            }
            "Workspace:show-folder" => {
                let path = self
                    .collections
                    .recent
                    .get(index)
                    .and_then(|item| item.root.as_deref())
                    .filter(|path| path.is_dir())
                    .ok_or("Workspace folder is unavailable")?;
                cx.open_with_system(path);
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
                    if self.ui.active_tool == Some(Tool::Workspace) {
                        return self.navigate("Close tool", 0, window, cx);
                    }
                    return Ok(());
                }
                return self.switch_workspace(path.as_deref(), window, cx);
            }
            "Workspace:local" => return self.switch_workspace(None, window, cx),
            "Workspace:open" | "Collection:open" | "Collection:browse" => {
                let destination = if let Some(form) = &self.collections.new_workspace {
                    form.folder.clone()
                } else if !self.git_ui.dock.is_empty() {
                    self.clone_chooser.git_folder.clone()
                } else if self.clone_dialog_open() {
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
                        } else if self.collections.new_workspace.is_some()
                            || action.starts_with("Workspace:")
                            || !self.git_ui.dock.is_empty()
                            || self.clone_dialog_open()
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
            "Workspace:clone" => return self.open_clone_dialog(window, cx),
            "Collection:create" => {
                self.collections.page = Some(Page::Collections);
                self.git_ui.visible = false;
                self.git_ui.settings = false;
                self.ui.drawer = None;
                self.git_ui.show_diff = false;
                self.collections.mode = action;
                if !self.ui.tools.iter().any(|t| t.tool == Tool::Collections) {
                    self.fields[12].update(cx, |s, cx| s.set_value("", window, cx));
                    if let Some(name) = &self.fields.0[40] {
                        name.update(cx, |s, cx| s.set_value("", window, cx));
                    }
                }
            }
            "Collection:github"
            | "Collection:options"
            | "Collection:switch-account"
            | "Collection:disconnect"
            | "Collection:gitlab"
            | "Collection:account"
            | "Collection:another"
            | "Collection:search"
            | "Collection:page"
            | "Collection:repository" => {
                return self.clone_chooser_action(action, index, window, cx);
            }
            "Collection:submit" => {
                if self.collections.mode != "Collection:create" {
                    return Err("Choose a collection action".into());
                }
                let path = PathBuf::from(self.fields[12].read(cx).value().trim());
                let name = self.fields[40].read(cx).value().trim().to_owned();
                if self.data.library.items.contains_key(&name)
                    || self.collection_names().contains(&name)
                {
                    return Err("Choose a unique collection name".into());
                }
                let path = if let Some(binding) = &self.data.library.binding {
                    if path.as_os_str().is_empty() {
                        let path = binding.child(&name)?;
                        std::fs::create_dir(&path)
                            .map_err(|e| format!("Cannot create collection directory: {e}"))?;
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

    pub(super) fn submit_clone(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let url = self.fields[25].read(cx).value().trim().to_owned();
        let path = PathBuf::from(self.clone_chooser.workspace_folder.read(cx).value().trim());
        self.prepare_workspace_switch(cx)?;
        self.start_repository(path, url, RepositoryAction::Clone, window, cx)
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
        let account = if clone {
            self.clone_chooser.workspace.selected_account(&url)?
        } else if connecting && !url.is_empty() {
            self.clone_chooser.dock.selected_account(&url)?
        } else {
            None
        };
        let original = fingerprint(&self.data);
        let path = if clone {
            let name = clone_folder_name(&url)?;
            if Path::new(&url).is_absolute() {
                crate::collection::check_root(Path::new(&url))?;
            }
            let path = if !path.try_exists().map_err(|e| e.to_string())? {
                if path == clone_chooser::suggested_path(&name)? {
                    default_workspace_folder(&name, true)?
                } else {
                    let parent = crate::collection::check_root(
                        path.parent().ok_or("Choose a local folder")?,
                    )?;
                    let leaf = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .filter(|s| crate::collection::safe_component(s))
                        .ok_or("Choose a valid folder name")?;
                    fs::create_dir(parent.join(leaf))
                        .map_err(|e| format!("Cannot create workspace folder: {e}"))?;
                    path
                }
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
        let identity = self.git_ui.probe.as_ref().and_then(|p| p.identity.clone());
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
                        identity,
                        &folder,
                        &url,
                        account.as_ref(),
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
                                app.git_ui.invalidate_remote();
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

    pub(super) fn workspace_dialog_open(&self) -> bool {
        self.collections.new_workspace.is_some()
    }

    pub(super) fn workspace_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.collections.new_workspace.as_ref().is_some_and(|form| {
            [&form.name, &form.folder]
                .iter()
                .any(|input| input.read(cx).focus_handle(cx).is_focused(window))
        })
    }

    pub(super) fn workspace_dialog(&self, p: &theme::Palette, cx: &Context<Self>) -> Option<Div> {
        let form = self.collections.new_workspace.as_ref()?;
        let busy = self.job.is_some();
        let field = |id, input: &Entity<InputState>| {
            self.accessibility
                .field(id, input.read(cx).focus_handle(cx), "Workspace")
                .child(Input::new(input).disabled(busy))
        };
        let button = |action, label: &'static str| self.button(action, 0, label, false, cx);
        let panel = self
            .accessibility
            .pane(
                v_flex().w(rems(28.)).max_w_full().max_h_full(),
                "new-workspace",
                cx,
            )
            .overflow_y_scroll()
            .gap_3()
            .p_4()
            .rounded_lg()
            .shadow_lg()
            .bg(p.workspace)
            .border_1()
            .border_color(p.divider)
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("New workspace"),
                    )
                    .when(!busy, |row| {
                        row.child(
                            self.button("Workspace:cancel", 1, "Close", false, cx)
                                .border_0(),
                        )
                    }),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child("Workspace name")
                    .child(field(64, &form.name)),
            )
            .child(
                h_flex().child(
                    self.button(
                        "Workspace:new-options",
                        0,
                        "Advanced options",
                        form.advanced,
                        cx,
                    )
                    .border_0(),
                ),
            )
            .when(form.advanced, |panel| {
                let folder = form.folder.read(cx).value();
                let destination = if folder.trim().is_empty() {
                    model::workspace_path()
                        .ok()
                        .and_then(|path| {
                            Some(
                                path.parent()?
                                    .join("workspaces")
                                    .join(workspace_folder_name(form.name.read(cx).value().trim())),
                            )
                        })
                        .map_or_else(
                            || "Default workspace folder".to_owned(),
                            |path| path.display().to_string(),
                        )
                } else {
                    folder.trim().to_owned()
                };
                panel
                    .child(
                        v_flex()
                            .gap_1()
                            .child("Local folder")
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().flex_1().min_w_0().child(field(12, &form.folder)))
                                    .child(button("Collection:browse", "Browse")),
                            )
                            .child(div().text_xs().text_color(p.muted).child(destination)),
                    )
                    .child(
                        h_flex().child(
                            self.button("Workspace:new-git", 0, "Initialize Git", form.git, cx)
                                .border_0(),
                        ),
                    )
            })
            .when(!self.message.is_empty(), |d| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(p.secondary_text)
                        .child(self.message.clone()),
                )
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(button(
                        if busy { "Cancel" } else { "Workspace:cancel" },
                        "Cancel",
                    ))
                    .when(!busy, |d| d.child(button("Workspace:create", "Create"))),
            );
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x00000088))
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .child(panel),
        )
    }

    pub(super) fn workspace_add_button(&self, cx: &Context<Self>) -> Stateful<Div> {
        self.button("Workspace:add", 0, "Add workspace", false, cx)
            .when(self.ui.drawer == Some("Workspace:add"), |button| {
                let palette = theme::Palette::new(&self.data.preferences);
                let item = |action, label: &'static str| {
                    self.button(action, 0, label, false, cx)
                        .justify_start()
                        .w_full()
                        .border_0()
                };
                let menu = chrome::popover_panel(&palette)
                    .w(rems(13.))
                    .p_1()
                    .child(item("Workspace:new", "New workspace"))
                    .child(item("Workspace:open", "Open folder"))
                    .child(item("Workspace:clone", "Clone from Git"));
                button.child(chrome::menu_anchor(menu, Corner::TopRight))
            })
    }

    pub(super) fn workspace_sections(&self, git: bool, cx: &Context<Self>) -> Div {
        h_flex()
            .gap_2()
            .child(self.button("Workspace:general", 0, "General", !git, cx))
            .child(self.button("Workspace:git", 0, "Git", git, cx))
    }

    pub(super) fn workspace_sidebar(&self, cx: &Context<Self>) -> Div {
        let state = &self.collections;
        let palette = theme::Palette::new(&self.data.preferences);
        let search = &self.clone_chooser.workspace_search;
        let query = search.read(cx).value().trim().to_lowercase();
        let matches = state.recent.iter().enumerate().filter(|(_, item)| {
            item.name.to_lowercase().contains(&query)
                || item
                    .root
                    .as_ref()
                    .is_some_and(|path| path.to_string_lossy().to_lowercase().contains(&query))
        });

        self.list_sidebar("Workspaces", self.workspace_add_button(cx), cx)
            .child(
                div().px_2().child(
                    self.accessibility
                        .field(65, search.read(cx).focus_handle(cx), "Workspace")
                        .child(
                            Input::new(search)
                                .prefix(controls::icon("search"))
                                .cleanable(true),
                        ),
                ),
            )
            .child(
                self.accessibility
                    .pane(v_flex().flex_1().min_h_0().gap_1(), "workspace-recent", cx)
                    .overflow_y_scroll()
                    .when(matches.clone().next().is_none(), |d| {
                        d.child(
                            div()
                                .px_2()
                                .text_sm()
                                .text_color(palette.muted)
                                .child("No matching workspaces."),
                        )
                    })
                    .children(matches.map(|(i, item)| {
                        let open = self.ui.drawer == Some("Workspace:actions")
                            && state.workspace_actions == i;
                        let selected = state.workspace_index == i
                            && matches!(state.mode, "Workspace:menu" | "Workspace:settings");
                        let actions = self
                            .button(
                                "Workspace:actions",
                                i,
                                format!("Actions for {}", item.name),
                                open,
                                cx,
                            )
                            .border_0()
                            .when(!open, |d| {
                                d.opacity(0.)
                                    .group_hover("workspace-row", |s| s.opacity(1.))
                                    .in_focus(|s| s.opacity(1.))
                            })
                            .when(open, |d| {
                                let menu = chrome::popover_panel(&palette)
                                    .w(rems(13.))
                                    .p_1()
                                    .child(
                                        self.button(
                                            "Workspace:recent",
                                            i,
                                            "Open workspace",
                                            false,
                                            cx,
                                        )
                                        .justify_start(),
                                    )
                                    .when(item.root.is_some(), |d| {
                                        d.child(
                                            self.button("Workspace:rename", i, "Rename", false, cx)
                                                .justify_start(),
                                        )
                                        .child(
                                            self.button(
                                                "Workspace:show-folder",
                                                i,
                                                "Reveal in Explorer",
                                                false,
                                                cx,
                                            )
                                            .justify_start(),
                                        )
                                    })
                                    .child(
                                        self.button("Workspace:preview", i, "Settings", false, cx)
                                            .justify_start(),
                                    )
                                    .when(item.root.is_some(), |d| {
                                        d.child(
                                            self.button(
                                                "Workspace:remove",
                                                i,
                                                "Remove workspace",
                                                false,
                                                cx,
                                            )
                                            .justify_start(),
                                        )
                                        .child(
                                            self.button(
                                                "Workspace:delete",
                                                i,
                                                "Delete local files…",
                                                false,
                                                cx,
                                            )
                                            .justify_start()
                                            .text_color(theme::method(
                                                "DELETE",
                                                self.data.preferences.light,
                                            )),
                                        )
                                    });
                                d.child(chrome::menu_anchor(menu, Corner::TopRight))
                            });
                        h_flex()
                            .group("workspace-row")
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |app, _: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    app.dispatch("Workspace:actions", i, window, cx);
                                }),
                            )
                            .flex_none()
                            .gap_1()
                            .child(
                                self.sidebar_item(
                                    "Workspace:preview",
                                    i,
                                    item.name.clone(),
                                    selected,
                                    i == 0,
                                    cx,
                                )
                                .flex_1(),
                            )
                            .child(actions)
                    })),
            )
    }

    pub(super) fn workspace_view(&self, cx: &Context<Self>) -> Div {
        let state = &self.collections;
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs);
        let busy = self.job.is_some();
        let key = |action, label: &'static str, active| self.button(action, 0, label, active, cx);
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
        let index = state.workspace_index;
        let Some(item) = state.recent.get(index) else {
            return root.child(panel().child("Workspace unavailable"));
        };
        let edit = state
            .workspace_edit
            .as_ref()
            .filter(|(path, _)| Some(path) == item.root.as_ref())
            .map(|(_, edit)| edit);
        let action = |a, label: &'static str| self.button(a, index, label, false, cx);
        return root.child(
            panel()
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Workspace settings"),
                        )
                        .when(index != 0, |row| {
                            row.child(self.button(
                                "Workspace:recent",
                                index,
                                "Open workspace",
                                false,
                                cx,
                            ))
                        })
                        .when(busy, |row| row.child(key("Cancel", "Cancel", false))),
                )
                .when(index == 0, |d| d.child(self.workspace_sections(false, cx)))
                .child(div().text_sm().text_color(palette.muted).child("Workspace name"))
                .child(if let Some(WorkspaceEdit::Rename(input)) = edit {
                    h_flex().gap_2().child(div().flex_1().min_w_0().child(self.accessibility.field(64, input.read(cx).focus_handle(cx), "Workspace").child(Input::new(input))))
                        .child(action("Workspace:apply-edit", "Save")).child(action("Workspace:cancel-edit", "Cancel"))
                } else {
                    h_flex().gap_2().child(div().flex_1().min_w_0().whitespace_normal().child(item.name.clone())).when(item.root.is_some(), |d| d.child(action("Workspace:rename", "Rename")))
                })
                .child(div().text_sm().text_color(palette.muted).child("Local directory"))
                .child(
                    h_flex()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .child(workspace_location(item.root.as_deref())),
                        )
                        .when(item.root.is_some(), |row| {
                            row.child(self.button(
                                "Workspace:show-folder",
                                index,
                                "Open",
                                false,
                                cx,
                            ))
                        }),
                )
                .when(index == 0, |panel| {
                    let git = &self.git_ui;
                    let status = if prefs.git_disconnected {
                        "Disconnected".to_owned()
                    } else if git.checking {
                        "Checking…".to_owned()
                    } else if let Some(branch) = &git.branch {
                        format!("{} · {branch} · {}", git.repository.as_deref().unwrap_or("Local repository"), git.connection_state())
                    } else {
                        "Not connected".to_owned()
                    };
                    panel
                        .child(div().text_sm().text_color(palette.muted).child("Git repository"))
                        .child(
                            h_flex()
                                .gap_3()
                                .child(div().flex_1().min_w_0().child(status))
                                .when(
                                    git.branch.is_none()
                                        && !git.checking
                                        && !prefs.git_disconnected,
                                    |row| row.child(key("Workspace:connect", "Set up Git", false)),
                                ),
                        )
                })
                .when(index != 0, |d| {
                    let cached = item.root.as_ref().and_then(|path| state.git_summaries.get(path));
                    d.when_some(cached.cloned().or_else(|| item.branch.clone()), |d, branch| {
                        d.child(
                            div()
                                .text_sm()
                                .text_color(palette.muted)
                                .child("Git · Last known status"),
                        )
                        .child(branch)
                    })
                })
                .when(item.root.is_some(), |panel| {
                    let danger = theme::method("DELETE", prefs.light);
                    let section = v_flex().gap_2().p_3().border_1().border_color(palette.divider).rounded_md()
                        .child(div().text_color(danger).child("Danger Zone"));
                    let section = match edit {
                        Some(WorkspaceEdit::Remove) => section
                            .child(format!("Remove {} from Insomnium? Local files and the remote repository will be kept.", item.name))
                            .child(h_flex().gap_2().child(action("Workspace:cancel-edit","Cancel")).child(action("Workspace:apply-edit","Confirm removal"))),
                        Some(WorkspaceEdit::Delete(_, count)) => section
                            .child(format!("Permanently delete {} ({} collections) and ALL other files in this directory, including local history? This cannot be undone. The remote repository is unchanged.", item.name, count))
                            .child(workspace_location(item.root.as_deref()))
                            .child(h_flex().gap_2().child(action("Workspace:cancel-edit","Cancel")).child(action("Workspace:apply-edit","Permanently delete").text_color(danger))),
                        _ => section
                            .child(h_flex().gap_2().child(div().flex_1().min_w_0().child("Remove from Insomnium. Keep local files and the remote repository.")).child(action("Workspace:remove", "Remove workspace")))
                            .child(h_flex().gap_2().child(div().flex_1().min_w_0().child("Permanently delete the entire local workspace directory.")).child(action("Workspace:delete", "Delete local files…").text_color(danger))),
                    };
                    panel.child(section)
                })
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
        h_flex()
            .px_4()
            .pt_2()
            .gap_1()
            .flex_none()
            .flex_wrap()
            .border_b_1()
            .border_color(p.divider)
            .children(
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
                            i == 1 && self.data.collection_auth.contains_key(&self.ui.collection),
                            |d| d.child(div().size(rems(0.45)).rounded_full().bg(p.primary)),
                        )
                        .when(active, |d| d.border_b_2().border_color(p.primary))
                }),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .gap_2()
                    .child(div().text_xs().text_color(p.muted).child(format!(
                        "{count} request{} · {} folder{}",
                        if count == 1 { "" } else { "s" },
                        folders.len(),
                        if folders.len() == 1 { "" } else { "s" }
                    )))
                    .child(self.button("Manage:menu", 0, "Collection actions", false, cx)),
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

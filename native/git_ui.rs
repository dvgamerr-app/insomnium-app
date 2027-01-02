use super::*;
use crate::{api_diff::Diff, git_ops::Action};
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct GitUi {
    pub(super) dock: &'static str,
    pub(super) probe: Option<git_dock::Probe>,
    pub(super) visible: bool,
    pub(super) show_diff: bool,
    pub(super) quick_sync: bool,
    pub(super) diff_show_all: bool,
    pub(super) review_advanced: bool,
    pub(super) incoming: Vec<git_ops::Change>,
    pub(super) outgoing: Vec<git_ops::Change>,
    pub(super) ssh_identity: Option<String>,
    pub(super) draft_identity: Option<String>,
    pub(super) repository: Option<String>,
    pub(super) account: Option<String>,
    pub(super) review_manual: Option<Entity<InputState>>,
    pub(super) review_whole: Option<bool>,
    pub(super) revision: bool,
    pub(super) settings: bool,
    pub(super) recovery_pending: bool,
    pub(super) recovery_preview: Option<String>,
    pub(super) failed: bool,
    pub(super) offline: bool,
    pub(super) edit_message: bool,
    pub(super) checking: bool,
    checked_remote: Option<String>,
    checked_at: Option<std::time::Instant>,
    generated: Option<String>,
    pub(super) root: Option<String>,
    pub(super) branch: Option<String>,
    pub(super) upstream: Option<String>,
    pub(super) remote: Option<String>,
    pub(super) tracking: Option<(usize, usize)>,
    pub(super) changes: Vec<git_ops::Change>,
    pub(super) pages: [usize; 3],
    pub(super) changes_collapsed: bool,
    pub(super) team_collapsed: bool,
    pub(super) history_page: usize,
    pub(super) history_more: bool,
    pub(super) recent_expanded: bool,
    pub(super) recent: Option<Result<String, String>>,
    pub(super) checked: HashSet<String>,
    pub(super) conflict_advanced: bool,
    pub(super) conflict_team: Option<bool>,
    pub(super) conflict_batch: Option<git_ops::ConflictBatch>,
    pub(super) path: Option<String>,
    pub(super) diff: Option<Diff>,
    review: Option<git_ops::FileReview>,
    pub(super) diff_tab: usize,
    pub(super) fields: Vec<Entity<InputState>>,
    pub(super) menu: &'static str,
    pub(super) branches: Vec<String>,
    pub(super) output: String,
    pub(super) discard: Option<(String, char)>,
    pub(super) merging: bool,
    fields_root: Option<String>,
    refresh_pending: bool,
    manual_pending: bool,
    refresh: Option<Arc<AtomicBool>>,
    operation: Option<Arc<AtomicBool>>,
}

fn transfer_unavailable(error: &str) -> bool {
    error.contains("failed. Offline.")
        || error.starts_with("Could not pin the local Git remote directory")
        || error.starts_with("Git command timed out")
}

impl GitUi {
    pub(super) fn connection_state(&self) -> &'static str {
        if self.recovery_pending {
            "Recovery required"
        } else if self.checking {
            "Checking…"
        } else if self.offline {
            "Offline"
        } else if self.failed {
            "Error"
        } else if self.remote.is_none() {
            "Local only"
        } else if self.repository.is_none() {
            "Invalid remote"
        } else if self.checked_remote.is_some() {
            "Connected"
        } else {
            "Not checked"
        }
    }

    pub(super) fn cancel_refresh(&mut self) {
        if let Some(stop) = self.refresh.take() {
            stop.store(true, Ordering::Relaxed);
        }
        self.checking = false;
        self.refresh_pending = false;
        self.manual_pending = false;
    }

    pub(super) fn sync_status(&self) -> (Option<&'static str>, String) {
        let conflicts = self.changes.iter().filter(|c| c.status == '!').count();
        let local = self.changes.len() + self.outgoing.len();
        let team = self.incoming.len();
        if self.busy() {
            return (Some("refresh"), "Working…".into());
        }
        if self.recovery_pending {
            return (Some("warning"), "Recovery required".into());
        }
        if conflicts > 0 {
            return (Some("warning"), format!("Resolve ({conflicts})"));
        }
        if self.merging {
            return (None, "Finish sync".into());
        }
        if self.offline {
            return (None, "Offline".into());
        }
        if self.failed {
            return (Some("warning"), "Git error".into());
        }
        if self.checking {
            return (Some("refresh"), "Checking…".into());
        }
        if self.remote.is_none() {
            return if local == 0 {
                (None, "Saved locally".into())
            } else {
                (None, format!("Save version ({local})"))
            };
        }
        match (local, team) {
            (0, 0) => (Some("check"), "Synced".into()),
            (n, 0) => (Some("refresh"), format!("Sync ({n})")),
            (0, n) => (Some("down"), format!("Updates ({n})")),
            (a, b) => (Some("refresh"), format!("Sync ({})", a + b)),
        }
    }
    fn suggestion(&self) -> String {
        if self.merging {
            return "Merge workspace changes".into();
        }
        let groups = self
            .changes
            .iter()
            .filter_map(|c| c.path.split_once('/').map(|p| p.0))
            .collect::<std::collections::BTreeSet<_>>();
        let names = groups.into_iter().take(3).collect::<Vec<_>>();
        match names.as_slice() {
            [a] => format!("Update {a}"),
            [a, b] => format!("Update {a} and {b}"),
            _ => "Update workspace".into(),
        }
    }
    pub(super) fn invalidate_remote(&mut self) {
        self.checked_remote = None;
        self.checked_at = None;
        self.offline = false;
        self.failed = false;
    }

    pub(super) fn busy(&self) -> bool {
        self.operation.is_some()
    }
}

impl Client {
    pub(super) fn git_prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.workspace_root();
        if self.git_ui.fields.is_empty() || self.git_ui.fields_root != root {
            self.git_ui.fields.clear();
            for (i, initial, hint) in [
                (58, "", "Remote name override"),
                (59, "", "New branch name"),
                (60, "", "Commit message"),
                (66, "", "Git account username"),
            ] {
                self.git_ui
                    .fields
                    .push(Self::editor(i, initial, hint, window, cx));
            }
            self.git_ui.fields_root = root.clone();
        }
        if (self.git_ui.settings
            || self.git_ui.visible
            || matches!(self.git_ui.dock, "daily" | "commit-options"))
            && self.git_ui.menu != "Git:branches"
            && !self.git_ui.busy()
        {
            let ui = &mut self.git_ui;
            let message = if self.data.preferences.git_no_message || ui.changes.is_empty() {
                String::new()
            } else {
                ui.suggestion()
            };
            if ui.generated.as_ref() != Some(&message) {
                let input = ui.fields[2].read(cx).value();
                if input.is_empty() || ui.generated.as_deref() == Some(input.as_str()) {
                    ui.fields[2].update(cx, |f, cx| f.set_value(message.clone(), window, cx));
                }
                ui.generated = Some(message);
            }
        }
        if self.git_ui.root != root {
            self.git_refresh(cx);
        }
    }

    pub(super) fn git_refresh(&mut self, cx: &mut Context<Self>) {
        self.refresh_git_status(false, cx);
    }

    fn refresh_git_status(&mut self, manual: bool, cx: &mut Context<Self>) {
        let root = self.workspace_root();
        let ui = &mut self.git_ui;
        if ui.refresh.is_some() && root == ui.root && !self.data.preferences.git_disconnected {
            if ui.checking && manual {
                return;
            }
            ui.refresh_pending = true;
            ui.manual_pending |= manual;
            return;
        }
        ui.cancel_refresh();
        if root != ui.root {
            let settings = ui.settings;
            let visible = ui.visible;
            let fields = std::mem::take(&mut ui.fields);
            let fields_root = ui.fields_root.take();
            let operation = ui.operation.take();
            *ui = GitUi {
                root: root.clone(),
                visible,
                settings,
                fields,
                fields_root,
                operation,
                ..Default::default()
            };
        }
        if ui.busy() || self.data.preferences.git_disconnected {
            return;
        }
        let Some(root) = root else { return };
        let stop = Arc::new(AtomicBool::new(false));
        ui.refresh = Some(stop.clone());
        let cancel = stop.clone();
        let folder = root.clone();
        let check = !ui.recovery_pending
            && !ui.merging
            && ui.remote.is_some()
            && (manual || (!self.data.preferences.git_no_check && ui.remote != ui.checked_remote));
        let remote = ui.remote.clone();
        let review_conflicts = ui.visible && !ui.settings && ui.conflict_batch.is_none();
        ui.checking = check;
        let destination = remote.clone();
        let task = cx.background_executor().spawn(async move {
            let fetch = if check {
                git_ops::run(
                    &folder,
                    destination.as_deref().unwrap_or("origin"),
                    Action::CheckUpdates,
                    &cancel,
                )
                .err()
            } else {
                None
            };
            let status = git_ops::workspace_status(&folder, &cancel);
            let batch = status
                .as_ref()
                .ok()
                .filter(|status| review_conflicts && status.changes.iter().any(|c| c.status == '!'))
                .map(|_| git_ops::review_conflicts(&folder, &cancel));
            (status, fetch, batch)
        });
        cx.spawn(async move |this, cx| {
            let (result, fetch_error, batch) = task.await;
            let _ = this.update(cx, |app, cx| {
                if app.workspace_root().as_ref() != Some(&root)
                    || !app
                        .git_ui
                        .refresh
                        .as_ref()
                        .is_some_and(|s| Arc::ptr_eq(s, &stop))
                {
                    return;
                }
                let pending = std::mem::take(&mut app.git_ui.refresh_pending);
                let manual = std::mem::take(&mut app.git_ui.manual_pending);
                app.git_ui.refresh = None;
                app.git_ui.checking = false;
                if check {
                    if app.git_ui.failed && fetch_error.is_none() {
                        app.git_ui.output.clear();
                    }
                    app.git_ui.checked_remote = remote;
                    app.git_ui.checked_at = Some(std::time::Instant::now());
                    app.git_ui.failed = fetch_error.is_some();
                    app.git_ui.offline = fetch_error.as_deref().is_some_and(transfer_unavailable);
                    if let Some(e) = fetch_error {
                        app.git_ui.output = e;
                    }
                }
                match result {
                    Ok(git_ops::WorkspaceStatus {
                        recovery_pending,
                        branch,
                        upstream,
                        remote,
                        tracking,
                        changes,
                        merging,
                        recent,
                        incoming,
                        outgoing,
                        repository,
                        ssh_identity,
                        account,
                        comparison_error,
                    }) => {
                        let ui = &mut app.git_ui;
                        if ui.recovery_pending && !recovery_pending {
                            ui.recovery_preview = None;
                            ui.invalidate_remote();
                        }
                        ui.recovery_pending = recovery_pending;
                        if let Some(error) = comparison_error {
                            ui.output = error;
                            ui.failed = true;
                        }
                        if ui.incoming.len() != incoming.len()
                            || ui.outgoing.len() != outgoing.len()
                            || ui.changes.len() != changes.len()
                        {
                            ui.pages = [0; 3];
                        }
                        ui.incoming = incoming;
                        ui.outgoing = outgoing;
                        if !check && ui.repository != repository {
                            ui.invalidate_remote();
                        }
                        ui.ssh_identity = ssh_identity;
                        ui.repository = repository;
                        ui.account = account;
                        ui.branch = Some(branch);
                        ui.upstream = upstream;
                        ui.remote = remote;
                        ui.tracking = tracking;
                        ui.recent = Some(recent);
                        ui.merging = merging;
                        ui.checked
                            .retain(|path| changes.iter().any(|c| &c.path == path));
                        if !changes.iter().any(|change| change.status == '!') {
                            ui.conflict_batch = None;
                            ui.conflict_team = None;
                            ui.conflict_advanced = false;
                        } else if let Some(batch) = batch {
                            match batch {
                                Ok(batch) => ui.conflict_batch = Some(batch),
                                Err(error) => {
                                    if ui.output.is_empty() {
                                        ui.output = error;
                                    } else {
                                        ui.output = format!("{} · {error}", ui.output);
                                    }
                                }
                            }
                        }
                        if !ui.revision
                            && ui
                                .path
                                .as_ref()
                                .is_some_and(|path| !changes.iter().any(|c| &c.path == path))
                        {
                            ui.path = None;
                            ui.diff = None;
                            ui.review = None;
                            ui.show_diff = false;
                        }
                        ui.changes = changes;
                        if !pending
                            && !ui.recovery_pending
                            && !app.data.preferences.git_no_check
                            && ui.remote.is_some()
                            && ui.checked_remote != ui.remote
                            && !ui.merging
                        {
                            app.git_refresh(cx);
                        }
                    }
                    Err(error) => {
                        let ui = &mut app.git_ui;
                        ui.incoming.clear();
                        ui.outgoing.clear();
                        ui.repository = None;
                        ui.account = None;
                        ui.changes.clear();
                        ui.conflict_batch = None;
                        ui.conflict_team = None;
                        ui.branch = None;
                        ui.upstream = None;
                        ui.remote = None;
                        ui.tracking = None;
                        ui.recent = None;
                        ui.path = None;
                        ui.diff = None;
                        ui.review = None;
                        ui.show_diff = false;
                        if !error.to_ascii_lowercase().contains("not a git repository") {
                            ui.failed = true;
                            ui.output = error;
                        }
                    }
                }
                if pending {
                    app.refresh_git_status(manual, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_diff_load(
        &mut self,
        action: &str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let folder = self.workspace_root().ok_or("Open a workspace first")?;
        use git_ops::RevisionSide;
        let (changes, side) = match action {
            "Git:incoming" => (&self.git_ui.incoming, Some(RevisionSide::Incoming)),
            "Git:outgoing" => (&self.git_ui.outgoing, Some(RevisionSide::Outgoing)),
            _ => (&self.git_ui.changes, None),
        };
        let change = changes
            .get(index)
            .cloned()
            .ok_or("The change is no longer available")?;
        self.flush_collection(cx)?;
        let stop = self.git_start("Reading diff")?;
        let path = change.path;
        self.git_ui.review_whole = None;
        self.git_ui.review_manual = None;
        self.git_ui.discard = None;
        self.git_ui.revision = side.is_some();
        self.git_ui.path = Some(path.clone());
        self.git_ui.diff = None;
        self.git_ui.review = None;
        self.git_ui.show_diff = true;
        self.git_ui.diff_tab = 0;
        self.git_ui.diff_show_all = false;
        self.git_ui.review_advanced = false;
        let cancel = stop.clone();
        let root = folder.clone();
        let task = cx.background_executor().spawn(async move {
            if let Some(side) = side {
                let (before, after) = git_ops::revision_diff(&folder, &path, side, &cancel)?;
                return Ok((Diff::new(&path, before, after, None, false), None));
            }
            let (before, after, base, review) = git_ops::reviewed_diff(&folder, &path, &cancel)?;
            let conflict = base.is_some();
            Ok::<_, String>((
                Diff::new(&path, before, after, base, conflict),
                Some(review),
            ))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                let Some(cancelled) = app.git_complete(&stop, &root, "Reading diff", cx) else {
                    return;
                };
                if !cancelled && app.git_ui.show_diff {
                    match result {
                        Ok((diff, review)) => {
                            app.git_ui.diff = Some(diff);
                            app.git_ui.review = review;
                            app.message = "Diff ready".into();
                        }
                        Err(error) => app.git_report(error),
                    }
                } else {
                    app.message = "Diff cancelled".into();
                }
                app.git_refresh(cx);
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    fn git_start(&mut self, label: &str) -> Result<Arc<AtomicBool>, String> {
        if self.job.is_some() {
            return Err("Wait for the active operation".into());
        }
        if self.git_ui.checking {
            return Err("Checking for team updates…".into());
        }
        self.git_ui.cancel_refresh();
        let stop = Arc::new(AtomicBool::new(false));
        self.job = Some(stop.clone());
        self.git_ui.operation = Some(stop.clone());
        self.message = format!("{label}…");
        Ok(stop)
    }

    fn git_complete(
        &mut self,
        stop: &Arc<AtomicBool>,
        root: &str,
        label: &str,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        if !self
            .git_ui
            .operation
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(s, stop))
        {
            return None;
        }
        self.git_ui.operation = None;
        self.git_ui.quick_sync = false;
        let cancelled = self.finish_job(stop)?;
        if self.workspace_root().as_deref() != Some(root) {
            if self.message == format!("{label}…") || self.message == "Cancelling…" {
                self.message.clear();
            }
            self.git_refresh(cx);
            cx.notify();
            return None;
        }
        Some(cancelled)
    }

    fn git_report(&mut self, message: String) {
        self.git_ui.output = message.clone();
        self.message = message;
    }

    fn git_remote_name(ui: &GitUi, cx: &App) -> String {
        let field = ui.fields[0].read(cx).value();
        let remote = field.trim();
        if ui.settings || !ui.dock.is_empty() || remote.is_empty() {
            ui.remote.as_deref().unwrap_or("origin").to_owned()
        } else {
            remote.to_owned()
        }
    }

    pub(super) fn git_run(
        &mut self,
        label: &'static str,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let folder = self.workspace_root().ok_or("Open a workspace first")?;
        let resolving = label == "Resolve & sync" || matches!(action, Action::ResolveBatch { .. });
        let syncing = matches!(action, Action::Sync(_)) || resolving;
        let transfer = syncing
            || matches!(
                action,
                Action::Fetch | Action::Push | Action::Pull | Action::Commit { push: true, .. }
            );
        let committing = matches!(action, Action::Commit { .. } | Action::FinishMerge(_));
        let merging = self.git_ui.merging;
        let reload = matches!(
            action,
            Action::Checkout(_)
                | Action::RemoteCheckout(_)
                | Action::Pull
                | Action::Merge(_)
                | Action::Discard(_)
                | Action::Resolve { .. }
                | Action::ResolveBatch { .. }
                | Action::FinishMerge(_)
                | Action::Sync(_)
        );
        let list_changes = matches!(action, Action::Sync(_))
            || matches!(
                action,
                Action::Checkout(_) | Action::RemoteCheckout(_) | Action::Pull
            );
        let branches = matches!(action, Action::Branches);
        let history = if let Action::History(page) = &action {
            Some(*page)
        } else {
            None
        };
        let listing = matches!(
            action,
            Action::Branches | Action::History(_) | Action::Remotes | Action::Recovery
        );
        let reviewed = match &action {
            Action::Discard(path) | Action::Resolve { path, .. } => {
                let review = self
                    .git_ui
                    .review
                    .as_ref()
                    .filter(|_| self.git_ui.path.as_ref() == Some(path))
                    .ok_or("Open and review the file diff first")?;
                Some(review.clone())
            }
            _ => None,
        };
        let paths = match &action {
            Action::Discard(path) | Action::Resolve { path, .. } => {
                vec![std::path::Path::new(&folder).join(path)]
            }
            _ => Vec::new(),
        };
        self.flush_collection(cx)?;
        let remote = if syncing {
            self.git_ui
                .remote
                .clone()
                .unwrap_or_else(|| "origin".into())
        } else {
            Self::git_remote_name(&self.git_ui, cx)
        };
        let current_remote = self.git_ui.remote.as_deref() == Some(remote.as_str());
        let dock_destination = if transfer && (!self.git_ui.dock.is_empty() || self.git_ui.settings)
        {
            if !current_remote {
                return Err("Refresh Git before transferring changes.".into());
            }
            Some(
                self.git_ui
                    .repository
                    .clone()
                    .ok_or("Refresh Git to verify the repository first.")?,
            )
        } else {
            None
        };
        let stop = self.git_start(label)?;
        self.git_ui.output.clear();
        self.git_ui.recovery_preview = None;
        let cancel = stop.clone();
        let root = folder.clone();
        let task = cx.background_executor().spawn(async move {
            if let Some(expected) = dock_destination {
                git_ops::verify_destination(
                    &folder,
                    &remote,
                    &expected,
                    matches!(action, Action::Push | Action::Commit { push: true, .. }),
                    &cancel,
                )?;
            }
            if list_changes {
                if merging && syncing {
                    git_ops::run(
                        &folder,
                        &remote,
                        Action::FinishMerge("Merge workspace changes".into()),
                        &cancel,
                    )?;
                }
                let (output, paths) =
                    git_ops::run_with_changed_paths(&folder, &remote, action, &cancel)?;
                let conflicts = if syncing && git_ops::merge_in_progress(&folder, &cancel)? {
                    Some(git_ops::changes(&folder, &cancel)?)
                } else {
                    None
                };
                return Ok((output, paths, conflicts));
            }
            let output = if label == "Acknowledge recovery" {
                git_ops::recovery(&folder, true, &cancel)
            } else if let Some(review) = reviewed {
                git_ops::run_reviewed(&folder, &remote, action, &review, &cancel)
            } else {
                git_ops::run(&folder, &remote, action, &cancel)
            }?;
            if resolving {
                let changes = git_ops::changes(&folder, &cancel)?;
                if changes.iter().any(|c| c.status == '!') {
                    return Ok((output, paths, Some(changes)));
                }
                git_ops::run(
                    &folder,
                    &remote,
                    Action::FinishMerge("Merge workspace changes".into()),
                    &cancel,
                )?;
                let output = git_ops::run(&folder, &remote, Action::Sync(String::new()), &cancel)?;
                let conflicts = if git_ops::merge_in_progress(&folder, &cancel)? {
                    Some(git_ops::changes(&folder, &cancel)?)
                } else {
                    None
                };
                return Ok((output, Vec::new(), conflicts));
            }
            Ok::<_, String>((output, paths, None))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                let Some(cancelled) = app.git_complete(&stop, &root, label, cx) else {
                    return;
                };
                match result {
                    Ok((output, paths, pending)) if !(listing && cancelled) => {
                        let conflicts = pending.is_some();
                        let ui = &mut app.git_ui;
                        if label == "Review recovery" && ui.recovery_pending {
                            ui.recovery_preview = Some(output.clone());
                        }
                        if label == "Acknowledge recovery" {
                            ui.menu = "";
                            ui.recovery_pending = false;
                            ui.invalidate_remote();
                        }
                        if transfer && current_remote {
                            ui.checked_remote = ui.remote.clone();
                            ui.checked_at = Some(std::time::Instant::now());
                            ui.failed = false;
                            ui.offline = false;
                        }
                        if committing || syncing {
                            ui.fields[2].update(cx, |f, cx| f.set_value("", window, cx));
                            ui.generated = None;
                            ui.edit_message = false;
                        }
                        if syncing && !cancelled && !conflicts {
                            ui.menu = "";
                            ui.settings = false;
                        }
                        if label == "Switch branch" {
                            ui.menu = "Git:advanced";
                        }
                        if label == "Change account" {
                            ui.menu = "";
                            ui.checked_remote = None;
                        }
                        if conflicts {
                            ui.dock = "";
                            ui.menu = "";
                            ui.settings = false;
                            ui.visible = true;
                        }

                        if branches {
                            app.git_ui.branches = output
                                .lines()
                                .map(str::trim)
                                .filter(|line| line.starts_with("refs/"))
                                .map(str::to_owned)
                                .collect();
                        }
                        let report = if app.git_ui.recovery_preview.is_some() {
                            String::new()
                        } else if let Some(page) = history {
                            app.git_ui.history_page = page;
                            app.git_ui.history_more = output.lines().nth(50).is_some();
                            output.lines().take(50).collect::<Vec<_>>().join("\n")
                        } else if branches && !app.git_ui.dock.is_empty() {
                            String::new()
                        } else if conflicts {
                            "You and your team changed the same files. Choose what to keep.".into()
                        } else if committing && !cancelled && !app.git_ui.dock.is_empty() {
                            if transfer {
                                "Version saved and shared".into()
                            } else {
                                "Version saved on this device".into()
                            }
                        } else if syncing && !cancelled {
                            if app.git_ui.remote.is_some() {
                                "Workspace synced".into()
                            } else {
                                "Version saved on this device".into()
                            }
                        } else if output.is_empty() {
                            format!("{label} complete")
                        } else {
                            output
                        };
                        app.git_report(report);
                        if reload {
                            app.git_ui.conflict_batch = None;
                            app.git_ui.conflict_team = None;
                            app.git_ui.diff = None;
                            app.git_ui.review = None;
                            app.git_ui.show_diff = false;
                            if let Some(changes) = pending {
                                app.git_ui.changes = changes;
                                app.git_ui.merging = true;
                            } else if let Err(error) = app.reload_git_paths(&paths, window, cx) {
                                app.git_ui.visible = true;
                                app.git_report(error);
                            } else if syncing && !cancelled && app.git_ui.remote.is_some() {
                                app.data.preferences.git_last_sync =
                                    Some(time::OffsetDateTime::now_utc().unix_timestamp().max(0)
                                        as u64);
                                app.schedule_save(cx);
                                if let Err(e) = app.flush_collection(cx) {
                                    app.git_report(e);
                                }
                            }
                        }
                    }
                    Ok(_) => app.git_report(format!("{label} cancelled")),
                    Err(error) => {
                        if transfer && current_remote {
                            app.git_ui.failed = true;
                            app.git_ui.offline = transfer_unavailable(&error);
                        }
                        if syncing && let Err(reload) = app.reload_git_paths(&[], window, cx) {
                            app.git_report(format!("{error} · {reload}"));
                        } else {
                            app.git_report(error);
                        }
                    }
                }
                app.git_refresh(cx);
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    pub(super) fn git_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.git_prepare(window, cx);
        match action {
            "Git:toggle" => {
                if self.git_ui.visible && self.ui.active_tool == Some(Tool::Sync) {
                    return Ok(());
                }
                self.check_auth_switch(cx)?;
                self.show_tool(Tool::Sync);
                self.git_ui.visible = true;
                self.git_ui.conflict_batch = None;
                self.git_ui.conflict_team = None;
                self.git_ui.conflict_advanced = false;
                self.git_ui.settings = false;
                self.git_ui.menu = "";
                self.git_ui.recent_expanded = self.git_ui.changes.is_empty()
                    && self.git_ui.incoming.is_empty()
                    && self.git_ui.outgoing.is_empty();
                if !self.git_ui.failed {
                    self.git_ui.output.clear();
                }
                if self
                    .git_ui
                    .checked_at
                    .is_some_and(|time| time.elapsed().as_secs() >= 60)
                {
                    self.git_ui.checked_remote = None;
                }
                self.git_refresh(cx);
                return Ok(());
            }
            "Git:done" => {
                self.git_ui.visible = false;
                self.git_ui.conflict_batch = None;
                self.git_ui.conflict_team = None;
                self.git_ui.conflict_advanced = false;
                self.git_ui.show_diff = false;
                if let Some(stop) = &self.git_ui.operation {
                    stop.store(true, Ordering::Relaxed);
                }
                self.git_ui.menu = "";
                self.git_ui.settings = false;
                return Ok(());
            }
            "Git:close-diff" => {
                self.git_ui.diff_show_all = false;
                self.git_ui.review_advanced = false;
                self.git_ui.show_diff = false;
                self.git_ui.discard = None;
                self.git_ui.review_manual = None;
                self.git_ui.review_whole = None;
                self.git_ui.review = None;
                self.git_ui.diff = None;
                return Ok(());
            }
            "Git:next" | "Git:previous" => {
                let page = self
                    .git_ui
                    .pages
                    .get_mut(index)
                    .ok_or("Unknown change list")?;
                *page = if action == "Git:next" {
                    page.saturating_add(1)
                } else {
                    page.saturating_sub(1)
                };
                return Ok(());
            }
            "Git:changes" => {
                self.git_ui.changes_collapsed = !self.git_ui.changes_collapsed;
                return Ok(());
            }
            "Git:team" => {
                self.git_ui.team_collapsed = !self.git_ui.team_collapsed;
                return Ok(());
            }
            "Git:suggest" => {
                let suggestion = self.git_ui.suggestion();
                self.git_ui.fields[2]
                    .update(cx, |f, cx| f.set_value(suggestion.clone(), window, cx));
                self.git_ui.generated = Some(suggestion);
                return Ok(());
            }
            "Git:recent" => {
                self.git_ui.recent_expanded = !self.git_ui.recent_expanded;
                return Ok(());
            }
            _ => {}
        }
        if self.job.is_some() {
            return Err("Wait for the active operation".into());
        }
        match action {
            "Git:batch-side" if index < 2 && self.git_ui.conflict_batch.is_some() => {
                self.git_ui.conflict_team = Some(index == 1);
                return Ok(());
            }
            "Git:batch-advanced" => {
                self.git_ui.conflict_advanced = !self.git_ui.conflict_advanced;
                return Ok(());
            }
            _ => {}
        }
        if action.starts_with("Git:review-")
            || matches!(action, "Git:resolve-sync" | "Git:diff-all")
        {
            return self.sync_diff_action(action, index, window, cx);
        }
        if action == "Git:branches" && self.git_ui.settings {
            self.show_tool(Tool::Sync);
        }
        if action == "Git:quick" {
            if !self.command_enabled(action, index) {
                return Err("Wait for the current task to finish.".into());
            }
            self.check_auth_switch(cx)?;
            self.show_tool(Tool::Sync);
            self.git_ui.visible = true;
            self.git_ui.menu = "";
            self.git_ui.settings = false;
            self.git_ui.show_diff = false;
            self.git_prepare(window, cx);
        }
        if action == "Git:settings" {
            self.check_auth_switch(cx)?;
            self.load_workspace_list();
            self.show_tool(Tool::Workspace);
            self.collections.workspace_index = 0;
            self.collections.mode = "Workspace:settings";
            self.git_ui.settings = true;
            self.git_ui.visible = false;
            self.git_ui.show_diff = false;
            self.git_ui.menu = "";
            if !self.git_ui.failed {
                self.git_ui.output.clear();
            }
            self.git_refresh(cx);
            return Ok(());
        }
        let ui = &mut self.git_ui;
        match action {
            "Git:account" => {
                ui.menu = action;
                ui.fields[3].update(cx, |f, cx| f.set_value("", window, cx));
            }
            "Git:open-folder" => {
                cx.open_with_system(std::path::Path::new(
                    ui.root.as_deref().ok_or("Choose a workspace first")?,
                ));
            }
            "Git:open-repo" => {
                let repo = ui.repository.as_deref().ok_or("Set a remote first")?;
                if let Some(path) = repo.strip_prefix("Local folder ") {
                    let path = std::path::Path::new(path);
                    if !path.is_dir() {
                        return Err("The folder is unavailable".into());
                    }
                    cx.open_with_system(path);
                } else {
                    let url = url::Url::parse(
                        repo.strip_prefix("HTTPS ")
                            .ok_or("Choose an HTTPS remote")?,
                    )
                    .map_err(|e| e.to_string())?;
                    if url.scheme() != "https"
                        || !url.username().is_empty()
                        || url.password().is_some()
                    {
                        return Err("Invalid repository URL".into());
                    }
                    browser_auth::open_default_browser(&url)?;
                }
            }
            "Git:auto-check" | "Git:auto-message" | "Git:disconnect-confirm" | "Git:reconnect" => {
                let p = &mut self.data.preferences;
                match action {
                    "Git:auto-check" => {
                        p.git_no_check = !p.git_no_check;
                        ui.checked_remote = None;
                    }
                    "Git:auto-message" => {
                        p.git_no_message = !p.git_no_message;
                    }
                    _ => {
                        p.git_disconnected = action == "Git:disconnect-confirm";
                        ui.menu = "";
                        ui.checked_remote = None;
                    }
                }
                self.schedule_save(cx);
                self.flush_collection(cx)?;
                self.git_refresh(cx);
            }
            "Git:refresh" => {
                self.flush_collection(cx)?;
                self.refresh_git_status(true, cx);
            }
            "Git:diff" | "Git:incoming" | "Git:outgoing" => {
                return self.git_diff_load(action, index, window, cx);
            }
            "Git:diff-tab" => {
                ui.diff_tab = index.min(api_diff::YAML);
                if index == api_diff::YAML
                    && ui
                        .diff
                        .as_ref()
                        .is_some_and(|diff| !diff.section_visible(index, false))
                {
                    ui.diff_show_all = true;
                }
            }
            "Git:check" => {
                let change = ui
                    .changes
                    .get(index)
                    .ok_or("The change is no longer available")?;
                if !ui.checked.remove(&change.path) {
                    ui.checked.insert(change.path.clone());
                }
            }
            "Git:edit-message" => ui.edit_message = !ui.edit_message,
            "Git:advanced" => {
                ui.menu = match ui.menu {
                    "Git:history" if ui.settings => "Git:advanced",
                    "" => "Git:advanced",
                    "Git:branches" => {
                        ui.output.clear();
                        "Git:advanced"
                    }
                    _ => "",
                };
            }
            "Git:disconnect" => {
                ui.menu = if ui.menu == action {
                    "Git:advanced"
                } else {
                    action
                };
            }
            _ => {
                let message = || ui.fields[2].read(cx).value().trim().to_owned();
                let (label, operation) = match action {
                    "Git:account-save" => (
                        "Change account",
                        Action::SetAccount(ui.fields[3].read(cx).value().trim().to_owned()),
                    ),
                    "Git:sync" | "Git:quick" => {
                        if ui.changes.iter().any(|change| change.status == '!') {
                            if action == "Git:quick" {
                                self.git_refresh(cx);
                                return Ok(());
                            }
                            let team = ui.conflict_team.ok_or("Choose Mine or Team first")?;
                            let batch = ui
                                .conflict_batch
                                .clone()
                                .ok_or("Review the conflicts first")?;
                            self.git_run(
                                "Resolve & sync",
                                Action::ResolveBatch { batch, team },
                                window,
                                cx,
                            )?;
                            self.git_ui.conflict_batch = None;
                            self.git_ui.conflict_team = None;
                            self.git_ui.conflict_advanced = false;
                            return Ok(());
                        }
                        let mut message = message();
                        if !ui.merging
                            && message.is_empty()
                            && (!ui.changes.is_empty() || action == "Git:quick")
                        {
                            if self.data.preferences.git_no_message {
                                return Err("Enter a short description of your changes".into());
                            }
                            message = ui.suggestion();
                        }
                        ("Sync", Action::Sync(message))
                    }
                    "Git:commit-push" | "Git:commit" | "Git:commit-selected" | "Git:amend" => {
                        let message = message();
                        if message.is_empty() {
                            return Err("Enter a commit message".into());
                        }
                        if ui.merging {
                            return Err("Use Finish merge to complete the merge".into());
                        }
                        let paths = if action == "Git:commit-selected" {
                            if ui.checked.is_empty() {
                                return Err("Select at least one change".into());
                            }
                            ui.changes
                                .iter()
                                .filter(|c| ui.checked.contains(&c.path))
                                .map(|c| c.path.clone())
                                .collect()
                        } else {
                            Vec::new()
                        };
                        (
                            if ui.dock.is_empty() {
                                "Commit"
                            } else if action == "Git:commit-push" {
                                "Saving and sharing"
                            } else {
                                "Saving version on this device"
                            },
                            Action::Commit {
                                message,
                                paths,
                                amend: action == "Git:amend",
                                push: action == "Git:commit-push",
                            },
                        )
                    }
                    "Git:branches" => {
                        ui.visible = true;
                        ui.settings = false;
                        ui.menu = "Git:branches";
                        ("Branches", Action::Branches)
                    }
                    "Git:new-branch" => (
                        "Create branch",
                        Action::NewBranch(ui.fields[1].read(cx).value().trim().to_owned()),
                    ),
                    "Git:checkout" | "Git:merge" => {
                        let branch = ui
                            .branches
                            .get(index)
                            .ok_or("Refresh branches and choose a branch")?
                            .clone();
                        if action == "Git:merge" {
                            ("Merge", Action::Merge(branch))
                        } else if let Some(branch) = branch.strip_prefix("refs/heads/") {
                            ("Switch branch", Action::Checkout(branch.to_owned()))
                        } else if let Some(branch) = branch
                            .strip_prefix("refs/remotes/")
                            .and_then(|branch| branch.split_once('/'))
                            .filter(|(remote, _)| *remote == Self::git_remote_name(ui, cx))
                        {
                            ("Switch branch", Action::RemoteCheckout(branch.1.to_owned()))
                        } else {
                            return Err("Choose the branch's remote before checking out".into());
                        }
                    }
                    "Git:pull" => (
                        if ui.dock.is_empty() {
                            "Pull"
                        } else {
                            "Getting updates"
                        },
                        Action::Pull,
                    ),
                    "Git:push" => (
                        if ui.dock.is_empty() {
                            "Push"
                        } else {
                            "Sharing saved versions"
                        },
                        Action::Push,
                    ),
                    "Git:fetch" => ("Fetch", Action::Fetch),
                    "Git:history" => {
                        ui.visible = true;
                        ui.menu = "Git:history";
                        ("History", Action::History(index))
                    }
                    "Git:remotes" => ("Remotes", Action::Remotes),
                    "Git:recovery" => {
                        ui.menu = "Git:recovery";
                        ("Review recovery", Action::Recovery)
                    }
                    "Git:recover-confirm" => ("Acknowledge recovery", Action::Recovery),
                    "Git:finish-merge" => {
                        let message = message();
                        if message.is_empty() {
                            return Err("Enter a merge commit message".into());
                        }
                        ("Finish merge", Action::FinishMerge(message))
                    }
                    _ => return Err("Unknown Workspace Git action".into()),
                };
                self.git_run(label, operation, window, cx)?;
                self.git_ui.quick_sync = action == "Git:quick";
                return Ok(());
            }
        }
        Ok(())
    }
}

pub(super) fn display_status(status: char) -> char {
    if status == '?' { 'A' } else { status }
}

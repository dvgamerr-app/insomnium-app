use super::*;
use std::path::{Path, PathBuf};

pub(super) fn suggested_path(name: &str) -> Result<PathBuf, String> {
    Ok(model::workspace_path()?
        .parent()
        .ok_or("Cannot locate the profile folder")?
        .join("workspaces")
        .join(collection_ui::workspace_folder_name(name)))
}

enum Destination {
    Empty,
    Existing,
    Invalid(String),
}

fn destination(path: &Path, suggested: bool) -> Destination {
    if !path.is_absolute() || path.to_string_lossy().starts_with(r"\") {
        return Destination::Invalid("Choose an absolute local folder.".into());
    }
    match path.try_exists() {
        Err(e) => Destination::Invalid(e.to_string()),
        Ok(false) if suggested => Destination::Empty,
        Ok(false) => {
            let valid = path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(crate::collection::safe_component);
            if valid
                && path
                    .parent()
                    .is_some_and(|p| crate::collection::check_root(p).is_ok())
            {
                Destination::Empty
            } else {
                Destination::Invalid("Choose a valid folder in an existing local directory.".into())
            }
        }
        Ok(true) if workspace_git::Binding::new(path).is_ok() => Destination::Empty,
        Ok(true) if workspace_git::Binding::open(path).is_ok() => Destination::Existing,
        Ok(true) => Destination::Invalid(
            "This folder is not empty or cannot be used. Choose another folder.".into(),
        ),
    }
}

struct CloneDialog {
    focus: Option<FocusHandle>,
    suggested: String,
    destination: Destination,
    _subscriptions: [Subscription; 2],
}

use crate::{git_ops::login, git_repos::Page};

pub(super) struct Picker {
    gitlab: Option<bool>,
    loading_accounts: bool,
    github_cli: bool,
    waiting_identity: bool,
    menu: bool,
    failed: bool,
    accounts: Vec<String>,
    account: Option<String>,
    page: Option<Page>,
    query: String,
    chosen: Option<Selection>,
    search: Entity<InputState>,
    username: Entity<InputState>,
}
type GithubIdentity = Result<(Vec<String>, bool), String>;
pub(super) struct State {
    identity: Option<GithubIdentity>,
    dialog: Option<CloneDialog>,
    pub(super) workspace: Picker,
    pub(super) dock: Picker,
    pub(super) git_url: Entity<InputState>,
    pub(super) workspace_folder: Entity<InputState>,
    pub(super) git_folder: Entity<InputState>,
    pub(super) workspace_search: Entity<InputState>,
}

struct Selection {
    name: String,
    url: String,
    account: String,
    gitlab: bool,
}

impl State {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Client>) -> Self {
        Self {
            identity: None,
            dialog: None,
            workspace: Picker::new(window, cx),
            dock: Picker::new(window, cx),
            git_url: Client::editor(25, "", "Repository URL", window, cx),
            workspace_folder: Client::editor(12, "", "Workspace folder", window, cx),
            git_folder: Client::editor(12, "", "Workspace folder", window, cx),
            workspace_search: Client::editor(65, "", "Search workspaces", window, cx),
        }
    }
}
impl Picker {
    fn new(window: &mut Window, cx: &mut Context<Client>) -> Self {
        let search = Client::editor(61, "", "Search repositories", window, cx);
        cx.subscribe(&search, |app, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                for picker in [
                    &mut app.clone_chooser.workspace,
                    &mut app.clone_chooser.dock,
                ] {
                    if picker.search == input {
                        if picker.gitlab == Some(false)
                            && let Some(page) = &mut picker.page
                        {
                            page.number = 1;
                        }
                        cx.notify();
                    }
                }
            }
        })
        .detach();
        Self {
            gitlab: None,
            loading_accounts: false,
            github_cli: false,
            waiting_identity: false,
            menu: false,
            failed: false,
            accounts: Vec::new(),
            account: None,
            page: None,
            query: String::new(),
            chosen: None,
            search,
            username: Client::editor(62, "", "GitLab username (optional)", window, cx),
        }
    }

    pub(super) fn clear_repositories(&mut self) {
        self.page = None;
        self.chosen = None;
        self.query.clear();
        self.waiting_identity = false;
    }

    fn use_identity(&mut self, identity: Option<&GithubIdentity>) {
        self.waiting_identity = identity.is_none();
        self.failed = matches!(identity, Some(Err(_)));
        if let Some(Ok((accounts, cli))) = identity {
            self.github_cli = *cli;
            self.accounts = accounts.clone();
            self.account = (accounts.len() == 1).then(|| accounts[0].clone());
        }
    }

    pub(super) fn reset(&mut self, window: &mut Window, cx: &mut Context<Client>) {
        self.clear_repositories();
        self.gitlab = None;
        self.loading_accounts = false;
        self.github_cli = false;
        self.menu = false;
        self.failed = false;
        self.accounts.clear();
        self.account = None;
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.username
            .update(cx, |input, cx| input.set_value("", window, cx));
    }
}

enum Work {
    Accounts { add: bool },
    Repositories(login::Browse),
}

enum Finished {
    Accounts(Vec<String>),
    Repositories {
        account: String,
        cli: bool,
        page: Page,
        query: String,
    },
}

impl Picker {
    pub(super) fn selected_account(
        &self,
        url: &str,
    ) -> Result<Option<git_ops::HostedAccount>, String> {
        let Some(gitlab) = self.gitlab else {
            return Ok(None);
        };
        let selected = self
            .chosen
            .as_ref()
            .filter(|s| {
                s.url == url && s.gitlab == gitlab && self.account.as_ref() == Some(&s.account)
            })
            .ok_or("Select the repository again or use Git URL.")?;
        Ok(Some(git_ops::HostedAccount {
            username: selected.account.clone(),
            github_cli: self.github_cli,
        }))
    }
    pub(super) fn github_setup_action(&self) -> Option<&'static str> {
        if self.failed {
            Some("Collection:github")
        } else if self.account.is_some() && self.page.is_none() {
            Some("Collection:search")
        } else if self.account.is_none() && self.accounts.is_empty() {
            Some("Collection:another")
        } else {
            None
        }
    }

    fn visible<'a>(&self, page: &'a Page, cx: &App) -> Vec<(usize, &'a git_repos::Repository)> {
        let gitlab = self.gitlab == Some(true);
        let query = self.search.read(cx).value().trim().to_ascii_lowercase();
        let size = crate::git_repos::PAGE_SIZE;
        let skip = if gitlab { 0 } else { (page.number - 1) * size };
        page.entries
            .iter()
            .enumerate()
            .filter(|(_, repo)| {
                gitlab || query.is_empty() || repo.name.to_ascii_lowercase().contains(&query)
            })
            .skip(skip)
            .take(size + 1)
            .collect()
    }

    pub(super) fn provider(&self) -> Option<bool> {
        self.gitlab
    }
}
impl Client {
    pub(super) fn clone_dialog_open(&self) -> bool {
        self.clone_chooser.dialog.is_some()
    }

    pub(super) fn prepare_clone_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = &self.clone_chooser.workspace;
        if self.clone_dialog_open()
            && self.job.is_none()
            && picker.gitlab == Some(false)
            && picker.account.is_some()
            && picker.page.is_none()
            && !picker.failed
            && let Err(error) = self.clone_chooser_action("Collection:search", 0, window, cx)
        {
            self.clone_chooser.workspace.failed = true;
            self.message = error;
        }
    }

    pub(super) fn open_clone_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.ui.drawer = None;
        self.menu_open = false;
        self.clone_chooser
            .workspace_folder
            .update(cx, |input, cx| input.set_value("", window, cx));
        let source = cx.subscribe_in(
            &self.fields[25],
            window,
            |app, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    app.update_clone_path(window, cx);
                }
            },
        );
        let folder = cx.subscribe(
            &self.clone_chooser.workspace_folder,
            |app, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(dialog) = &mut app.clone_chooser.dialog
                {
                    let value = input.read(cx).value();
                    let path = value.trim();
                    dialog.destination = destination(Path::new(path), path == dialog.suggested);
                    cx.notify();
                }
            },
        );
        self.clone_chooser.dialog = Some(CloneDialog {
            focus: window.focused(cx),
            suggested: String::new(),
            destination: Destination::Empty,
            _subscriptions: [source, folder],
        });
        self.clone_chooser
            .workspace_folder
            .read(cx)
            .focus_handle(cx)
            .focus(window);
        self.clone_chooser_action("Collection:github", 0, window, cx)
    }

    fn update_clone_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.clone_chooser.dialog else {
            return;
        };
        let source = self.fields[25].read(cx).value();
        let folder = &self.clone_chooser.workspace_folder;
        let current = folder.read(cx).value();
        if !current.trim().is_empty() && current.as_str() != dialog.suggested {
            cx.notify();
            return;
        }
        dialog.suggested = collection_ui::clone_folder_name(source.trim())
            .and_then(|name| suggested_path(&name))
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        let path = dialog.suggested.clone();
        if current.as_str() != path {
            folder.update(cx, |input, cx| input.set_value(path, window, cx));
        }
        dialog.destination = destination(Path::new(&dialog.suggested), true);
        cx.notify();
    }

    pub(super) fn clone_command_enabled(&self, action: &str, cx: &App) -> bool {
        let Some(dialog) = &self.clone_chooser.dialog else {
            return false;
        };
        if self.dialog {
            return false;
        }
        if self.job.is_some() {
            return action == "Cancel"
                || self.clone_chooser.workspace.loading_accounts
                    && matches!(
                        action,
                        "Collection:github"
                            | "Collection:gitlab"
                            | "Collection:url"
                            | "Clone:cancel"
                    );
        }
        match action {
            "Clone:submit" => {
                let source = self.fields[25].read(cx).value();
                let picker = &self.clone_chooser.workspace;
                let selected_visible = picker.gitlab.is_none()
                    || picker.page.as_ref().is_some_and(|page| {
                        picker
                            .visible(page, cx)
                            .iter()
                            .take(git_repos::PAGE_SIZE)
                            .any(|(_, repo)| repo.url == source.as_str())
                    });
                selected_visible
                    && matches!(dialog.destination, Destination::Empty)
                    && !self
                        .clone_chooser
                        .workspace_folder
                        .read(cx)
                        .value()
                        .trim()
                        .is_empty()
                    && collection_ui::clone_folder_name(source.trim()).is_ok()
                    && picker.selected_account(source.trim()).is_ok()
                    && (picker.gitlab != Some(true)
                        || picker.search.read(cx).value().trim() == picker.query)
            }
            "Clone:existing" => matches!(dialog.destination, Destination::Existing),
            "Clone:cancel"
            | "Collection:github"
            | "Collection:gitlab"
            | "Collection:url"
            | "Collection:options"
            | "Collection:disconnect"
            | "Collection:switch-account"
            | "Collection:account"
            | "Collection:another"
            | "Collection:search"
            | "Collection:page"
            | "Collection:repository"
            | "Collection:browse" => true,
            _ => false,
        }
    }

    pub(super) fn clone_dialog_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !self.clone_command_enabled(action, cx) {
            return Ok(());
        }
        if self.clone_chooser.workspace.loading_accounts
            && action != "Cancel"
            && let Some(job) = self.job.take()
        {
            job.store(true, Ordering::Relaxed);
        }
        if action != "Collection:options" {
            self.clone_chooser.workspace.menu = false;
        }
        match action {
            "Cancel" => self.act("Cancel", 0, window, cx),
            "Clone:cancel" => {
                if let Some(dialog) = self.clone_chooser.dialog.take()
                    && let Some(focus) = dialog.focus
                {
                    focus.focus(window);
                }
                self.clone_chooser.workspace.reset(window, cx);
                self.fields[25].update(cx, |input, cx| input.set_value("", window, cx));
                self.message.clear();
                Ok(())
            }
            "Collection:url" => {
                self.clone_chooser.workspace.reset(window, cx);
                self.fields[25].update(cx, |input, cx| input.set_value("", window, cx));
                self.fields[25].read(cx).focus_handle(cx).focus(window);
                self.message.clear();
                Ok(())
            }
            "Collection:browse" => self.collection_action(action, index, window, cx),
            "Clone:submit" => self.submit_clone(window, cx),
            "Clone:existing" => {
                let path =
                    PathBuf::from(self.clone_chooser.workspace_folder.read(cx).value().trim());
                workspace_git::Binding::open(&path)?;
                self.switch_workspace(Some(&path), window, cx)
            }
            _ => self.clone_chooser_action(action, index, window, cx),
        }
    }

    pub(super) fn clone_keys(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let picker = &self.clone_chooser.workspace;
        if key == "tab" {
            self.accessibility
                .clone_tab(event.keystroke.modifiers.shift, window);
            return true;
        }
        if key == "escape" {
            let action = if picker.menu {
                "Collection:options"
            } else if self.job.is_some() && !picker.loading_accounts {
                "Cancel"
            } else {
                "Clone:cancel"
            };
            self.dispatch(action, 0, window, cx);
            return true;
        }
        let search = picker.search.read(cx).focus_handle(cx).is_focused(window);
        let row = matches!(
            self.accessibility.focused_command(),
            Some(("Collection:repository", _))
        );
        if (search || row)
            && matches!(key, "up" | "down")
            && let Some(page) = &picker.page
        {
            let visible = picker.visible(page, cx);
            let selected = visible
                .iter()
                .position(|(_, r)| picker.chosen.as_ref().is_some_and(|s| s.url == r.url));
            let pos = if key == "up" {
                selected.unwrap_or(visible.len()).saturating_sub(1)
            } else {
                selected.map_or(0, |i| i + 1)
            };
            if let Some((i, _)) = visible.get(pos).filter(|_| pos < git_repos::PAGE_SIZE) {
                let i = *i;
                self.dispatch("Collection:repository", i, window, cx);
                self.accessibility.focus_repository(i, window);
            }
            return true;
        }
        if key == "enter" {
            if search
                && picker.gitlab == Some(true)
                && picker.search.read(cx).value().trim() != picker.query
            {
                self.dispatch("Collection:search", 0, window, cx);
                return true;
            }
            if search
                || row
                || self.fields[25].read(cx).focus_handle(cx).is_focused(window)
                || self
                    .clone_chooser
                    .workspace_folder
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            {
                if let Some(("Collection:repository", index)) = self.accessibility.focused_command()
                {
                    self.dispatch("Collection:repository", index, window, cx);
                }
                self.dispatch("Clone:submit", 0, window, cx);
                return true;
            }
        }
        false
    }

    pub(super) fn clone_dialog(&self, p: &theme::Palette, cx: &Context<Self>) -> Option<Div> {
        let dialog = self.clone_chooser.dialog.as_ref()?;
        let state = &self.clone_chooser.workspace;
        let busy = self.job.is_some() && !state.loading_accounts;
        let button = |action, label: &'static str| self.button(action, 0, label, false, cx);
        let field = |id, input: &Entity<InputState>| {
            self.accessibility
                .field(id, input.read(cx).focus_handle(cx), "Workspace")
                .child(Input::new(input).disabled(busy).cleanable(true))
        };
        let panel = self
            .accessibility
            .pane(
                v_flex().w(rems(40.)).max_w_full().max_h_full(),
                "clone-dialog",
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
                            .child("Clone workspace"),
                    )
                    .when(!busy, |d| {
                        d.child(
                            self.button("Clone:cancel", 1, "Close", false, cx)
                                .border_0(),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .border_b_1()
                    .border_color(p.divider)
                    .child(self.button(
                        "Collection:github",
                        0,
                        "GitHub",
                        state.gitlab == Some(false),
                        cx,
                    ))
                    .child(self.button(
                        "Collection:gitlab",
                        0,
                        "GitLab",
                        state.gitlab == Some(true),
                        cx,
                    ))
                    .child(self.button("Collection:url", 0, "Git URL", state.gitlab.is_none(), cx)),
            )
            .child(if state.gitlab.is_some() {
                self.clone_chooser_panel(false, cx)
            } else {
                let url = self.fields[25].read(cx).value();
                v_flex()
                    .gap_1()
                    .child("Repository URL")
                    .child(field(25, &self.fields[25]))
                    .when(!url.trim().is_empty(), |d| {
                        d.when_some(
                            collection_ui::clone_folder_name(url.trim()).err(),
                            |d, err| {
                                d.child(div().text_sm().text_color(p.secondary_text).child(err))
                            },
                        )
                    })
            })
            .child(
                v_flex()
                    .gap_1()
                    .child("Local folder")
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(field(12, &self.clone_chooser.workspace_folder)),
                            )
                            .child(button("Collection:browse", "Browse")),
                    )
                    .when(
                        !self
                            .clone_chooser
                            .workspace_folder
                            .read(cx)
                            .value()
                            .is_empty(),
                        |d| match &dialog.destination {
                            Destination::Empty => d,
                            Destination::Existing => d.child(
                                div()
                                    .text_sm()
                                    .text_color(p.secondary_text)
                                    .child("This folder already contains a workspace."),
                            ),
                            Destination::Invalid(error) => d.child(
                                div()
                                    .text_sm()
                                    .text_color(p.secondary_text)
                                    .child(error.clone()),
                            ),
                        },
                    ),
            )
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
                        if busy { "Cancel" } else { "Clone:cancel" },
                        "Cancel",
                    ))
                    .when(!busy, |d| {
                        d.child(if matches!(dialog.destination, Destination::Existing) {
                            button("Clone:existing", "Open existing")
                        } else {
                            button("Clone:submit", "Clone & Open")
                        })
                    }),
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
                .child(panel)
                .when(state.menu, |layer| {
                    layer.child(div().absolute().inset_0().occlude().on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|app, _, window, cx| {
                            app.dispatch("Collection:options", 0, window, cx)
                        }),
                    ))
                }),
        )
    }

    pub(super) fn check_github_identity(&mut self, cx: &mut Context<Self>) {
        self.clone_chooser.identity = None;
        let task = cx
            .background_executor()
            .spawn(async { login::github_identity(&AtomicBool::new(false)) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                let chooser = &mut app.clone_chooser;
                for picker in [&mut chooser.dock, &mut chooser.workspace] {
                    if picker.waiting_identity {
                        picker.use_identity(Some(&result));
                    }
                }
                chooser.identity = Some(result);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn clone_chooser_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let setup = self.git_ui.dock == "setup";
        let in_dock = setup || self.git_ui.dock == "provider";
        if action == "Collection:github" && matches!(self.clone_chooser.identity, Some(Err(_))) {
            self.check_github_identity(cx);
        }
        let (state, field) = if in_dock {
            (&mut self.clone_chooser.dock, &self.clone_chooser.git_url)
        } else {
            (&mut self.clone_chooser.workspace, &self.fields[25])
        };
        if matches!(action, "Collection:github" | "Collection:gitlab") {
            state.reset(window, cx);
            state.gitlab = Some(action == "Collection:gitlab");
            field.update(cx, |input, cx| input.set_value("", window, cx));
            self.message.clear();
            if state.gitlab == Some(true) {
                state.username.read(cx).focus_handle(cx).focus(window);
            } else {
                state.use_identity(self.clone_chooser.identity.as_ref());
            }
            return Ok(());
        }
        let gitlab = state.gitlab.ok_or("Choose GitHub or GitLab")?;
        if action == "Collection:options" {
            state.menu = !state.menu;
            return Ok(());
        }
        if action == "Collection:disconnect" {
            state.reset(window, cx);
            state.gitlab = Some(gitlab);
            field.update(cx, |input, cx| input.set_value("", window, cx));
            self.message.clear();
            return Ok(());
        }
        state.menu = false;
        state.failed = false;
        let query = state.search.read(cx).value().trim().to_owned();
        if query.len() > 1024 {
            return Err("Repository search exceeds the size limit".into());
        }
        if action == "Collection:repository" {
            if gitlab && query != state.query {
                return Err("Search to refresh the repository results".into());
            }
            let repo = state
                .page
                .as_ref()
                .and_then(|page| page.entries.get(index))
                .ok_or("Refresh the repository results")?;
            let account = state.account.clone().ok_or("Choose an account")?;
            field.update(cx, |input, cx| {
                input.set_value(repo.url.clone(), window, cx)
            });
            state.chosen = Some(Selection {
                name: repo.name.clone(),
                gitlab,
                url: repo.url.clone(),
                account,
            });
            if !in_dock {
                self.update_clone_path(window, cx);
            }
            self.message.clear();
            return Ok(());
        }

        let work = match action {
            "Collection:switch-account" => Work::Accounts { add: false },
            "Collection:another" if !gitlab => Work::Accounts { add: true },
            "Collection:account" if !gitlab => {
                state.account = Some(
                    state
                        .accounts
                        .get(index)
                        .cloned()
                        .ok_or("Refresh the account list")?,
                );
                self.message.clear();
                return Ok(());
            }
            "Collection:account" | "Collection:another" => {
                let user = state.username.read(cx).value().trim().to_owned();
                if !user.is_empty() && !login::valid_account(&user) {
                    return Err("Enter a valid GitLab username".into());
                }
                let user = (!user.is_empty()).then_some(user);
                Work::Repositories(login::Browse {
                    gitlab,
                    user,
                    fresh: action == "Collection:another",
                    reuse: false,
                    page: 1,
                    forward: true,
                    query,
                })
            }
            "Collection:page" if !gitlab => {
                let page = state.page.as_mut().ok_or("Choose a repository first")?;
                page.number = if index == 0 {
                    page.number.saturating_sub(1).max(1)
                } else {
                    page.number + 1
                };
                return Ok(());
            }
            "Collection:search" | "Collection:page" => {
                let user = state.account.clone().ok_or("Choose an account first")?;
                let current = state.page.as_ref().map_or(1, |page| page.number);
                let (page, forward) = if action == "Collection:search" || query != state.query {
                    (1, true)
                } else if index == 0 && current > 1 {
                    (current - 1, false)
                } else if index == 1 && state.page.as_ref().is_some_and(|page| page.next) {
                    (current + 1, true)
                } else {
                    return Err("No more repository pages in that direction".into());
                };
                Work::Repositories(login::Browse {
                    gitlab,
                    user: Some(user),
                    fresh: false,
                    reuse: true,
                    page,
                    forward,
                    query,
                })
            }
            _ => return Err("Unknown repository chooser action".into()),
        };
        if matches!(
            action,
            "Collection:account" | "Collection:another" | "Collection:switch-account"
        ) {
            if action == "Collection:switch-account" {
                state
                    .search
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
            state.github_cli = false;
            state.page = None;
            state.account = None;
            state.chosen = None;
            field.update(cx, |input, cx| input.set_value("", window, cx));
        }

        self.message = if action == "Collection:search" && !gitlab {
            "Loading GitHub repositories…"
        } else if matches!(action, "Collection:search" | "Collection:page") {
            "Searching repositories…"
        } else {
            "Opening Git Credential Manager…"
        }
        .into();
        let stop = Arc::new(AtomicBool::new(false));
        state.loading_accounts = !in_dock || matches!(work, Work::Accounts { add: false });
        self.job = Some(stop.clone());

        let cli = state.github_cli;
        let cancel = stop.clone();
        let task = cx.background_executor().spawn(async move {
            let (browse, credentials) = match work {
                Work::Accounts { add } => {
                    return login::github_accounts(add, &cancel).map(Finished::Accounts);
                }
                Work::Repositories(browse) => {
                    let credentials = if cli {
                        Some(
                            login::github_cli(&cancel)?
                                .ok_or("GitHub CLI is signed out. Reconnect to GitHub.")?,
                        )
                    } else {
                        None
                    };
                    (browse, credentials)
                }
            };
            let query = browse.query.clone();
            let cli = credentials.is_some();
            login::repositories(browse, credentials, &cancel).map(|(account, page)| {
                Finished::Repositories {
                    account,
                    cli,
                    page,
                    query,
                }
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                let Some(cancelled) = app.finish_job(&stop) else {
                    return;
                };
                if (in_dock && app.git_ui.dock != "provider")
                    || (!in_dock && !app.clone_dialog_open())
                {
                    return;
                }
                let state = if in_dock {
                    &mut app.clone_chooser.dock
                } else {
                    &mut app.clone_chooser.workspace
                };
                state.loading_accounts = false;
                app.message = match result {
                    _ if cancelled => {
                        if !in_dock {
                            state.failed = true;
                        }
                        "Cancelled".into()
                    }
                    Err(error) => {
                        state.failed = true;
                        error
                    }
                    Ok(Finished::Accounts(accounts)) => {
                        state.accounts = accounts;
                        if action == "Collection:another" && state.accounts.len() == 1 {
                            state.account = state.accounts.first().cloned();
                        }
                        if state.accounts.is_empty() || state.account.is_some() {
                            ""
                        } else {
                            "Choose a GitHub account"
                        }
                        .into()
                    }
                    Ok(Finished::Repositories {
                        account,
                        cli,
                        page,
                        query,
                    }) => {
                        let message = if page.entries.is_empty() {
                            if page.next {
                                "No matches on the scanned pages. Choose Next to continue."
                            } else {
                                "No repositories found"
                            }
                        } else if in_dock && !setup {
                            "Choose a repository"
                        } else {
                            ""
                        };
                        if state.gitlab == Some(false) {
                            app.clone_chooser.identity = Some(Ok((vec![account.clone()], cli)));
                        }
                        state.github_cli = cli;
                        state.account = Some(account);
                        state.page = Some(page);
                        state.query = query;
                        message.into()
                    }
                };
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    pub(super) fn clone_chooser_panel(&self, dock: bool, cx: &Context<Self>) -> Div {
        let setup = dock && self.git_ui.dock == "setup";
        let state = if dock {
            &self.clone_chooser.dock
        } else {
            &self.clone_chooser.workspace
        };
        let Some(gitlab) = state.gitlab else {
            return v_flex();
        };
        if state.failed
            && state.account.is_none()
            && let Some(Err(error)) = &self.clone_chooser.identity
            && !gitlab
        {
            return v_flex().gap_2().child(error.clone()).child(self.button(
                if setup {
                    "Dock:github"
                } else {
                    "Collection:github"
                },
                0,
                "Retry GitHub",
                false,
                cx,
            ));
        }
        if (dock && state.loading_accounts) || state.waiting_identity {
            return v_flex().child("Checking GitHub…");
        }
        let field = |index, editor: &Entity<InputState>| {
            self.accessibility
                .field(index, editor.read(cx).focus_handle(cx), "Workspace")
                .child(
                    Input::new(editor)
                        .disabled(self.job.is_some())
                        .when(index == 61 && !dock, |input| {
                            input.prefix(controls::icon("search")).cleanable(true)
                        }),
                )
        };
        let button =
            |action, index, label: &'static str| self.button(action, index, label, false, cx);
        let palette = theme::Palette::new(&self.data.preferences);
        let mut panel = v_flex().w_full().gap_2();
        if let Some(account) = &state.account {
            if !dock {
                let account_button = self
                    .button("Collection:options", 0, account.clone(), state.menu, cx)
                    .border_0()
                    .child(controls::icon("chevron-down").ml_2())
                    .when(state.menu, |d| {
                        let menu = chrome::popover_panel(&palette)
                            .w(rems(15.))
                            .p_1()
                            .child(
                                button(
                                    if gitlab {
                                        "Collection:gitlab"
                                    } else {
                                        "Collection:switch-account"
                                    },
                                    0,
                                    "Switch account",
                                )
                                .justify_start(),
                            )
                            .child(
                                button("Collection:disconnect", 0, "Disconnect from Insomnium")
                                    .justify_start(),
                            );
                        d.child(chrome::menu_anchor(menu, Corner::TopLeft))
                    });
                panel = panel.child(h_flex().child(account_button));
            } else {
                panel = panel.child(
                    h_flex()
                        .gap_2()
                        .child(controls::icon("check").text_color(palette.accent))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("Connected as {account}")),
                        )
                        .when(state.github_cli, |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(palette.muted)
                                    .child("GitHub CLI"),
                            )
                        })
                        .child(self.button(
                            "Collection:options",
                            0,
                            "Account options",
                            state.menu,
                            cx,
                        )),
                );
                if state.menu {
                    panel = panel.child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(button(
                                if gitlab {
                                    "Collection:gitlab"
                                } else {
                                    "Collection:switch-account"
                                },
                                0,
                                "Switch account",
                            ))
                            .child(button(
                                "Collection:disconnect",
                                0,
                                "Disconnect from Insomnium",
                            )),
                    );
                }
            }
        } else if setup {
            panel = panel.child(div().text_sm().child(if state.failed {
                "Could not verify GitHub access"
            } else if state.accounts.is_empty() {
                "Not connected"
            } else {
                "Choose an account to continue"
            }));
            return panel.child(
                button(
                    "Dock:github",
                    0,
                    if state.failed {
                        "Retry GitHub"
                    } else if state.accounts.is_empty() {
                        "Connect to GitHub"
                    } else {
                        "Choose GitHub account"
                    },
                )
                .w_full(),
            );
        } else {
            if gitlab {
                panel = panel
                    .child(field(62, &state.username))
                    .child(div().text_xs().child(
                    "GitLab requires a personal access token with read_api and repository access.",
                ));
            }
            panel = panel.child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .when(gitlab, |row| {
                        row.child(button("Collection:account", 0, "Use saved account"))
                    })
                    .children(state.accounts.iter().enumerate().map(|(index, account)| {
                        self.button(
                            "Collection:account",
                            index,
                            account.clone(),
                            state.account.as_ref() == Some(account),
                            cx,
                        )
                    }))
                    .child(button(
                        "Collection:another",
                        0,
                        if !state.accounts.is_empty() || state.account.is_some() {
                            "Use another account"
                        } else if dock {
                            if gitlab {
                                "Sign in with GitLab"
                            } else {
                                "Sign in with GitHub"
                            }
                        } else if gitlab {
                            "Connect to GitLab"
                        } else {
                            "Connect to GitHub"
                        },
                    )),
            );
        }
        if setup
            || (dock
                && !gitlab
                && state.account.is_some()
                && state.page.is_none()
                && !state.failed
                && self.job.is_none())
        {
            return panel.child(
                button(
                    if setup {
                        "Dock:github"
                    } else {
                        "Collection:search"
                    },
                    0,
                    "Choose repository",
                )
                .w_full()
                .justify_center(),
            );
        }
        if state.failed {
            panel = panel.child(h_flex().child(button(
                if state.account.is_some() {
                    "Collection:search"
                } else if gitlab {
                    "Collection:account"
                } else {
                    "Collection:github"
                },
                0,
                "Retry",
            )));
        }
        if let Some(page) = &state.page {
            let visible = state.visible(page, cx);
            let size = git_repos::PAGE_SIZE;
            panel = panel
                .when(!gitlab && visible.is_empty(), |d| {
                    d.child("No matching repositories")
                })
                .child(
                    h_flex()
                        .gap_1()
                        .child(div().flex_1().child(field(61, &state.search)))
                        .when(gitlab, |d| {
                            d.child(button("Collection:search", 0, "Search"))
                        }),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .when(page.number > 1, |row| {
                            row.child(button("Collection:page", 0, "Previous"))
                        })
                        .when(page.next || visible.len() > size, |row| {
                            row.child(button("Collection:page", 1, "Next"))
                        }),
                )
                .child(
                    self.accessibility
                        .pane(
                            v_flex().items_start().when(!dock, |list| {
                                list.border_1()
                                    .border_color(palette.divider)
                                    .rounded_md()
                                    .p_1()
                            }),
                            "clone-repositories",
                            cx,
                        )
                        .max_h(px(if self.git_ui.dock.is_empty() {
                            180.
                        } else {
                            175.
                        }))
                        .overflow_y_scroll()
                        .children(visible.into_iter().take(size).map(|(index, repo)| {
                            let title = if dock && repo.private {
                                format!("{} · Private", repo.name)
                            } else {
                                repo.name.clone()
                            };
                            self.button(
                                "Collection:repository",
                                index,
                                title,
                                state
                                    .chosen
                                    .as_ref()
                                    .is_some_and(|selection| selection.url == repo.url),
                                cx,
                            )
                            .w_full()
                            .justify_start()
                            .when(!dock, |d| d.border_0().min_w_0().truncate())
                            .when(repo.private, |d| {
                                d.child(controls::icon("lock").ml_auto().text_color(palette.muted))
                            })
                        })),
                );
        }
        panel.when_some(
            state.chosen.as_ref().filter(|_| dock),
            |panel, selection| {
                panel.child(
                    div()
                        .text_xs()
                        .child(format!("Selected repository · {}", selection.name)),
                )
            },
        )
    }
}

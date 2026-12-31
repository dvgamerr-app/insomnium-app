use super::*;
use crate::{git_ops::login, git_repos::Page};

pub(super) struct Picker {
    gitlab: Option<bool>,
    pub(super) loading_accounts: bool,
    accounts: Vec<String>,
    account: Option<String>,
    page: Option<Page>,
    query: String,
    chosen: Option<Selection>,
    search: Entity<InputState>,
    username: Entity<InputState>,
}
pub(super) struct State {
    pub(super) workspace: Picker,
    pub(super) dock: Picker,
    pub(super) git_url: Entity<InputState>,
    pub(super) workspace_folder: Entity<InputState>,
    pub(super) git_folder: Entity<InputState>,
    pub(super) workspace_name: Entity<InputState>,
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
            workspace: Picker::new(window, cx),
            dock: Picker::new(window, cx),
            git_url: Client::editor(25, "", "Repository URL", window, cx),
            workspace_folder: Client::editor(12, "", "Workspace folder", window, cx),
            git_folder: Client::editor(12, "", "Workspace folder", window, cx),
            workspace_name: Client::editor(64, "", "Workspace name", window, cx),
            workspace_search: Client::editor(65, "", "Find workspace", window, cx),
        }
    }
}
impl Picker {
    fn new(window: &mut Window, cx: &mut Context<Client>) -> Self {
        Self {
            gitlab: None,
            loading_accounts: false,
            accounts: Vec::new(),
            account: None,
            page: None,
            query: String::new(),
            chosen: None,
            search: Client::editor(61, "", "Search repositories", window, cx),
            username: Client::editor(62, "", "GitLab username (optional)", window, cx),
        }
    }

    pub(super) fn reset(&mut self, window: &mut Window, cx: &mut Context<Client>) {
        self.gitlab = None;
        self.loading_accounts = false;
        self.accounts.clear();
        self.account = None;
        self.page = None;
        self.query.clear();
        self.chosen = None;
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
        page: Page,
        query: String,
    },
}

impl Picker {
    pub(super) fn selected_account(&self, url: &str) -> Result<Option<String>, String> {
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
        Ok(Some(selected.account.clone()))
    }
    pub(super) fn provider(&self) -> Option<bool> {
        self.gitlab
    }
}
impl Client {
    pub(super) fn clone_chooser_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let in_dock = self.git_ui.dock == "provider";
        let (state, field) = if in_dock {
            (&mut self.clone_chooser.dock, &self.clone_chooser.git_url)
        } else {
            (&mut self.clone_chooser.workspace, &self.fields[25])
        };
        if matches!(action, "Collection:github" | "Collection:gitlab") {
            if self.git_ui.dock.is_empty() {
                self.collections.mode = "Workspace:clone";
            }
            state.reset(window, cx);
            state.gitlab = Some(action == "Collection:gitlab");
            field.update(cx, |input, cx| input.set_value("", window, cx));
            if state.gitlab == Some(true) {
                self.message.clear();
                state.username.read(cx).focus_handle(cx).focus(window);
                return Ok(());
            }
        }
        let gitlab = state.gitlab.ok_or("Choose GitHub or GitLab")?;
        let query = state.search.read(cx).value().trim().to_owned();
        if query.len() > 1024 {
            return Err("Repository search exceeds the size limit".into());
        }
        if action == "Collection:repository" {
            if query != state.query {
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
            self.message.clear();
            return Ok(());
        }

        let work = match action {
            "Collection:github" => Work::Accounts { add: false },
            "Collection:another" if !gitlab => Work::Accounts { add: true },
            "Collection:account" | "Collection:another" => {
                let user = if gitlab {
                    let user = state.username.read(cx).value().trim().to_owned();
                    if !user.is_empty() && !login::valid_account(&user) {
                        return Err("Enter a valid GitLab username".into());
                    }
                    (!user.is_empty()).then_some(user)
                } else {
                    Some(
                        state
                            .accounts
                            .get(index)
                            .cloned()
                            .ok_or("Refresh the account list")?,
                    )
                };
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
        if matches!(action, "Collection:account" | "Collection:another") {
            state.page = None;
            state.account = None;
            state.chosen = None;
            field.update(cx, |input, cx| input.set_value("", window, cx));
        }

        self.message = if matches!(action, "Collection:search" | "Collection:page") {
            "Searching repositories…"
        } else if action == "Collection:github" {
            "Checking for saved GitHub accounts…"
        } else {
            "Opening Git Credential Manager…"
        }
        .into();
        let stop = Arc::new(AtomicBool::new(false));
        state.loading_accounts = matches!(work, Work::Accounts { add: false });
        self.job = Some(stop.clone());
        let window = window.window_handle();

        let discovering = state.loading_accounts && !in_dock;
        let cancel = stop.clone();
        let task = cx.background_executor().spawn(async move {
            match work {
                Work::Accounts { add } => {
                    login::github_accounts(add, &cancel).map(Finished::Accounts)
                }
                Work::Repositories(browse) => {
                    let query = browse.query.clone();
                    login::repositories(browse, &cancel).map(|(account, page)| {
                        Finished::Repositories {
                            account,
                            page,
                            query,
                        }
                    })
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            if in_dock
                && action == "Collection:another"
                && matches!(&result,Ok(Finished::Accounts(accounts)) if accounts.len()==1)
            {
                let _ = window.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |app, cx| {
                        let Some(cancelled) = app.finish_job(&stop) else {
                            return;
                        };
                        if cancelled || app.git_ui.dock != "provider" {
                            app.message = "Cancelled".into();
                        } else if let Ok(Finished::Accounts(accounts)) = result {
                            app.clone_chooser.dock.accounts = accounts;
                            if let Err(error) =
                                app.clone_chooser_action("Collection:account", 0, window, cx)
                            {
                                app.message = error;
                            }
                        }
                        cx.notify();
                    });
                });
                return;
            }
            if discovering
                && matches!(&result, Ok(Finished::Accounts(accounts)) if accounts.is_empty())
            {
                let _ = window.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |app, cx| {
                        let Some(cancelled) = app.finish_job(&stop) else {
                            return;
                        };
                        app.clone_chooser.workspace.loading_accounts = false;
                        if cancelled {
                            app.message = "Cancelled".into();
                        } else if let Err(error) =
                            app.clone_chooser_action("Collection:another", 0, window, cx)
                        {
                            app.message = error;
                        }
                        cx.notify();
                    });
                });
                return;
            }
            let _ = this.update(cx, |app, cx| {
                let Some(cancelled) = app.finish_job(&stop) else {
                    return;
                };
                let state = if in_dock {
                    &mut app.clone_chooser.dock
                } else {
                    &mut app.clone_chooser.workspace
                };
                let cancelled = cancelled || (in_dock && app.git_ui.dock != "provider");
                state.loading_accounts = false;
                app.message = match result {
                    _ if cancelled => "Cancelled".into(),
                    Err(error) => error,
                    Ok(Finished::Accounts(accounts)) => {
                        state.accounts = accounts;
                        if state.accounts.is_empty() {
                            "No saved GitHub accounts"
                        } else {
                            "Choose a GitHub account"
                        }
                        .into()
                    }
                    Ok(Finished::Repositories {
                        account,
                        page,
                        query,
                    }) => {
                        let message = if page.entries.is_empty() {
                            if page.next {
                                "No matches on the scanned pages. Choose Next to continue."
                            } else {
                                "No repositories found"
                            }
                        } else {
                            "Choose a repository"
                        };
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

    pub(super) fn clone_chooser_panel(&self, cx: &Context<Self>) -> Div {
        let state = if self.git_ui.dock == "provider" {
            &self.clone_chooser.dock
        } else {
            &self.clone_chooser.workspace
        };
        let Some(gitlab) = state.gitlab else {
            return v_flex();
        };
        if state.loading_accounts {
            return v_flex();
        }
        let field = |index, editor: &Entity<InputState>| {
            self.accessibility
                .field(index, editor.read(cx).focus_handle(cx), "")
                .child(Input::new(editor).disabled(self.job.is_some()))
        };
        let button =
            |action, index, label: &'static str| self.button(action, index, label, false, cx);
        let mut panel = v_flex().w_full().gap_2();
        if gitlab {
            panel = panel.child(field(62, &state.username)).child(div().text_xs()
                .child("GitLab sign-in requires a personal access token with read_api and repository access."));
        }
        panel = panel.child(
            h_flex()
                .gap_1()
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
                    if state.accounts.is_empty() && state.account.is_none() {
                        if self.git_ui.dock.is_empty() {
                            "Sign in"
                        } else if gitlab {
                            "Sign in with GitLab"
                        } else {
                            "Sign in with GitHub"
                        }
                    } else {
                        "Use another account"
                    },
                )),
        );
        if let Some(page) = &state.page {
            panel = panel
                .child(
                    h_flex()
                        .gap_1()
                        .child(div().flex_1().child(field(61, &state.search)))
                        .child(button("Collection:search", 0, "Search")),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .when(page.number > 1, |row| {
                            row.child(button("Collection:page", 0, "Previous"))
                        })
                        .when(page.next, |row| {
                            row.child(button("Collection:page", 1, "Next"))
                        }),
                )
                .child(
                    v_flex()
                        .items_start()
                        .id("clone-repositories")
                        .max_h(px(if self.git_ui.dock.is_empty() {
                            260.
                        } else {
                            175.
                        }))
                        .overflow_y_scroll()
                        .children(page.entries.iter().enumerate().map(|(index, repo)| {
                            let title = if repo.private {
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
                        })),
                );
        }
        panel.when_some(state.chosen.as_ref(), |panel, selection| {
            panel.child(
                div()
                    .text_xs()
                    .child(format!("Selected repository · {}", selection.name)),
            )
        })
    }
}

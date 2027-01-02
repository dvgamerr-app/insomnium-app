use super::*;

pub(super) struct Probe {
    pub(super) identity: Option<String>,
    url: String,
    account: Option<git_ops::HostedAccount>,
    branches: Vec<String>,
    branch: usize,
}
impl Probe {
    pub(super) fn selected(&self) -> Option<&str> {
        self.branches.get(self.branch).map(String::as_str)
    }
}

impl Client {
    pub(super) fn close_git_dock(&mut self) {
        self.clone_chooser.dock.clear_repositories();
        self.git_ui.dock = "";
        self.git_ui.probe = None;
    }

    pub(super) fn git_dock_keys(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let action = match event.keystroke.key.as_str() {
            "escape" => "Dock:close",
            "enter"
                if event.keystroke.modifiers == Default::default()
                    && self
                        .clone_chooser
                        .git_url
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                    && self.git_ui.dock == "url" =>
            {
                "Dock:check"
            }
            _ => return false,
        };
        self.dispatch(action, 0, window, cx);
        true
    }

    fn check_repository(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let url = self
            .clone_chooser
            .git_url
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if url.is_empty() {
            return Err("Enter a repository URL first.".into());
        }
        let account = self.clone_chooser.dock.selected_account(&url)?;
        let identity = if git_ops::ssh_path(&url).is_some() {
            self.git_ui.draft_identity.clone()
        } else {
            None
        };
        self.git_ui.probe = None;
        self.message = "Checking repository…".into();
        let stop = Arc::new(AtomicBool::new(false));
        self.job = Some(stop.clone());
        let cancel = stop.clone();
        let task = cx.background_executor().spawn(async move {
            git_ops::probe_remote(identity.as_deref(), &url, account.as_ref(), &cancel).map(
                |branches| Probe {
                    identity,
                    url,
                    account,
                    branches,
                    branch: 0,
                },
            )
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                let Some(cancelled) = app.finish_job(&stop) else {
                    return;
                };
                match result {
                    _ if cancelled || app.git_ui.dock != "url" => {
                        app.message = "Check cancelled".into()
                    }
                    Err(error) => app.message = error,
                    Ok(probe) => {
                        app.git_ui.probe = Some(probe);
                        app.message.clear();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    pub(super) fn dock_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let page = self.git_ui.dock;
        if action == "Dock:close" {
            if matches!(page, "url" | "provider" | "connecting")
                && let Some(stop) = &self.job
            {
                stop.store(true, Ordering::Relaxed);
            }
            self.close_git_dock();
            return Ok(());
        }
        if !self.command_enabled(action, index) {
            return Err("Wait for the active operation.".into());
        }
        if action == "Dock:open" {
            self.ui.drawer = None;
            self.menu_open = false;
            if self.data.preferences.git_disconnected {
                return self.git_action("Git:reconnect", 0, window, cx);
            }
            if self.git_ui.branch.is_some() {
                self.git_ui.dock = "daily";
                self.git_refresh(cx);
                return Ok(());
            }
        }
        if matches!(action, "Dock:open" | "Dock:setup" | "Workspace:connect") {
            if self.collections.page.is_some()
                && !self.git_ui.settings
                && action != "Workspace:connect"
            {
                return Err("Finish the open workspace or collection form first.".into());
            }
            self.flush_collection(cx)?;
            self.collections.connect_root = self.workspace_root();
            self.git_ui.probe = None;
            self.clone_chooser.dock.reset(window, cx);
            for input in [&self.clone_chooser.git_folder, &self.clone_chooser.git_url] {
                input.update(cx, |f, cx| f.set_value("", window, cx));
            }
            self.git_ui.draft_identity = None;
            if action == "Workspace:connect" && self.git_ui.remote.is_some() {
                self.git_ui.dock = "url";
                self.git_ui.draft_identity = self.git_ui.ssh_identity.clone();
                let url = self
                    .git_ui
                    .repository
                    .as_deref()
                    .and_then(|s| {
                        s.strip_prefix("SSH ")
                            .or_else(|| s.strip_prefix("HTTPS "))
                            .or_else(|| s.strip_prefix("Local folder "))
                    })
                    .unwrap_or("")
                    .to_owned();
                self.clone_chooser
                    .git_url
                    .update(cx, |f, cx| f.set_value(url, window, cx));
                self.clone_chooser
                    .git_url
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window);
                return Ok(());
            }
            self.git_ui.dock = "setup";
            return self.clone_chooser_action("Collection:github", 0, window, cx);
        }
        if page.is_empty() {
            return Err("Open the Git menu first.".into());
        }
        match action {
            "Dock:back" => {
                self.git_ui.dock = "setup";
                self.git_ui.probe = None;
                self.message.clear();
                if self.clone_chooser.dock.provider() != Some(false) {
                    return self.clone_chooser_action("Collection:github", 0, window, cx);
                }
            }
            "Dock:github" => {
                self.git_ui.dock = "provider";
                if let Some(command) = self.clone_chooser.dock.github_setup_action() {
                    return self.clone_chooser_action(command, 0, window, cx);
                }
            }
            "Dock:gitlab" => {
                self.git_ui.dock = "provider";
                return self.clone_chooser_action("Collection:gitlab", 0, window, cx);
            }
            "Dock:agent" => {
                self.git_ui.probe = None;
                self.git_ui.draft_identity = None;
            }
            "Dock:key" => {
                let picker = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Choose SSH private key".into()),
                });
                self.dialog = true;
                let stop = Arc::new(AtomicBool::new(false));
                self.job = Some(stop.clone());
                cx.spawn(async move |this, cx| {
                    let result = picker
                        .await
                        .map_err(|_| "Key picker closed".to_owned())
                        .and_then(|r| r.map_err(|e| e.to_string()));
                    let _ = this.update(cx, |app, cx| {
                        if let Some(cancelled) = app.finish_job(&stop) {
                            app.dialog = false;
                            if !cancelled && app.git_ui.dock == "url" {
                                match result {
                                    Ok(Some(paths)) => {
                                        if let Some(path) = paths.first() {
                                            app.git_ui.probe = None;
                                            app.git_ui.draft_identity =
                                                Some(path.display().to_string());
                                        }
                                    }
                                    Ok(None) => {}
                                    Err(e) => app.message = e,
                                }
                            }
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            "Dock:url" => {
                self.git_ui.draft_identity = None;
                self.git_ui.probe = None;
                self.git_ui.dock = "url";
                self.message.clear();
                self.clone_chooser.dock.reset(window, cx);
                self.clone_chooser
                    .git_url
                    .update(cx, |f, cx| f.set_value("", window, cx));
                self.clone_chooser
                    .git_url
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window);
            }
            "Collection:repository" => {
                self.clone_chooser_action(action, index, window, cx)?;
                self.git_ui.dock = "url";
                return self.check_repository(cx);
            }
            a if a.starts_with("Collection:") => {
                if a == "Collection:switch-account" {
                    self.git_ui.dock = "provider";
                }
                return self.clone_chooser_action(action, index, window, cx);
            }
            "Dock:check" => return self.check_repository(cx),
            "Dock:recovery" => return self.git_action("Git:recovery", 0, window, cx),
            "Dock:recover-confirm" => return self.git_action("Git:recover-confirm", 0, window, cx),
            "Dock:branch" => self.git_ui.dock = if page == "choose" { "url" } else { "choose" },
            "Dock:select-branch" => {
                let p = self
                    .git_ui
                    .probe
                    .as_mut()
                    .ok_or("Check the repository again.")?;
                if index >= p.branches.len() {
                    return Err("Select an available branch.".into());
                }
                p.branch = index;
                self.git_ui.dock = "url";
            }
            "Dock:init" if self.workspace_root().is_none() && page != "folder" => {
                self.git_ui.dock = "folder"
            }
            "Dock:init" | "Dock:connect" => {
                let url = if action == "Dock:init" {
                    String::new()
                } else {
                    self.git_ui
                        .probe
                        .as_ref()
                        .filter(|p| p.url == self.clone_chooser.git_url.read(cx).value().trim())
                        .filter(|p| {
                            self.clone_chooser.dock.selected_account(&p.url).as_ref()
                                == Ok(&p.account)
                        })
                        .ok_or("Check this URL first.")?
                        .url
                        .clone()
                };
                if self.workspace_root().is_none()
                    && self
                        .clone_chooser
                        .git_folder
                        .read(cx)
                        .value()
                        .trim()
                        .is_empty()
                {
                    return Err("Choose an empty workspace folder.".into());
                }
                self.git_ui.dock = "connecting";
                if let Err(e) = self.connect_workspace(url, window, cx) {
                    self.git_ui.dock = page;
                    return Err(e);
                }
            }
            "Dock:branches" => {
                if page == "branches" {
                    self.git_ui.dock = "daily";
                } else {
                    self.git_run("Branches", git_ops::Action::Branches, window, cx)?;
                    self.git_ui.dock = "branches";
                }
            }
            "Dock:commit-options" => {
                self.git_ui.dock = if page == "commit-options" {
                    "daily"
                } else {
                    "commit-options"
                }
            }
            "Dock:refresh" | "Dock:checkout" | "Dock:commit" | "Dock:commit-push" | "Dock:push"
            | "Dock:pull" => {
                let command = match action {
                    "Dock:refresh" => "Git:refresh",
                    "Dock:checkout" => "Git:checkout",
                    "Dock:commit" => "Git:commit",
                    "Dock:commit-push" => "Git:commit-push",
                    "Dock:push" => "Git:push",
                    _ => "Git:pull",
                };
                self.git_action(command, index, window, cx)?;
                self.git_ui.dock = "daily";
            }
            "Dock:settings" | "Dock:sync" | "Dock:history" | "Dock:all" | "Dock:resolve"
            | "Dock:new-branch" | "Dock:diff" => {
                self.close_git_dock();
                if action == "Dock:settings" {
                    return self.navigate("Workspace:git", 0, window, cx);
                }
                if action == "Dock:sync" {
                    return self.navigate("Git:quick", 1, window, cx);
                }
                self.navigate("Git:toggle", 0, window, cx)?;
                self.git_ui.menu = "";
                self.git_ui.show_diff = false;
                let command = match action {
                    "Dock:history" => "Git:history",
                    "Dock:diff" => "Git:diff",
                    "Dock:new-branch" => "Git:branches",
                    _ => return Ok(()),
                };
                return self.git_action(command, index, window, cx);
            }
            _ => return Err("Unknown Git menu action".into()),
        }
        Ok(())
    }

    pub(super) fn git_dock(&self, cx: &Context<Self>) -> Option<Div> {
        let page = self.git_ui.dock;
        if page.is_empty() {
            return None;
        }
        let p = theme::Palette::new(&self.data.preferences);
        let button = |a, l: &'static str| self.button(a, 0, l, false, cx);
        let field = |i: usize, input: &Entity<InputState>| {
            self.accessibility
                .field(i, input.read(cx).focus_handle(cx), "Workspace")
                .child(Input::new(input).disabled(self.job.is_some()))
        };
        let folder = || {
            v_flex().gap_1().child("Local workspace folder").child(h_flex().gap_1().child(div().min_w_0().flex_1().child(field(12,&self.clone_chooser.git_folder))).child(button("Collection:browse","Browse"))).child(div().text_xs().text_color(p.secondary_text).child("Choose an empty folder. Public YAML will be copied here. Original files stay in place."))
        };
        let daily = matches!(page, "daily" | "branches" | "commit-options");
        let mut body = if daily {
            self.git_daily(cx)
        } else {
            let title = match page {
                "provider" if self.clone_chooser.dock.provider() == Some(true) => "GitLab",
                "provider" => "GitHub",
                "url" | "choose" => "Repository settings",
                "folder" => "Initialize Git",
                "connecting" => "Connecting…",
                _ => "Set up Git",
            };
            let mut body = v_flex().flex_none().w_full().gap_3().p_3().text_sm().child(
                h_flex()
                    .gap_1()
                    .when(page != "setup" && page != "connecting", |r| {
                        r.child(button("Dock:back", "Back"))
                    })
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(button("Dock:close", "Close")),
            );
            let name = self.data.workspace_name().to_owned();
            let count = self
                .collection_names()
                .len()
                .max(self.data.library.items.len());
            if page != "provider" {
                body = body.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .id("git-workspace-name")
                                .truncate()
                                .child(name.clone())
                                .tooltip(move |w, c| {
                                    gpui_component::tooltip::Tooltip::new(name.clone()).build(w, c)
                                }),
                        )
                        .child(div().text_xs().text_color(p.secondary_text).child(format!(
                            "{count} collection{} · {} request{}",
                            if count == 1 { "" } else { "s" },
                            self.data.requests.len(),
                            if self.data.requests.len() == 1 {
                                ""
                            } else {
                                "s"
                            }
                        ))),
                );
            }
            match page {
                "setup" => {
                    body = body.child(
                        v_flex()
                            .gap_2()
                            .border_b_1()
                            .border_color(p.divider)
                            .pb_3()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        gpui::svg()
                                            .path("icons/github.svg")
                                            .size(rems(1.))
                                            .text_color(p.text),
                                    )
                                    .child(div().font_weight(FontWeight::SEMIBOLD).child("GitHub")),
                            )
                            .child(self.clone_chooser_panel(true, cx)),
                    );
                    if self.git_ui.branch.is_none() {
                        body = body.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    button("Dock:init", "Initialize Git Repository")
                                        .w_full()
                                        .justify_center(),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.secondary_text)
                                        .child("Track changes locally on this device."),
                                ),
                        );
                    }
                    let mut links = v_flex().gap_1().border_t_1().border_color(p.divider).pt_2();
                    for (action, label) in [
                        ("Dock:gitlab", "Connect to GitLab"),
                        ("Dock:url", "Connect with Git URL"),
                    ] {
                        links = links.child(
                            button(action, label)
                                .w_full()
                                .border_0()
                                .justify_between()
                                .child(controls::icon("chevron-right")),
                        );
                    }
                    body.child(links)
                }
                "folder" => body.child(folder()).child(
                    button("Dock:init", "Initialize Git Repository")
                        .w_full()
                        .justify_center(),
                ),
                "provider" => body
                    .child(self.clone_chooser_panel(true, cx))
                    .child(button("Dock:url", "Use Git URL")),
                "url" | "choose" => {
                    body = body.child(
                        v_flex()
                            .gap_1()
                            .child("Remote URL · origin")
                            .child(field(25, &self.clone_chooser.git_url))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.muted)
                                    .child("SSH, HTTPS or an absolute local repository folder"),
                            ),
                    );
                    let url = self.clone_chooser.git_url.read(cx).value();
                    if git_ops::ssh_path(url.trim()).is_some() {
                        let key = self.git_ui.draft_identity.as_deref();
                        body = body
                            .child("Authentication method")
                            .child(
                                h_flex()
                                    .gap_1()
                                    .flex_wrap()
                                    .child(self.button(
                                        "Dock:agent",
                                        0,
                                        "System SSH Agent",
                                        key.is_none(),
                                        cx,
                                    ))
                                    .child(self.button(
                                        "Dock:key",
                                        0,
                                        "SSH Private Key…",
                                        key.is_some(),
                                        cx,
                                    )),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .whitespace_normal()
                                    .child(key.unwrap_or("Windows OpenSSH Agent").to_owned()),
                            )
                            .child(div().text_xs().text_color(p.muted).child(
                                "System OpenSSH · ~/.ssh/config · Requires a trusted host key",
                            ));
                    } else if url.trim().starts_with("https://") {
                        body = body.child("HTTPS / Access Token · Use Git Credential Manager. Keep tokens out of the URL.");
                    }
                    if let Some(probe) = self
                        .git_ui
                        .probe
                        .as_ref()
                        .filter(|p| p.url == self.clone_chooser.git_url.read(cx).value().trim())
                    {
                        body = body.child(
                            div()
                                .text_xs()
                                .text_color(p.accent)
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(controls::icon("check"))
                                .child("Repository accessible"),
                        );
                        if let Some(branch) = probe.selected() {
                            body = body.child("Remote branch").child(
                                self.button(
                                    "Dock:branch",
                                    0,
                                    branch.to_owned(),
                                    page == "choose",
                                    cx,
                                )
                                .w_full()
                                .justify_between()
                                .child(controls::icon("chevron-down")),
                            );
                            if page == "choose" {
                                body = body.child(
                                    v_flex()
                                        .id("git-remote-branches")
                                        .max_h(px(144.))
                                        .overflow_y_scroll()
                                        .children(probe.branches.iter().enumerate().map(
                                            |(i, b)| {
                                                self.button(
                                                    "Dock:select-branch",
                                                    i,
                                                    b.clone(),
                                                    i == probe.branch,
                                                    cx,
                                                )
                                                .flex_none()
                                                .w_full()
                                            },
                                        )),
                                );
                            }
                            body=body.child(div().text_xs().text_color(p.secondary_text).child("This repository has existing branches. Saving sets the upstream only. Review changes before syncing or pushing."));
                        } else {
                            body = body.child("No remote branches yet. Nothing will be pushed.");
                        }
                        if self.workspace_root().is_none() {
                            body = body.child(folder());
                        }
                        if self.git_ui.remote.is_some() {
                            body =
                                body.child("Saving replaces the origin remote for this workspace.");
                        }
                        body.child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(button("Dock:close", "Cancel"))
                                .child(button("Dock:connect", "Save settings")),
                        )
                    } else {
                        body.child(
                            button("Dock:check", "Test connection")
                                .w_full()
                                .justify_center(),
                        )
                    }
                }
                _ => body,
            }
        };
        if self.job.is_some()
            || !self.message.is_empty() && (!daily || self.git_ui.output == self.message)
        {
            body = body.child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .whitespace_normal()
                            .child(self.message.clone()),
                    )
                    .when(self.job.is_some(), |r| r.child(button("Cancel", "Cancel"))),
            );
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .child(div().absolute().inset_0().occlude().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|app, _, window, cx| app.dispatch("Dock:close", 0, window, cx)),
                ))
                .child(
                    v_flex()
                        .id("git-dock")
                        .absolute()
                        .left(px(8.))
                        .bottom(rems(2.75))
                        .w(px(360.))
                        .max_h(relative(0.82))
                        .overflow_y_scroll()
                        .occlude()
                        .bg(p.workspace)
                        .rounded_lg()
                        .border_1()
                        .border_color(p.divider)
                        .shadow_lg()
                        .child(body),
                ),
        )
    }
}

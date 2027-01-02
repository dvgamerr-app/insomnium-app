use super::*;

impl Client {
    pub(super) fn git_field(&self, i: usize, cx: &Context<Self>) -> Div {
        let field = &self.git_ui.fields[if i == 66 { 3 } else { i - 58 }];
        self.accessibility
            .field(i, field.read(cx).focus_handle(cx), "")
            .child(Input::new(field).disabled(self.job.is_some()))
    }

    fn git_conflicts(&self, cx: &Context<Self>) -> Div {
        let ui = &self.git_ui;
        let palette = theme::Palette::new(&self.data.preferences);
        let count = ui
            .changes
            .iter()
            .filter(|change| change.status == '!')
            .count();
        let version = |label: &str, active: bool| {
            div()
                .flex_1()
                .min_w(px(0.))
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(if active {
                    palette.primary
                } else {
                    palette.divider
                })
                .whitespace_normal()
                .child(label.to_owned())
        };
        let mut content =
            v_flex()
                .gap_3()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if count == 1 {
                            "Resolve 1 conflict".into()
                        } else {
                            format!("Resolve {count} conflicts")
                        }),
                );
        if let Some(batch) = &ui.conflict_batch {
            content = content
                .child("Choose which version to keep for all conflicting files.")
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child("Yours"))
                        .child(div().flex_1().child("Team")),
                );
            for (path, preview) in batch.entries() {
                content = content.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(path.to_owned()),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette.secondary_text)
                                .child(preview.summary.clone()),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_start()
                                .child(version(&preview.mine, ui.conflict_team == Some(false)))
                                .child(version(&preview.team, ui.conflict_team == Some(true))),
                        ),
                );
            }
        }
        if !ui.busy() {
            content = content.child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(self.button(
                        "Git:batch-advanced",
                        0,
                        "Advanced",
                        ui.conflict_advanced,
                        cx,
                    ))
                    .when(ui.conflict_batch.is_some(), |row| {
                        row.child(div().flex_1())
                            .child(self.button(
                                "Git:batch-side",
                                0,
                                "Mine",
                                ui.conflict_team == Some(false),
                                cx,
                            ))
                            .child(self.button(
                                "Git:batch-side",
                                1,
                                "Team",
                                ui.conflict_team == Some(true),
                                cx,
                            ))
                            .when(ui.conflict_team.is_some(), |row| {
                                row.child(self.button("Git:sync", 0, "Sync", false, cx))
                            })
                    }),
            );
        }
        if ui.conflict_advanced {
            for (i, change) in ui
                .changes
                .iter()
                .enumerate()
                .filter(|(_, c)| c.status == '!')
            {
                content = content.child(self.button("Git:diff", i, change.path.clone(), false, cx));
            }
            content = content.child(self.git_advanced(cx));
        }
        content
    }

    pub(super) fn git_footer(&self, cx: &Context<Self>) -> Div {
        let ui = &self.git_ui;
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs);
        let footer = h_flex()
            .flex_shrink()
            .min_w_0()
            .max_w(relative(0.65))
            .gap_1();
        let branch = ui.branch.as_deref().filter(|_| !prefs.git_disconnected);
        let Some(branch) = branch else {
            return footer.child(self.button(
                "Dock:open",
                0,
                if prefs.git_disconnected {
                    "Reconnect Git"
                } else {
                    "Set up Git"
                },
                !ui.dock.is_empty(),
                cx,
            ));
        };
        let (icon, label) = ui.sync_status();
        let (ahead, behind) = ui.tracking.unwrap_or_default();
        let show_counts = !ui.busy()
            && !ui.failed
            && !ui.offline
            && !ui.checking
            && !ui.merging
            && icon != Some("warning");
        let mut status = h_flex().gap_1();
        if show_counts && (!ui.changes.is_empty() || ahead > 0 || behind > 0) {
            if !ui.changes.is_empty() {
                status = status
                    .child(
                        div()
                            .size(rems(0.45))
                            .rounded_full()
                            .bg(palette.secondary_text),
                    )
                    .child(ui.changes.len().to_string());
            }
            for (name, count) in [("up", ahead), ("down", behind)] {
                if count > 0 {
                    status = status.child(controls::icon(name)).child(count.to_string());
                }
            }
        } else if show_counts && ui.remote.is_none() {
            status = status.child("Local");
        } else {
            status = status
                .when_some(icon, |d, name| d.child(controls::icon(name)))
                .when(!ui.busy() || ui.dock.is_empty(), |row| row.child(label));
        }
        footer.child(
            self.button("Dock:open", 0, branch.to_owned(), !ui.dock.is_empty(), cx)
                .min_w_0()
                .max_w(rems(30.))
                .child(
                    div()
                        .flex_none()
                        .ml_2()
                        .text_color(if icon == Some("warning") {
                            rgb(0xe68a32)
                        } else {
                            palette.secondary_text
                        })
                        .child(status),
                ),
        )
    }

    pub(super) fn git_recovery_prompt(&self, dock: bool, cx: &Context<Self>) -> Div {
        let ui = &self.git_ui;
        let panel = v_flex()
            .gap_2()
            .p_2()
            .rounded_md()
            .bg(theme::Palette::new(&self.data.preferences).workspace)
            .text_sm()
            .whitespace_normal();
        if let Some(preview) = &ui.recovery_preview {
            panel.child(preview.clone())
                .child("Acknowledging clears only the recovery record. Files, staging and commits stay unchanged.")
                .child(self.button(if dock { "Dock:recover-confirm" } else { "Git:recover-confirm" }, 0, "Acknowledge recovery", false, cx))
        } else {
            panel
                .child("Git was interrupted. Review the operation before committing or syncing.")
                .child(self.button(
                    if dock {
                        "Dock:recovery"
                    } else {
                        "Git:recovery"
                    },
                    0,
                    "Review recovery",
                    false,
                    cx,
                ))
        }
    }

    pub(super) fn git_overlay(&self, cx: &Context<Self>) -> Div {
        let ui = &self.git_ui;
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs);
        let row = || h_flex().gap_2().w_full().flex_wrap();
        let key = |a, l: &'static str| self.button(a, 0, l, false, cx);
        let title = |text: String| {
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(text)
        };
        let rule = || div().h(px(1.)).w_full().flex_none().bg(palette.divider);
        let quick_sync = ui.quick_sync && ui.busy();
        let branches = ui.menu == "Git:branches";
        let conflicts = ui.changes.iter().any(|change| change.status == '!');
        let name = self.data.workspace_name();
        let heading = if ui.settings {
            format!("Source Control · {name}")
        } else if branches {
            format!("Branches · {name}")
        } else {
            "Sync Changes".to_owned()
        };
        let mut body = v_flex().w_full().flex_none().gap_3().p_5();
        if !ui.show_diff {
            body = body.child(v_flex().gap_1().child(title(heading)).when(
                !ui.settings && !branches,
                |column| {
                    column.child(
                        div()
                            .text_sm()
                            .text_color(palette.secondary_text)
                            .child(name.clone()),
                    )
                },
            ));
        }
        if ui.busy() {
            body = body.child(
                row()
                    .justify_between()
                    .child(self.message.clone())
                    .child(key("Cancel", "Cancel")),
            );
        } else if !ui.output.is_empty()
            && !branches
            && (ui.settings
                || !ui.offline
                || ui.menu == "Git:advanced"
                || ui.menu == "Git:recovery")
        {
            body = body.child(
                div()
                    .id("sync-report")
                    .max_h(rems(7.))
                    .overflow_y_scroll()
                    .text_sm()
                    .whitespace_normal()
                    .text_color(palette.secondary_text)
                    .child(ui.output.clone()),
            );
        }
        if ui.recovery_pending && !ui.busy() && !ui.show_diff && !prefs.git_disconnected {
            body = body.child(self.git_recovery_prompt(false, cx));
        }
        if ui.menu == "Git:history" && !ui.busy() {
            body = body.child(
                row()
                    .when(ui.history_page > 0, |d| {
                        d.child(self.button("Git:history", ui.history_page - 1, "Newer", false, cx))
                    })
                    .child(format!("Page {}", ui.history_page + 1))
                    .when(ui.history_more, |d| {
                        d.child(self.button("Git:history", ui.history_page + 1, "Older", false, cx))
                    }),
            );
        }
        if quick_sync {
            // Keep the one-click sync focused on progress and cancellation.
        } else if ui.show_diff {
            body = body.child(self.sync_diff(cx));
        } else if conflicts && !ui.settings && !branches {
            body = body.child(self.git_conflicts(cx));
        } else if ui.settings {
            body = body
                .child(self.workspace_sections(true, cx))
                .child(self.git_connection(cx))
                .child(rule());
            if prefs.git_disconnected {
                body = body
                    .child(
                        "Git is disconnected on this device. Your files and history are unchanged.",
                    )
                    .child(key("Git:reconnect", "Reconnect Git"));
            } else if ui.branch.is_none() {
                body = body
                    .child("Connect this workspace to share all its collections.")
                    .child(row().child(key("Workspace:connect", "Set up Git")));
            } else {
                body = body
                    .when(ui.remote.is_none(), |d| {
                        d.child("Versions are saved on this device.")
                            .child(key("Workspace:connect", "Set up team sync"))
                    })
                    .child(self.repository_actions(cx))
                    .child(rule())
                    .child(self.git_advanced(cx));
            }
        } else if branches {
            body = body
                .child(key("Git:advanced", "Back to advanced"))
                .child(self.git_field(59, cx))
                .child(key("Git:new-branch", "Create branch"))
                .child(rule());
            for (i, branch) in ui.branches.iter().enumerate() {
                let label = branch
                    .strip_prefix("refs/heads/")
                    .or_else(|| branch.strip_prefix("refs/remotes/"))
                    .unwrap_or(branch);
                let active = branch.strip_prefix("refs/heads/") == ui.branch.as_deref();
                body = body.child(
                    row()
                        .child(
                            self.button("Git:checkout", i, label.to_owned(), active, cx)
                                .flex_1(),
                        )
                        .when(!active, |d| {
                            d.child(self.button(
                                "Git:merge",
                                i,
                                format!("Merge {label}"),
                                false,
                                cx,
                            ))
                        }),
                );
            }
            if !ui.output.starts_with("refs/") && !ui.output.is_empty() {
                body = body.child(ui.output.clone());
            }
        } else {
            body = body
                .child(
                    row()
                        .justify_between()
                        .child(
                            div()
                                .flex_1()
                                .text_color(palette.secondary_text)
                                .child(if ui.offline {
                                    "Team sync is offline. Your work is on this device. Try Sync now when you’re connected."
                                } else if ui.checking {
                                    "Checking for team updates…"
                                } else if ui.failed && ui.remote.is_some() {
                                    "Team sync needs attention. Review the details and try again."
                                } else if ui.remote.is_none() {
                                    "Versions are saved on this device."
                                } else {
                                    "Share your changes and bring in team updates."
                                }),
                        )
                        .child(key("Git:settings", "Workspace Git")),
                )
                .child(rule());
            if !ui.checking
                && ui.changes.is_empty()
                && ui.outgoing.is_empty()
                && ui.incoming.is_empty()
                && !ui.merging
            {
                body = body.child("No changes to review.");
            }
            if !ui.changes.is_empty() {
                body = body.child(self.button(
                    "Git:changes",
                    0,
                    format!(
                        "{} Your changes ({})",
                        if ui.changes_collapsed {
                            "Collapsed"
                        } else {
                            "Expanded"
                        },
                        ui.changes.len()
                    ),
                    false,
                    cx,
                ));
                if !ui.changes_collapsed {
                    body = body.child(self.git_rows("Git:diff", &ui.changes, cx));
                }
            }
            if !ui.outgoing.is_empty() {
                body = body
                    .child(div().child(format!("Ready to share ({})", ui.outgoing.len())))
                    .child(self.git_rows("Git:outgoing", &ui.outgoing, cx));
            }
            if !ui.incoming.is_empty() {
                body = body.child(rule()).child(self.button(
                    "Git:team",
                    0,
                    format!(
                        "{} Team changes ({})",
                        if ui.team_collapsed {
                            "Collapsed"
                        } else {
                            "Expanded"
                        },
                        ui.incoming.len()
                    ),
                    false,
                    cx,
                ));
                if !ui.team_collapsed {
                    body = body.child(self.git_rows("Git:incoming", &ui.incoming, cx));
                }
            }
            let can_save = !ui.changes.is_empty() || ui.merging;
            if can_save || ui.menu == "Git:advanced" {
                body = body
                    .child(rule())
                    .when(!prefs.git_no_message, |d| {
                        d.child(key(
                            "Git:edit-message",
                            if ui.edit_message {
                                "Hide message"
                            } else {
                                "Edit message"
                            },
                        ))
                    })
                    .when(prefs.git_no_message || ui.edit_message, |d| {
                        d.child("Version message").child(self.git_field(60, cx))
                    });
            }
            let last = prefs
                .git_last_sync
                .filter(|_| ui.remote.is_some())
                .map(|t| {
                    let elapsed = (time::OffsetDateTime::now_utc().unix_timestamp().max(0) as u64)
                        .saturating_sub(t)
                        / 60;
                    match elapsed {
                        0 => "Synced just now".into(),
                        1..=59 => format!("Last synced {elapsed} min ago"),
                        _ => format!("Last synced {} h ago", elapsed / 60),
                    }
                })
                .unwrap_or_default();
            let label = if ui.remote.is_none() {
                "Save version"
            } else {
                "Sync now"
            };
            let branch = ui.branch.as_deref().unwrap_or("Unknown branch");
            let direction = if ui.remote.is_some() {
                format!(
                    "{branch} · This device to Team ({} ready to share) · Team to This device ({} incoming)",
                    ui.outgoing.len(),
                    ui.incoming.len(),
                )
            } else {
                format!("{branch} · Save version history on this device")
            };
            body = body.child(
                row()
                    .flex_wrap()
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap_1()
                            .text_xs()
                            .text_color(palette.secondary_text)
                            .child(direction)
                            .when(!last.is_empty(), |d| d.child(last)),
                    )
                    .when(can_save || ui.remote.is_some(), |r| {
                        r.child(key("Git:sync", label))
                    }),
            );
            body = body.child(self.git_advanced(cx));
        }
        div()
            .size_full()
            .min_h_0()
            .bg(palette.editor)
            .text_color(palette.text)
            .child(
                self.accessibility
                    .pane(
                        v_flex().size_full(),
                        if ui.settings {
                            "workspace-settings"
                        } else {
                            "sync-changes"
                        },
                        cx,
                    )
                    .overflow_y_scroll()
                    .child(body.max_w(if ui.show_diff || conflicts {
                        px(1160.)
                    } else {
                        px(800.)
                    })),
            )
    }

    fn git_rows(
        &self,
        action: &'static str,
        changes: &[git_ops::Change],
        cx: &Context<Self>,
    ) -> Div {
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs);
        let mut rows = v_flex().gap_1();
        let mut group = String::new();
        let slot = match action {
            "Git:diff" => 0,
            "Git:incoming" => 1,
            _ => 2,
        };
        let pages = changes.len().div_ceil(50);
        let page = self.git_ui.pages[slot].min(pages.saturating_sub(1));
        if pages > 1 {
            rows = rows.child(
                h_flex()
                    .gap_2()
                    .child(format!("Page {} of {pages}", page + 1))
                    .when(page > 0, |d| {
                        d.child(self.button("Git:previous", slot, "Previous", false, cx))
                    })
                    .when(page + 1 < pages, |d| {
                        d.child(self.button("Git:next", slot, "Next", false, cx))
                    }),
            );
        }
        for (i, c) in changes.iter().enumerate().skip(page * 50).take(50) {
            let (folder, file) = c.path.split_once('/').unwrap_or(("Workspace", &c.path));
            if group != folder {
                group = folder.to_owned();
                rows = rows.child(
                    h_flex()
                        .gap_2()
                        .pt_1()
                        .text_color(palette.secondary_text)
                        .child(controls::icon("folder"))
                        .child(group.clone()),
                );
            }
            let req = self.workspace_request(&c.path);
            let label = req
                .map(|r| format!("{}   {}", r.method, r.name))
                .unwrap_or_else(|| match file {
                    "collection.yaml" => "Collection details".into(),
                    "workspace.yaml" => "Workspace details".into(),
                    _ => file.trim_end_matches(".yaml").replace('-', " "),
                });
            let (status, color) = match git_ui::display_status(c.status) {
                'A' => ("Added", "GET"),
                'D' => ("Deleted", "DELETE"),
                '!' => ("Conflict", "DELETE"),
                _ => ("Edited", "POST"),
            };
            rows = rows.child(
                h_flex()
                    .gap_1()
                    .pl_3()
                    .when(
                        self.git_ui.menu == "Git:advanced"
                            && action == "Git:diff"
                            && c.status != '!',
                        |row| {
                            let checked = self.git_ui.checked.contains(&c.path);
                            row.child(self.button(
                                "Git:check",
                                i,
                                if checked { "Selected" } else { "Select" },
                                checked,
                                cx,
                            ))
                        },
                    )
                    .child(
                        self.button(action, i, label, false, cx)
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .justify_between()
                            .h_8()
                            .child(
                                div()
                                    .text_color(theme::method(color, prefs.light))
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(status)
                                    .child(controls::icon("chevron-right")),
                            ),
                    ),
            );
        }
        rows
    }
    fn git_connection(&self, cx: &Context<Self>) -> Div {
        let ui = &self.git_ui;
        let state = if self.data.preferences.git_disconnected {
            "Disconnected"
        } else {
            ui.connection_state()
        };
        let mut body = v_flex().gap_2();
        if let Some(repository) = ui.repository.as_deref() {
            let label = if let Some(path) = repository.strip_prefix("Local folder ") {
                std::path::Path::new(path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            } else {
                repository
                    .trim_start_matches("HTTPS https://")
                    .trim_start_matches("SSH ")
                    .trim_end_matches(".git")
                    .to_owned()
            };
            body = body.child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(if repository.starts_with("SSH ") {
                        div().whitespace_normal().child(label)
                    } else {
                        div().child(self.button("Git:open-repo", 0, label, false, cx))
                    })
                    .child(state),
            );
        } else {
            body = body.child(state);
        }
        body.child(
            h_flex()
                .gap_3()
                .flex_wrap()
                .child(format!(
                    "Current branch · {}",
                    ui.branch.as_deref().unwrap_or("—")
                ))
                .child(format!("Remote · {}", ui.remote.as_deref().unwrap_or("—"))),
        )
    }

    fn repository_actions(&self, cx: &Context<Self>) -> Div {
        let ui = &self.git_ui;
        let key = |a, l: &'static str| self.button(a, 0, l, false, cx);
        let metric = |name: &'static str, count: Option<usize>, hint: &'static str| {
            v_flex()
                .flex_1()
                .min_w(rems(8.))
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(theme::Palette::new(&self.data.preferences).workspace)
                .child(name)
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(count.map_or_else(|| "—".to_owned(), |n| n.to_string())),
                )
                .child(div().text_xs().child(hint))
        };
        let mut body = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(metric(
                        "Incoming",
                        ui.tracking.map(|v| v.1),
                        "Commits behind",
                    ))
                    .child(metric(
                        "Outgoing",
                        ui.tracking.map(|v| v.0),
                        "Commits ahead",
                    ))
                    .child(metric(
                        "Local changes",
                        Some(ui.changes.len()),
                        "Changed files",
                    )),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .when(ui.remote.is_some(), |d| {
                        d.child(key("Git:pull", "Pull"))
                            .child(key("Git:push", "Push"))
                            .child(key("Git:fetch", "Fetch"))
                    })
                    .child(key("Git:refresh", "Refresh"))
                    .child(key("Git:branches", "Branches")),
            )
            .child(format!("Changes · {} files", ui.changes.len()));
        if ui.merging || ui.changes.iter().any(|c| c.status == '!') {
            body = body.child(key("Git:toggle", "Review merge conflicts"));
        } else if ui.changes.is_empty() {
            body = body.child("No local changes");
        } else {
            body = body
                .child(self.git_rows("Git:diff", &ui.changes, cx))
                .child(self.git_field(60, cx))
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(key("Git:suggest", "Suggest message"))
                        .child(key("Git:commit", "Commit changes")),
                );
        }
        body = body.child(
            h_flex()
                .gap_2()
                .child("Recent commits")
                .child(key("Git:history", "View history")),
        );
        if let Some(recent) = &ui.recent {
            body = body.child(div().text_sm().whitespace_normal().child(match recent {
                Ok(text) if text.is_empty() => "No commits yet".to_owned(),
                Ok(text) | Err(text) => text.clone(),
            }));
        }
        body
    }

    fn git_advanced(&self, cx: &Context<Self>) -> Div {
        let ui = &self.git_ui;
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs);
        let row = || h_flex().gap_2().w_full().flex_wrap();
        let key = |a, l: &'static str| self.button(a, 0, l, false, cx);
        let expanded = matches!(
            ui.menu,
            "Git:advanced" | "Git:history" | "Git:recovery" | "Git:account" | "Git:disconnect"
        ) && !(ui.settings && ui.menu == "Git:history");
        let mut body = v_flex().gap_2().child(key(
            "Git:advanced",
            if ui.conflict_advanced && !ui.settings {
                if expanded {
                    "Back to conflicts"
                } else {
                    "Git commands"
                }
            } else if expanded {
                if ui.settings {
                    "Hide repository settings"
                } else {
                    "Back to sync changes"
                }
            } else {
                if ui.settings {
                    "Repository settings"
                } else {
                    "Advanced"
                }
            },
        ));
        if !expanded {
            return body;
        }
        if !ui.settings
            && let Some(branch) = &ui.branch
        {
            body = body.child(
                row()
                    .child(div().flex_1().child("Branch"))
                    .child(self.button("Git:branches", 1, branch.to_owned(), false, cx)),
            );
        }
        if ui.settings {
            let root = ui.root.as_deref().unwrap_or_default();
            body = body
                .when(ui.remote.is_some(), |d| {
                    let auth = match ui.repository.as_deref() {
                        Some(s) if s.starts_with("SSH ") && ui.ssh_identity.is_some() => {
                            "SSH Private Key"
                        }
                        Some(s) if s.starts_with("SSH ") => "System SSH Agent · Windows OpenSSH",
                        Some(s) if s.starts_with("HTTPS ") && ui.account.is_some() => {
                            "HTTPS / Access Token · Configured account"
                        }
                        Some(s) if s.starts_with("HTTPS ") => {
                            "HTTPS / Access Token · Git credentials"
                        }
                        Some(_) => "Local folder",
                        None => "Unavailable",
                    };
                    d.child(format!("Authentication method · {auth}"))
                        .when_some(ui.ssh_identity.clone(), |d, path| d.child(path))
                        .child(key("Workspace:connect", "Edit remote and authentication"))
                })
                .when(
                    ui.repository
                        .as_deref()
                        .is_some_and(|url| url.starts_with("HTTPS ")),
                    |d| {
                        d.child(key("Git:account", "Change account")).when(
                            ui.menu == "Git:account",
                            |d| {
                                d.child(self.git_field(66, cx))
                                    .child(key("Git:account-save", "Save account"))
                            },
                        )
                    },
                )
                .child("Local folder")
                .child(
                    row()
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .child(root.strip_prefix(r"\\?\").unwrap_or(root).to_owned()),
                        )
                        .child(key("Git:open-folder", "Open")),
                );
            for (action, label, on) in [
                (
                    "Git:auto-check",
                    "Check for team updates",
                    !prefs.git_no_check,
                ),
                (
                    "Git:auto-message",
                    "Suggest a version message",
                    !prefs.git_no_message,
                ),
            ] {
                body = body.child(
                    self.button(action, 0, label, false, cx)
                        .w_full()
                        .justify_between()
                        .h_9()
                        .child(
                            h_flex()
                                .rounded_full()
                                .w_9()
                                .h_5()
                                .px_1()
                                .bg(if on { palette.primary } else { palette.muted })
                                .when(on, |r| r.justify_end())
                                .child(div().size_3().bg(rgb(0xffffff)).rounded_full()),
                        ),
                );
            }
        }
        if !ui.settings {
            body = body.child(self.git_field(58, cx)).child(
                row()
                    .child(key("Git:refresh", "Refresh"))
                    .child(key("Git:pull", "Pull"))
                    .child(key("Git:push", "Push"))
                    .child(key("Git:fetch", "Fetch"))
                    .child(key("Git:history", "History"))
                    .child(key("Git:remotes", "Remotes"))
                    .when(!ui.recovery_pending, |d| {
                        d.child(key("Git:recovery", "Recovery"))
                    }),
            );
            body = body.child(
                row()
                    .when(ui.merging, |r| {
                        r.child(key("Git:finish-merge", "Finish merge"))
                    })
                    .when(!ui.merging, |r| {
                        r.child(key("Git:commit", "Commit"))
                            .child(key("Git:commit-selected", "Commit Selected"))
                            .child(key("Git:commit-push", "Commit & Push"))
                            .child(key("Git:amend", "Amend"))
                    }),
            );
            body = body.child(key(
                "Git:recent",
                if ui.recent_expanded {
                    "Expanded Recent commits"
                } else {
                    "Collapsed Recent commits"
                },
            ));
            if ui.recent_expanded
                && let Some(recent) = &ui.recent
            {
                let text = match recent {
                    Ok(text) if text.is_empty() => "No commits yet",
                    Ok(text) | Err(text) => text.as_str(),
                };
                body = body.child(div().text_xs().whitespace_normal().child(text.to_owned()));
            }
        } else {
            body = body.child(
                div()
                    .pt_3()
                    .text_color(theme::method("DELETE", prefs.light))
                    .child("Danger Zone"),
            );
            body = if ui.menu == "Git:disconnect" {
                body.child("Stop Git sync on this device? Files, history and remote settings will be kept.")
                    .child(
                        row()
                            .child(key("Git:disconnect", "Keep connected"))
                            .child(key("Git:disconnect-confirm", "Disconnect Git")),
                    )
            } else {
                body.child(
                    key("Git:disconnect", "Disconnect Git…")
                        .text_color(theme::method("DELETE", prefs.light)),
                )
            };
        }
        body
    }
}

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
        let label = ui.sync_label();
        let status = if ui.busy()
            || ui.failed
            || ui.offline
            || ui.checking
            || ui.merging
            || label.starts_with('⚠')
        {
            label.clone()
        } else {
            let (ahead, behind) = ui.tracking.unwrap_or_default();
            let mut s = String::new();
            if !ui.changes.is_empty() {
                s.push_str(&format!("● {}  ", ui.changes.len()));
            }
            if ahead > 0 {
                s.push_str(&format!("↑{ahead}  "));
            }
            if behind > 0 {
                s.push_str(&format!("↓{behind}"));
            }
            if s.is_empty() {
                if ui.remote.is_none() {
                    "Local".into()
                } else {
                    label.clone()
                }
            } else {
                s
            }
        };
        let hint = format!("{branch} · {label}");
        footer.child(
            self.button("Dock:open", 0, branch.to_owned(), !ui.dock.is_empty(), cx)
                .min_w_0()
                .max_w(rems(30.))
                .child(
                    div()
                        .flex_none()
                        .ml_2()
                        .text_color(if label.starts_with('⚠') {
                            rgb(0xe68a32)
                        } else {
                            palette.secondary_text
                        })
                        .child(status),
                )
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(hint.clone()).build(window, cx)
                }),
        )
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
            format!("Workspace Git · {name}")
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
            && (!ui.offline || ui.menu == "Git:advanced" || ui.menu == "Git:recovery")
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
        if quick_sync {
            // Keep the one-click sync focused on progress and cancellation.
        } else if ui.show_diff {
            body = body.child(self.sync_diff(cx));
        } else if conflicts && !ui.settings && !branches {
            body = body.child(self.git_conflicts(cx));
        } else if ui.settings {
            body = body
                .child(row().child(key("Workspace:menu", "Back to Workspaces")))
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
                        if ui.changes_collapsed { "▸" } else { "▾" },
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
                        if ui.team_collapsed { "▸" } else { "▾" },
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
                    "{branch} · This device → Team ({} ready to share) · Team → This device ({} incoming)",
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
                                if checked {
                                    "☑ Selected"
                                } else {
                                    "☐ Select"
                                },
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
                                    .child(format!("{status}  ›")),
                            ),
                    ),
            );
        }
        rows
    }
    fn git_connection(&self, cx: &Context<Self>) -> Div {
        let ui = &self.git_ui;
        let mut body = v_flex().gap_2().child(format!(
            "Branch · {}",
            ui.branch.as_deref().unwrap_or("Unavailable")
        ));
        if let Some(repository) = ui.repository.as_deref() {
            let (label, account) = if let Some(path) = repository.strip_prefix("Local folder ") {
                let name = std::path::Path::new(path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("Local folder");
                (name.to_owned(), "Local folder, no sign-in")
            } else {
                let label = repository
                    .strip_prefix("HTTPS ")
                    .and_then(|url| url::Url::parse(url).ok())
                    .and_then(|url| {
                        let host = url.host_str()?;
                        let path = url.path().trim_matches('/');
                        let path = path.strip_suffix(".git").unwrap_or(path);
                        Some(if path.is_empty() {
                            host.to_owned()
                        } else {
                            format!("{host}/{path}")
                        })
                    })
                    .unwrap_or_else(|| "Team repository".to_owned());
                (
                    label,
                    if ui.account.is_some() {
                        "Configured (hidden)"
                    } else {
                        "Managed by Git"
                    },
                )
            };
            body = body
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child("Repository")
                        .child(self.button("Git:open-repo", 0, label, false, cx)),
                )
                .child(format!("Account · {account}"));
        } else {
            body = body
                .child(if ui.remote.is_some() {
                    "Repository · Details unavailable"
                } else if ui.branch.is_some() {
                    "Repository · Local version history"
                } else {
                    "Repository · No connection details"
                })
                .child("Account · No account shown");
        }
        body.when(ui.offline, |d| {
            d.child("Offline. Your work is saved on this device.")
        })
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
        );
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
                    "Back to workspace Git"
                } else {
                    "Back to sync changes"
                }
            } else {
                "Advanced"
            },
        ));
        if !expanded {
            return body;
        }
        if let Some(branch) = &ui.branch {
            body = body.child(
                row()
                    .child(div().flex_1().child("Branch"))
                    .child(self.button("Git:branches", 1, format!("⑂ {branch} ▾"), false, cx)),
            );
        }
        if ui.settings {
            let root = ui.root.as_deref().unwrap_or_default();
            body = body
                .when(ui.remote.is_some(), |d| {
                    d.child(key("Workspace:connect", "Set remote"))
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
        body = body.child(self.git_field(58, cx)).child(
            row()
                .child(key("Git:refresh", "Refresh"))
                .child(key("Git:pull", "Pull"))
                .child(key("Git:push", "Push"))
                .child(key("Git:fetch", "Fetch"))
                .child(key("Git:history", "History"))
                .child(key("Git:remotes", "Remotes"))
                .child(key("Git:recovery", "Recovery"))
                .when(ui.menu == "Git:recovery" && !ui.output.is_empty(), |d| {
                    d.child(key("Git:recover-confirm", "Acknowledge recovery"))
                }),
        );
        if !ui.settings {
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
        }
        body = body.child(key(
            "Git:recent",
            if ui.recent_expanded {
                "▾ Recent commits"
            } else {
                "▸ Recent commits"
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
        if ui.settings {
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

use super::*;
use gpui_component::tooltip::Tooltip;

impl Client {
    pub(super) fn git_daily(&self, cx: &Context<Self>) -> Div {
        const CHANGE_LIMIT: usize = 50;
        let ui = &self.git_ui;
        let total = ui.changes.len();
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs);
        let button = |action, label: &'static str| self.button(action, 0, label, false, cx);
        let icon_button = |action, glyph, hint: &'static str| {
            button(action, glyph)
                .size(rems(1.75))
                .border_0()
                .bg(transparent_black())
                .tooltip(move |window, cx| Tooltip::new(hint).build(window, cx))
        };
        let branch = ui.branch.as_deref().unwrap_or("Branch unavailable");
        let branch_hint = format!("Switch branch · {branch}");
        let branches_open = ui.dock == "branches";
        let commit_options_open = ui.dock == "commit-options";
        let conflict_count = ui
            .changes
            .iter()
            .filter(|change| change.status == '!')
            .count();
        let transfer_label = |verb: &str, ahead: bool| {
            ui.tracking.map_or_else(
                || verb.to_owned(),
                |(a, b)| format!("{verb} ({})", if ahead { a } else { b }),
            )
        };
        let repository = ui.repository.as_deref().unwrap_or(if ui.remote.is_some() {
            "Team repository"
        } else {
            "Local repository"
        });
        let repository = repository
            .strip_prefix("HTTPS ")
            .unwrap_or(repository)
            .to_owned();
        let repository = if let Some(upstream) = &ui.upstream {
            format!("{upstream} · {repository}")
        } else {
            repository
        };
        let repo_hint = repository.clone();

        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .flex_none()
            .gap_2()
            .p_3()
            .text_sm()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        self.button("Dock:branches", 0, branch.to_owned(), branches_open, cx)
                            .max_w(px(216.))
                            .min_w_0()
                            .overflow_hidden()
                            .child(controls::icon("chevron-down").ml_2())
                            .tooltip(move |window, cx| {
                                Tooltip::new(branch_hint.clone()).build(window, cx)
                            }),
                    )
                    .child(div().flex_1())
                    .child(icon_button("Dock:refresh", "↻", "Refresh Git status"))
                    .child(icon_button("Dock:settings", "⚙", "Workspace Git settings"))
                    .child(icon_button("Dock:close", "×", "Close Workspace Git")),
            )
            .child(
                div()
                    .id("daily-repository")
                    .truncate()
                    .text_xs()
                    .text_color(palette.muted)
                    .child(repository)
                    .tooltip(move |window, cx| Tooltip::new(repo_hint.clone()).build(window, cx)),
            );

        if branches_open {
            let mut branches = v_flex()
                .id("daily-branches")
                .max_h(px(144.))
                .overflow_y_scroll()
                .gap_1();
            for (index, reference) in ui.branches.iter().enumerate().take(50) {
                let local = reference.strip_prefix("refs/heads/");
                let label = local
                    .or_else(|| reference.strip_prefix("refs/remotes/"))
                    .unwrap_or(reference);
                let current = local.is_some() && local == ui.branch.as_deref();
                let hint = label.to_owned();
                branches = branches.child(
                    self.button("Dock:checkout", index, label.to_owned(), current, cx)
                        .w_full()
                        .min_w_0()
                        .justify_start()
                        .overflow_hidden()
                        .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx)),
                );
            }
            body = body.child(
                v_flex()
                    .gap_2()
                    .rounded_md()
                    .border_1()
                    .border_color(palette.divider)
                    .p_2()
                    .when(!ui.branches.is_empty(), |panel| panel.child(branches))
                    .when(ui.branches.is_empty() && !ui.busy(), |panel| {
                        panel.child(
                            div()
                                .text_color(palette.muted)
                                .child("No branches available"),
                        )
                    })
                    .child(button("Dock:new-branch", "Manage branches…")),
            );
        }

        if ui.busy() || ui.checking || ui.offline || ui.failed {
            let status = if ui.busy() {
                "Working…"
            } else if ui.checking {
                "Checking for updates…"
            } else if ui.offline {
                "Offline · You can still commit locally."
            } else {
                "Git needs attention. Open changes for details."
            };
            body = body.child(
                div()
                    .text_xs()
                    .text_color(palette.secondary_text)
                    .child(status),
            );
        }

        let mut changes = v_flex()
            .id("daily-changes")
            .max_h(px(160.))
            .overflow_y_scroll();
        for (index, change) in ui.changes.iter().enumerate().take(CHANGE_LIMIT) {
            let name = self.workspace_request(&change.path).map_or_else(
                || match change.path.rsplit('/').next().unwrap_or(&change.path) {
                    "collection.yaml" => "Collection details".into(),
                    "workspace.yaml" => "Workspace details".into(),
                    file => file.trim_end_matches(".yaml").replace('-', " "),
                },
                |request| format!("{}   {}", request.request_badge(), request.name),
            );
            let (status, description, color) = match git_ui::display_status(change.status) {
                'A' => ("A", "Added", "GET"),
                'D' => ("D", "Deleted", "DELETE"),
                '!' => ("!", "Conflict", "DELETE"),
                _ => ("M", "Modified", "POST"),
            };
            let hint = format!("{description} · {}", change.path);
            changes = changes.child(
                self.button("Dock:diff", index, name, false, cx)
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .justify_between()
                    .overflow_hidden()
                    .border_0()
                    .bg(transparent_black())
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::method(color, prefs.light))
                            .child(status),
                    )
                    .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx)),
            );
        }
        body =
            body.child(div().pt_1().font_weight(FontWeight::SEMIBOLD).child(
                if total > CHANGE_LIMIT {
                    format!("Changes · Showing {CHANGE_LIMIT} of {total}")
                } else {
                    format!("Changes ({total})")
                },
            ))
            .when(ui.changes.is_empty(), |body| {
                body.child(
                    div()
                        .text_color(palette.muted)
                        .child("No uncommitted changes"),
                )
            })
            .when(!ui.changes.is_empty(), |body| body.child(changes));

        if conflict_count > 0 {
            let label = if conflict_count == 1 {
                "Resolve 1 conflict".into()
            } else {
                format!("Resolve {conflict_count} conflicts")
            };
            body = body.child(self.button("Dock:resolve", 0, label, false, cx));
        } else if ui.merging {
            body = body.child(button("Dock:resolve", "Finish merge"));
        } else if !ui.changes.is_empty() && ui.fields.len() > 2 {
            body = body
                .child(self.git_field(60, cx))
                .child(
                    h_flex()
                        .child(
                            self.button(
                                "Dock:commit",
                                0,
                                format!("Commit all ({total})"),
                                false,
                                cx,
                            )
                            .flex_1()
                            .rounded_tr(px(0.))
                            .rounded_br(px(0.)),
                        )
                        .when(ui.remote.is_some(), |row| {
                            row.child(
                                icon_button("Dock:commit-options", "⌄", "Commit options")
                                    .bg(if commit_options_open {
                                        palette.selected
                                    } else {
                                        palette.sidebar
                                    })
                                    .border_1()
                                    .border_color(palette.divider)
                                    .rounded_tl(px(0.))
                                    .rounded_bl(px(0.)),
                            )
                        }),
                )
                .when(commit_options_open && ui.remote.is_some(), |body| {
                    body.child(self.button(
                        "Dock:commit-push",
                        0,
                        format!("Commit all ({total}) & Push"),
                        false,
                        cx,
                    ))
                });
        }

        body.child(
            h_flex()
                .pt_1()
                .gap_1()
                .flex_wrap()
                .when(ui.remote.is_some(), |row| {
                    row.child(self.button("Dock:push", 0, transfer_label("Push", true), false, cx))
                        .child(self.button(
                            "Dock:pull",
                            0,
                            transfer_label("Pull", false),
                            false,
                            cx,
                        ))
                })
                .when(ui.remote.is_none(), |row| {
                    row.child(button("Dock:setup", "Set up team sync"))
                })
                .when(
                    ui.remote.is_some()
                        && !ui.visible
                        && self.collections.page.is_none()
                        && !ui.merging
                        && conflict_count == 0,
                    |row| row.child(button("Dock:sync", "Sync now")),
                )
                .child(button("Dock:history", "History"))
                .child(button("Dock:all", "View all changes")),
        )
    }
}

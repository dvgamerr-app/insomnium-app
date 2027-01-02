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
        let icon_button = |action, hint: &'static str| {
            button(action, hint)
                .size(rems(1.75))
                .border_0()
                .bg(transparent_black())
        };
        let branch = ui.branch.as_deref().unwrap_or("Branch unavailable");
        let branches_open = ui.dock == "branches";
        let commit_options_open = ui.dock == "commit-options";
        let conflict_count = ui
            .changes
            .iter()
            .filter(|change| change.status == '!')
            .count();
        let transfer_label =
            |verb: &str, ahead: bool| match ui.tracking.map(|(a, b)| if ahead { a } else { b }) {
                Some(count) if count > 0 => format!("{verb} ({count})"),
                _ => verb.to_owned(),
            };
        let repository = ui.repository.as_deref().unwrap_or(if ui.remote.is_some() {
            "Team repository"
        } else {
            "Only on this device"
        });
        let repo_hint = match &ui.upstream {
            Some(upstream) => format!("{upstream} · {repository}"),
            None => repository.to_owned(),
        };
        let repository = repository
            .strip_prefix("HTTPS https://")
            .or_else(|| repository.strip_prefix("SSH git@"))
            .unwrap_or(repository)
            .to_owned();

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
                            .child(controls::icon("chevron-down").ml_2()),
                    )
                    .child(div().flex_1())
                    .child(icon_button("Dock:refresh", "Refresh Git status"))
                    .child(icon_button("Dock:settings", "Workspace Git settings"))
                    .child(icon_button("Dock:close", "Close")),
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
                branches = branches.child(
                    self.button("Dock:checkout", index, label.to_owned(), current, cx)
                        .w_full()
                        .min_w_0()
                        .justify_start()
                        .overflow_hidden(),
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

        if ui.recovery_pending && !ui.busy() {
            body = body.child(self.git_recovery_prompt(true, cx));
        } else if !ui.busy()
            && (ui.checking
                || ui.offline
                || (ui.failed && (ui.output.is_empty() || ui.output != self.message)))
        {
            let status = if ui.checking {
                "Checking for updates…"
            } else if ui.offline {
                "Offline · You can still save versions on this device."
            } else {
                if ui.output.is_empty() {
                    "Check repository settings and refresh."
                } else {
                    &ui.output
                }
            };
            body = body.child(
                div()
                    .text_xs()
                    .text_color(palette.secondary_text)
                    .child(status.to_owned()),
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
            let (status, color) = match git_ui::display_status(change.status) {
                'A' => ("Added", "GET"),
                'D' => ("Deleted", "DELETE"),
                '!' => ("Conflict", "DELETE"),
                _ => ("Edited", "POST"),
            };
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
                    ),
            );
        }
        body =
            body.child(div().pt_1().font_weight(FontWeight::SEMIBOLD).child(
                if total > CHANGE_LIMIT {
                    format!("Your changes · Showing {CHANGE_LIMIT} of {total}")
                } else if total == 0 {
                    "No changes to save".into()
                } else {
                    format!("Your changes ({total})")
                },
            ))
            .when(!ui.changes.is_empty(), |body| body.child(changes));

        if ui.recovery_pending {
            return body;
        }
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
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.secondary_text)
                        .child("What changed?"),
                )
                .child(self.git_field(60, cx))
                .child(
                    h_flex()
                        .child(
                            self.button(
                                "Dock:commit",
                                0,
                                format!("Save version on this device ({total})"),
                                false,
                                cx,
                            )
                            .flex_1()
                            .rounded_tr(px(0.))
                            .rounded_br(px(0.)),
                        )
                        .when(ui.remote.is_some(), |row| {
                            row.child(
                                icon_button("Dock:commit-options", "More save options")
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
                        format!("Save and share ({total})"),
                        false,
                        cx,
                    ))
                });
        }

        body.child(
            h_flex()
                .border_t_1()
                .border_color(palette.divider)
                .pt_2()
                .gap_1()
                .flex_wrap()
                .when(ui.remote.is_some(), |row| {
                    row.child(self.button(
                        "Dock:push",
                        0,
                        transfer_label("Share saved versions", true),
                        false,
                        cx,
                    ))
                    .child(self.button(
                        "Dock:pull",
                        0,
                        transfer_label("Get updates", false),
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
                ),
        )
        .child(
            h_flex()
                .gap_1()
                .flex_wrap()
                .child(
                    button("Dock:history", "Version history")
                        .border_0()
                        .bg(transparent_black()),
                )
                .child(
                    button("Dock:all", "View all changes")
                        .border_0()
                        .bg(transparent_black()),
                ),
        )
    }
}

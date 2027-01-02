use super::*;
use crate::api_diff::{Diff, Field, TABS, YAML, short};
use crate::git_ops::Action;

fn title(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(text.into())
}

fn code(text: &str) -> Div {
    div()
        .min_w_0()
        .whitespace_normal()
        .font_family("Consolas")
        .child(short(text))
}

fn panel(palette: &theme::Palette) -> Div {
    v_flex()
        .min_w_0()
        .gap_2()
        .border_1()
        .border_color(palette.divider)
        .rounded_md()
        .p_3()
}

fn excerpt(text: &str, max_lines: usize) -> Div {
    v_flex()
        .min_w_0()
        .text_sm()
        .children(text.lines().take(max_lines).map(code))
        .when(text.lines().nth(max_lines).is_some(), |d| {
            d.child(format!("Preview limited to {max_lines} lines"))
        })
        .when(text.lines().take(max_lines).any(long_line), |d| {
            d.child("Long lines are shortened in this preview")
        })
}

fn long_line(text: &str) -> bool {
    text.chars().nth(8192).is_some()
}

fn version_label(theirs: bool, text: &str) -> &'static str {
    match (theirs, text.is_empty()) {
        (false, false) => "Yours",
        (true, false) => "Team",
        (false, true) => "Yours · Delete file",
        (true, true) => "Team · Delete file",
    }
}

fn change_label(status: char) -> &'static str {
    match status {
        '?' | 'A' => "Added",
        'D' => "Deleted",
        'R' => "Renamed",
        _ => "Modified",
    }
}

fn query_rows(request: Option<&Request>) -> Option<Vec<(&str, String)>> {
    let Some(request) = request else {
        return Some(Vec::new());
    };
    request
        .rows(RowKind::Query)
        .ok()?
        .into_iter()
        .map(|(enabled, raw)| {
            let delimiter = crate::model::query_delimiter(raw, &['=']).ok()?;
            let (key, value) = delimiter.map_or((raw, ""), |i| (&raw[..i], &raw[i + 1..]));
            Some((
                key,
                if enabled {
                    value.to_owned()
                } else {
                    format!("{value} (disabled)")
                },
            ))
        })
        .collect()
}

fn query_table(diff: &Diff, palette: &theme::Palette, light: bool) -> Option<(Div, bool)> {
    let before = query_rows(diff.before_request.as_ref())?;
    let after = query_rows(diff.after_request.as_ref())?;
    let removed_color = theme::method("DELETE", light);
    let added_color = theme::method("GET", light);
    let mut table = v_flex()
        .border_1()
        .border_color(palette.divider)
        .rounded_md()
        .child(h_flex().bg(palette.sidebar).children(
            ["Key", "Before", "After"].map(|text| title(text).flex_1().min_w_0().px_3().py_2()),
        ));
    let row = |key: &str, before: Option<&str>, after: Option<&str>| {
        h_flex()
            .items_start()
            .border_t_1()
            .border_color(palette.divider)
            .child(code(key).flex_1().px_3().py_2())
            .child(
                code(&before.map_or_else(|| "—".into(), |value| format!("− {value}")))
                    .flex_1()
                    .px_3()
                    .py_2()
                    .border_l_1()
                    .border_color(palette.divider)
                    .text_color(removed_color),
            )
            .child(
                code(&after.map_or_else(|| "—".into(), |value| format!("+ {value}")))
                    .flex_1()
                    .px_3()
                    .py_2()
                    .border_l_1()
                    .border_color(palette.divider)
                    .text_color(added_color),
            )
    };
    let differing = (0..before.len().max(after.len())).filter_map(|i| {
        let left = before.get(i);
        let right = after.get(i);
        (left != right).then_some((left, right))
    });
    if differing.clone().next().is_none() {
        return None;
    }
    for (left, right) in differing.clone().take(200) {
        match (left, right) {
            (Some((a, x)), Some((b, y))) if a == b => {
                table = table.child(row(a, Some(x), Some(y)));
            }
            _ => {
                if let Some((key, value)) = left {
                    table = table.child(row(key, Some(value), None));
                }
                if let Some((key, value)) = right {
                    table = table.child(row(key, None, Some(value)));
                }
            }
        }
    }
    let limited = differing.clone().nth(200).is_some()
        || differing.take(200).any(|(left, right)| {
            left.into_iter()
                .chain(right)
                .any(|(key, value)| long_line(key) || long_line(value))
        });
    Some((
        v_flex()
            .gap_2()
            .child(title("Query parameters"))
            .child(table),
        limited,
    ))
}

impl Client {
    pub(super) fn sync_diff(&self, cx: &Context<Self>) -> Div {
        let ui = &self.git_ui;
        let preferences = &self.data.preferences;
        let palette = theme::Palette::new(preferences);
        let path = ui.path.as_deref().unwrap_or_default();
        let close = self.button("Git:close-diff", 0, "Close", false, cx);
        let content = v_flex().w_full().gap_4().p_6();
        let Some(diff) = &ui.diff else {
            return content
                .child(
                    h_flex()
                        .justify_between()
                        .child(title(short(path)))
                        .child(close),
                )
                .child(if ui.busy() {
                    "Reading diff…".to_owned()
                } else {
                    ui.output.clone()
                });
        };
        let request = diff.after_request.as_ref().or(diff.before_request.as_ref());
        let workspace_name = self.data.workspace_name();
        let workspace = workspace_name.as_str();
        let breadcrumb = match request {
            Some(request) => {
                let folder = path.split_once('/').map_or("", |(folder, _)| folder);
                [workspace, folder, &request.folder]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" / ")
            }
            None => format!("{workspace} / {path}"),
        };
        if diff.conflict {
            return content.child(self.sync_conflict(diff, path, breadcrumb, close, &palette, cx));
        }
        let visible = |tab| diff.section_visible(tab, ui.diff_show_all);
        let tab = if visible(ui.diff_tab) {
            ui.diff_tab
        } else {
            (0..TABS.len()).find(|&tab| visible(tab)).unwrap_or(YAML)
        };
        let status = ui
            .changes
            .iter()
            .find(|change| change.path == path)
            .map(|change| change.status);
        content
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        self.button("Git:close-diff", 1, "Back to sync", false, cx)
                            .text_color(palette.accent),
                    )
                    .child(close),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .text_xl()
                            .when_some(request, |row, request| {
                                row.child(
                                    title(request.method.clone()).text_color(theme::method(
                                        &request.method,
                                        preferences.light,
                                    )),
                                )
                            })
                            .child(
                                title(request.map_or_else(|| short(path), |r| r.name.clone()))
                                    .flex_1(),
                            )
                            .when_some(status.filter(|_| !ui.revision), |row, status| {
                                let amber = theme::method("POST", preferences.light);
                                row.child(
                                    div()
                                        .rounded_md()
                                        .px_2()
                                        .py_1()
                                        .text_xs()
                                        .text_color(amber)
                                        .bg(amber.opacity(0.13))
                                        .child(change_label(status)),
                                )
                            }),
                    )
                    .child(div().text_color(palette.muted).text_sm().child(breadcrumb)),
            )
            .child(
                panel(&palette)
                    .child(title("What changed"))
                    .child(diff.summary())
                    .when(diff.semantic(), |d| {
                        d.child(h_flex().child(self.button(
                            "Git:diff-all",
                            0,
                            if ui.diff_show_all {
                                "Show changed sections"
                            } else {
                                "Show all sections"
                            },
                            false,
                            cx,
                        )))
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .border_b_1()
                    .border_color(palette.divider)
                    .children(TABS.iter().enumerate().filter_map(|(i, label)| {
                        visible(i).then(|| {
                            self.button("Git:diff-tab", i, *label, tab == i, cx).when(
                                tab == i,
                                |button| {
                                    button
                                        .rounded_none()
                                        .bg(palette.editor)
                                        .border_b_2()
                                        .border_color(palette.accent)
                                },
                            )
                        })
                    })),
            )
            .child(self.sync_diff_section(diff, tab, &palette, cx))
            .when(!ui.revision, |d| {
                d.child(
                    h_flex()
                        .gap_2()
                        .justify_between()
                        .flex_wrap()
                        .child(
                            self.button("Git:review-discard", 0, "Discard changes…", false, cx)
                                .text_color(theme::method("DELETE", preferences.light)),
                        )
                        .child(
                            self.button("Git:close-diff", 2, "Done", true, cx)
                                .bg(palette.primary)
                                .text_color(rgb(0xffffff)),
                        ),
                )
                .when(
                    ui.discard
                        .as_ref()
                        .is_some_and(|(pending, _)| pending == path),
                    |d| {
                        d.child(
                            panel(&palette)
                                .child(title(format!("Discard changes to {path}?")))
                                .child("This replaces the reviewed local changes.")
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(self.button(
                                            "Git:review-keep",
                                            0,
                                            "Keep changes",
                                            false,
                                            cx,
                                        ))
                                        .child(self.button(
                                            "Git:review-discard-confirm",
                                            0,
                                            "Discard changes",
                                            true,
                                            cx,
                                        )),
                                ),
                        )
                    },
                )
            })
            .when(ui.revision, |d| {
                d.child(
                    h_flex().justify_end().child(
                        self.button("Git:close-diff", 2, "Done", true, cx)
                            .bg(palette.primary)
                            .text_color(rgb(0xffffff)),
                    ),
                )
            })
    }

    fn sync_diff_section(
        &self,
        diff: &Diff,
        tab: usize,
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Div {
        if tab == YAML {
            return h_flex()
                .gap_3()
                .items_start()
                .child(
                    panel(palette)
                        .flex_1()
                        .child(title("Before"))
                        .child(excerpt(&diff.before, 4000)),
                )
                .child(
                    panel(palette)
                        .flex_1()
                        .child(title("After"))
                        .child(excerpt(&diff.after, 4000)),
                );
        }
        let light = self.data.preferences.light;
        let mut content = v_flex().gap_4();
        let query = (tab == 1 && diff.request)
            .then(|| query_table(diff, palette, light))
            .flatten();
        if let Some((table, limited)) = query {
            return content.child(table).when(limited, |d| {
                d.child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child("Preview limited to 200 changed positions and shortened long lines.")
                        .child(self.button("Git:diff-tab", YAML, "Review YAML", false, cx)),
                )
            });
        }
        let fields = diff.fields.iter().filter(|field| field.tab == tab);
        if fields.clone().next().is_none() {
            return content.child(
                div()
                    .text_color(palette.muted)
                    .child("No changes in this section"),
            );
        }
        let shade = |text: &str, theirs| {
            let color = theme::method(if theirs { "GET" } else { "DELETE" }, light);
            h_flex()
                .gap_3()
                .items_start()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(color.opacity(0.18))
                .bg(color.opacity(0.10))
                .child(
                    div()
                        .text_color(color)
                        .child(if theirs { "+" } else { "−" }),
                )
                .child(excerpt(text, 200).flex_1())
        };
        let mut limited = fields.clone().nth(4000).is_some();
        for field in fields.take(4000) {
            let name = if field.name.eq_ignore_ascii_case("url") {
                "URL"
            } else {
                &field.name
            };
            let before = field.text(false);
            let after = field.text(true);
            limited |= [&before, &after].into_iter().any(|text| {
                text.lines().nth(200).is_some()
                    || text.lines().any(|line| {
                        long_line(line) || line == "Preview limited to 200 changed lines"
                    })
            });
            content = content.child(
                v_flex()
                    .gap_1()
                    .child(title(short(name)))
                    .child(shade(&before, false))
                    .child(shade(&after, true)),
            );
        }
        content.when(limited, |d| {
            d.child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child("This section has a shortened preview.")
                    .child(self.button("Git:diff-tab", YAML, "Review YAML", false, cx)),
            )
        })
    }

    fn conflict_preview(&self, text: &str, max_lines: usize, palette: &theme::Palette) -> Div {
        let light = self.data.preferences.light;
        if let Ok(request) = collection::parse_request(text.as_bytes(), "", "") {
            let mut url = request.url;
            if !request.query.is_empty() {
                url.push(if url.contains('?') { '&' } else { '?' });
                url.push_str(&request.query);
            }
            return h_flex()
                .gap_3()
                .items_start()
                .border_1()
                .border_color(palette.divider)
                .p_2()
                .rounded_md()
                .child(
                    title(request.method.clone()).text_color(theme::method(&request.method, light)),
                )
                .child(code(&url).text_sm().flex_1());
        }
        if text.is_empty() {
            div().text_color(palette.muted).child("File deleted")
        } else {
            panel(palette).child(excerpt(text, max_lines))
        }
    }

    fn conflict_choices(
        &self,
        field: Option<(usize, &Field)>,
        diff: &Diff,
        raw: bool,
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Div {
        let action = if field.is_some() {
            "Git:review-field"
        } else {
            "Git:review-all"
        };
        h_flex()
            .items_start()
            .gap_3()
            .children([false, true].map(|theirs| {
                let (text, selected, index) = match field {
                    Some((i, field)) => (
                        field.text(theirs),
                        field.theirs == Some(theirs),
                        i * 2 + usize::from(theirs),
                    ),
                    None => (
                        if theirs { &diff.after } else { &diff.before }.clone(),
                        self.git_ui.review_whole == Some(theirs),
                        usize::from(theirs),
                    ),
                };
                let label = if field.is_some() {
                    if theirs {
                        "Team version"
                    } else {
                        "Your version"
                    }
                } else {
                    version_label(theirs, &text)
                };
                let summary = if field.is_some() {
                    if text.is_empty() {
                        div().text_color(palette.muted).child("Empty value")
                    } else {
                        excerpt(&text, 200)
                    }
                } else if raw && !text.is_empty() {
                    excerpt(&text, 4000)
                } else {
                    v_flex()
                        .gap_2()
                        .child(self.conflict_preview(&text, 4, palette))
                        .when(!text.is_empty(), |d| {
                            d.children(
                                diff.fields
                                    .iter()
                                    .filter(|field| {
                                        !diff.request
                                            || !matches!(field.name.as_str(), "url" | "method")
                                    })
                                    .take(4)
                                    .map(|field| {
                                        v_flex()
                                            .gap_1()
                                            .child(title(short(&field.name)))
                                            .child(excerpt(&field.text(theirs), 4))
                                    }),
                            )
                        })
                };
                panel(palette)
                    .flex_1()
                    .when(selected, |d| {
                        d.border_color(palette.accent).bg(palette.selected)
                    })
                    .when(field.is_none(), |d| d.child(title(label)))
                    .when(self.git_ui.review_manual.is_none(), |d| {
                        let label = if field.is_some() {
                            label
                        } else if theirs {
                            "Use all team"
                        } else {
                            "Use all mine"
                        };
                        d.child(
                            self.button(action, index, label, selected, cx)
                                .w_full()
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                    })
                    .child(summary)
            }))
    }

    fn sync_conflict(
        &self,
        diff: &Diff,
        path: &str,
        mut breadcrumb: String,
        close: Stateful<Div>,
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Div {
        let ui = &self.git_ui;
        let conflicts = ui.changes.iter().filter(|change| change.status == '!');
        let count = conflicts.clone().count();
        let current = conflicts
            .clone()
            .position(|change| change.path == path)
            .map_or(1, |i| i + 1);
        if let Some(request) = diff.after_request.as_ref().or(diff.before_request.as_ref()) {
            breadcrumb.push_str(" / ");
            breadcrumb.push_str(&request.name);
        }
        let manual = ui.review_manual.as_ref();
        let use_yaml = !diff.semantic() || ui.diff_tab == YAML;
        let pending = diff
            .fields
            .iter()
            .filter(|field| field.theirs.is_none())
            .count();
        let unresolved = if manual.is_some() || ui.review_whole.is_some() {
            0
        } else if diff.semantic() {
            pending
        } else {
            1
        };
        let result = if ui.review_advanced || ui.review_whole.is_some() {
            Self::review_result(ui, diff)
        } else {
            Err("Choose a version".into())
        };
        let mut content = v_flex()
            .gap_4()
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .text_2xl()
                            .text_color(theme::method("POST", self.data.preferences.light))
                            .child(controls::icon("warning")),
                    )
                    .child(title("Resolve conflict").text_2xl())
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(palette.muted)
                            .child(format!("{current} of {}", count.max(current))),
                    )
                    .when(count > 1, |row| {
                        row.child(self.button(
                            "Git:close-diff",
                            1,
                            "Back to conflict list",
                            false,
                            cx,
                        ))
                    })
                    .child(close),
            )
            .child(div().text_sm().text_color(palette.muted).child(breadcrumb))
            .child(
                div()
                    .text_sm()
                    .text_color(palette.secondary_text)
                    .child(format!("{path} · {unresolved} choices remaining")),
            )
            .child(diff.summary())
            .child(self.conflict_choices(None, diff, ui.review_advanced && use_yaml, palette, cx))
            .child(h_flex().child(self.button(
                "Git:review-advanced",
                0,
                if ui.review_advanced {
                    "Hide advanced options"
                } else {
                    "Advanced options"
                },
                false,
                cx,
            )));
        if ui.review_advanced && !use_yaml && manual.is_none() {
            for (tab, label) in TABS.iter().enumerate() {
                if diff.fields.iter().filter(|f| f.tab == tab).take(2).count() == 2 {
                    content = content.child(
                        h_flex()
                            .gap_2()
                            .child(format!("All {label} fields"))
                            .child(self.button(
                                "Git:review-section",
                                tab * 2,
                                "Use Yours",
                                false,
                                cx,
                            ))
                            .child(self.button(
                                "Git:review-section",
                                tab * 2 + 1,
                                "Use Team",
                                false,
                                cx,
                            )),
                    );
                }
            }
            content = content
                .children(
                    diff.fields
                        .iter()
                        .enumerate()
                        .filter(|(_, field)| field.theirs.is_none())
                        .chain(
                            diff.fields
                                .iter()
                                .enumerate()
                                .filter(|(_, field)| field.theirs.is_some()),
                        )
                        .take(200)
                        .map(|(i, field)| {
                            let name = if field.name.eq_ignore_ascii_case("url") {
                                "URL"
                            } else {
                                &field.name
                            };
                            v_flex()
                                .gap_2()
                                .child(title(if field.theirs.is_none() {
                                    format!("Choose a version for {name}")
                                } else {
                                    short(name)
                                }))
                                .child(self.conflict_choices(
                                    Some((i, field)),
                                    diff,
                                    false,
                                    palette,
                                    cx,
                                ))
                        }),
                )
                .when(diff.fields.len() > 200, |d| {
                    d.child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child("Showing up to 200 fields.")
                            .child(self.button(
                                "Git:review-version-mode",
                                1,
                                "Review YAML",
                                false,
                                cx,
                            )),
                    )
                });
        }
        content
            .when(ui.review_advanced, |d| {
                d.child(
                    v_flex()
                        .gap_2()
                        .border_t_1()
                        .border_color(palette.divider)
                        .pt_3()
                        .child(
                            h_flex()
                                .justify_between()
                                .gap_2()
                                .flex_wrap()
                                .child(title("Result preview").text_lg())
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .when(diff.semantic(), |d| {
                                            d.child(self.button(
                                                "Git:review-version-mode",
                                                0,
                                                if use_yaml {
                                                    "Review fields"
                                                } else {
                                                    "Review YAML"
                                                },
                                                false,
                                                cx,
                                            ))
                                        })
                                        .child(
                                            self.button(
                                                "Git:review-manual",
                                                0,
                                                if manual.is_some() {
                                                    "Use selections"
                                                } else {
                                                    "Edit manually"
                                                },
                                                false,
                                                cx,
                                            )
                                            .text_color(palette.accent),
                                        ),
                                ),
                        )
                        .when_some(manual, |d, editor| {
                            d.child(
                                self.accessibility
                                    .field(63, editor.read(cx).focus_handle(cx), "")
                                    .child(Input::new(editor).disabled(self.job.is_some())),
                            )
                        })
                        .when(manual.is_none(), |d| {
                            d.when_some(ui.review_whole, |d, theirs| {
                                d.child(if theirs {
                                    "Using the team version for this file."
                                } else {
                                    "Using your version for this file."
                                })
                            })
                        })
                        .when(manual.is_none(), |d| match result.as_ref() {
                            Ok(text) if use_yaml && !text.is_empty() => {
                                d.child(panel(palette).child(excerpt(text, 4000)))
                            }
                            Ok(text) => d.child(self.conflict_preview(text, 200, palette)),
                            Err(_) => d.child("Choose a version to preview the result."),
                        }),
                )
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        self.button("Git:close-diff", 3, "Cancel", false, cx)
                            .border_1()
                            .border_color(palette.divider),
                    )
                    .when(
                        (ui.review_advanced && manual.is_some())
                            || (manual.is_none() && result.is_ok()),
                        |d| {
                            d.child(
                                self.button("Git:resolve-sync", 0, "Resolve & sync", true, cx)
                                    .bg(palette.primary)
                                    .text_color(rgb(0xffffff)),
                            )
                        },
                    ),
            )
    }

    fn review_result(ui: &git_ui::GitUi, diff: &Diff) -> Result<String, String> {
        match ui.review_whole {
            Some(false) => Ok(diff.before.clone()),
            Some(true) => Ok(diff.after.clone()),
            None => diff.resolution(),
        }
    }

    pub(super) fn sync_diff_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let ui = &mut self.git_ui;
        if !ui.show_diff || (ui.revision && action != "Git:diff-all") {
            return Err("Open a working-copy review first".into());
        }
        let path = ui.path.clone().ok_or("No file is open for review")?;
        let diff = ui.diff.as_mut().ok_or("Wait for the diff to load")?;
        let operation = match action {
            "Git:diff-all" if !diff.conflict => {
                ui.diff_show_all = !ui.diff_show_all;
                return Ok(());
            }
            "Git:review-discard" if !diff.conflict => {
                let status = ui
                    .changes
                    .iter()
                    .find(|c| c.path == path && c.status != '!')
                    .ok_or("The change is no longer available")?
                    .status;
                ui.discard = Some((path, status));
                return Ok(());
            }
            "Git:review-keep" => {
                ui.discard = None;
                return Ok(());
            }
            "Git:review-discard-confirm" if !diff.conflict => {
                let (reviewed, status) = ui.discard.take().ok_or("Confirm the discard first")?;
                if reviewed != path
                    || !ui
                        .changes
                        .iter()
                        .any(|c| c.path == path && c.status == status && status != '!')
                {
                    return Err("The change is no longer available".into());
                }
                ("Discard changes", Action::Discard(path))
            }
            "Git:review-advanced" if diff.conflict => {
                ui.review_advanced = !ui.review_advanced;
                return Ok(());
            }
            "Git:review-version-mode" if diff.conflict && ui.review_advanced => {
                ui.diff_tab = if ui.diff_tab == YAML { 0 } else { YAML };
                return Ok(());
            }
            "Git:review-section"
                if diff.conflict && ui.review_advanced && ui.review_manual.is_none() =>
            {
                diff.choose_section(index / 2, index % 2 != 0)?;
                ui.review_whole = None;
                return Ok(());
            }
            "Git:review-field"
                if diff.conflict && ui.review_advanced && ui.review_manual.is_none() =>
            {
                diff.choose(index / 2, index % 2 != 0)?;
                ui.review_whole = None;
                return Ok(());
            }
            "Git:review-all" if diff.conflict && index < 2 => {
                if ui.review_manual.is_some() {
                    return Err("Choose Use selections to leave the manual editor first".into());
                }
                let theirs = index == 1;
                for field in &mut diff.fields {
                    field.theirs = Some(theirs);
                }
                ui.review_whole = Some(theirs);
                return Ok(());
            }
            "Git:review-manual" if diff.conflict && ui.review_advanced => {
                if ui.review_manual.take().is_none() {
                    let content = match ui.review_whole {
                        Some(true) => diff.after.clone(),
                        Some(false) => diff.before.clone(),
                        None => diff.resolution().unwrap_or_else(|_| {
                            if diff.before.is_empty() {
                                diff.after.clone()
                            } else {
                                diff.before.clone()
                            }
                        }),
                    };
                    ui.review_manual = Some(cx.new(|cx| {
                        InputState::new(window, cx)
                            .multi_line(true)
                            .rows(12)
                            .default_value(content)
                            .placeholder("Resolved YAML")
                    }));
                }
                return Ok(());
            }
            "Git:resolve-sync"
                if diff.conflict
                    && (ui.review_advanced
                        || (ui.review_manual.is_none() && ui.review_whole.is_some())) =>
            {
                let content = match &ui.review_manual {
                    Some(editor) => {
                        let content = editor.read(cx).value().to_string();
                        if content.trim().is_empty() {
                            return Err("Enter YAML or choose a deleted version".into());
                        }
                        content
                    }
                    None => match ui.review_whole {
                        Some(false) => diff.before.clone(),
                        Some(true) => diff.after.clone(),
                        None => diff.resolution()?,
                    },
                };
                ("Resolve & sync", Action::Resolve { path, content })
            }
            _ => return Err("This action is unavailable for the reviewed file".into()),
        };
        self.git_run(operation.0, operation.1, window, cx)
    }
}

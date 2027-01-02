use super::*;

fn count(n: usize, label: &str) -> String {
    format!("{n} {label}{}", if n == 1 { "" } else { "s" })
}

impl Client {
    pub(super) fn run_confirmation(&self) -> Option<&'static str> {
        self.confirm.filter(|a| {
            self.ui.active_tool == Some(Tool::Runner) && matches!(*a, "Run all" | "Run + tests")
        })
    }

    pub(super) fn runner_screen(
        &self,
        editor: Div,
        palette: &theme::Palette,
        narrow: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let line = || h_flex().w_full().gap_2().flex_wrap();
        let hint = |text: String| div().text_sm().text_color(palette.muted).child(text);
        let title = |text: &'static str| div().font_weight(FontWeight::SEMIBOLD).child(text);
        if self.run_ui.recent {
            let mut page = self
                .accessibility
                .pane(v_flex(), "runner-recent", cx)
                .h_full()
                .min_w_0()
                .overflow_y_scroll()
                .p_4()
                .gap_3()
                .bg(palette.editor)
                .child(
                    line()
                        .child(div().flex_1().text_xl().child("Recent runs"))
                        .child(self.button("Runner recent", 0, "Back", false, cx)),
                );
            let mut empty = true;
            for (index, h) in self
                .data
                .history
                .iter()
                .enumerate()
                .filter(|(_, h)| h.request.kind == "Runner")
            {
                empty = false;
                page = page.child(
                    line()
                        .border_b_1()
                        .border_color(palette.divider)
                        .pb_2()
                        .child(self.button(
                            "Runner history",
                            index,
                            h.request.name.clone(),
                            false,
                            cx,
                        ))
                        .child(hint(h.recorded_label()))
                        .child(hint(
                            if h.request.name.ends_with(" · Performance") {
                                "Performance"
                            } else {
                                "Functional"
                            }
                            .into(),
                        ))
                        .child(div().flex_1())
                        .child(div().text_sm().child(h.response.status.clone()))
                        .child(hint(format!("{} ms", h.response.elapsed_ms))),
                );
            }
            if empty {
                page = page.child(hint("Run a collection to see its report here.".into()));
            }
            return page;
        }
        if self.ui.runner_action.is_some()
            || self.report_view != ReportView::Preview && self.runner_report.is_some()
        {
            return self.runner_results(palette, cx);
        }
        let raw = self.fields[18].read(cx).value();
        let items = self.runner_items(&raw);
        let settings = self.runner_settings(&raw, &items);
        let csv = self.runner_csv.as_deref();
        let perf = self.run_ui.perf;
        let vus = self.run_ui.vus.max(1);
        let plan = settings
            .as_deref()
            .map_err(Clone::clone)
            .and_then(|s| super::runner_state::run_plan(&self.data, s, csv, perf, vus));
        let ready = plan.as_ref().ok();
        let has_tests = ready.is_some_and(|p| {
            p.requests
                .iter()
                .any(|&i| self.data.requests[i].has_tests())
        });
        let scripted = !perf && has_tests;
        let collection = raw
            .lines()
            .filter_map(|s| s.split_once('='))
            .find(|(k, _)| k.trim() == "collection")
            .map_or("All collections", |(_, v)| v.trim());
        let rounds = Self::rounds(&raw);
        let header = v_flex()
            .flex_none()
            .gap_3()
            .p_4()
            .border_b_1()
            .border_color(palette.divider)
            .child(
                line()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Runner"),
                    )
                    .child(div().flex_1())
                    .when(self.runner_report.is_some(), |d| {
                        d.child(self.button("Report view", 0, "Last results", false, cx))
                    })
                    .child(self.button("Runner recent", 0, "Recent runs", false, cx)),
            )
            .child(
                line()
                    .child(self.button("Runner mode", 0, "Functional", !perf, cx))
                    .child(self.button("Runner mode", 1, "Performance", perf, cx))
                    .child(hint(
                        if perf {
                            "Measure response times under load."
                        } else {
                            "Check responses by running requests in order."
                        }
                        .into(),
                    )),
            );
        let mut requests = v_flex().flex_1().min_h_0().min_w_0().p_4().gap_3().child(
            line().child(title("Collection")).child(
                self.button(
                    "Runner collection",
                    0,
                    collection.to_owned(),
                    self.ui.runner_picker.is_some(),
                    cx,
                )
                .max_w(relative(0.7))
                .overflow_hidden()
                .child(controls::icon("chevron-down")),
            ),
        );
        if self.ui.runner_picker.is_some() {
            let mut seen = std::collections::HashSet::new();
            requests = requests.child(
                self.accessibility
                    .pane(v_flex(), "runner-targets", cx)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .gap_1()
                    .rounded_lg()
                    .bg(palette.sidebar)
                    .child(self.button(
                        "Scope",
                        0,
                        "All collections",
                        collection == "All collections",
                        cx,
                    ))
                    .children(self.data.requests.iter().enumerate().filter_map(|(i, r)| {
                        if !matches!(r.kind.as_str(), "HTTP" | "GraphQL")
                            || !seen.insert(&r.collection)
                        {
                            return None;
                        }
                        Some(self.button(
                            "Pick collection",
                            i,
                            r.collection.clone(),
                            collection == r.collection,
                            cx,
                        ))
                    })),
            );
        } else {
            requests = requests.child(self.runner_picker(&items, palette, cx));
        }

        let stepper = |name: &'static str, action: &'static str, value: usize| {
            line()
                .child(div().flex_1().text_sm().child(name))
                .child(self.button(action, 0, "Decrease", false, cx))
                .child(div().text_center().min_w(rems(2.)).child(value.to_string()))
                .child(self.button(action, 1, "Increase", false, cx))
        };
        let presets = |action: &'static str, values: &[usize], selected: usize| {
            line().children(
                values
                    .iter()
                    .map(|&n| self.button(action, n, n.to_string(), n == selected, cx)),
            )
        };
        let profiles = super::runner_state::LOAD_PROFILES;
        let selected = profiles
            .iter()
            .position(|&(_, users, runs)| (users, runs) == (vus, rounds));
        let custom = self.run_ui.custom_load || selected.is_none();
        let mut options = self
            .accessibility
            .pane(v_flex(), "runner-options", cx)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .child(hint(format!(
                "{} · Runs in the order shown",
                count(
                    items.iter().filter(|(_, checked)| *checked).count(),
                    "selected request"
                ),
            )))
            .when(!perf, |d| {
                d.child(stepper("Iterations", "Runner rounds", rounds))
            })
            .when(perf, |d| {
                d.child(title("Choose a load"))
                    .child(
                        line()
                            .children(profiles.iter().enumerate().map(|(i, &(label, _, _))| {
                                self.button(
                                    "Runner load",
                                    i,
                                    label,
                                    !custom && selected == Some(i),
                                    cx,
                                )
                            }))
                            .child(self.button(
                                "Runner load",
                                profiles.len(),
                                "Custom",
                                custom,
                                cx,
                            )),
                    )
                    .when(custom, |d| {
                        d.child(stepper("Virtual users", "Runner vus", vus))
                            .child(presets(
                                "Runner users",
                                &[1, 5, 10, 25, 50, k6::MAX_VUS],
                                vus,
                            ))
                            .child(stepper("Runs per user", "Runner rounds", rounds))
                            .child(presets("Runner repeats", &[1, 5, 10, 25, 50, 100], rounds))
                    })
                    .child(hint(format!(
                        "{} · {} per user. Stops after 10 minutes.",
                        count(vus, "user"),
                        count(rounds, "run")
                    )))
            })
            .child(
                line()
                    .mt_1()
                    .pt_3()
                    .border_t_1()
                    .border_color(palette.divider)
                    .child(title("CSV data (optional)"))
                    .child(self.button("Choose CSV", 0, "Choose CSV", false, cx))
                    .when(csv.is_some(), |d| {
                        d.child(self.button("Remove CSV", 0, "Remove CSV", false, cx))
                    })
                    .child(self.button("Runner template", 0, "CSV template", false, cx)),
            );
        if let Some(file) = csv {
            let cell = |text: &str| {
                div()
                    .w(rems(7.))
                    .flex_none()
                    .truncate()
                    .text_sm()
                    .child(text.chars().take(80).collect::<String>())
            };
            let table = self
                .accessibility
                .pane(v_flex(), "runner-data", cx)
                .flex_none()
                .overflow_x_scroll()
                .border_1()
                .border_color(palette.divider)
                .rounded_md()
                .child(
                    h_flex().gap_2().px_2().py_1().bg(palette.hover).children(
                        file.headers
                            .iter()
                            .map(|h| cell(h).font_weight(FontWeight::SEMIBOLD)),
                    ),
                )
                .children(file.rows.iter().take(3).map(|row| {
                    h_flex()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .children(row.iter().zip(&file.headers).map(|(v, k)| {
                            cell(if crate::git::sensitive_name(k) {
                                "••••"
                            } else {
                                v
                            })
                        }))
                }));
            options = options
                .child(
                    line()
                        .child(div().flex_1().truncate().text_sm().child(file.name.clone()))
                        .child(hint(count(file.rows.len(), "row"))),
                )
                .child(table)
                .when(ready.is_some(), |d| {
                    d.child(
                        div()
                            .text_sm()
                            .text_color(theme::method("GET", self.data.preferences.light))
                            .child(format!("{} matched", count(file.headers.len(), "column"))),
                    )
                });
        }
        options = options
            .child(
                line()
                    .pt_3()
                    .border_t_1()
                    .border_color(palette.divider)
                    .child(self.button(
                        "Advanced settings",
                        0,
                        "Advanced settings",
                        self.ui.runner_advanced,
                        cx,
                    )),
            )
            .when(self.ui.runner_advanced, |d| {
                d.when(perf, |d| {
                    d.child(line().child(self.button(
                        "Runner script",
                        0,
                        "Save k6 script",
                        false,
                        cx,
                    )))
                    .child(hint(
                        "Export supports public HTTP data. Run signed requests, uploads and tests here.".into(),
                    ))
                })
                .child(hint("Expected HTTP status".into()))
                .child(
                    line().children(
                        [(0, "2xx"), (200, "200"), (201, "201"), (204, "204")]
                            .into_iter()
                            .map(|(i, label)| {
                                self.button(
                                    "Expected",
                                    i,
                                    label,
                                    ready.is_some_and(|p| p.expected == label),
                                    cx,
                                )
                            }),
                    ),
                )
                .child(hint(
                    "One option per line. Editing scope or order resets the selection.".into(),
                ))
                .child(div().h(rems(9.)).flex_none().child(editor))
            });

        let mut footer = v_flex()
            .flex_none()
            .gap_2()
            .p_3()
            .border_t_1()
            .border_color(palette.divider)
            .bg(palette.sidebar);
        if let Some(error) = &self.run_ui.error {
            footer = footer.child(
                div()
                    .text_sm()
                    .text_color(theme::method("DELETE", self.data.preferences.light))
                    .child(error.clone()),
            );
        }
        if self.ui.runner_picker.is_some() {
            footer = footer.child(hint("Choose a collection to continue.".into()));
        } else if let Ok(plan) = plan {
            let total = plan.requests.len() * plan.iterations;
            let confirmation = self.run_confirmation();
            let includes_tests = has_tests && (perf || confirmation != Some("Run all"));
            let mut factors = vec![count(plan.requests.len(), "request")];
            if let Some(file) = csv {
                factors.push(count(file.rows.len(), "row"));
            }
            if perf {
                factors.push(count(vus, "user"));
            }
            factors.push(count(rounds, if perf { "run" } else { "iteration" }));
            let first_collection = &self.data.requests[plan.requests[0]].collection;
            let scope = if plan
                .requests
                .iter()
                .all(|&index| self.data.requests[index].collection == *first_collection)
            {
                first_collection.as_str()
            } else {
                "Multiple collections"
            };
            footer = footer
                .child(hint(format!(
                    "{} · {scope}",
                    if perf { "Performance" } else { "Functional" }
                )))
                .child(
                    line().child(hint(factors.join(" × ")).flex_1()).child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{} planned", count(total, "send"))),
                    ),
                )
                .child(hint(format!(
                    "Expected HTTP status {}{}",
                    plan.expected,
                    if includes_tests {
                        " · Saved tests"
                    } else {
                        ""
                    }
                )));
            if let Some(file) = csv {
                footer = footer.child(
                    hint(format!(
                        "CSV data · {} · {}",
                        file.name,
                        count(file.rows.len(), "row")
                    ))
                    .whitespace_normal(),
                );
            }
            if let Some(action) = confirmation {
                let label = match action {
                    "Run + tests" => "Confirm Run + tests",
                    _ if perf => "Confirm performance run",
                    _ if scripted => "Confirm Status only",
                    _ => "Confirm Run",
                };
                footer = footer.child(hint(self.message.clone())).child(
                    line()
                        .child(self.button(action, usize::from(scripted), label, false, cx))
                        .child(self.button("Cancel", 0, "Cancel", false, cx)),
                );
            } else {
                footer = footer.child(
                    line()
                        .child(if scripted {
                            self.button("Run + tests", 1, "Run + tests", false, cx)
                        } else {
                            self.button(
                                "Run all",
                                0,
                                if perf { "Run performance test" } else { "Run" },
                                false,
                                cx,
                            )
                        })
                        .when(scripted && self.ui.runner_advanced, |d| {
                            d.child(self.button("Run all", 1, "Status only", false, cx))
                        }),
                );
            }
        } else if let Err(e) = plan {
            footer = footer.child(
                div()
                    .text_sm()
                    .text_color(theme::method("DELETE", self.data.preferences.light))
                    .child(e),
            );
        }
        let right = v_flex()
            .min_w_0()
            .min_h_0()
            .border_color(palette.divider)
            .when_else(
                narrow,
                |d| d.w_full().h(relative(0.57)).border_t_1(),
                |d| d.w(relative(0.40)).h_full().border_l_1(),
            )
            .child(options)
            .child(footer);
        v_flex()
            .id("run-setup-page")
            .h_full()
            .min_w_0()
            .bg(palette.editor)
            .child(header)
            .child(
                div()
                    .flex()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .when(narrow, |d| d.flex_col())
                    .child(requests)
                    .child(right),
            )
    }
}

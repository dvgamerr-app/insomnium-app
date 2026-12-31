use super::*;

const PAGE_SIZE: usize = 50;

fn elapsed(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms} ms")
    } else {
        format!("{:.1} s", ms as f64 / 1_000.)
    }
}

fn verdict_count(summary: &str, verdict: &str) -> Option<usize> {
    summary.split(',').find_map(|part| {
        let (number, unit) = part.trim().split_once(' ')?;
        (unit == verdict).then(|| number.parse().ok()).flatten()
    })
}

impl Client {
    pub(super) fn runner_results(
        &self,
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let spec = self.run_ui.last.as_ref();
        let busy = self.ui.runner_action.is_some();
        let report = self.runner_report.as_ref();
        let archive = self.run_ui.archive.as_ref();
        let perf = spec.is_some_and(|s| s.perf)
            || archive.is_some_and(|run| run.perf)
            || report.is_some_and(|r| r.response.body.starts_with("Grafana k6 · "));
        let steps = self.run_ui.tracking.progress.lock().ok();
        let steps = steps.as_deref().map(Vec::as_slice).unwrap_or_default();
        let has_steps = spec.is_some() && !perf;
        let summary = report.map(|r| {
            let status = r.response.status.as_str();
            if verdict_count(status, "passed").is_some() {
                status
            } else {
                r.response.body.lines().last().unwrap_or(status)
            }
        });
        let (passed, failed) = if has_steps {
            let passed = steps.iter().filter(|step| step.passed).count();
            (Some(passed), Some(steps.len() - passed))
        } else {
            (
                summary.and_then(|s| verdict_count(s, "passed")),
                summary.and_then(|s| verdict_count(s, "failed")),
            )
        };
        let completed = if !busy || has_steps {
            passed.unwrap_or(0) + failed.unwrap_or(0)
        } else {
            spec.map_or(0, |s| s.completed.load(Ordering::Relaxed))
        };
        let total = spec.map(|s| s.total).or_else(|| {
            let total = passed?.checked_add(failed?)?;
            if perf {
                total.checked_add(
                    summary
                        .and_then(|s| verdict_count(s, "skipped"))
                        .unwrap_or(0),
                )
            } else {
                total.checked_add(
                    summary
                        .and_then(|s| verdict_count(s, "unfinished"))
                        .unwrap_or(0),
                )
            }
        });
        let duration = if busy {
            spec.map(|s| s.started.elapsed().as_millis() as u64)
        } else {
            report.map(|r| r.response.elapsed_ms)
        };
        let pass_color = theme::method("GET", self.data.preferences.light);
        let fail_color = theme::method("DELETE", self.data.preferences.light);
        let metric = |label: &'static str, value: String, color: Hsla| {
            h_flex()
                .gap_1()
                .text_sm()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color)
                        .child(value),
                )
                .child(div().text_color(palette.muted).child(label))
        };
        let metric_count =
            |count: Option<usize>| count.map_or_else(|| "—".into(), |count| count.to_string());
        let action = |action, index, label, active| self.button(action, index, label, active, cx);
        let line = || h_flex().flex_wrap().gap_2();
        let title = spec
            .map(|s| s.title.as_str())
            .or_else(|| archive.map(|run| run.title.as_str()))
            .unwrap_or("Runner results")
            .to_owned();
        let timestamp = spec.map(|s| s.started_label.clone()).or_else(|| {
            archive.map(|run| {
                if run.recorded.is_empty() {
                    "Recorded time unavailable".into()
                } else {
                    format!("Recorded {}", run.recorded)
                }
            })
        });
        let state = if busy {
            if total.is_some_and(|total| completed >= total) {
                "Finalizing results…"
            } else {
                "Running…"
            }
        } else {
            report
                .map(|r| r.response.status.as_str())
                .filter(|status| matches!(*status, "Cancelled" | "Stopped"))
                .unwrap_or("Finished")
        };
        let mut header = v_flex()
            .flex_none()
            .gap_3()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(palette.divider)
            .child(
                line()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(rems(10.))
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(div().text_sm().text_color(palette.muted).child(if perf {
                                spec.map_or_else(
                                    || format!("Performance · Grafana k6 · {state}"),
                                    |s| {
                                        format!(
                                            "Performance · Grafana k6 · {} virtual users · {state}",
                                            s.vus
                                        )
                                    },
                                )
                            } else if spec.is_some() {
                                format!("Functional · {state} · Grafana k6 · 1 virtual user")
                            } else if archive.is_some() {
                                format!("Functional · {state}")
                            } else {
                                state.to_owned()
                            }))
                            .when_some(timestamp, |title, time| {
                                title.child(div().text_sm().text_color(palette.muted).child(time))
                            }),
                    )
                    .when(busy, |row| row.child(action("Cancel", 0, "Stop", false)))
                    .when(!busy, |row| {
                        row.when_else(
                            archive.is_some_and(|run| run.from_recent),
                            |row| {
                                row.child(action("Runner recent", 1, "Back to recent runs", false))
                            },
                            |row| row.child(action("Runner recent", 0, "Recent runs", false)),
                        )
                        .child(action("Report view", 3, "Edit run", false))
                    }),
            )
            .child(
                line()
                    .gap_4()
                    .child(metric("passed", metric_count(passed), pass_color))
                    .child(metric("failed", metric_count(failed), fail_color))
                    .child(metric("planned", metric_count(total), palette.text.into()))
                    .child(metric(
                        "elapsed",
                        duration.map_or_else(|| "—".into(), elapsed),
                        palette.text.into(),
                    )),
            );
        if busy && let Some(s) = spec {
            let fraction = if s.total == 0 {
                0.
            } else {
                completed.min(s.total) as f32 / s.total as f32
            };
            let next_index = s
                .only
                .as_ref()
                .map_or(Some(completed), |only| only.steps.get(completed).copied());
            let next = (!perf && s.width > 0)
                .then(|| {
                    next_index
                        .filter(|_| completed < s.total)
                        .and_then(|index| s.names.get(index % s.width))
                })
                .flatten();
            header = header
                .child(
                    div()
                        .h_1()
                        .rounded_full()
                        .overflow_hidden()
                        .bg(palette.divider)
                        .child(div().h_full().w(relative(fraction)).bg(palette.accent)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.muted)
                        .child(next.map_or_else(
                            || {
                                if completed >= s.total {
                                    format!("{completed} responses received · Finalizing results…")
                                } else {
                                    format!("{completed} of {} completed", s.total)
                                }
                            },
                            |name| format!("{completed} of {} completed · Next {name}", s.total),
                        )),
                );
        }
        if let Some(confirm) = self.run_confirmation() {
            header = header.child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .bg(palette.sidebar)
                    .when_some(self.run_ui.replay.as_ref(), |el, spec| {
                        el.child(
                            div()
                                .text_sm()
                                .child(format!("Requests to send · {}", spec.total)),
                        )
                        .when(spec.only.is_none(), |el| {
                            el.child(div().text_sm().child(if spec.retry_edited {
                                "Requests or settings changed. Confirm to repeat the saved run setup with the current values."
                            } else {
                                "Repeats the saved run setup using the current request values and settings."
                            }))
                        })
                        .when_some(spec.only.as_ref(), |el, retry| {
                            let rows = spec.csv.as_ref().map_or(1, |csv| csv.rows.len());
                            el.child(div().text_sm().child(format!(
                                "Failed steps selected · {}",
                                retry.failed.len()
                            )))
                            .when(spec.retry_edited, |el| {
                                el.child(div().text_sm().child(
                                    "Requests or settings changed. Confirm to retry using the current values.",
                                ))
                            })
                            .when(retry.steps.len() > retry.failed.len(), |el| {
                                el.child(
                                    div().text_sm().child(
                                        "Prerequisites send requests again and can repeat their side effects.",
                                    ),
                                )
                            })
                            .when(spec.unfinished_before_retry > 0, |el| {
                                el.child(div().text_sm().child(format!(
                                    "Unfinished steps excluded · {}",
                                    spec.unfinished_before_retry
                                )))
                            })
                            .child(
                                v_flex()
                                    .id("runner-rerun-steps")
                                    .max_h(px(180.))
                                    .overflow_y_scroll()
                                    .children(retry.steps.iter().map(|&step| {
                                        let cycle = step / spec.width;
                                        let iteration = cycle / rows + 1;
                                        let name = &spec.names[step % spec.width];
                                        let kind = if retry.failed.contains(&step) {
                                            "Failed"
                                        } else {
                                            "Prerequisite"
                                        };
                                        let mut context = format!("Step {} · iteration {iteration}", step + 1);
                                        if spec.csv.is_some() {
                                            context.push_str(&format!(" · CSV row {}", cycle % rows + 1));
                                        }
                                        div().text_sm().child(format!("{context} · {kind} · {name}"))
                                    })),
                            )
                        })
                    })
                    .child(div().text_sm().child(self.message.clone()))
                    .child(
                        line()
                            .child(action(confirm, 0, "Confirm rerun", false))
                            .child(action("Cancel", 0, "Cancel", false)),
                    ),
            );
        } else if !busy {
            header = header.child(
                line()
                    .when_some(spec, |row, spec| {
                        row.child(action("Runner again", 0, "Run again", false))
                            .child(
                                div().text_sm().text_color(palette.muted).child(format!(
                                    "{} · {} planned sends",
                                    if spec.only.is_some() { "Last retry plan" } else { "Full run" },
                                    spec.total
                                )),
                            )
                    })
                    .when(report.is_some(), |row| {
                        row.child(action("Runner export", 0, "Export report", false))
                            .child(div().text_sm().text_color(palette.muted).child(
                                "Exports the full report text, including every recorded result.",
                            ))
                    }),
            )
            .when(!perf && has_steps && failed.unwrap_or(0) > 0, |header| {
                header.child(
                    line()
                        .child(action("Runner failed", 0, "Rerun failed", false))
                        .child(div().text_sm().text_color(palette.muted).child(format!(
                            "{} failed steps in this run. Review prerequisite sends before confirming.",
                            failed.unwrap_or(0)
                        ))),
                )
            });
        }
        if !busy
            && self.run_confirmation().is_none()
            && self.report_view == ReportView::Results
            && failed.is_some_and(|count| count > 0)
        {
            header = header.child(div().text_sm().text_color(palette.secondary_text).child(
                if has_steps {
                    "Choose Failed only, then select a request name to inspect its details."
                } else if report.is_some_and(|r| !r.failures.is_empty()) {
                    "Choose Failed only to review failures."
                } else {
                    "Choose Text to inspect the full report."
                },
            ));
        }
        header = header.child(
            line()
                .child(action(
                    "Report view",
                    0,
                    "Results",
                    self.report_view == ReportView::Results,
                ))
                .when(
                    has_steps || report.is_some_and(|r| !r.failures.is_empty()),
                    |row| {
                        row.child(action(
                            "Report view",
                            2,
                            "Failed only",
                            self.report_view == ReportView::Failures,
                        ))
                    },
                )
                .when(has_steps, |row| {
                    row.child(action(
                        "Report view",
                        4,
                        "Passed",
                        self.report_view == ReportView::Passed,
                    ))
                })
                .when(report.is_some(), |row| {
                    row.child(action(
                        "Report view",
                        1,
                        "Text",
                        self.report_view == ReportView::Text,
                    ))
                }),
        );

        let pane = v_flex()
            .id("runner-results-page")
            .h_full()
            .min_w_0()
            .bg(palette.response)
            .child(header);
        if self.report_view != ReportView::Text
            && !has_steps
            && let Some(report) = report
        {
            return pane.child(controls::report_list(
                report.clone(),
                self.report_view == ReportView::Failures,
                self.data.preferences.light,
                palette,
            ));
        }
        let mut content = self
            .accessibility
            .pane(v_flex(), "runner-result-steps", cx)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .gap_2()
            .p_4();
        if self.report_view == ReportView::Text
            && let Some(report) = report
        {
            return pane.child(
                content.child(
                    div()
                        .font_family("Consolas")
                        .text_sm()
                        .child(report.response.body.clone()),
                ),
            );
        }

        let matches = |step: &runner::Step| match self.report_view {
            ReportView::Failures => !step.passed,
            ReportView::Passed => step.passed,
            _ => true,
        };
        let count = steps.iter().filter(|step| matches(step)).count();
        if count == 0 {
            return pane.child(
                content.child(div().text_sm().text_color(palette.muted).child(if busy {
                    "Waiting for matching results…"
                } else if self.report_view == ReportView::Failures {
                    "No failed requests."
                } else if self.report_view == ReportView::Passed {
                    "No passed requests."
                } else {
                    "No request results are available."
                })),
            );
        }
        let pages = count.div_ceil(PAGE_SIZE);
        let page = self.run_ui.page.min(pages - 1);
        if pages > 1 {
            content = content.child(
                line()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(palette.muted)
                            .child(format!("Page {} of {pages}", page + 1)),
                    )
                    .when(page > 0, |row| {
                        row.child(action(
                            "Runner page",
                            page.saturating_sub(1),
                            "Previous",
                            false,
                        ))
                    })
                    .when(page + 1 < pages, |row| {
                        row.child(action("Runner page", page + 1, "Next", false))
                    }),
            );
        }
        pane.child(
            content.children(
                steps
                    .iter()
                    .enumerate()
                    .filter(|(_, step)| matches(step))
                    .skip(page * PAGE_SIZE)
                    .take(PAGE_SIZE)
                    .map(|(offset, step)| self.runner_result_step(offset, step, spec, palette, cx)),
            ),
        )
    }

    fn runner_result_step(
        &self,
        offset: usize,
        step: &runner::Step,
        spec: Option<&runner_state::RunSpec>,
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Div {
        let open = self.run_ui.expanded == Some(offset);
        let verdict = |passed| {
            theme::method(
                if passed { "GET" } else { "DELETE" },
                self.data.preferences.light,
            )
        };
        let context = spec.filter(|s| s.width > 0).map_or_else(
            || format!("Step {}", step.index + 1),
            |s| {
                let cycle = step.index / s.width;
                let rows = s.csv.as_ref().map_or(1, |csv| csv.rows.len().max(1));
                let label = format!("Step {} · Round {}", step.index + 1, cycle / rows + 1);
                if s.csv.is_some() {
                    format!("{label} · CSV row {}", cycle % rows + 1)
                } else {
                    label
                }
            },
        );
        let line = || h_flex().flex_wrap().gap_2();
        let first_failed_case = step
            .cases
            .lines()
            .find_map(|case| case.trim().strip_prefix("FAIL  "));
        v_flex()
            .flex_none()
            .rounded_lg()
            .border_1()
            .border_color(palette.divider)
            .bg(palette.editor)
            .child(
                v_flex()
                    .gap_1()
                    .p_3()
                    .child(
                        line()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(verdict(step.passed))
                                    .child(if step.passed { "Passed" } else { "Failed" }),
                            )
                            .child(
                                self.button("Runner expand", offset, step.name.clone(), open, cx)
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .justify_start(),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.muted)
                                    .child(elapsed(step.elapsed_ms)),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.muted)
                            .child(if step.passed {
                                format!("{context} · {}", step.detail)
                            } else {
                                context.clone()
                            }),
                    )
                    .when(!step.passed, |row| {
                        row.child(
                            div()
                                .text_sm()
                                .text_color(verdict(false))
                                .child(step.detail.clone()),
                        )
                    })
                    .when_some(first_failed_case.filter(|_| !open), |row, name| {
                        row.child(
                            div()
                                .text_sm()
                                .text_color(verdict(false))
                                .child(format!("Failed check · {name}")),
                        )
                    })
                    .when(
                        !step.passed && self.job.is_none() && self.run_confirmation().is_none(),
                        |row| {
                            let required = spec
                                .filter(|s| s.width > 0 && !step.dependencies.is_empty())
                                .map(|s| {
                                    step.dependencies
                                        .iter()
                                        .filter_map(|i| s.names.get(i % s.width))
                                        .map(String::as_str)
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                });
                            row.when_some(required, |d, names| {
                                d.child(div().text_sm().child(format!("Requires {names}")))
                            })
                            .child(
                                line()
                                    .child(self.button(
                                        "Runner retry",
                                        step.index,
                                        "Retry",
                                        false,
                                        cx,
                                    ))
                                    .child(div().text_sm().text_color(palette.muted).child(
                                        if step.dependencies.is_empty() {
                                            "1 request"
                                        } else {
                                            "This step and its prerequisites"
                                        },
                                    ))
                                    .when(
                                        self.data
                                            .requests
                                            .iter()
                                            .any(|request| request.id == step.request_id),
                                        |line| {
                                            line.child(self.button(
                                                "Runner open request",
                                                step.index,
                                                "Open request",
                                                false,
                                                cx,
                                            ))
                                        },
                                    ),
                            )
                        },
                    ),
            )
            .when(open, |card| {
                let detail = match self.run_ui.detail {
                    1 => &step.response,
                    2 => &step.script,
                    _ => &step.request,
                };
                card.child(
                    v_flex()
                        .gap_2()
                        .p_3()
                        .border_t_1()
                        .border_color(palette.divider)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .whitespace_normal()
                                .child(format!("{} · {context}", step.name)),
                        )
                        .child(
                            line().children(
                                ["Request", "Response", "Test script"]
                                    .into_iter()
                                    .enumerate()
                                    .map(|(index, label)| {
                                        self.button(
                                            "Runner detail",
                                            index,
                                            label,
                                            self.run_ui.detail == index,
                                            cx,
                                        )
                                    }),
                            ),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette.secondary_text)
                                .child(detail.clone()),
                        )
                        .children(step.cases.lines().filter_map(|case| {
                            let (result, name) = case.trim().split_once(' ')?;
                            Some(
                                line()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(verdict(result == "PASS"))
                                            .child(result.to_owned()),
                                    )
                                    .child(div().text_sm().child(name.trim().to_owned())),
                            )
                        })),
                )
            })
    }
}

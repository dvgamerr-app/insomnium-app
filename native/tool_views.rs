use super::*;
use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveDateTime};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum HistoryGroup {
    Day(NaiveDate),
    Month(NaiveDate),
    Unknown,
}

fn history_local(ms: Option<i64>) -> Option<NaiveDateTime> {
    let date = DateTime::from_timestamp_millis(ms?)?;
    date.naive_utc()
        .checked_add_offset(*date.with_timezone(&Local).offset())
}

impl HistoryGroup {
    fn new(recorded: Option<NaiveDateTime>, today: NaiveDate) -> Self {
        let Some(date) = recorded.map(|t| t.date()) else {
            return Self::Unknown;
        };
        if (today - date).num_days() < 7 {
            Self::Day(date)
        } else {
            Self::Month(date.with_day(1).unwrap())
        }
    }

    fn title(self, today: NaiveDate) -> String {
        match self {
            Self::Day(date) => match (today - date).num_days() {
                0 => "Today".into(),
                1 => "Yesterday".into(),
                _ => date.format("%A, %-d %b").to_string(),
            },
            Self::Month(month) => month.format("%B %Y").to_string(),
            Self::Unknown => "Unknown date".into(),
        }
    }
}

#[path = "settings_view.rs"]
mod settings_view;
pub(crate) use settings_view::SettingsEditor;

impl Client {
    pub(super) fn tool_view(
        &self,
        id: &'static str,
        title: &'static str,
        content: Div,
        cx: &Context<Self>,
    ) -> Div {
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs);
        div()
            .flex()
            .size_full()
            .min_h_0()
            .bg(palette.editor)
            .text_color(palette.text)
            .child(
                self.accessibility
                    .pane(v_flex().size_full(), id, cx)
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .flex_none()
                            .w_full()
                            .max_w(px(if id == "environment-view" {
                                1120.
                            } else {
                                800.
                            }))
                            .p_5()
                            .gap_4()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(content),
                    ),
            )
    }

    pub(super) fn tool_field(&self, index: usize, cx: &Context<Self>) -> Div {
        let input = &self.fields[index];
        self.accessibility
            .field(
                index,
                input.read(cx).focus_handle(cx),
                &self.data.editor_request().kind,
            )
            .child(Input::new(input))
    }

    pub(super) fn toggle_history_group(&mut self, index: usize, cx: &App) {
        let Some(entry) = self.data.history.get(index) else {
            return;
        };
        let group = HistoryGroup::new(
            history_local(entry.recorded_at_ms),
            Local::now().date_naive(),
        );
        let searching = !self.history_search.read(cx).value().trim().is_empty();
        let folds = &mut self.history_folds[usize::from(searching)];
        if !folds.remove(&group) {
            folds.insert(group);
        }
    }

    pub(super) fn history_view(&self, palette: &theme::Palette, cx: &Context<Self>) -> Div {
        let selected = &self.data.editor_request().id;
        let query = self.history_search.read(cx).value().trim().to_lowercase();
        let searching = !query.is_empty();
        let folds = &self.history_folds[usize::from(searching)];
        let today = Local::now().date_naive();
        let mut entries: Vec<_> = self
            .data
            .history
            .iter()
            .enumerate()
            .filter(|(_, entry)| !self.request_history || &entry.request.id == selected)
            .filter(|(_, entry)| {
                !searching
                    || [
                        entry.request.name.as_str(),
                        entry.request.request_badge(),
                        entry.response.status.as_str(),
                        &entry.context_label(),
                    ]
                    .iter()
                    .any(|text| text.to_lowercase().contains(&query))
            })
            .map(|(index, entry)| {
                let recorded = history_local(entry.recorded_at_ms);
                (index, entry, recorded, HistoryGroup::new(recorded, today))
            })
            .collect();
        entries
            .sort_by_key(|(_, h, recorded, _)| std::cmp::Reverse(recorded.and(h.recorded_at_ms)));
        let light = self.data.preferences.light;
        let mut remaining = (self.collections.history_page + 1) * history_db::PAGE;
        let mut more = false;
        let empty = entries.is_empty();
        let mut list = self
            .accessibility
            .pane(v_flex().flex_1().min_h_0().items_start(), "history", cx)
            .overflow_y_scroll()
            .overflow_x_hidden();
        for rows in entries.chunk_by(|a, b| a.3 == b.3) {
            if remaining == 0 {
                more = true;
                break;
            }
            let (first, _, _, group) = rows[0];
            let heading = group.title(today);
            let folded = folds.contains(&group);
            let action = if folded { "Expand" } else { "Collapse" };
            list = list.child(
                self.button(
                    "History group",
                    first,
                    format!("{action} {heading} ({})", rows.len()),
                    false,
                    cx,
                )
                .child(controls::icon(if folded {
                    "chevron-right"
                } else {
                    "chevron-down"
                }))
                .child(div().flex_1().min_w_0().truncate().child(heading))
                .child(
                    div()
                        .text_color(palette.muted)
                        .child(rows.len().to_string()),
                ),
            );
            if folded {
                continue;
            }
            more = rows.len() > remaining;
            for &(i, h, recorded, _) in rows.iter().take(remaining) {
                remaining -= 1;
                let active =
                    matches!(self.response_source,ResponseSource::History{index,..} if index==i);
                let clock = recorded
                    .map(|date| {
                        date.format(if matches!(group, HistoryGroup::Month(_)) {
                            "%-d %b %H:%M:%S"
                        } else {
                            "%H:%M:%S"
                        })
                        .to_string()
                    })
                    .unwrap_or_default();
                let method = h.request.request_badge();
                let status = &h.response.status;
                let tone = match status.as_bytes().first() {
                    Some(b'2') => theme::method("GET", light),
                    Some(b'4' | b'5') => theme::method("DELETE", light),
                    _ => palette.accent.into(),
                };
                let context = h.context_label();
                let elapsed = format!("{} ms", h.response.elapsed_ms);
                let timestamp = recorded.map_or_else(
                    || "Unknown date".into(),
                    |date| date.format("%Y-%m-%d %H:%M:%S").to_string(),
                );
                let label = format!(
                    "{status}  {} · {method} · {context} · {timestamp} · {elapsed}",
                    h.request.name
                );
                list = list.child(
                    self.button("History", i, label, active, cx).child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_none()
                                            .w(rems(2.25))
                                            .text_xs()
                                            .text_color(theme::method(method, light))
                                            .child(controls::sidebar_badge(method)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(h.request.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .max_w(rems(4.5))
                                            .truncate()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(tone)
                                            .child(
                                                status
                                                    .split_whitespace()
                                                    .next()
                                                    .unwrap_or_default()
                                                    .to_owned(),
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .text_xs()
                                    .text_color(palette.muted)
                                    .when(!clock.is_empty(), |row| {
                                        row.child(div().flex_none().child(clock))
                                    })
                                    .child(div().flex_1().min_w_0().truncate().child(context))
                                    .child(div().flex_none().child(elapsed)),
                            ),
                    ),
                );
            }
        }
        let clear = if self.request_history {
            "Clear request history"
        } else {
            "Clear all history"
        };
        let clear_scope = if self.request_history {
            "Applies to this request in all environments."
        } else {
            "Includes all environments and Runner reports."
        };
        v_flex()
            .size_full()
            .p_2()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .px_1()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("History"),
                    )
                    .child(self.button("Back to collections", 0, "Collections", false, cx)),
            )
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(self.button(
                        "History scope",
                        0,
                        "All requests",
                        !self.request_history,
                        cx,
                    ))
                    .child(self.button(
                        "History scope",
                        1,
                        "This request",
                        self.request_history,
                        cx,
                    )),
            )
            .when(self.request_history, |d| {
                d.child(div().text_sm().whitespace_normal().child(format!(
                    "{} / {}",
                    self.data.editor_request().collection,
                    self.data.editor_request().name
                )))
            })
            .child(
                self.accessibility
                    .field(71, self.history_search.read(cx).focus_handle(cx), "")
                    .child(
                        Input::new(&self.history_search)
                            .prefix(controls::icon("search"))
                            .cleanable(true),
                    ),
            )
            .when(empty, |d| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(palette.muted)
                        .child(if searching {
                            "No matching history."
                        } else {
                            "No saved responses in this view."
                        }),
                )
            })
            .child(list)
            .when(more, |d| {
                d.child(self.button("History more", 0, "Load older", false, cx))
            })
            .when(!empty && !searching, |d| {
                d.child(
                    v_flex()
                        .w_full()
                        .items_start()
                        .gap_2()
                        .pt_2()
                        .border_t_1()
                        .border_color(palette.divider)
                        .child(
                            div()
                                .text_xs()
                                .w_full()
                                .whitespace_normal()
                                .text_color(palette.muted)
                                .child(clear_scope),
                        )
                        .child(self.button("Clear history", 0, clear, false, cx)),
                )
            })
    }
    pub(super) fn console_view(&self, cx: &Context<Self>) -> Div {
        let palette = theme::Palette::new(&self.data.preferences);
        self.tool_view(
            "session-console",
            "Console",
            v_flex()
                .text_sm()
                .gap_2()
                .when(!self.ui.messages.is_empty(), |d| {
                    d.child(div().text_color(palette.muted).child("Newest first"))
                })
                .when(self.ui.messages.is_empty(), |d| d.child("No messages yet."))
                .children(self.ui.messages.iter().rev().map(|message| {
                    let kind = if message == "Cancelled" || message.ends_with(" cancelled.") {
                        Some("Cancelled")
                    } else if message.starts_with("Invalid ") || message.starts_with("Error:") {
                        Some("Error")
                    } else {
                        None
                    };
                    v_flex()
                        .gap_1()
                        .py_2()
                        .border_b_1()
                        .border_color(palette.divider)
                        .when_some(kind, |row, kind| {
                            row.child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(kind),
                            )
                        })
                        .child(
                            div()
                                .font_family("Consolas")
                                .whitespace_normal()
                                .child(message.clone()),
                        )
                })),
            cx,
        )
    }
    pub(super) fn import_view(&self, cx: &Context<Self>) -> Div {
        if let Some(review) = self.environment_review(cx) {
            return self.tool_view("import-review", "Import environment", review, cx);
        }
        let key = |name| self.button(name, 0, name, false, cx);
        let row = || h_flex().flex_wrap().gap_2();
        let palette = theme::Palette::new(&self.data.preferences);
        let note = |text: String| {
            div()
                .text_sm()
                .whitespace_normal()
                .text_color(palette.secondary_text)
                .child(text)
        };
        let section = self.ui.import_section;
        let sections = [
            "Requests",
            "Environment",
            "HAR",
            "WebSocket",
            "Spec",
            "Tests",
        ];
        let tests = self
            .imported_tests
            .as_ref()
            .filter(|(source, _)| *source == self.fields[5].read(cx).value());
        let socket = self.data.editor_request();
        let review = self.review_items().map(|items| {
            let mut counts = std::collections::BTreeMap::new();
            for item in items {
                *counts.entry(item.collection.as_str()).or_insert(0usize) += 1;
            }
            v_flex()
                .gap_1()
                .text_sm()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("Requests to import · {}", items.len())))
                .child(
                    v_flex()
                        .id("import-review-destinations")
                        .max_h(px(100.))
                        .overflow_y_scroll()
                        .children(counts.into_iter().map(|(collection, count)| {
                            div().child(format!("{collection} · {count}"))
                        })),
                )
                .child(if self.har_review.is_some() {
                    "Adds requests and captured responses to workspace history. Requests and scripts stay idle."
                } else {
                    "Adds requests to the workspace. Requests and scripts stay idle."
                })
        });
        let hint = match section {
            1 => format!("Review variables for {} before applying changes.", self.context_collection()),
            2 => "Add requests and captured responses from a HAR file to history.".into(),
            3 if socket.kind == "WebSocket" => format!("Save messages to {} / {} without sending.",socket.collection,socket.name),
            3 => "Select a WebSocket request in Collections, then return to this tab.".into(),
            4 => "Format or check an OpenAPI document in JSON or YAML.".into(),
            5 => "Choose a script from the source to review in the request editor.".into(),
            _ => "Paste cURL, a collection or an API specification. Review requests before adding them.".into(),
        };
        let files = self.ui.drawer == Some("Import files");
        let actions = match section {
            1 => row().child(self.button("Import env", 0, "Review variables", false, cx)),
            2 => row().child(self.button(
                "HAR + history",
                0,
                if self.har_review.is_some() {
                    "Add requests and history"
                } else {
                    "Review HAR"
                },
                false,
                cx,
            )),
            3 => row().when(socket.kind == "WebSocket", |d| {
                d.child(self.button(
                    "Import messages",
                    0,
                    if self.confirm == Some("Import messages") {
                        "Save messages"
                    } else {
                        "Review messages"
                    },
                    false,
                    cx,
                ))
            }),
            4 => row()
                .child(key("Lint"))
                .child(key("Format spec"))
                .child(self.button(
                    "Rules",
                    0,
                    if self.recommended_rules {
                        "Recommended"
                    } else {
                        "Structural"
                    },
                    self.recommended_rules,
                    cx,
                )),
            5 => row().child(key("List tests")),
            _ => row().child(self.button(
                "Import",
                0,
                if self.pending.is_some() {
                    "Import requests"
                } else {
                    "Review requests"
                },
                false,
                cx,
            )),
        };
        self.tool_view(
            "import-spec",
            if review.is_some() {"Review import"} else {"Import / Spec"},
            v_flex().gap_3()
                .when(review.is_none(), |d|d.child(row().gap_0().border_b_1().border_color(palette.divider)
                    .children(sections.iter().enumerate().map(|(i, name)|self.button("Import section",i,*name,i==section,cx))))
                .child(note(hint))
                .child(v_flex().gap_2().p_3().rounded_lg().border_1().border_color(palette.divider).bg(palette.sidebar)
                    .child(row()
                        .child(self.button("Open",0,"Open file",false,cx))
                        .child(div().text_xs().text_color(palette.muted).child("or paste below"))
                        .child(div().flex_1())
                        .when(matches!(section,0|4), |d|d.child(self.button("Import files",0,if files {"Hide files"} else {"Supporting files"}, files,cx))))
                    .when(files && matches!(section,0|4), |d|d.child(row().child(key("Add refs")).when(section==0, |r|r.child(key("cURL files")).child(key("Postman files")))))
                    .child(self.accessibility.field(5,self.fields[5].read(cx).focus_handle(cx),&socket.kind)
                        .child(Input::new(&self.fields[5]).h(rems(8.))))))
                .children(review)
                .child(actions)
                .when(section==4, |d|d.child(note(if self.recommended_rules {
                    "Recommended rules also check operation IDs, summaries, and documented responses."
                } else {
                    "Structural rules check document structure, path bindings, and local references."
                }.into())))
                .when((section==4 && self.message.starts_with("Invalid OpenAPI")) || (section==5 && self.message=="No scripts found"),|d|d.child(note(self.message.clone())))
                .when_some(tests.filter(|_|section==5), |d, (_, tests)| {
                    d.child(
                        self.accessibility
                            .pane(v_flex().items_start().max_h(px(120.)), "test-picker", cx)
                            .overflow_y_scroll()
                            .children(tests.iter().enumerate().map(|(i, (name, _))| {
                                self.button(
                                    "Load test",
                                    i,
                                    name.clone(),
                                    self.test_pending == Some(i),
                                    cx,
                                )
                            })),
                    )
                })
                .when(section==0 && self.review_items().is_none(), |d|d.child(row().mt_2().pt_3().border_t_1().border_color(palette.divider)
                    .child(note("Export workspace".into())).child(div().flex_1()).child(key("Export YAML")))),
            cx,
        )
    }
}

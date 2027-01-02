use super::*;

fn body_bytes(response: &Response) -> usize {
    if let Some(large) = &response.large {
        return large.len;
    }
    match response.body.strip_prefix("Base64:\n") {
        Some(encoded) if response.binary => {
            let padding = encoded
                .as_bytes()
                .iter()
                .rev()
                .take(2)
                .filter(|&&b| b == b'=')
                .count();
            (encoded.len() * 3 / 4).saturating_sub(padding)
        }
        _ => response.body.len(),
    }
}
pub(super) fn body_size(response: &Response) -> String {
    let n = body_bytes(response);
    match n {
        0..1000 => format!("{n} B"),
        1000..1_000_000 => format!("{:.1} KB", n as f64 / 1000.),
        _ => format!("{:.2} MB", n as f64 / 1_000_000.),
    }
}

pub(super) struct ReplyRoute {
    response: std::sync::Weak<Response>,
    method: String,
    kind: String,
    url: String,
    query: String,
}

impl ReplyRoute {
    pub(super) fn new(response: &Arc<Response>, request: &Request) -> Self {
        Self {
            response: Arc::downgrade(response),
            method: request.method.clone(),
            kind: request.kind.clone(),
            url: request.url.clone(),
            query: request.query.clone(),
        }
    }
}

impl Client {
    pub(super) fn previous_method(&self, cx: &App) -> Option<&str> {
        let route = self.ui.reply_route.as_ref()?;
        if !self.request_visible()
            || !std::ptr::eq(
                route.response.as_ptr(),
                Arc::as_ptr(self.response.as_ref()?),
            )
        {
            return None;
        }
        let r = self.data.editor_request();
        let changed = route.method != r.method
            || route.kind != r.kind
            || self.fields[9].read(cx).text() != route.url.as_str()
            || route.query != r.query
            || r.query_change(&self.fields[2].read(cx).value()).is_some();
        changed.then_some(
            if matches!(route.kind.as_str(), "HTTP" | "GraphQL" | "SSE") {
                &route.method
            } else {
                &route.kind
            },
        )
    }

    pub(super) fn url_preview(&self, cx: &App) -> Result<(String, usize), String> {
        let r = self.data.editor_request();
        let raw = self.fields[9].read(cx).value();
        let raw = raw.trim();
        let query = r.query_change(&self.fields[2].read(cx).value());
        let query = query.as_deref().unwrap_or(&r.query).trim();
        let preview = if [raw, query]
            .iter()
            .any(|s| s.contains("{{") || s.contains("{%"))
        {
            let end = model::query_delimiter(raw, &['#'])?.unwrap_or(raw.len());
            let mut preview = raw[..end].to_owned();
            let query = query.strip_prefix('?').unwrap_or(query);
            if !query.is_empty() {
                match model::query_delimiter(&preview, &['?'])? {
                    None => preview.push('?'),
                    Some(i) if i + 1 < preview.len() => preview.push('&'),
                    _ => {}
                }
                preview.push_str(query);
            }
            preview
        } else if matches!(r.kind.as_str(), "WebSocket" | "SSE") {
            stream::url_with_query(raw, query)?.to_string()
        } else {
            http::url_with_query(raw, query)?.to_string()
        };
        let count = model::query_delimiter(&preview, &['?'])?.map_or(0, |i| {
            RowKind::Query
                .bulk_text(&preview[i + 1..])
                .lines()
                .filter(|s| !s.is_empty())
                .count()
        });
        Ok((preview, count))
    }
}

pub(super) fn row_parts(text: &str, headers: bool) -> (&str, &str) {
    let split = if headers {
        text.find(':')
    } else {
        model::query_delimiter(text, &['=']).ok().flatten()
    };
    split.map_or((text, ""), |p| (&text[..p], &text[p + 1..]))
}

impl Client {
    pub(super) fn request_rows_view(
        &self,
        kind: RowKind,
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Div {
        let headers = kind == RowKind::Headers;
        let title = match kind {
            RowKind::Query => "Query parameters",
            RowKind::Headers => {
                if self.data.editor_request().kind == "gRPC" {
                    "Metadata"
                } else {
                    "Request headers"
                }
            }
            RowKind::Form => "Form fields",
        };
        let key = |name| self.button(name, 0, name, false, cx);
        let tool = |name| {
            key(name)
                .border_0()
                .bg(transparent_black())
                .text_xs()
                .text_color(palette.secondary_text)
        };
        let raw = !self.row_mode;
        let target = if raw { self.panel } else { 47 };
        let bar = h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(div().text_xs().text_color(palette.muted).child(title))
            .child(div().flex_1())
            .when(headers, |d| {
                d.child(
                    self.button("Request authorization", 0, "Authorization", false, cx)
                        .border_0()
                        .bg(transparent_black())
                        .text_xs(),
                )
            })
            .when(
                kind == RowKind::Query && self.fields[9].read(cx).value().contains('?'),
                |d| d.child(tool("Extract query")),
            )
            .child(self.button(
                "Pick tag",
                target,
                "Insert tag",
                self.picker.as_ref().is_some_and(|p| p.target == target),
                cx,
            ))
            .child(tool(if raw { "Rows" } else { "Bulk edit" }));
        let pane = v_flex().w_full().gap_2().child(bar);
        if raw {
            return pane;
        }
        let rows = match self.data.editor_request().rows(kind) {
            Ok(rows) => rows,
            Err(error) => return pane.child(error),
        };
        let cell = || div().flex_1().min_w_0().truncate().px_2();
        let editing = self.row.is_some();
        let enabled = self.command_enabled("Select row", 0);
        let hover = palette.hover;
        let titles = h_flex()
            .border_b_1()
            .border_color(palette.divider)
            .text_color(palette.muted)
            .text_xs()
            .py_1()
            .child(div().w(rems(2.3)))
            .child(cell().child("Key"))
            .child(cell().child("Value"));
        let list = self
            .accessibility
            .pane(v_flex().w_full(), "request-rows", cx)
            .max_h(rems(14.))
            .overflow_y_scroll()
            .children(rows.iter().enumerate().map(|(i, &(on, text))| {
                let (name, value) = row_parts(text, headers);
                let label = format!(
                    "{} · {}  {}",
                    i + 1,
                    if on { "On" } else { "Off" },
                    name.chars().take(40).collect::<String>()
                );
                self.accessibility
                    .button("Select row", i, label.into(), enabled, cx)
                    .flex()
                    .items_center()
                    .w_full()
                    .flex_none()
                    .h(rems(2.))
                    .text_sm()
                    .border_b_1()
                    .border_color(palette.divider)
                    .when(self.row == Some(i), |d| {
                        d.bg(palette.selected)
                            .border_l_2()
                            .border_color(palette.accent)
                    })
                    .when(!on, |d| d.text_color(palette.muted))
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .hover(move |d| d.bg(hover))
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.dispatch("Select row", i, window, cx)
                            }))
                    })
                    .child(
                        div()
                            .w(rems(2.3))
                            .text_center()
                            .text_xs()
                            .text_color(if on { palette.accent } else { palette.muted })
                            .child(if on { "On" } else { "Off" }),
                    )
                    .child(cell().child(name.to_owned()))
                    .child(
                        cell()
                            .border_l_1()
                            .border_color(palette.divider)
                            .child(value.trim_start().to_owned()),
                    )
            }));
        pane.when_some(self.row, |pane, i| {
            pane.child(div().text_xs().text_color(palette.accent).child(format!(
                "Editing row {} · Enter to replace · Esc to cancel",
                i + 1
            )))
        })
        .child(
            v_flex()
                .border_1()
                .rounded_md()
                .border_color(palette.divider)
                .child(titles)
                .when(!rows.is_empty(), |d| d.child(list))
                .child(
                    h_flex()
                        .px_1()
                        .py_1()
                        .gap_1()
                        .child(
                            self.accessibility
                                .field(47, self.fields[47].read(cx).focus_handle(cx), "")
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.fields[47]).appearance(false))
                                .relative()
                                .children(self.completion_popup(47, Point::default(), cx)),
                        )
                        .child(key(if editing { "Replace row" } else { "Add row" }))
                        .when(editing, |d| {
                            d.child(self.button("Clear row", 0, "Cancel", false, cx))
                        }),
                ),
        )
        .when_some(self.row, |d, i| {
            d.child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(self.button(
                        "Toggle row",
                        0,
                        if rows.get(i).is_some_and(|r| r.0) {
                            "Disable"
                        } else {
                            "Enable"
                        },
                        false,
                        cx,
                    ))
                    .when(i > 0, |d| d.child(key("Earlier")))
                    .when(i + 1 < rows.len(), |d| d.child(key("Later")))
                    .child(key("Remove row")),
            )
        })
    }
    pub(super) fn paged_response(&self) -> Option<&Arc<Response>> {
        self.visible_response().filter(|r| {
            !r.binary
                && !self.headers
                && self.formatted.is_none()
                && !self.transcript
                && self.ui.active_tool != Some(Tool::Runner)
                && matches!(self.ui.response_tab, None | Some("Raw"))
                && (r.large.is_some() || r.body.len() > 128 * 1024)
        })
    }

    pub(super) fn current_response_page(&self) -> Option<(usize, &str)> {
        let response = self.paged_response()?;
        if let Some((owner, index, text)) = &self.response_page
            && owner.as_ptr() == Arc::as_ptr(response)
        {
            return Some((*index, text));
        }
        Some((
            0,
            &response.body[..response.body.ceil_char_boundary(crate::large_body::PAGE)],
        ))
    }

    pub(super) fn load_response_page(
        &mut self,
        target: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use crate::large_body::PAGE;
        let response = self.paged_response().ok_or("No paged response")?.clone();
        let count = body_bytes(&response).div_ceil(PAGE);
        let page = if target == 0 {
            self.fields[11].read(cx).value().trim().parse().unwrap_or(0)
        } else {
            target
        };
        if !(1..=count).contains(&page) {
            return Err(format!("Enter a page between 1 and {count}"));
        }
        self.fields[11].update(cx, |state, cx| state.set_value("", window, cx));
        let index = page - 1;
        let owner = Arc::downgrade(&response);
        let task = cx.background_executor().spawn(async move {
            if let Some(file) = &response.large {
                return String::from_utf8(file.read_page(index)?).map_err(|_| {
                    "Page is not valid UTF-8. Download the original bytes.".to_owned()
                });
            }
            let text = &response.body;
            Ok(
                text[text.ceil_char_boundary(index * PAGE)..text.ceil_char_boundary(page * PAGE)]
                    .to_owned(),
            )
        });
        self.page_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                if app
                    .paged_response()
                    .is_some_and(|r| Arc::as_ptr(r) == owner.as_ptr())
                {
                    match result {
                        Ok(text) => {
                            app.response_page = Some((owner, index, text));
                            app.response_editor = None;
                            app.response_scroll.set_offset(point(px(0.), px(0.)));
                        }
                        Err(error) => app.message = error,
                    }
                    cx.notify();
                }
            });
        }));
        Ok(())
    }

    pub(super) fn response_pager(&self, p: &theme::Palette, cx: &Context<Self>) -> Option<Div> {
        let r = self.paged_response()?;
        let total = body_bytes(r).div_ceil(crate::large_body::PAGE);
        let page = self.current_response_page()?.0 + 1;
        let button =
            |target, label: &'static str| self.button("Response:page", target, label, false, cx);
        Some(
            h_flex()
                .flex_none()
                .flex_wrap()
                .gap_1()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(p.divider)
                .child(
                    div()
                        .text_sm()
                        .text_color(p.secondary_text)
                        .child(format!("Page {page} of {total}")),
                )
                .when(page > 1, |d| d.child(button(page - 1, "Previous")))
                .when(page < total, |d| d.child(button(page + 1, "Next")))
                .child(
                    self.accessibility
                        .field(11, self.fields[11].read(cx).focus_handle(cx), "")
                        .w(rems(4.5))
                        .child(Input::new(&self.fields[11]).h(rems(1.8))),
                )
                .child(button(0, "Go"))
                .when(r.large.is_some(), |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .child("Find and Copy use this page · Download saves all"),
                    )
                }),
        )
    }

    pub(super) fn can_find_response(&self) -> bool {
        self.response_editor.is_some()
            && (!self.headers || self.ui.response_tab == Some("Header text"))
    }

    pub(super) fn response_tabs(&self, palette: &theme::Palette, cx: &Context<Self>) -> Div {
        let active = self.ui.response_tab;
        let json = self
            .visible_response()
            .is_some_and(|r| !r.binary && r.body.trim_start().starts_with(['{', '[']));
        let body = !self.headers && matches!(active, None | Some("Raw"));
        let tab = |action, label: &'static str, on| {
            self.button(action, 0, label, on, cx).px_1().text_sm()
        };
        let key = |action| self.button(action, 0, action, false, cx);
        let title = if self.headers {
            if active == Some("Header text") {
                "Header text"
            } else {
                "Header List"
            }
        } else {
            match active {
                Some("Test Results") => "Test Results",
                Some("Response cookies") => "Response Cookies",
                Some("Timeline") => "Request Timeline",
                Some("Raw") => "Raw Response",
                _ => "Response Body",
            }
        };
        let origin = match self.response_source {
            ResponseSource::History { .. } => "History",
            ResponseSource::Live => "Live",
            ResponseSource::Background => "Background",
            ResponseSource::Current if self.previous_method(cx).is_some() => "Previous",
            ResponseSource::Current => "Current",
        };
        let title = if let Some(response) = self.visible_response() {
            if body {
                let kind = if response.binary {
                    "Binary"
                } else if json {
                    "JSON"
                } else {
                    "Text"
                };
                format!("{origin} · {title} · {kind}")
            } else if active == Some("Test Results") {
                title.to_owned()
            } else {
                format!("{origin} · {title}")
            }
        } else {
            title.to_owned()
        };
        let tabs = v_flex().w_full().flex_none().child(
            h_flex()
                .flex_wrap()
                .w_full()
                .px_1()
                .border_b_1()
                .border_color(palette.divider)
                .child(tab(
                    "Preview",
                    if json { "JSON" } else { "Body" },
                    !self.headers && active.is_none(),
                ))
                .child(tab("Raw", "Raw", active == Some("Raw")))
                .child(tab("Raw headers", "Headers", self.headers))
                .when(
                    self.request_visible()
                        && matches!(self.data.editor_request().kind.as_str(), "HTTP" | "GraphQL"),
                    |d| {
                        d.child(tab(
                            "Response variables",
                            "Variables",
                            active == Some("Response variables"),
                        ))
                    },
                )
                .when(self.request_visible(), |d| {
                    d.child(
                        tab(
                            "Test Results",
                            "Test Results",
                            active == Some("Test Results"),
                        )
                        .when(self.ui.pending_tests.is_some(), |d| {
                            d.child(div().ml_1().text_xs().child("Running"))
                        })
                        .when_some(
                            self.ui
                                .test_result
                                .as_deref()
                                .filter(|_| self.ui.pending_tests.is_none()),
                            |d, result| {
                                let passed = result.starts_with("Script complete");
                                d.child(
                                    controls::icon(if passed { "check" } else { "close" })
                                        .ml_1()
                                        .text_color(theme::method(
                                            if passed { "GET" } else { "DELETE" },
                                            self.data.preferences.light,
                                        )),
                                )
                            },
                        ),
                    )
                })
                .child(tab(
                    "Response cookies",
                    "Cookies",
                    active == Some("Response cookies"),
                ))
                .child(tab("Timeline", "Timeline", active == Some("Timeline"))),
        );
        if active == Some("Response variables") {
            return tabs;
        }
        tabs.child(
            h_flex()
                .px_2()
                .min_h(rems(2.))
                .flex_wrap()
                .border_b_1()
                .border_color(palette.divider)
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(palette.muted)
                        .child(title),
                )
                .child(
                    h_flex()
                        .rounded_md()
                        .border_1()
                        .border_color(palette.divider)
                        .gap_1()
                        .when(self.can_find_response(), |d| d.child(key("Find response")))
                        .when(
                            body && self.visible_response().is_none_or(|r| r.large.is_none()),
                            |d| {
                                d.child(self.button(
                                    "Response options",
                                    0,
                                    if active == Some("Raw") {
                                        "Filter raw response"
                                    } else {
                                        "Filter response"
                                    },
                                    self.ui.drawer == Some("Response options"),
                                    cx,
                                ))
                            },
                        )
                        .when(self.headers, |d| {
                            d.child(
                                if active == Some("Header text") {
                                    self.button("Raw headers", 1, "Table", false, cx)
                                } else {
                                    self.button("Header text", 0, "View text", false, cx)
                                }
                                .border_0()
                                .text_xs()
                                .bg(transparent_black()),
                            )
                        })
                        .child(div().h(rems(1.)).w(px(1.)).bg(palette.divider))
                        .when(body, |d| {
                            d.child(key("Download")).when(
                                self.formatted.is_some()
                                    && !self.headers
                                    && self.ui.active_tool != Some(Tool::Runner),
                                |d| d.child(key("Save view")),
                            )
                        })
                        .when(
                            !body
                                || self
                                    .visible_response()
                                    .is_none_or(|r| r.large.is_none() || !r.binary),
                            |d| {
                                d.child(self.button(
                                    "Copy",
                                    0,
                                    if self.output().contains('\0') {
                                        "Copy Base64"
                                    } else {
                                        "Copy"
                                    },
                                    false,
                                    cx,
                                ))
                            },
                        )
                        .when(
                            self.request_visible() || self.ui.active_tool == Some(Tool::History),
                            |d| {
                                d.child(div().h(rems(1.)).w(px(1.)).bg(palette.divider))
                                    .child(self.button(
                                        "Expand response",
                                        0,
                                        if self.ui.response_expanded {
                                            "Restore split view"
                                        } else {
                                            "Expand response"
                                        },
                                        false,
                                        cx,
                                    ))
                            },
                        ),
                ),
        )
    }

    pub(super) fn header_list(
        &self,
        editor: &Entity<InputState>,
        preview: &str,
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Div {
        let pane = self
            .accessibility
            .response(editor.read(cx).focus_handle(cx));
        let Some(response) = self.visible_response().cloned() else {
            return pane;
        };
        let mut offset = 0;
        let lines: Vec<_> = preview
            .split_inclusive('\n')
            .filter_map(|line| {
                let start = offset;
                offset += line.len();
                line.contains(':').then_some(start..offset)
            })
            .collect();
        if lines.is_empty() {
            return pane
                .p_3()
                .text_color(palette.muted)
                .child("No response headers. Check the response status.");
        }
        let divider = palette.divider;
        let hover = palette.hover;
        let muted = palette.secondary_text;
        let client = cx.weak_entity();
        pane.child(
            uniform_list("response-header-table", lines.len(), move |range, _, _| {
                lines[range]
                    .iter()
                    .map(|line| {
                        let text = &response.headers[line.clone()];
                        let (key, value) = text.split_once(':').unwrap();
                        let owner = response.clone();
                        let client = client.clone();
                        let byte = line.start;
                        h_flex()
                            .id(("header", byte))
                            .tooltip(|window, cx| {
                                gpui_component::tooltip::Tooltip::new(
                                    "View text for full headers · Right-click for this value",
                                )
                                .build(window, cx)
                            })
                            .w_full()
                            .h(rems(2.))
                            .text_sm()
                            .hover(move |s| s.bg(hover))
                            .border_b_1()
                            .border_color(divider)
                            .on_mouse_down(MouseButton::Right, move |event, _, cx| {
                                let _ = client.update(cx, |app, cx| {
                                    app.pick_at(owner.clone(), byte, event.position, cx)
                                });
                            })
                            .child(
                                div()
                                    .w(relative(0.42))
                                    .px_2()
                                    .truncate()
                                    .text_color(muted)
                                    .child(key.trim().to_owned()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .px_2()
                                    .truncate()
                                    .border_l_1()
                                    .border_color(divider)
                                    .child(value.trim().to_owned()),
                            )
                    })
                    .collect::<Vec<_>>()
            })
            .size_full(),
        )
    }
}

use super::*;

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
                let split = if headers {
                    text.find(':')
                } else {
                    model::query_delimiter(text, &['=']).ok().flatten()
                };
                let (name, value) = split.map_or((text, ""), |p| (&text[..p], &text[p + 1..]));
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
                    .when(self.row == Some(i), |d| d.bg(palette.selected))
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
        pane.child(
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
                                .child(Input::new(&self.fields[47]).appearance(false)),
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
    pub(super) fn response_tabs(&self, palette: &theme::Palette, cx: &Context<Self>) -> Div {
        let active = self.ui.response_tab;
        let json = self
            .visible_response()
            .is_some_and(|r| !r.binary && r.body.trim_start().starts_with(['{', '[']));
        let body = !self.headers && matches!(active, None | Some("Raw"));
        let tab = |action, label: &'static str, on| {
            self.button(action, 0, label, on, cx).px_2().text_sm()
        };
        let key = |action| self.button(action, 0, action, false, cx);
        let title = if self.headers {
            "Header List"
        } else {
            match active {
                Some("Test Results") => "Test Results",
                Some("Response cookies") => "Response Cookies",
                Some("Timeline") => "Request Timeline",
                Some("Raw") => "Raw Response",
                _ => "Response Body",
            }
        };
        v_flex()
            .w_full()
            .flex_none()
            .child(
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
                    .when(self.request_visible(), |d| {
                        d.child(tab(
                            "Test Results",
                            "Test Results",
                            active == Some("Test Results"),
                        ))
                    })
                    .child(tab(
                        "Response cookies",
                        "Cookies",
                        active == Some("Response cookies"),
                    ))
                    .child(tab("Timeline", "Timeline", active == Some("Timeline"))),
            )
            .child(
                h_flex()
                    .px_2()
                    .min_h(rems(2.))
                    .border_b_1()
                    .border_color(palette.divider)
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(palette.muted)
                            .child(title),
                    )
                    .when(body, |d| {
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
                    })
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
                    .when(body, |d| d.child(key("Download")))
                    .child(self.button(
                        "Copy",
                        0,
                        if self.output().contains('\0') {
                            "Copy Base64"
                        } else {
                            "Copy"
                        },
                        false,
                        cx,
                    )),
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
                .child("No response headers.");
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

use super::*;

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
        let palette = theme::Palette::new(prefs.light, prefs.nocturne);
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

    pub(super) fn history_view(&self, palette: &theme::Palette, cx: &Context<Self>) -> Div {
        let selected = &self.data.editor_request().id;
        let entries = self
            .data
            .history
            .iter()
            .enumerate()
            .filter(|(_, entry)| !self.request_history || &entry.request.id == selected);
        let limit = (self.collections.history_page + 1) * history_db::PAGE;
        let mut visible = entries.peekable();
        let empty = visible.peek().is_none();
        let mut list = self
            .accessibility
            .pane(v_flex().flex_1().min_h_0().items_start(), "history", cx)
            .overflow_y_scroll()
            .overflow_x_hidden();
        for (i, h) in visible.by_ref().take(limit) {
            let timestamp = h.recorded_label();
            let active =
                matches!(self.response_source,ResponseSource::History{index,..} if index==i);
            let entry = self.button(
                "History",
                i,
                format!("{}  {}", h.response.status, h.request.name),
                active,
                cx,
            );
            list = list.child(
                v_flex()
                    .w_full()
                    .flex_none()
                    .py_2()
                    .items_start()
                    .border_b_1()
                    .border_color(palette.divider)
                    .child(entry)
                    .child(
                        div()
                            .px_2()
                            .text_xs()
                            .text_color(palette.muted)
                            .child(h.context_label()),
                    )
                    .when(!timestamp.is_empty(), |d| {
                        d.child(
                            div()
                                .px_2()
                                .text_xs()
                                .child(format!("{timestamp} · {} ms", h.response.elapsed_ms)),
                        )
                    }),
            );
        }
        let scope = if self.request_history {
            "This request"
        } else {
            "All requests"
        };
        let clear = if self.request_history {
            "Clear request history"
        } else {
            "Clear all history"
        };
        v_flex()
            .size_full()
            .p_5()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("History"),
                    )
                    .child(self.button("History scope", 0, scope, self.request_history, cx)),
            )
            .when(empty, |d| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(palette.muted)
                        .child("No saved responses in this view."),
                )
            })
            .child(list)
            .when(!empty, |d| {
                d.child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .when(visible.peek().is_some(), |row| {
                            row.child(self.button("History more", 0, "Load older", false, cx))
                        })
                        .child(self.button("Clear history", 0, clear, false, cx)),
                )
            })
    }
    pub(super) fn console_view(&self, cx: &Context<Self>) -> Div {
        self.tool_view(
            "session-console",
            "Console",
            v_flex()
                .font_family("Consolas")
                .text_sm()
                .gap_2()
                .when(self.ui.messages.is_empty(), |d| d.child("No messages yet."))
                .children(
                    self.ui
                        .messages
                        .iter()
                        .rev()
                        .cloned()
                        .map(|m| div().child(m)),
                ),
            cx,
        )
    }
    pub(super) fn import_view(&self, cx: &Context<Self>) -> Div {
        if let Some(review) = self.environment_review(cx) {
            return self.tool_view("import-review", "Import environment", review, cx);
        }
        let key = |name| self.button(name, 0, name, false, cx);
        let row = || h_flex().flex_wrap().gap_2();
        let label = |name: &'static str| {
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_sm()
                .child(name)
        };
        let tests = self
            .imported_tests
            .as_ref()
            .filter(|(source, _)| *source == self.fields[5].read(cx).value());
        self.tool_view(
            "import-spec",
            "Import / Spec",
            v_flex()
                .gap_3()
                .child(
                    row()
                        .child(key("Open"))
                        .child(key("Add refs"))
                        .child(key("cURL files"))
                        .child(key("Postman files"))
                        .child(key("HAR + history")),
                )
                .child(self.tool_field(5, cx))
                .child(
                    row()
                        .child(key("Import"))
                        .child(key("Import env"))
                        .when(self.data.editor_request().kind == "WebSocket", |d| {
                            d.child(key("Import messages"))
                        }),
                )
                .child(label("Specification"))
                .child(
                    row()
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
                        ))
                        .child(key("Lint"))
                        .child(key("List tests"))
                        .child(key("Export YAML")),
                )
                .when_some(tests, |d, (_, tests)| {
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
                }),
            cx,
        )
    }
}

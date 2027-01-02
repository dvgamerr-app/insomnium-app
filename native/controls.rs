use super::*;
use gpui_component::tooltip::Tooltip;
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ReportView {
    Results,
    Text,
    Failures,
    Passed,
    Preview,
}

pub(super) struct Report {
    pub response: Arc<Response>,
    starts: Vec<usize>,
    pub failures: Vec<usize>,
}

impl Client {
    pub(super) fn index_report(&mut self, response: Arc<Response>) {
        self.report_view = ReportView::Results;
        self.ui.runner_picker = None;
        let mut starts = Vec::new();
        let mut failures = Vec::new();
        let mut offset = 0;
        let mut failed = false;
        for line in response.body.split_inclusive('\n') {
            if !line.starts_with("    ") {
                failed = report_row(line).1.starts_with("FAIL ");
            }
            if failed {
                failures.push(starts.len());
            }
            starts.push(offset);
            offset += line.len();
        }
        self.runner_report = Some(Arc::new(Report {
            response,
            starts,
            failures,
        }));
    }
}

fn report_row(line: &str) -> (&str, &str) {
    line.split_once(" · ")
        .filter(|(prefix, _)| prefix.starts_with("Row "))
        .unwrap_or(("", line))
}

pub(super) fn report_list(
    report: Arc<Report>,
    failed_only: bool,
    light: bool,
    palette: &theme::Palette,
) -> impl IntoElement + use<> {
    let (muted, border, background) = (palette.muted, palette.divider, palette.sidebar);
    let (id, count) = if failed_only {
        ("runner-failures", report.failures.len())
    } else {
        ("runner-results", report.starts.len())
    };
    uniform_list(id, count, move |range, _, _| {
        let Report {
            response,
            starts,
            failures,
        } = report.as_ref();
        range
            .map(|i| {
                let i = if failed_only { failures[i] } else { i };
                let end = starts.get(i + 1).copied().unwrap_or(response.body.len());
                let line = response.body[starts[i]..end].trim_end();
                let test = line.starts_with("    ");
                let (row, content) = report_row(line);
                let (verdict, content) = content
                    .trim()
                    .split_once(' ')
                    .filter(|(v, _)| matches!(*v, "PASS" | "FAIL"))
                    .unwrap_or(("", content));
                let (title, detail) = if test {
                    (content.trim(), "")
                } else {
                    content.split_once(" — ").unwrap_or((content, ""))
                };
                let tone = theme::method(if verdict == "FAIL" { "DELETE" } else { "GET" }, light);
                h_flex()
                    .w_full()
                    .h(rems(2.))
                    .px_3()
                    .gap_2()
                    .text_sm()
                    .when(!test, |d| {
                        d.bg(background).border_t_1().border_color(border)
                    })
                    .when(test, |d| d.pl_8())
                    .when(!row.is_empty(), |d| {
                        d.child(div().text_xs().text_color(muted).child(row.to_owned()))
                    })
                    .when(!verdict.is_empty(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(tone)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(verdict.to_owned()),
                        )
                    })
                    .child(
                        div()
                            .whitespace_nowrap()
                            .when(!test, |d| d.font_weight(FontWeight::SEMIBOLD))
                            .child(title.to_owned()),
                    )
                    .when(!detail.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(muted)
                                .text_xs()
                                .child(detail.to_owned()),
                        )
                    })
            })
            .collect::<Vec<_>>()
    })
    .flex_1()
    .w_full()
    .min_h(px(100.))
}

pub(super) fn sidebar_badge(label: &str) -> String {
    match label {
        "GraphQL" => "GQL".into(),
        "WebSocket" => "WS".into(),
        "QUERY" => "QRY".into(),
        "DELETE" => "DEL".into(),
        "PATCH" => "PTCH".into(),
        "OPTIONS" => "OPT".into(),
        other => other.chars().take(4).collect(),
    }
}

pub(super) fn icon(name: &str) -> Div {
    let glyph = match name {
        "home" => "\u{e80f}",
        "back" => "\u{e72b}",
        "refresh" => "\u{e72c}",
        "minus" => "\u{e738}",
        "checkbox" => "\u{e739}",
        "checked" => "\u{e73a}",
        "up" => "\u{e74a}",
        "down" => "\u{e74b}",
        "enter" => "\u{e751}",
        "undo" => "\u{e7a7}",
        "warning" => "\u{e7ba}",
        "star" => "\u{e735}",
        "lock" => "\u{e72e}",
        "chevron-left" => "\u{e76b}",
        "layers" => "\u{e81e}",
        "chevron-down" => "\u{e70d}",
        "chevron-right" => "\u{e76c}",
        "search" => "\u{e721}",
        "expand" => "\u{e740}",
        "restore" => "\u{e73f}",
        "settings" => "\u{e713}",
        "plus" => "\u{e710}",
        "more" => "\u{e712}",
        "folder" => "\u{e8b7}",
        "history" => "\u{e81c}",
        "play" => "\u{e768}",
        "terminal" => "\u{e756}",
        "send" => "\u{e724}",
        "copy" => "\u{e8c8}",
        "download" => "\u{e896}",
        "close" => "\u{e711}",
        "check" => "\u{e73e}",
        "code" => "\u{e943}",
        "pin" => "\u{e718}",
        "filter" => "\u{e71c}",
        "link" => "\u{e71b}",
        "attach" => "\u{e723}",
        "save" => "\u{e74e}",
        "import" => "\u{e8b5}",
        "network" => "\u{e968}",
        "signing" => "\u{e72e}",
        "moon" => "\u{e708}",
        _ => return div(),
    };
    static FALLBACKS: OnceLock<FontFallbacks> = OnceLock::new();
    let mut font = font("Segoe Fluent Icons");
    font.fallbacks = Some(
        FALLBACKS
            .get_or_init(|| FontFallbacks::from_fonts(vec!["Segoe MDL2 Assets".to_owned()]))
            .clone(),
    );
    div()
        .flex_none()
        .font(font)
        .text_size(rems(0.875))
        .line_height(relative(1.))
        .child(glyph)
}

pub(super) fn drag_grip(
    id: (&'static str, usize),
    palette: &theme::Palette,
    enabled: bool,
) -> Stateful<Div> {
    let highlight = palette.text;
    let gap = rems(0.14);
    let dots = (0..3).map(|_| {
        h_flex().gap(gap).children((0..2).map(|_| {
            div()
                .size(rems(0.17))
                .rounded_full()
                .bg(palette.muted)
                .when(enabled, |dot| {
                    dot.group_hover("drag-grip", move |s| s.bg(highlight))
                })
        }))
    });
    v_flex()
        .id(id)
        .group("drag-grip")
        .flex_none()
        .items_center()
        .justify_center()
        .gap(gap)
        .children(dots)
        .when(enabled, |grip| {
            grip.cursor_move()
                .tooltip(|window, cx| Tooltip::new("Drag to reorder").build(window, cx))
        })
}

fn gitlab_icon() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |bounds, (), window, _| {
            let unit = bounds.size.width / 24.;
            let pos = |x, y| bounds.origin + point(unit * x, unit * y);
            let mut path = gpui::PathBuilder::fill();
            path.move_to(pos(12., 22.));
            for (x, y) in [
                (2., 14.),
                (1., 11.),
                (4., 2.),
                (7.5, 9.),
                (16.5, 9.),
                (20., 2.),
                (23., 11.),
                (22., 14.),
            ] {
                path.line_to(pos(x, y));
            }
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(0xfc6d26));
            }
        },
    )
    .size(rems(1.))
    .flex_none()
}

fn branch_icon(color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let unit = bounds.size.width / 18.;
            let area = |x, y, w, h| Bounds {
                origin: bounds.origin + point(unit * x, unit * y),
                size: size(unit * w, unit * h),
            };
            for (x, y, width, height) in [
                (4.25, 6., 1.5, 6.),
                (5.5, 9.75, 7.75, 1.5),
                (11.75, 6., 1.5, 4.),
            ] {
                window.paint_quad(fill(area(x, y, width, height), color));
            }
            for (x, y) in [(2.25, 1.), (9.75, 1.), (2.25, 11.5)] {
                window.paint_quad(quad(
                    area(x, y, 5.5, 5.5),
                    unit * 2.75,
                    transparent_black(),
                    unit * 1.4,
                    color,
                    BorderStyle::default(),
                ));
            }
        },
    )
    .size(rems(0.95))
    .flex_none()
}

impl Client {
    pub(super) fn request_rename_input(
        &self,
        action: &str,
        index: usize,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let (source, input) = self.ui.renaming.as_ref()?;
        let target = self
            .tree
            .rename_id
            .as_ref()
            .map_or(index == self.data.selected, |id| {
                self.data.requests.get(index).is_some_and(|r| &r.id == id)
            });
        (*source == action && target).then(|| self.rename_input(6, input, cx))
    }

    pub(super) fn rename_input(
        &self,
        field: usize,
        input: &Entity<InputState>,
        cx: &Context<Self>,
    ) -> Div {
        let button = |action, label: &'static str| {
            self.button(action, 0, label, false, cx)
                .min_w_0()
                .size(rems(1.4))
                .px_0()
                .rounded_sm()
        };
        let actions = h_flex()
            .flex_none()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(button("Tree:apply", "Apply"))
            .child(button("Tree:cancel", "Cancel"));
        self.accessibility
            .field(field, input.read(cx).focus_handle(cx), "")
            .min_w_0()
            .child(Input::new(input).h(rems(1.75)).py_0().suffix(actions))
    }

    pub(super) fn button(
        &self,
        action: &'static str,
        i: usize,
        label: impl Into<SharedString>,
        active: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let label = label.into();
        let enabled = if self.clone_dialog_open() && self.exit_prompt.is_none() {
            self.clone_command_enabled(action, cx)
        } else {
            self.command_enabled(action, i)
                && (!matches!(action, "Run script" | "Run with response")
                    || !self.fields[26].read(cx).value().trim().is_empty())
        };
        let access_name = match action {
            "Editor font −" | "Editor font +" => Some(action.into()),
            "History" => Some(format!(
                "History · {label}{}",
                if active { " · Selected" } else { "" }
            )),
            "Row:menu" => self
                .data
                .requests
                .get(i)
                .map(|r| format!("Request actions · {}", r.name)),
            "Collection:tools" | "Tree:add" => self
                .sidebar
                .fold_paths
                .get(i)
                .map(|path| format!("{action} · {}", path.trim_end_matches('/'))),
            "Dock:open"
                if self.git_ui.branch.is_some() && !self.data.preferences.git_disconnected =>
            {
                Some(format!(
                    "Dock:open · {} · {label}",
                    self.git_ui.sync_status().1
                ))
            }
            "Git:diff" | "Dock:diff" => self
                .git_ui
                .changes
                .get(i)
                .map(|change| format!("{action} · {}", change.path)),
            "Search commands" => Some("Search commands · Search commands (Ctrl+K)".into()),
            "Protocol" if i == 0 && self.data.editor_request().uses_http_method() => Some(format!(
                "Protocol · {label} · {}",
                self.fields[8].read(cx).value()
            )),
            "Workspace switch" => Some(format!("Workspace · {label}")),
            "Environment switch" => Some(format!("Tab · Environment · {label}")),
            "ReqNet:defaults" => Some(label.to_string()),
            "Settings" | "Git" | "Runner" | "Import / Spec" | "Network" | "Signing" => {
                Some(format!("Tab · {action}"))
            }
            _ => None,
        };
        let wrapper = if let Some(name) = access_name {
            self.accessibility
                .button_with_name(action, i, label.clone(), name, enabled, cx)
        } else {
            self.accessibility
                .button(action, i, label.clone(), enabled, cx)
        };
        let collection_tab = action == "Tool" && self.ui.tools[i].tool == Tool::Manage;
        let click = cx.listener(move |app, event: &ClickEvent, window, cx| {
            if matches!(app.ui.drawer, Some("Workspace:add" | "Workspace:actions")) {
                cx.stop_propagation();
            }
            if app.clone_dialog_open() {
                cx.stop_propagation();
                app.dispatch(action, i, window, cx);
                if action == "Collection:repository" && event.click_count() == 2 {
                    app.dispatch("Clone:submit", 0, window, cx);
                }
                return;
            }
            if collection_tab && event.click_count() == 2 && app.tool_index() == Some(i) {
                app.dispatch("Manage:rename", 0, window, cx);
            } else if matches!(action, "Select" | "SelectTab")
                && i == app.data.selected
                && app.request_visible()
                && app.job.is_none()
            {
                if event.click_count() == 2 {
                    app.begin_rename(action, window, cx);
                } else if app.ui.renaming.is_some() {
                    app.finish_rename(true, window, cx);
                }
            } else {
                app.dispatch(action, i, window, cx);
            }
            if matches!(action, "Select" | "Fold") && app.ui.renaming.is_none() {
                app.accessibility.focus_row(action, i, window);
            }
        });
        let light = self.data.preferences.light;
        let palette = theme::Palette::new(&self.data.preferences);
        let sidebar_row = matches!(action, "Select" | "Fold");
        let sidebar_action = matches!(action, "Tree:add" | "Collection:tools" | "Row:menu");
        let row = sidebar_row || action == "History";
        let close_tab = matches!(action, "Close request" | "Close tool");
        let strip_tab = close_tab || matches!(action, "SelectTab" | "Tool");
        let request_tab = strip_tab || action == "Runner";
        let tab = (self.clone_dialog_open()
            && matches!(
                action,
                "Collection:github" | "Collection:gitlab" | "Collection:url"
            ))
            || matches!(
                action,
                "Tab"
                    | "Workspace:general"
                    | "Workspace:git"
                    | "Preview"
                    | "Raw"
                    | "Test Results"
                    | "Response variables"
                    | "Raw headers"
                    | "Response cookies"
                    | "Timeline"
                    | "Report view"
                    | "Manage section"
                    | "Settings section"
                    | "Import section"
                    | "Env section"
            )
            || request_tab;
        let primary = matches!(
            action,
            "Send"
                | "Apply method"
                | "Insert expression"
                | "Insert at cursor"
                | "Env apply"
                | "Import"
                | "Import env"
                | "Import messages"
                | "HAR + history"
                | "Lint"
                | "List tests"
                | "Auth setup"
                | "Auth save"
                | "Runner retry"
                | "Runner again"
                | "Send options"
                | "Git:sync"
                | "Git:account-save"
                | "Git:resolve-sync"
                | "Exit:save"
                | "Clone:submit"
                | "Clone:existing"
                | "Workspace:create"
                | "Collection:submit"
                | "Collection:another"
        );
        let primary = matches!(
            action,
            "Dock:github" | "Dock:connect" | "Dock:check" | "Dock:commit"
        ) || primary
            || (action == "Run all" && i == 0)
            || (action == "Run + tests" && i == 1)
            || (action == "Git:close-diff" && i == 2)
            || (action == "Git:done" && label.as_ref() == "Done");
        let git_row = matches!(
            action,
            "Dock:diff" | "Git:diff" | "Git:incoming" | "Git:outgoing"
        );
        let flat = git_row
            || matches!(
                action,
                "Tree:add"
                    | "Row:menu"
                    | "Collection:tools"
                    | "Change type"
                    | "Custom method"
                    | "Choose method"
                    | "Choose protocol"
                    | "Body type"
                    | "Auth choice"
                    | "Auth type"
                    | "Switch tool"
                    | "Switch request"
                    | "Workspace:recent"
                    | "Workspace:new"
                    | "Workspace:open"
                    | "Workspace:clone"
                    | "Workspace:settings"
                    | "Dock:open"
                    | "Git:changes"
                    | "Git:team"
                    | "Git:toggle"
                    | "Git:quick"
                    | "Git:branches"
            );
        let hover = if primary {
            palette.primary_hover
        } else if row && active {
            palette.selected
        } else {
            palette.hover
        };
        let wrapper = wrapper
            .relative()
            .flex()
            .items_center()
            .text_sm()
            .whitespace_nowrap()
            .text_color(palette.text)
            .when(!row, |button| button.flex_none())
            .when(!tab && !primary, |button| button.rounded_md())
            .when(active && !sidebar_row && !tab && !primary, |button| {
                button.bg(palette.selected)
            })
            .when(!enabled, |button| button.opacity(0.48))
            .when(enabled, |button| {
                button
                    .cursor_pointer()
                    .when(!sidebar_row && !sidebar_action && !strip_tab, |button| {
                        button.hover(move |style| style.bg(hover))
                    })
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(click)
            });

        if action == "Accent color" {
            let swatch = theme::ACCENTS[i].swatch(light);
            return wrapper
                .size(rems(1.875))
                .justify_center()
                .rounded_full()
                .border_2()
                .border_color(if active { swatch } else { palette.workspace })
                .child(
                    div()
                        .size(rems(1.4))
                        .rounded_full()
                        .bg(swatch)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(if light { 0xffffff } else { 0x101116 }))
                        .when(active, |d| d.child(icon("check"))),
                )
                .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx));
        }
        if let Some(content) = self.chrome_button(action, &label, &palette) {
            return wrapper
                .h(super::chrome::TITLE_CONTROL_SIZE)
                .when(action == "Search commands", |button| {
                    button.border_1().border_color(palette.divider)
                })
                .child(content)
                .when(action == "Settings" && !active, |button| {
                    button.tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                });
        }

        if action == "Edit tag" {
            return wrapper
                .size(rems(1.8))
                .justify_center()
                .text_color(palette.muted)
                .child(icon("code"))
                .tooltip(|window, cx| {
                    Tooltip::new("Edit expression before inserting").build(window, cx)
                });
        }
        if action == "Choose tag"
            && let Some(picker) = self.picker.as_ref()
        {
            let expression = &picker.options[i].1;
            let (name, source) = if let Some(parts) = label.split_once(" · Output · ") {
                parts
            } else if let Some(response) = label.strip_prefix("Response · ") {
                (response, "Response")
            } else if let Some(field) = label.strip_prefix("Request · ") {
                (field, "Request")
            } else {
                label.rsplit_once(" · ").unwrap_or((expression, "Built-in"))
            };
            return wrapper
                .w_full()
                .h(rems(2.))
                .px_2()
                .gap_2()
                .when(picker.completion.is_some(), |d| d.flex_none().text_sm())
                .when(active && picker.completion.is_none(), |d| {
                    d.child(div().text_color(palette.accent).child(icon("check")))
                })
                .child(div().flex_1().min_w_0().truncate().child(name.to_owned()))
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.secondary_text)
                        .max_w(rems(13.))
                        .truncate()
                        .child(source.to_owned()),
                );
        }

        if action == "Switch request" {
            let r = &self.data.requests[i];
            return wrapper.w_full().px_2().py_1().child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .child(format!("{}  {}", r.request_badge(), r.name)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.muted)
                            .truncate()
                            .child(Workspace::scope(r)),
                    ),
            );
        }

        if action == "History group" {
            return wrapper
                .w_full()
                .flex_none()
                .gap_2()
                .px_2()
                .h(rems(1.9))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.secondary_text);
        }
        if action == "History" {
            return wrapper
                .w_full()
                .min_w_0()
                .flex_none()
                .px_2()
                .py_1()
                .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx));
        }
        if sidebar_row {
            let mut content = h_flex().gap_2().w_full().px_2();
            if action == "Select" {
                let request = &self.data.requests[i];
                content = content.child(
                    div()
                        .flex_none()
                        .w(rems(2.15))
                        .font_family("Consolas")
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::method(request.request_badge(), light))
                        .child(sidebar_badge(request.request_badge())),
                );
                if request.pinned {
                    content = content.child(icon("pin").text_color(palette.muted));
                }
                // Let GPUI remeasure the label after flex assigns the remaining width.
                content = content.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .line_clamp(1)
                        .text_overflow(gpui::TextOverflow::Truncate("...".into()))
                        .child(request.name.clone()),
                );
                if let Some(code) = self.sidebar_status(i, cx).and_then(|status| {
                    status.split_ascii_whitespace().next().filter(|token| {
                        token.len() == 3 && token.bytes().all(|b| b.is_ascii_digit())
                    })
                }) {
                    let color = match code.as_bytes()[0] {
                        b'2' => theme::method("GET", light),
                        b'3' => theme::method("POST", light),
                        b'4' | b'5' => theme::method("DELETE", light),
                        _ => palette.muted.into(),
                    };
                    content = content.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(color)
                            .child(code.to_owned()),
                    );
                }
            } else {
                let (arrow, name) = label.split_once(' ').unwrap_or(("", label.as_ref()));
                content = content
                    .gap_3()
                    .child(
                        icon(if arrow == "Collapsed" {
                            "chevron-right"
                        } else {
                            "chevron-down"
                        })
                        .text_color(palette.muted),
                    )
                    .child(icon("folder").text_size(rems(1.)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .flex_1()
                            .id(("group-label", i))
                            .on_click(cx.listener(move |app, event: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                if event.click_count() == 2 {
                                    app.dispatch("Collection:tools", i, window, cx);
                                    app.dispatch("Tree:rename", 0, window, cx);
                                } else {
                                    app.dispatch("Manage:open", i, window, cx);
                                    app.accessibility.focus_row("Fold", i, window);
                                }
                            }))
                            .child(name.to_owned()),
                    );
            }
            return wrapper.h_full().w_full().child(content);
        }

        let icon_name = match action {
            "EnvUI:new" if self.env_editor.create => Some("close"),
            "Workspace:add" | "EnvUI:new" => Some("plus"),
            "Workspace:actions" | "Script actions" => Some("more"),
            "Insert example" => Some("plus"),
            "Copy output" => Some("copy"),
            "Remove output" => Some("close"),
            "Script examples" if i == 1 => Some("close"),
            "Collection:options" if self.clone_dialog_open() => None,
            "Workspace:cancel" | "Clone:cancel" if i == 1 => Some("close"),
            "Tree:add" | "Collection:menu" | "Editor font +" | "Zoom +" => Some("plus"),
            "Editor font −" | "Zoom −" => Some("minus"),
            "Runner rounds" | "Runner vus" => Some(if i == 0 { "minus" } else { "plus" }),
            "Collection:tools" | "Var:menu" | "Collection:options" => Some("more"),
            "Tab list" | "Dock:commit-options" => Some("chevron-down"),
            "Runner up" => Some("up"),
            "Runner down" => Some("down"),
            "SettingsUI:reset" => Some("undo"),
            "Dock:back" => Some("back"),
            "Dock:refresh" => Some("refresh"),
            "Dock:settings" => Some("settings"),
            "Dock:close" | "Git:toggle" if label.as_ref() == "Close" => Some("close"),
            "Git:close-diff" if i == 0 => Some("close"),
            "Manage:menu" | "Row:menu" | "More" | "Request options" => Some("more"),
            "New" if i == 1 => Some("plus"),
            "Pick tag" if matches!(i, 0..=2 | 9 | 47) => Some("code"),
            "Find response" => Some("search"),
            "Expand response" => Some(if self.ui.response_expanded {
                "restore"
            } else {
                "expand"
            }),
            "Response options" => Some("filter"),
            "Download" => Some("download"),
            "Tree:apply" => Some("check"),
            "Tree:cancel" | "Close tab" | "Close request" | "Close tool" => Some("close"),
            "Send options" => Some("chevron-down"),
            "Pin" => Some("pin"),
            "Filter collection" => Some("filter"),
            "Copy" => Some("copy"),
            "Save" => Some("save"),
            "Attach" => Some("attach"),
            "Import / Spec" => Some("import"),
            "Network" => Some("network"),
            "Signing" => Some("signing"),
            _ => None,
        };
        let prompt = match action {
            "Tree:add" => "Add to collection",
            "Collection:menu" => "Add collection",
            "Workspace:add" => "Add workspace",
            "Workspace:actions" => "Workspace actions",
            "Script actions" => "More script actions",
            "Script examples" if i == 1 => "Close examples",
            "Insert example" => "Insert at cursor",
            "Workspace:cancel" | "Clone:cancel" => "Close",
            "EnvUI:new" if self.env_editor.create => "Cancel new environment",
            "EnvUI:new" => "New environment",
            "Collection:tools" => "Collection actions",
            "Var:menu" => "Variable actions",
            "Collection:options" if !self.git_ui.dock.is_empty() => "Account options",
            "Collection:options" => "Account and folder options",
            "Tab list" => "Show open tabs",
            "Editor font +" => "Increase editor font size",
            "Editor font −" => "Decrease editor font size",
            "Zoom +" => "Zoom in",
            "Zoom −" => "Zoom out",
            "Runner rounds" | "Runner vus" if i == 0 => "Decrease",
            "Runner rounds" | "Runner vus" => "Increase",
            "Runner up" => "Move up",
            "Runner down" => "Move down",
            "SettingsUI:reset" => "Reset to default",
            "Git:toggle" | "Git:close-diff" | "Dock:close" => "Close",
            "Dock:settings" => "Workspace Git settings",
            "Dock:refresh" => "Refresh Git status",
            "Dock:back" => "Back to Git setup",
            "Dock:commit-options" => "More save options",
            "Copy" if label.as_ref() == "Copy Base64" => "Copy response as Base64",
            "Copy" if self.headers => "Copy all response headers",
            "Copy" if self.ui.response_tab == Some("Timeline") => "Copy timeline",
            "Copy" if self.ui.response_tab == Some("Test Results") => "Copy test results",
            "Copy" if self.ui.response_tab == Some("Response cookies") => "Copy response cookies",
            "Copy" if self.transcript && self.ui.response_tab.is_none() => "Copy full transcript",
            "Find response" => "Find in preview (Ctrl+F)",
            "Expand response" if self.ui.response_expanded => "Restore split view (Esc)",
            "Expand response" => "Expand response",
            "Download" => "Save response to file",
            "Timeline" => "View request timings",
            "Copy" if self.paged_response().is_some_and(|r| r.large.is_some()) => {
                "Copy current page"
            }
            "Copy" => "Copy response body",
            "Pick tag" => "Insert template tag",
            "Attach" if http::editor_mode(self.data.editor_request()) == "multipart" => {
                "Append a file to the multipart body"
            }
            "Attach" => "Choose a file to replace the body with binary data",
            "Pin" if active => "Unpin request",
            "Filter collection" if active => "Show all collections",
            "Filter collection" => "Search only this collection",
            "Response options" => "Format, filter or preview response",
            "New" => "New request",
            "More" => "More actions",
            "Row:menu" => "Request actions",
            "Manage:menu" => "Collection actions",
            "Tree:apply" => "Apply (Enter)",
            "Tree:cancel" => "Cancel (Esc)",
            _ => action,
        };
        let display: SharedString = match (action, label.as_ref()) {
            ("Git:changes" | "Git:team" | "Git:recent" | "Cookie:fold" | "Runner toggle", text) => {
                text.split_once(' ')
                    .map_or(text, |(_, name)| name)
                    .to_owned()
                    .into()
            }
            ("EOF", _) => "Close input (EOF)".into(),
            ("Dismiss tags", _) => "Cancel".into(),
            ("Insert expression", _) => "Insert tag".into(),
            ("Tag page", "Previous tags") => "Previous".into(),
            ("Tag page", _) => "Next".into(),
            ("Response cookies", _) => "Cookies".into(),
            ("Format body", _) => "Format".into(),
            _ => label.clone(),
        };
        let prefix = match action {
            "Home" | "SettingsUI:back" => Some("back"),
            "Git:close-diff" if i == 1 => Some("back"),
            "Protocol" if i == 1 => Some("chevron-left"),
            "Runner toggle" | "Git:check" => Some(if active { "checked" } else { "checkbox" }),
            "Git:changes" | "Git:team" | "Git:recent" | "Cookie:fold" => {
                Some(if label.starts_with("Collapsed ") {
                    "chevron-right"
                } else {
                    "chevron-down"
                })
            }
            "Dock:url" => Some("link"),
            "Send" => Some("send"),
            "Workspace:new-options" => Some(if active {
                "chevron-down"
            } else {
                "chevron-right"
            }),
            "Workspace:new-git" => Some(if active { "checked" } else { "checkbox" }),
            "Workspace:new" => Some("plus"),
            "Workspace:open" => Some("folder"),
            "Workspace:recent" => Some("layers"),
            "Workspace:settings" => Some("settings"),
            "Console" => Some("terminal"),
            "Runner" | "Run + tests" | "Run all" if action == "Runner" || primary => Some("play"),
            "History panel" => Some("history"),
            "Format body" => Some("code"),
            _ => None,
        };
        let mut content = h_flex().gap_2().when(
            active
                && matches!(
                    action,
                    "Workspace:recent"
                        | "Choose env"
                        | "Base environment"
                        | "Choose tag"
                        | "Pin"
                        | "Body type"
                ),
            |row| row.child(div().text_color(palette.accent).child(icon("check"))),
        );
        if matches!(
            action,
            "Choose method" | "Choose protocol" | "Custom method"
        ) {
            content = content.child(
                div()
                    .w(rems(0.8))
                    .text_color(palette.accent)
                    .when(active, |d| d.child(icon("check"))),
            );
        }
        if action == "Collection:github" {
            content = content.child(
                gpui::svg()
                    .path("icons/github.svg")
                    .size(rems(1.))
                    .text_color(palette.text),
            );
        } else if matches!(action, "Dock:gitlab" | "Collection:gitlab") {
            content = content.child(gitlab_icon());
        }
        if let Some(name) = icon_name {
            content = content.child(icon(name));
        } else {
            if matches!(
                action,
                "Git" | "Workspace:clone" | "Git:branches" | "Dock:open" | "Dock:branches"
            ) {
                content = content.child(branch_icon(palette.text));
            }
            if let Some(name) = prefix {
                content = content.child(icon(name));
            }
            if collection_tab {
                content = content.child(icon("folder"));
            }
            if action == "SelectTab" {
                let method = self.data.requests[i].request_badge();
                content = content.child(
                    div()
                        .max_w(px(56.))
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::method(method, light))
                        .child(method.to_owned()),
                );
            }
            content = if action == "Protocol" && i == 0 && label.as_ref() == "HTTP" {
                content
            } else if git_row && let Some((method, name)) = display.split_once("   ") {
                content
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .w(rems(3.5))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::method(method, light))
                            .child(method.to_owned()),
                    )
                    .child(div().flex_1().truncate().child(name.to_owned()))
            } else if matches!(
                action,
                "Dock:open"
                    | "Dock:checkout"
                    | "Dock:branches"
                    | "Dock:branch"
                    | "Dock:select-branch"
                    | "Collection:repository"
            ) {
                content
                    .min_w_0()
                    .child(div().min_w_0().truncate().child(display))
            } else if matches!(action, "SelectTab" | "Tool") {
                content.child(div().max_w(px(148.)).truncate().child(display))
            } else {
                content.child(display)
            };
            if action == "Protocol" && i == 0 && self.data.editor_request().uses_http_method() {
                let method = self.fields[8].read(cx).value();
                content = content.child(
                    div()
                        .max_w(rems(5.))
                        .whitespace_normal()
                        .line_clamp(1)
                        .text_ellipsis()
                        .text_color(theme::method(&method, light))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if method.is_empty() {
                            "Method".into()
                        } else {
                            method
                        }),
                );
            }
            if action == "SettingsUI:remove-bypass" {
                content = content.child(icon("close"));
            }
            if (action == "Protocol" && i == 0)
                || matches!(
                    action,
                    "Mode" | "Auth types" | "Auth mode" | "SettingsUI:menu" | "Git:branches"
                )
            {
                content = content.child(icon("chevron-down").text_color(palette.muted));
            }
            if action == "Response variables"
                || (label.as_ref() == "Headers" && matches!(action, "Tab" | "Raw headers"))
            {
                let count = if action == "Response variables" {
                    runner::chain::mappings(&self.fields[OUTPUTS_FIELD].read(cx).value())
                        .map_or(0, |rows| rows.len())
                } else if action == "Tab" {
                    self.fields[1]
                        .read(cx)
                        .value()
                        .lines()
                        .filter(|line| !line.trim().is_empty())
                        .count()
                } else {
                    self.visible_response().map_or(0, |r| {
                        r.headers.lines().filter(|line| line.contains(':')).count()
                    })
                };
                if count > 0 {
                    content = content.child(
                        div()
                            .rounded_sm()
                            .bg(palette.hover)
                            .px_1()
                            .text_xs()
                            .text_color(palette.secondary_text)
                            .child(count.to_string()),
                    );
                }
            }
        }
        let secondary = !flat
            && icon_name.is_none()
            && !tab
            && !primary
            && !matches!(
                action,
                "Mode"
                    | "Menu"
                    | "Jump"
                    | "Response options"
                    | "Format body"
                    | "History panel"
                    | "Console"
                    | "Runner"
                    | "Git"
            );
        let icon_prompt = if close_tab {
            label.clone()
        } else {
            prompt.into()
        };
        wrapper
            .when(!flat, |d| d.justify_center())
            .h(rems(if primary {
                2.25
            } else if request_tab {
                2.45
            } else if tab {
                2.1
            } else {
                1.75
            }))
            .px_2()
            .when(tab && !close_tab, |button| button.px_3())
            .when(tab && !request_tab, |button| button.pr_4())
            .when(secondary, |button| {
                button
                    .border_1()
                    .border_color(palette.divider)
                    .when(!active, |button| button.bg(palette.sidebar))
            })
            .when(icon_name.is_some() || close_tab, |button| button.min_w_7())
            .when(sidebar_action, |button| {
                let text = palette.text;
                button
                    .text_color(palette.secondary_text)
                    .hover(move |style| style.text_color(text))
            })
            .when(primary, |button| {
                button
                    .bg(palette.primary)
                    .text_color(rgb(0xffffff))
                    .font_weight(FontWeight::SEMIBOLD)
                    .px_3()
            })
            .when(
                primary && !matches!(action, "Send" | "Send options"),
                |button| button.rounded_md(),
            )
            .when(action == "Send", |button| {
                button
                    .rounded_tr(px(0.))
                    .rounded_br(px(0.))
                    .rounded_tl(px(6.))
                    .rounded_bl(px(6.))
            })
            .when(action == "Send options", |button| {
                button
                    .rounded_tl(px(0.))
                    .rounded_bl(px(0.))
                    .rounded_tr(px(6.))
                    .rounded_br(px(6.))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .w(px(1.))
                            .bg(rgba(0xffffff38)),
                    )
            })
            .when(action == "Runner" && active, |button| {
                button.bg(palette.hover)
            })
            .when(tab && active, |button| {
                button.font_weight(FontWeight::SEMIBOLD)
            })
            .when(tab && active && !strip_tab, |button| {
                button.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(rems(0.15))
                        .bg(palette.accent),
                )
            })
            .when(icon_name.is_some(), |button| {
                button.tooltip(move |window, cx| {
                    Tooltip::new(icon_prompt.clone())
                        .when(matches!(action, "Copy" | "Download"), |tooltip| {
                            tooltip.mt_5()
                        })
                        .build(window, cx)
                })
            })
            .child(content)
    }
}

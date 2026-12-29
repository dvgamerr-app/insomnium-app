use super::*;
use gpui_component::tooltip::Tooltip;
use std::sync::OnceLock;

pub(super) fn icon(name: &str) -> Div {
    let glyph = match name {
        "layers" => "\u{e81e}",
        "chevron-down" => "\u{e70d}",
        "chevron-right" => "\u{e76c}",
        "search" => "\u{e721}",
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
    pub(super) fn button(
        &self,
        action: &'static str,
        i: usize,
        label: impl Into<SharedString>,
        active: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let label = label.into();
        let enabled = self.command_enabled(action, i);
        let access_name = match action {
            "History" => self.data.history.get(i).map(|entry| {
                format!(
                    "History · {label} · {} · {} · {} ms{}",
                    entry.context_label(),
                    entry.recorded_label(),
                    entry.response.elapsed_ms,
                    if active { " · Selected" } else { "" }
                )
            }),
            "Collection:tools" => self
                .sidebar
                .fold_paths
                .get(i)
                .map(|path| format!("{action} · {}", path.trim_end_matches('/'))),
            "Git:diff" => self
                .git_ui
                .changes
                .get(i)
                .map(|change| format!("Git:diff · {}", change.path)),
            "Workspace switch" => Some(format!("Workspace · {label}")),
            "Environment switch" => Some("Tab · Environment".into()),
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
        let click = cx.listener(move |app, _: &ClickEvent, window, cx| {
            app.dispatch(action, i, window, cx);
        });
        let light = self.data.preferences.light;
        let palette = theme::Palette::new(light, self.data.preferences.nocturne);
        let row = matches!(action, "Select" | "Fold" | "History");
        let request_tab = matches!(action, "SelectTab" | "Close request");
        let tab = matches!(
            action,
            "Tab" | "Preview" | "Raw headers" | "Response cookies"
        ) || request_tab;
        let primary = matches!(
            action,
            "Send"
                | "Send options"
                | "Git:sync"
                | "Git:account-save"
                | "Git:resolve-sync"
                | "Collection:submit"
        );
        let primary = primary
            || (action == "Git:close-diff" && i == 2)
            || (action == "Git:done" && label.as_ref() == "Done");
        let git_row = matches!(action, "Git:diff" | "Git:incoming" | "Git:outgoing");
        let flat = git_row
            || matches!(
                action,
                "Workspace:recent"
                    | "Workspace:new"
                    | "Workspace:open"
                    | "Workspace:clone"
                    | "Workspace:settings"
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
            .when(active && !tab && !primary, |button| {
                button.bg(palette.selected)
            })
            .when(!enabled, |button| button.opacity(0.48))
            .when(enabled, |button| {
                button
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(click)
            });

        if let Some(content) = self.chrome_button(action, &label, &palette) {
            return wrapper
                .h(rems(2.))
                .child(content)
                .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx));
        }

        if row {
            let mut content = h_flex().gap_2().w_full().px_2();
            if action == "Select" {
                let request = &self.data.requests[i];
                let method = request.method.as_str();
                let method_label = if method == "DELETE" { "DEL" } else { method };
                content = content
                    .child(
                        div()
                            .min_w(rems(2.7))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_xs()
                            .text_color(theme::method(method, light))
                            .child(method_label.to_owned()),
                    )
                    .child(div().flex_1().child(if request.pinned {
                        format!("★ {}", request.name)
                    } else {
                        request.name.clone()
                    }));
                if let Some(code) = self.sidebar_status(i).and_then(|status| {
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
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child(code.to_owned()),
                    );
                }
            } else if action == "Fold" {
                let (arrow, name) = label.split_once(' ').unwrap_or(("", label.as_ref()));
                content = content
                    .child(
                        icon(if arrow == "▸" {
                            "chevron-right"
                        } else {
                            "chevron-down"
                        })
                        .text_color(palette.muted),
                    )
                    .child(icon("folder").text_size(rems(1.)))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name.to_owned()),
                    );
            } else {
                content = content.child(label);
            }
            return wrapper.h_7().w_full().child(content);
        }

        let icon_name = match action {
            "More" | "Request options" => Some("more"),
            "New" => Some("plus"),
            "Pick tag" if i == 9 => Some("code"),
            "Download" => Some("download"),
            "Close tab" | "Close request" => Some("close"),
            "Send options" | "Method list" => Some("chevron-down"),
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
            "Copy" if label.as_ref() == "Copy Base64" => "Copy response as Base64",
            "Copy" => "Copy response",
            "Download" => "Download response",
            "Pick tag" => "Insert template tag",
            "New" => "New request",
            "More" => "More actions",
            _ => action,
        };
        let display: SharedString = match (action, label.as_ref()) {
            ("Git:branches", text) => text.trim_start_matches("⑂ ").to_owned().into(),
            ("Git:toggle", "Close") => "×".into(),
            ("Tab", "Query") => "Params".into(),
            ("Tab", "Script") => "Scripts".into(),
            ("Response cookies", _) => "Cookies".into(),
            ("Response options", _) => "Pretty".into(),
            ("History panel", _) => "History".into(),
            ("Format body", _) => "Format".into(),
            _ => label.clone(),
        };
        let prefix = match action {
            "Send" => Some("send"),
            "Workspace:new" => Some("plus"),
            "Workspace:open" => Some("folder"),
            "Workspace:recent" => Some("layers"),
            "Workspace:settings" => Some("settings"),
            "Console" => Some("terminal"),
            "Runner" => Some("play"),
            "History panel" => Some("history"),
            "Format body" => Some("code"),
            _ => None,
        };
        let mut content = h_flex().gap_2();
        if let Some(name) = icon_name {
            content = content.child(icon(name));
        } else {
            if matches!(action, "Git" | "Workspace:clone" | "Git:branches") {
                content = content.child(branch_icon(palette.text));
            }
            if let Some(name) = prefix {
                content = content.child(icon(name));
            }
            if action == "SelectTab" {
                let method = &self.data.requests[i].method;
                content = content.child(
                    div()
                        .max_w(px(56.))
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::method(method, light))
                        .child(method.clone()),
                );
            }
            content = if git_row && let Some((method, name)) = display.split_once("   ") {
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
            } else if action == "SelectTab" {
                content.child(div().max_w(px(148.)).truncate().child(display))
            } else {
                content.child(display)
            };
            if matches!(action, "Response options" | "Mode") {
                content = content.child(icon("chevron-down").text_color(palette.muted));
            }
            if action == "Tab" && label.as_ref() == "Headers" {
                let count = self.fields[1]
                    .read(cx)
                    .value()
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .count();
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
                    | "Response options"
                    | "Format body"
                    | "History panel"
                    | "Console"
                    | "Runner"
                    | "Git"
            );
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
            .when(tab && action != "Close request", |button| button.px_3())
            .when(tab && !request_tab, |button| button.pr_4())
            .when(action == "SelectTab", |button| button.pr_4())
            .when(secondary, |button| {
                button
                    .border_1()
                    .border_color(palette.divider)
                    .when(!active, |button| button.bg(palette.sidebar))
            })
            .when(icon_name.is_some(), |button| button.min_w_7())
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
            .when(request_tab && active, |button| button.bg(palette.hover))
            .when(tab && active, |button| {
                button.font_weight(FontWeight::SEMIBOLD).child(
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
                    Tooltip::new(prompt)
                        .when(matches!(action, "Copy" | "Download"), |tooltip| {
                            tooltip.mt_5()
                        })
                        .build(window, cx)
                })
            })
            .when(action == "SelectTab", |button| {
                button.tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            })
            .child(content)
    }
}

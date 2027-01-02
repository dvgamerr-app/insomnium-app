use super::*;
use gpui_component::tooltip::Tooltip;
use std::time::{SystemTime, UNIX_EPOCH};

fn age(now: u64, used: u64) -> String {
    if used == 0 {
        return String::new();
    }
    let elapsed = now.saturating_sub(used);
    for (seconds, unit) in [(31_536_000, "y"), (86_400, "d"), (3600, "h"), (60, "m")] {
        if elapsed >= seconds {
            return format!("{}{unit} ago", elapsed / seconds);
        }
    }
    "Just now".into()
}

fn ellipsis() -> Div {
    div()
        .min_w_0()
        .whitespace_normal()
        .line_clamp(1)
        .text_ellipsis()
}

fn heading(label: &'static str) -> Div {
    div()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(label)
}

impl Client {
    fn home_button(
        &self,
        action: &'static str,
        index: usize,
        label: impl Into<SharedString>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let label = label.into();
        let name = match action {
            "Home:new" => "New · New request".into(),
            "Collection:create" => "Collection:create · New collection".into(),
            "History panel" => "History panel · History".into(),
            "EnvUI:base" => format!("Base environment · {label}"),
            "EnvUI:select" => format!("Choose env · {label}"),
            "Workspace:preview" => format!("{action} · {label}"),
            _ => label.to_string(),
        };
        let palette = theme::Palette::new(&self.data.preferences);
        let enabled = self.command_enabled(action, index);
        self.accessibility
            .button_with_name(action, index, label.clone(), name, enabled, cx)
            .flex()
            .items_center()
            .min_h_8()
            .min_w_0()
            .gap_2()
            .px_2()
            .rounded_md()
            .when(enabled, |button| {
                button
                    .cursor_pointer()
                    .hover(move |style| style.bg(palette.hover))
                    .on_click(cx.listener(move |app, _: &ClickEvent, window, cx| {
                        app.dispatch(action, index, window, cx);
                    }))
            })
            .when(!enabled, |button| button.text_color(palette.muted))
            .when(action == "Home:menu", |button| {
                button.tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            })
    }

    fn sidebar_home(&self, selected: bool, cx: &Context<Self>) -> Stateful<Div> {
        let p = theme::Palette::new(&self.data.preferences);
        self.home_button("Home", 0, "Home", cx)
            .flex_none()
            .when(selected, |d| {
                d.bg(p.selected).font_weight(FontWeight::SEMIBOLD)
            })
            .child(
                controls::icon("home")
                    .w(rems(0.875))
                    .text_color(if selected { p.accent } else { p.muted }),
            )
            .child("Home")
    }

    pub(super) fn sidebar_item(
        &self,
        action: &'static str,
        index: usize,
        name: String,
        selected: bool,
        current: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let p = theme::Palette::new(&self.data.preferences);
        let button = self.home_button(action, index, name.clone(), cx);
        if action == "Workspace:preview" {
            let root = self.collections.recent[index].root.as_deref();
            let location = collection_ui::workspace_location(root);
            let hint = format!("{name}\n{location}");
            return button
                .py_2()
                .when(selected, |d| d.bg(p.selected))
                .child(
                    controls::icon(if root.is_some() { "folder" } else { "home" })
                        .flex_none()
                        .text_color(p.muted),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    ellipsis()
                                        .flex_1()
                                        .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                                        .child(name),
                                )
                                .when(current, |row| {
                                    row.child(
                                        div()
                                            .flex_none()
                                            .text_xs()
                                            .text_color(p.secondary_text)
                                            .child("In use"),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(p.muted)
                                .child(location),
                        ),
                )
                .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx));
        }
        button
            .flex_none()
            .when(selected, |d| {
                d.bg(p.selected).font_weight(FontWeight::SEMIBOLD)
            })
            .child(ellipsis().flex_1().child(name))
            .when(current, |d| {
                d.child(
                    div()
                        .flex_none()
                        .size(rems(0.375))
                        .rounded_full()
                        .bg(p.accent),
                )
            })
    }

    pub(super) fn list_sidebar(
        &self,
        title: &'static str,
        add: Stateful<Div>,
        cx: &Context<Self>,
    ) -> Div {
        v_flex()
            .size_full()
            .min_w_0()
            .px_2()
            .pt_2()
            .gap_2()
            .child(self.sidebar_home(false, cx))
            .child(
                h_flex()
                    .flex_none()
                    .px_2()
                    .h(rems(2.25))
                    .child(
                        div()
                            .flex_1()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(add),
            )
    }

    pub(super) fn home_sidebar(&self, cx: &Context<Self>) -> Div {
        let p = theme::Palette::new(&self.data.preferences);
        v_flex()
            .h_full()
            .min_h_0()
            .w_full()
            .min_w_0()
            .bg(p.sidebar)
            .text_color(p.text)
            .p_2()
            .gap_2()
            .child(
                v_flex()
                    .flex_none()
                    .child(self.sidebar_home(true, cx))
                    .child(
                        self.home_button("History panel", 0, "History", cx)
                            .child(controls::icon("history").text_color(p.muted))
                            .child("History"),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .justify_between()
                    .border_t_1()
                    .border_color(p.divider)
                    .pt_2()
                    .px_1()
                    .child(heading("Workspaces"))
                    .child(self.workspace_add_button(cx)),
            )
            .child(
                v_flex()
                    .id("home-workspaces")
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_y_scroll()
                    .children(
                        self.collections
                            .recent
                            .iter()
                            .enumerate()
                            .map(|(i, workspace)| {
                                let title = workspace.root.as_ref().map_or_else(
                                    || workspace.name.clone(),
                                    |path| format!("{} · {}", workspace.name, path.display()),
                                );
                                self.home_button("Home:workspace", i, title, cx)
                                    .w_full()
                                    .flex_none()
                                    .child(controls::icon("folder").text_color(p.muted))
                                    .child(ellipsis().flex_1().child(workspace.name.clone()))
                                    .when(i == 0, |button| {
                                        button.child(
                                            div()
                                                .flex_none()
                                                .size(rems(0.375))
                                                .rounded_full()
                                                .bg(p.accent),
                                        )
                                    })
                            }),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(p.divider)
                    .pt_2()
                    .child(
                        self.home_button("Home:settings", 0, "Settings", cx)
                            .child(controls::icon("settings").text_color(p.muted))
                            .child("Settings"),
                    ),
            )
    }

    pub(super) fn home_view(&self, cx: &Context<Self>) -> Div {
        let p = theme::Palette::new(&self.data.preferences);
        let root = v_flex()
            .id("home-page")
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .bg(p.editor)
            .text_color(p.text)
            .px_5()
            .py_4();
        if self.home.loading.is_some() {
            return div()
                .size_full()
                .child(root.child("Loading recent requests…"));
        }
        if self.home.rows.is_empty() {
            return div()
                .size_full()
                .min_w_0()
                .child(root.child(self.home_welcome(cx)));
        }
        let client = cx.weak_entity();
        let items = &self.home.items;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let requests = uniform_list("home-requests", items.len(), move |range, _, cx| {
            client
                .update(cx, |app, cx| {
                    app.home
                        .items
                        .get(range)
                        .unwrap_or_default()
                        .iter()
                        .map(|item| {
                            let row = match *item {
                                home::Item::Request(i) => app.home_row(i, now, cx),
                                home::Item::Menu(i) => app.home_row_menu(i, cx),
                                home::Item::Pinned => heading("Pinned").pt_2(),
                            };
                            div().w_full().h(rems(2.55)).pb_1().child(row)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .track_scroll(self.home.scroll.clone())
        .flex_1()
        .min_h_0()
        .w_full();
        div().size_full().min_w_0().child(
            root.items_center().child(
                v_flex()
                    .w_full()
                    .max_w(rems(53.))
                    .h_full()
                    .min_h_0()
                    .gap_5()
                    .child(
                        v_flex()
                            .gap_2()
                            .child(heading("Start"))
                            .child(self.home_start_actions(cx)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .gap_2()
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .justify_between()
                                    .gap_2()
                                    .child(heading(
                                        if matches!(items.first(), Some(home::Item::Pinned)) {
                                            "Requests"
                                        } else {
                                            "Recent"
                                        },
                                    ))
                                    .when_some(self.home.filter.as_ref(), |row, input| {
                                        row.child(
                                            self.accessibility
                                                .environment_import_field(
                                                    10_000,
                                                    input.read(cx).focus_handle(cx),
                                                    "Filter requests".into(),
                                                    false,
                                                )
                                                .w(rems(13.))
                                                .max_w_full()
                                                .child(Input::new(input).h(rems(1.875))),
                                        )
                                    }),
                            )
                            .when(items.is_empty(), |list| {
                                list.child(
                                    div()
                                        .text_sm()
                                        .text_color(p.muted)
                                        .child("No recent requests match."),
                                )
                            })
                            .when(!items.is_empty(), |list| list.child(requests)),
                    ),
            ),
        )
    }

    fn home_start_actions(&self, cx: &Context<Self>) -> Div {
        let p = theme::Palette::new(&self.data.preferences);
        let action = |command, label, icon, hint: &'static str, primary| {
            self.home_button(command, 0, label, cx)
                .flex_none()
                .border_1()
                .border_color(p.divider)
                .when(primary, |button| button.bg(p.selected))
                .child(controls::icon(icon).text_color(if primary { p.accent } else { p.muted }))
                .child(label)
                .when(!hint.is_empty(), |button| {
                    button.child(
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .bg(p.editor)
                            .rounded_sm()
                            .px_1()
                            .child(hint),
                    )
                })
        };
        h_flex()
            .flex_wrap()
            .gap_2()
            .child(action("Home:new", "New request", "plus", "Ctrl+N", true))
            .child(action("Home:import", "Import", "import", "Ctrl+O", false))
            .child(action("Workspace:open", "Open folder", "folder", "", false))
    }

    fn home_row(&self, i: usize, now: u64, cx: &Context<Self>) -> Div {
        let row = &self.home.rows[i];
        let workspace = &self.collections.recent[row.workspace].name;
        let p = theme::Palette::new(&self.data.preferences);
        let badge = if row.kind == "HTTP" {
            &row.method
        } else {
            &row.kind
        };
        let full_label = format!("{} · {workspace} · {badge}", row.name);
        v_flex()
            .min_w_0()
            .border_1()
            .border_color(p.divider)
            .rounded_md()
            .child(
                h_flex()
                    .min_w_0()
                    .gap_1()
                    .pr_1()
                    .child(
                        self.home_button("Home:open", i, full_label, cx)
                            .flex_1()
                            .child(
                                div()
                                    .w(rems(2.7))
                                    .flex_none()
                                    .text_xs()
                                    .font_family("Consolas")
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::method(badge, self.data.preferences.light))
                                    .child(controls::sidebar_badge(badge)),
                            )
                            .child(ellipsis().flex_1().text_sm().child(row.name.clone()))
                            .child(
                                ellipsis()
                                    .w(relative(0.25))
                                    .text_xs()
                                    .text_color(p.muted)
                                    .child(workspace.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .w(rems(3.5))
                                    .text_right()
                                    .text_xs()
                                    .text_color(p.muted)
                                    .child(age(now, row.used)),
                            ),
                    )
                    .child(
                        self.home_button("Home:menu", i, format!("Actions for {}", row.name), cx)
                            .flex_none()
                            .child(controls::icon("more")),
                    ),
            )
    }

    fn home_row_menu(&self, i: usize, cx: &Context<Self>) -> Div {
        let row = &self.home.rows[i];
        let p = theme::Palette::new(&self.data.preferences);
        h_flex()
            .justify_end()
            .flex_wrap()
            .gap_1()
            .px_1()
            .border_t_1()
            .border_color(p.divider)
            .when(row.workspace == 0, |menu| {
                let pin = if row.pinned {
                    "Unpin request"
                } else {
                    "Pin request"
                };
                menu.child(
                    self.home_button("Home:pin", i, pin, cx)
                        .child(controls::icon("pin"))
                        .child(pin),
                )
            })
            .when(row.workspace != 0, |menu| {
                menu.child(
                    self.home_button("Home:menu-open", i, "Open request", cx)
                        .child("Open request"),
                )
                .child(
                    self.home_button("Home:menu-workspace", row.workspace, "Open workspace", cx)
                        .child("Open workspace"),
                )
            })
    }

    fn home_welcome(&self, cx: &Context<Self>) -> Div {
        let p = theme::Palette::new(&self.data.preferences);
        v_flex()
            .flex_1()
            .w_full()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                controls::icon("moon")
                    .text_size(rems(2.))
                    .text_color(p.accent),
            )
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Insomnium"),
            )
            .child(
                v_flex().w_full().max_w(rems(28.)).gap_1().children(
                    [
                        ("Home:new", "New request", "plus", "Ctrl+N"),
                        ("Home:import", "Import", "import", "Ctrl+O"),
                        ("Collection:create", "New collection", "layers", ""),
                        ("Workspace:open", "Open workspace", "folder", ""),
                        ("Workspace:clone", "Clone from Git", "link", ""),
                    ]
                    .map(|(action, label, icon, hint)| {
                        self.home_button(action, 0, label, cx)
                            .w_full()
                            .h(rems(2.5))
                            .px_3()
                            .when(action == "Home:new", |button| button.bg(p.selected))
                            .child(controls::icon(icon).text_color(p.accent))
                            .child(div().flex_1().text_sm().child(label))
                            .child(div().text_xs().text_color(p.muted).child(hint))
                    }),
                ),
            )
            .when_some(self.home.curl.as_ref(), |panel, input| {
                panel.child(
                    v_flex()
                        .w_full()
                        .max_w(rems(28.))
                        .gap_2()
                        .pt_2()
                        .child(heading("Paste cURL"))
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    self.accessibility
                                        .environment_import_field(
                                            10_001,
                                            input.read(cx).focus_handle(cx),
                                            "Paste cURL".into(),
                                            false,
                                        )
                                        .flex_1()
                                        .min_w(rems(10.))
                                        .child(Input::new(input).h(rems(3.5))),
                                )
                                .child(
                                    self.home_button("Home:curl", 0, "Review import", cx)
                                        .border_1()
                                        .border_color(p.divider)
                                        .child("Review import"),
                                ),
                        ),
                )
            })
    }

    pub(super) fn workspace_start_view(&self, cx: &Context<Self>) -> Div {
        let p = theme::Palette::new(&self.data.preferences);
        let name = self.data.workspace_name();
        div().size_full().min_w_0().child(
            v_flex()
                .id("workspace-start")
                .size_full()
                .overflow_y_scroll()
                .min_w_0()
                .items_center()
                .justify_center()
                .gap_3()
                .p_4()
                .child(
                    controls::icon("folder")
                        .text_size(rems(1.5))
                        .text_color(p.accent),
                )
                .child(
                    ellipsis()
                        .max_w_full()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .id("workspace-start-name")
                        .tooltip({
                            let full_name = name.clone();
                            move |window, cx| Tooltip::new(full_name.clone()).build(window, cx)
                        })
                        .child(name),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .justify_center()
                        .gap_2()
                        .child(
                            self.button("New", 0, "New request", false, cx)
                                .bg(p.selected),
                        )
                        .child(self.button("Collection:create", 0, "New collection", false, cx))
                        .child(
                            self.home_button("Home:import", 0, "Import", cx)
                                .border_1()
                                .border_color(p.divider)
                                .child(controls::icon("import"))
                                .child("Import"),
                        ),
                )
                .child(
                    div()
                        .text_center()
                        .text_sm()
                        .text_color(p.muted)
                        .child("cURL · Postman · OpenAPI · HAR"),
                ),
        )
    }
}

use super::*;

pub(super) const TITLE_CONTROL_SIZE: Rems = Rems(1.95);

pub(super) fn menu_anchor(panel: Div, corner: Corner) -> Div {
    div()
        .absolute()
        .top(relative(1.))
        .size(px(0.))
        .when(corner == Corner::TopRight, |anchor| anchor.right_0())
        .when(corner == Corner::TopLeft, |anchor| anchor.left_0())
        .child(
            deferred(
                anchored()
                    .anchor(corner)
                    .offset(point(px(0.), px(4.)))
                    .snap_to_window_with_margin(px(4.))
                    .child(panel),
            )
            .with_priority(1),
        )
}

fn divider(palette: &theme::Palette) -> Div {
    div()
        .h(rems(1.35))
        .w(px(1.))
        .flex_none()
        .bg(palette.divider)
}

pub(super) fn popover_panel(palette: &theme::Palette) -> Div {
    v_flex()
        .occlude()
        .rounded_lg()
        .border_1()
        .border_color(palette.divider)
        .bg(palette.workspace)
        .text_color(palette.text)
        .shadow_lg()
}

fn brand_mark(palette: &theme::Palette) -> impl IntoElement {
    // Keep the crescent in the same quad batch as the chrome, without a full-frame path resolve.
    let lavender = rgb(0xb386ff);
    let circle = || div().absolute().size(rems(1.13)).rounded_full();
    let star = |x: f32, y: f32, size: f32| {
        controls::icon("star")
            .absolute()
            .left(rems(x))
            .top(rems(y))
            .text_size(rems(size))
            .line_height(relative(1.))
            .text_color(lavender)
    };
    div()
        .relative()
        .w(rems(1.8))
        .h(rems(1.45))
        .flex_none()
        .child(circle().left_0().bottom_0().bg(lavender))
        .child(
            circle()
                .left(rems(0.39))
                .top_0()
                .bg(palette.workspace)
                .group_hover("brand", |d| d.bg(palette.hover)),
        )
        .child(star(1.06, 0., 0.64))
        .child(star(1.49, 0.55, 0.35))
}

fn caption_control(
    id: &'static str,
    area: WindowControlArea,
    content: impl IntoElement,
    compact: bool,
    resize_gutter: Pixels,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    let close = id == "Close window";
    let hover = if close {
        theme.danger
    } else {
        theme.secondary_hover
    };
    let hover_text = if close {
        theme.danger_foreground
    } else {
        theme.foreground
    };

    h_flex()
        .id(id)
        .relative()
        .w(rems(if compact { 2.15 } else { 3.25 }))
        .h_full()
        .flex_none()
        .justify_center()
        .items_center()
        .hover(move |button| button.bg(hover).text_color(hover_text))
        .child(content)
        .child(
            div()
                .absolute()
                .inset_0()
                .top(resize_gutter)
                .when(close, |hit_area| hit_area.right(resize_gutter))
                .window_control_area(area),
        )
}

impl Client {
    pub(super) fn topbar(&self, window: &Window, cx: &Context<Self>) -> Div {
        let preferences = &self.data.preferences;
        let palette = theme::Palette::new(preferences);
        let environment = self.context_environment();
        let maximized = window.is_maximized();
        let compact = window.viewport_size().width < window.rem_size() * 55.;
        let compact_search = window.viewport_size().width < window.rem_size() * 62.;
        let spacing = rems(if compact { 0.25 } else { 0.5 });
        // GPUI checks caption hit areas before the Windows resize edges.
        let resize_gutter = px(if maximized { 0. } else { 6. });
        let menu = self.button("Insomnium menu", 0, "Insomnium menu", self.menu_open, cx);
        let name = self.data.workspace_name();
        let workspace = self
            .button(
                "Workspace switch",
                0,
                name.to_owned(),
                self.ui.drawer == Some("Workspace switch"),
                cx,
            )
            .flex_shrink()
            .min_w(rems(4.));
        let environment = self
            .button(
                "Environment switch",
                0,
                if environment.is_empty() {
                    "Base environment".into()
                } else {
                    SharedString::from(environment.to_owned())
                },
                self.ui.drawer == Some("Environment switch"),
                cx,
            )
            .flex_shrink()
            .min_w(rems(4.));
        let panel = self.title_menu(&palette, cx);
        let focused = self.accessibility.focused_command();
        let focus_name = |text: String| {
            menu_anchor(
                popover_panel(&palette).p_2().max_w(rems(25.)).child(text),
                Corner::TopLeft,
            )
        };
        let (menu, workspace, environment) = match panel {
            Some((panel, "Insomnium menu")) => (
                menu.child(menu_anchor(panel, Corner::TopLeft)),
                workspace,
                environment,
            ),
            Some((panel, "Workspace switch")) => (
                menu,
                workspace.child(menu_anchor(panel, Corner::TopLeft)),
                environment,
            ),
            Some((panel, _)) => (
                menu,
                workspace,
                environment.child(menu_anchor(panel, Corner::TopLeft)),
            ),
            None => (
                menu,
                workspace.when(focused == Some(("Workspace switch", 0)), |d| {
                    d.child(focus_name(name.to_owned()))
                }),
                environment.when(focused == Some(("Environment switch", 0)), |d| {
                    let env = self.context_environment();
                    d.child(focus_name(format!(
                        "{} · {}",
                        self.context_collection(),
                        if env.is_empty() {
                            "Base environment"
                        } else {
                            env
                        }
                    )))
                }),
            ),
        };
        let drag = div()
            .id("titlebar-drag")
            .relative()
            .flex_1()
            .min_w_2()
            .h_full()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .top(resize_gutter)
                    .window_control_area(WindowControlArea::Drag),
            );
        let minimize = div().w(rems(0.7)).h(px(1.5)).bg(palette.text);
        let box_outline = || {
            div()
                .absolute()
                .size(rems(0.7))
                .border(px(1.5))
                .border_color(palette.text)
                .bg(palette.workspace)
        };
        let maximize = div()
            .relative()
            .size(rems(0.7))
            .when(maximized, |glyph| {
                glyph.child(box_outline().top_0().right_0())
            })
            .child(
                box_outline()
                    .left(px(if maximized { -2. } else { 0. }))
                    .bottom(px(if maximized { -2. } else { 0. })),
            );

        h_flex()
            .w_full()
            .h(rems(2.375))
            .flex_none()
            .bg(palette.workspace)
            .text_color(palette.text)
            .border_b_1()
            .border_color(palette.divider)
            .pl_1()
            .child(menu.group("brand"))
            .when(self.ui.active_tool != Some(navigation::Tool::Home), |d| {
                d.child(div().px(spacing).child(divider(&palette)))
                    .child(workspace)
                    .child(div().px(spacing).child(divider(&palette)))
                    .child(environment)
            })
            .child(drag)
            .child(
                self.button(
                    "Search commands",
                    0,
                    if compact_search {
                        "Search"
                    } else {
                        "Search commands (Ctrl+K)"
                    },
                    self.ui.drawer == Some("Search commands"),
                    cx,
                )
                .w(rems(if compact_search { 5.5 } else { 14.5 }))
                .min_w(rems(3.))
                .flex_shrink()
                .overflow_hidden()
                .when(!compact_search, |button| {
                    button.child(
                        div()
                            .flex_none()
                            .mr_2()
                            .rounded_sm()
                            .border_1()
                            .border_color(palette.divider)
                            .px_1()
                            .text_xs()
                            .text_color(palette.secondary_text)
                            .child("Ctrl K"),
                    )
                }),
            )
            .child(
                div()
                    .ml(spacing)
                    .child(self.button("Settings", 0, "Settings", false, cx)),
            )
            .child(div().mx(spacing).child(divider(&palette)))
            .child(caption_control(
                "Minimize window",
                WindowControlArea::Min,
                minimize,
                compact,
                resize_gutter,
                cx,
            ))
            .child(caption_control(
                if maximized {
                    "Restore window"
                } else {
                    "Maximize window"
                },
                WindowControlArea::Max,
                maximize,
                compact,
                resize_gutter,
                cx,
            ))
            .child(caption_control(
                "Close window",
                WindowControlArea::Close,
                controls::icon("close").text_size(rems(0.95)),
                compact,
                resize_gutter,
                cx,
            ))
    }

    pub(super) fn global_popover(&mut self, cx: &Context<Self>) -> Option<Div> {
        let drawer = self.ui.drawer;
        let dismiss = if self.menu_open {
            "Insomnium menu"
        } else if matches!(
            drawer,
            Some(
                "Search commands"
                    | "Workspace switch"
                    | "Environment switch"
                    | "Workspace:add"
                    | "Workspace:actions"
            )
        ) {
            "Dismiss panel"
        } else {
            return None;
        };
        let prefs = &self.data.preferences;
        let palette = theme::Palette::new(prefs);
        let layer =
            div()
                .absolute()
                .inset_0()
                .child(div().absolute().inset_0().occlude().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |app, _, window, cx| app.dispatch(dismiss, 0, window, cx)),
                ));
        if drawer == Some("Search commands") {
            return self
                .palette_panel(popover_panel(&palette), &palette, cx)
                .map(|panel| layer.child(panel));
        }
        Some(layer)
    }

    fn title_menu(
        &self,
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Option<(Div, &'static str)> {
        let target = if self.menu_open {
            "Insomnium menu"
        } else {
            match self.ui.drawer {
                Some(target @ ("Workspace switch" | "Environment switch")) => target,
                _ => return None,
            }
        };
        let panel = popover_panel(palette).p_1();
        let row = |action, index, label: SharedString, active| {
            self.button(action, index, label, active, cx)
                .w_full()
                .h_8()
                .justify_start()
                .overflow_hidden()
                .border_0()
                .when(!active, |row| row.bg(transparent_black()))
        };
        let heading = |name: &'static str| {
            div()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(palette.muted)
                .child(name)
        };
        let separator = || div().mx_2().my_1().h(px(1.)).bg(palette.divider);
        let panel = if target == "Insomnium menu" {
            panel.w(rems(15.5)).children(
                crate::palette::APPLICATION_COMMANDS.iter().enumerate().map(
                    |(index, &(label, shortcut))| {
                        v_flex()
                            .when(matches!(index, 4 | 7), |group| group.child(separator()))
                            .child(
                                row("Menu", index, label.into(), false)
                                    .justify_between()
                                    .when(!shortcut.is_empty(), |row| {
                                        row.child(
                                            div()
                                                .text_xs()
                                                .text_color(palette.muted)
                                                .child(shortcut),
                                        )
                                    }),
                            )
                    },
                ),
            )
        } else if target == "Workspace switch" {
            panel
                .w(rems(16.))
                .child(heading("Workspaces"))
                .child(
                    v_flex()
                        .id("workspace-switch-recent")
                        .max_h(rems(14.))
                        .overflow_y_scroll()
                        .children(self.collections.recent.iter().enumerate().map(
                            |(index, workspace)| {
                                let duplicate =
                                    self.collections.recent.iter().enumerate().any(|(i, w)| {
                                        i != index && w.name.eq_ignore_ascii_case(&workspace.name)
                                    });
                                let entry = row(
                                    "Workspace:recent",
                                    index,
                                    workspace.name.clone().into(),
                                    index == 0,
                                );
                                v_flex().flex_none().child(entry).when(duplicate, |d| {
                                    let location = collection_ui::workspace_location(
                                        workspace.root.as_deref(),
                                    );
                                    d.child(
                                        div()
                                            .id(("workspace-location", index))
                                            .px_2()
                                            .text_xs()
                                            .text_color(palette.muted)
                                            .truncate()
                                            .child(location.clone())
                                            .tooltip(move |window, cx| {
                                                gpui_component::tooltip::Tooltip::new(
                                                    location.clone(),
                                                )
                                                .build(window, cx)
                                            }),
                                    )
                                })
                            },
                        )),
                )
                .child(separator())
                .child(row("Workspace:new", 0, "New workspace".into(), false))
                .child(row("Workspace:open", 0, "Open workspace".into(), false))
                .child(row(
                    "Workspace:settings",
                    0,
                    "Workspace settings".into(),
                    false,
                ))
                .child(row("Workspace:menu", 0, "Manage workspaces".into(), false))
        } else {
            let active = self.context_environment();
            panel
                .w(rems(16.))
                .child(heading("Environments"))
                .child(
                    div()
                        .px_2()
                        .text_sm()
                        .child(self.context_collection().to_owned()),
                )
                .child(
                    v_flex()
                        .id("environment-switch-names")
                        .max_h(rems(14.))
                        .overflow_y_scroll()
                        .child(row(
                            "Base environment",
                            0,
                            "Base environment".into(),
                            active.is_empty(),
                        ))
                        .children(
                            self.environment_names(self.context_collection())
                                .enumerate()
                                .map(|(index, name)| {
                                    row("Choose env", index, name.to_owned().into(), active == name)
                                }),
                        ),
                )
                .child(separator())
                .child(row("Tab", 4, "Manage environments".into(), false))
        };
        Some((panel, target))
    }

    pub(super) fn chrome_button(
        &self,
        action: &str,
        label: &SharedString,
        palette: &theme::Palette,
    ) -> Option<Div> {
        let row = h_flex().items_center().gap_2().px_2();
        Some(match action {
            "Insomnium menu" => row
                .text_size(rems(1.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(brand_mark(palette))
                .child("Insomnium")
                .child(controls::icon("chevron-down")),
            "Workspace switch" | "Environment switch" => row
                .w_full()
                .min_w_0()
                .text_size(rems(0.95))
                .when(action == "Workspace switch", |row| {
                    row.child(controls::icon("layers").flex_none())
                })
                .when(action == "Environment switch", |row| {
                    row.child(div().flex_none().size(rems(0.4375)).rounded_full().bg(rgb(
                        if self.data.preferences.light {
                            0x167b49
                        } else {
                            0x77efa1
                        },
                    )))
                })
                .child(div().min_w_0().max_w(rems(12.)).truncate().child(
                    if action == "Environment switch" && !self.context_collection().is_empty() {
                        format!("{} · {}", label, self.context_collection()).into()
                    } else {
                        label.clone()
                    },
                ))
                .child(controls::icon("chevron-down").flex_none()),
            "Search commands" => row
                .flex_1()
                .min_w_0()
                .text_color(palette.muted)
                .child(controls::icon("search").flex_none())
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(rems(0.95))
                        .child(if label.as_ref() == "Search" {
                            "Search"
                        } else {
                            "Search commands"
                        }),
                ),
            "Settings" => row
                .size(TITLE_CONTROL_SIZE)
                .justify_center()
                .child(controls::icon("settings").text_size(rems(1.))),
            _ => return None,
        })
    }
}

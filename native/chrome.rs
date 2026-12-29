use super::*;
use gpui_component::tooltip::Tooltip;

fn divider(palette: &theme::Palette) -> Div {
    div()
        .h(rems(1.35))
        .w(px(1.))
        .flex_none()
        .bg(palette.divider)
}

fn brand_mark(palette: &theme::Palette) -> impl IntoElement {
    // Keep the crescent in the same quad batch as the chrome, without a full-frame path resolve.
    let lavender = rgb(0xb386ff);
    let circle = || div().absolute().size(rems(1.13)).rounded_full();
    let star = |x: f32, y: f32, size: f32| {
        div()
            .absolute()
            .left(rems(x))
            .top(rems(y))
            .text_size(rems(size))
            .line_height(relative(1.))
            .font_family("Segoe UI Symbol")
            .text_color(lavender)
            .child("✦")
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
        .window_control_area(area)
        .w(rems(if compact { 2.15 } else { 3.25 }))
        .h_full()
        .flex_none()
        .justify_center()
        .items_center()
        .hover(move |button| button.bg(hover).text_color(hover_text))
        .tooltip(move |window, cx| Tooltip::new(id).build(window, cx))
        .child(content)
}

impl Client {
    pub(super) fn topbar(&self, window: &Window, cx: &Context<Self>) -> Div {
        let preferences = &self.data.preferences;
        let palette = theme::Palette::new(preferences.light, preferences.nocturne);
        let request = &self.data.requests[self.data.selected];
        let environment = self.data.active_environment(request);
        let maximized = window.is_maximized();
        let compact = window.viewport_size().width < window.rem_size() * 48.;
        let menu = self.button("Insomnium menu", 0, "Insomnium menu", self.menu_open, cx);
        let name = self.data.workspace_name();
        let workspace = self.button("Workspace switch", 0, name.to_owned(), false, cx);
        let environment = self.button(
            "Environment switch",
            0,
            if environment.is_empty() {
                "Base environment".into()
            } else {
                SharedString::from(environment.to_owned())
            },
            false,
            cx,
        );
        let drag = div()
            .id("titlebar-drag")
            .flex_1()
            .min_w_2()
            .h_full()
            .window_control_area(WindowControlArea::Drag);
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
            .pl(rems(0.3))
            .pb(px(4.))
            .when(!maximized, |d| d.pt(px(6.)).pr(px(6.)).pb(px(10.)))
            .child(menu.group("brand"))
            .child(
                div()
                    .px(rems(if compact { 0.15 } else { 0.7 }))
                    .child(divider(&palette)),
            )
            .child(workspace.flex_shrink().min_w(rems(3.25)).overflow_hidden())
            .when(!self.data.preferences.git_disconnected, |row| {
                row.when(self.git_ui.branch.is_some(), |row| {
                    let label = self.git_ui.sync_label();
                    let light = self.data.preferences.light;
                    let color = match label.chars().next() {
                        Some('✓') => rgb(if light { 0x13774b } else { 0x76d7a0 }),
                        Some('↓') => rgb(if light { 0x1856b6 } else { 0x85baff }),
                        Some('⚠') => rgb(if light { 0x975100 } else { 0xffbc59 }),
                        Some('↻') => palette.accent,
                        _ => palette.secondary_text,
                    };
                    if self.git_ui.remote.is_some() {
                        row.child(
                            self.button("Git:quick", 1, label, false, cx)
                                .text_color(color),
                        )
                        .child(
                            self.button("Git:toggle", 1, "Details", self.git_ui.visible, cx)
                                .text_color(palette.secondary_text),
                        )
                    } else {
                        row.child(
                            self.button("Git:toggle", 1, label, self.git_ui.visible, cx)
                                .text_color(color),
                        )
                    }
                })
            })
            .child(
                div()
                    .px(rems(if compact { 0.15 } else { 0.7 }))
                    .child(divider(&palette)),
            )
            .child(
                environment
                    .flex_shrink()
                    .min_w(rems(2.75))
                    .overflow_hidden(),
            )
            .child(drag)
            .child(
                self.button("Search commands", 0, "Search commands (Ctrl+K)", false, cx)
                    .w(rems(if compact { 9.25 } else { 11.625 })),
            )
            .child(
                div()
                    .ml(rems(if compact { 0.15 } else { 1.15 }))
                    .child(self.button("Settings", 0, "Settings", false, cx)),
            )
            .child(
                div()
                    .mx(rems(if compact { 0.15 } else { 0.9 }))
                    .child(divider(&palette)),
            )
            .child(caption_control(
                "Minimize window",
                WindowControlArea::Min,
                minimize,
                compact,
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
                cx,
            ))
            .child(caption_control(
                "Close window",
                WindowControlArea::Close,
                controls::icon("close").text_size(rems(0.95)),
                compact,
                cx,
            ))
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
                .text_size(rems(1.1))
                .font_weight(FontWeight::SEMIBOLD)
                .child(brand_mark(palette))
                .child("Insomnium"),
            "Workspace switch" | "Environment switch" => row
                .min_w_0()
                .gap(rems(0.55))
                .text_size(rems(0.95))
                .when(action == "Workspace switch", |row| {
                    row.child(controls::icon("layers"))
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
                .child(
                    div()
                        .min_w_0()
                        .max_w(rems(7.))
                        .truncate()
                        .child(label.clone()),
                )
                .child(controls::icon("chevron-down")),
            "Search commands" => row
                .h(rems(1.85))
                .w_full()
                .px_3()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(palette.divider)
                .text_color(palette.muted)
                .child(controls::icon("search"))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(rems(0.95))
                        .child("Search"),
                )
                .child(
                    div()
                        .flex_none()
                        .rounded_sm()
                        .border_1()
                        .border_color(palette.divider)
                        .px_1()
                        .text_xs()
                        .text_color(palette.secondary_text)
                        .child("Ctrl K"),
                ),
            "Settings" => row.child(controls::icon("settings").text_size(rems(1.))),
            _ => return None,
        })
    }
}

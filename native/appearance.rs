use super::*;
use gpui_component::slider::{Slider, SliderEvent, SliderState};

const APPEARANCE_KEYWORDS: [&str; 7] = [
    "theme color scheme mode nocturne dark light",
    "accent color purple blue sky teal green lime amber orange red pink indigo",
    "app zoom size scaling display",
    "editor font size text code json preview",
    "request panel split layout height width response narrower wider shorter taller",
    "hardware acceleration graphics renderer gpu cpu warp restart adapter",
    "on startup launch continue where i left off open home new request",
];

const STARTUP_CHOICES: [(startup::Mode, &str); 3] = [
    (startup::Mode::Continue, "Continue where I left off"),
    (startup::Mode::Home, "Open Home"),
    (startup::Mode::NewRequest, "New request"),
];

fn matches_row(query: &str, keywords: &str) -> bool {
    query
        .split_whitespace()
        .all(|term| term == "appearance" || keywords.contains(term))
}

#[derive(Default)]
pub(super) struct Appearance {
    split_slider: Option<(Entity<SliderState>, Subscription)>,
}

fn split_percent(preferences: &model::Preferences) -> u8 {
    if preferences.split == 0 {
        50
    } else {
        preferences.split.clamp(30, 70)
    }
}

impl Client {
    pub(super) fn appearance_matches(query: &str) -> bool {
        APPEARANCE_KEYWORDS
            .iter()
            .any(|keywords| matches_row(query, keywords))
    }

    pub(super) fn appearance_prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let split = f32::from(split_percent(&self.data.preferences));
        if let Some((slider, _)) = &self.appearance.split_slider {
            if slider.read(cx).value().start() != split {
                slider.update(cx, |slider, cx| slider.set_value(split, window, cx));
            }
            return;
        }

        let slider = cx.new(|_| SliderState::new().min(30.).max(70.).default_value(split));
        let subscription = cx.subscribe_in(&slider, window, |app, _, event, window, cx| {
            let SliderEvent::Change(value) = event;
            app.dispatch("Appearance:split", value.start() as usize, window, cx);
        });
        self.appearance.split_slider = Some((slider, subscription));
    }

    pub(super) fn appearance_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.ui.active_tool != Some(navigation::Tool::Settings)
            || !self.command_enabled(action, index)
        {
            return Err("Open Settings when the current operation finishes.".into());
        }

        let preferences = &mut self.data.preferences;
        match action {
            "Appearance:startup" | "Appearance:reset-startup" => {
                let (mode, _) = STARTUP_CHOICES.get(index).ok_or("Unknown startup option")?;
                if *mode != self.startup.mode || !self.home.startup_ready || self.home.skip_startup
                {
                    let startup = startup::Startup {
                        mode: *mode,
                        ..self.startup
                    };
                    startup.save_selection()?;
                    self.startup = startup;
                    self.home.startup_ready = true;
                    self.home.skip_startup = false;
                }
                return Ok(());
            }
            "Appearance:reset-theme" => {
                preferences.light = false;
                preferences.nocturne = false;
                self.theme(window, cx);
            }
            "Appearance:reset-accent" => {
                preferences.accent_color = None;
                self.sidebar.invalidate();
                self.theme(window, cx);
            }
            "Appearance:reset-zoom" => {
                preferences.zoom = 0;
                self.theme(window, cx);
            }
            "Appearance:reset-font" => {
                preferences.editor_font_size = None;
                window.refresh();
            }
            "Appearance:split" => {
                let split = index.clamp(30, 70) as u8;
                if split_percent(preferences) == split {
                    return Ok(());
                }
                preferences.split = split;
            }
            "Appearance:reset-split" => preferences.split = 0,
            "Appearance:reset-renderer" if cfg!(insomnium_warp) => {
                preferences.software_rendering = false;
                self.message = "Hardware acceleration changed. Restart after saving.".into();
            }
            _ => return Err("Unknown Appearance action".into()),
        }
        self.schedule_save(cx);
        Ok(())
    }

    pub(super) fn appearance_view(
        &self,
        window: &Window,
        narrow: bool,
        query: &str,
        cx: &Context<Self>,
    ) -> Div {
        let preferences = &self.data.preferences;
        let palette = theme::Palette::new(preferences);
        let row = |label, reset, changed, content| {
            let heading = h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .when(!narrow, |d| d.w(rems(13.)).flex_none())
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(label),
                )
                .when(changed, |d| {
                    d.child(self.button(reset, 0, "Reset", false, cx))
                });
            div()
                .flex()
                .gap_3()
                .py_3()
                .border_b_1()
                .border_color(palette.divider)
                .when(narrow, |d| d.flex_col())
                .when(!narrow, |d| d.items_start())
                .child(heading)
                .child(div().flex_1().min_w_0().child(content))
        };
        let button = |action, label| self.button(action, 0, label, false, cx);
        let controls = || h_flex().items_center().gap_2().flex_wrap();
        let selected_accent = theme::accent_index(preferences);
        let split = split_percent(preferences);
        let [theme, accent, zoom, font, layout, renderer, startup] = APPEARANCE_KEYWORDS;

        v_flex()
            .when(matches_row(query, startup), |d| {
                d.child(row(
                    "On startup",
                    "Appearance:reset-startup",
                    self.startup.mode != startup::Mode::Continue,
                    controls().children(STARTUP_CHOICES.into_iter().enumerate().map(
                        |(index, (mode, label))| {
                            self.button(
                                "Appearance:startup",
                                index,
                                label,
                                self.startup.mode == mode,
                                cx,
                            )
                        },
                    )),
                ))
            })
            .when(matches_row(query, theme), |d| {
                d.child(row(
                    "Theme",
                    "Appearance:reset-theme",
                    preferences.light || preferences.nocturne,
                    controls().children(
                        [
                            ("Nocturne", false, true),
                            ("Dark", false, false),
                            ("Light", true, false),
                        ]
                        .into_iter()
                        .map(|(name, light, nocturne)| {
                            let active = preferences.light == light
                                && (light || preferences.nocturne == nocturne);
                            let sample = theme::Palette::new(&model::Preferences {
                                light,
                                nocturne,
                                accent_color: preferences.accent_color.clone(),
                                ..Default::default()
                            });
                            self.button(name, 0, name, active, cx)
                                .h_auto()
                                .w(rems(5.5))
                                .flex_col_reverse()
                                .gap_1()
                                .p_1()
                                .when(active, |card| card.border_color(palette.accent))
                                .child(theme_preview(&sample))
                        }),
                    ),
                ))
            })
            .when(matches_row(query, accent), |d| {
                d.child(row(
                    "Accent color",
                    "Appearance:reset-accent",
                    selected_accent != 0,
                    v_flex()
                        .gap_1()
                        .child(
                            controls()
                                .gap_1()
                                .children(theme::ACCENTS.iter().enumerate().map(
                                    |(index, color)| {
                                        self.button(
                                            "Accent color",
                                            index,
                                            color.name,
                                            index == selected_accent,
                                            cx,
                                        )
                                    },
                                )),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette.muted)
                                .child(theme::ACCENTS[selected_accent].name),
                        ),
                ))
            })
            .when(matches_row(query, zoom), |d| {
                d.child(row(
                    "App zoom",
                    "Appearance:reset-zoom",
                    preferences.zoom != 0,
                    controls()
                        .child(button("Zoom −", "Zoom −"))
                        .child(
                            div().text_sm().child(format!(
                                "{:.0}%",
                                f32::from(window.rem_size()) * 100. / 16.
                            )),
                        )
                        .child(button("Zoom +", "Zoom +")),
                ))
            })
            .when(matches_row(query, font), |d| {
                d.child(row(
                    "Editor font size",
                    "Appearance:reset-font",
                    preferences.editor_size() != model::Preferences::default().editor_size(),
                    v_flex()
                        .gap_2()
                        .child(
                            controls()
                                .child(button("Editor font −", "−"))
                                .child(
                                    div()
                                        .text_sm()
                                        .child(format!("{} px", preferences.editor_size())),
                                )
                                .child(button("Editor font +", "+")),
                        )
                        .child(json_preview(preferences.editor_size(), &palette)),
                ))
            })
            .when(matches_row(query, layout), |d| {
                d.child(row(
                    if narrow {
                        "Request panel height"
                    } else {
                        "Request panel width"
                    },
                    "Appearance:reset-split",
                    split != 50,
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .child(format!("Request {split}% · Response {}%", 100 - split)),
                        )
                        .when_some(self.appearance.split_slider.as_ref(), |d, (slider, _)| {
                            d.child(
                                div().max_w(rems(18.)).child(
                                    Slider::new(slider)
                                        .disabled(!self.command_enabled(
                                            "Appearance:split",
                                            usize::from(split),
                                        ))
                                        .bg(palette.accent)
                                        .text_color(palette.accent),
                                ),
                            )
                        })
                        .child(
                            controls()
                                .child(button(
                                    "Narrower",
                                    if narrow { "Shorter" } else { "Narrower" },
                                ))
                                .child(button("Wider", if narrow { "Taller" } else { "Wider" })),
                        ),
                ))
            })
            .when(matches_row(query, renderer), |d| {
                d.child(row(
                    "Hardware Acceleration",
                    "Appearance:reset-renderer",
                    cfg!(insomnium_warp) && preferences.software_rendering,
                    self.appearance_renderer(window, &palette, cx),
                ))
            })
    }

    fn appearance_renderer(
        &self,
        window: &Window,
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Div {
        let gpu = self.renderer.get_or_init(|| window.gpu_specs());
        let active = match gpu {
            Some(spec) if spec.is_software_emulated => "CPU (WARP)",
            Some(_) => "GPU",
            None => "Unknown",
        };
        let software = self.data.preferences.software_rendering;
        v_flex()
            .gap_1()
            .when(cfg!(insomnium_warp), |d| {
                let track = h_flex()
                    .w(px(32.))
                    .h(px(18.))
                    .px(px(2.))
                    .rounded_full()
                    .bg(if software {
                        palette.muted
                    } else {
                        palette.primary
                    })
                    .when(!software, |d| d.justify_end())
                    .child(div().size(px(14.)).rounded_full().bg(rgb(0xffffff)));
                let label = if software {
                    "Off · CPU (WARP)"
                } else {
                    "On · GPU"
                };
                d.child(
                    h_flex().child(
                        self.button("Renderer", usize::from(!software), label, false, cx)
                            .gap_2()
                            .child(track),
                    ),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.muted)
                        .child("Restart after saving to apply changes."),
                )
            })
            .child(div().text_sm().child(format!("Active renderer: {active}")))
            .when_some(gpu.as_ref(), |d, spec| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(palette.muted)
                        .child(spec.device_name.clone()),
                )
            })
            .when(!cfg!(insomnium_warp), |d| {
                d.child(
                    div().text_sm().text_color(palette.muted).child(
                        "Use the Windows dev or release build to switch between GPU and CPU.",
                    ),
                )
            })
    }
}

fn theme_preview(palette: &theme::Palette) -> Div {
    v_flex()
        .w_full()
        .h(rems(3.))
        .overflow_hidden()
        .rounded_sm()
        .border_1()
        .border_color(palette.divider)
        .bg(palette.editor)
        .child(div().h(rems(0.5)).bg(palette.divider))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_1()
                .child(
                    v_flex()
                        .w(rems(1.25))
                        .bg(palette.sidebar)
                        .p_1()
                        .gap_1()
                        .child(div().h(px(4.)).rounded_full().bg(palette.accent))
                        .child(div().h(px(2.)).rounded_full().bg(palette.muted)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .p_1()
                        .gap_1()
                        .child(
                            div()
                                .w(rems(1.5))
                                .h(px(3.))
                                .rounded_full()
                                .bg(palette.primary),
                        )
                        .child(div().w(rems(1.)).h(px(2.)).rounded_full().bg(palette.muted))
                        .child(
                            div()
                                .w(rems(1.75))
                                .h(px(2.))
                                .rounded_full()
                                .bg(palette.divider),
                        ),
                ),
        )
}

fn json_preview(size: u8, palette: &theme::Palette) -> Div {
    v_flex()
        .max_w_full()
        .rounded_md()
        .border_1()
        .border_color(palette.divider)
        .bg(palette.editor)
        .px_3()
        .py_2()
        .font_family("Consolas")
        .text_size(px(f32::from(size)))
        .line_height(px(f32::from(size) * 1.35))
        .text_color(palette.text)
        .child("{")
        .child(
            h_flex()
                .items_baseline()
                .pl_4()
                .child(div().text_color(palette.accent).child("\"status\""))
                .child(": ")
                .child(div().text_color(palette.muted).child("\"ok\"")),
        )
        .child("}")
}

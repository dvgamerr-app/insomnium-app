use super::*;
use gpui_component::{
    IndexPath,
    select::{Select, SelectState},
};

const SECTIONS: [&str; 8] = [
    "General",
    "Appearance",
    "Network",
    "Certificates",
    "Proxy",
    "Storage",
    "Shortcuts",
    "About",
];

struct Setting {
    key: &'static str,
    label: &'static str,
    hint: &'static str,
    options: &'static [&'static str],
}

const NETWORK: &[Setting] = &[
    Setting {
        key: "timeout_ms",
        label: "Request timeout (ms)",
        hint: "Default: 30000",
        options: &[],
    },
    Setting {
        key: "connect_timeout_ms",
        label: "Connection timeout (ms)",
        hint: "Default: 10000",
        options: &[],
    },
    Setting {
        key: "redirects",
        label: "Redirect limit",
        hint: "0 to 50, on, or off",
        options: &[],
    },
    Setting {
        key: "http",
        label: "HTTP version",
        hint: "",
        options: &["auto", "1.1", "2"],
    },
    Setting {
        key: "compression",
        label: "Response compression",
        hint: "",
        options: &["on", "off"],
    },
];

const CERTIFICATES: &[Setting] = &[
    Setting {
        key: "tls_min",
        label: "Minimum TLS version",
        hint: "",
        options: &["1.2", "1.3"],
    },
    Setting {
        key: "tls_max",
        label: "Maximum TLS version",
        hint: "",
        options: &["1.2", "1.3"],
    },
    Setting {
        key: "ca_pem",
        label: "CA certificate bundle",
        hint: "Absolute PEM file path",
        options: &[],
    },
    Setting {
        key: "crl_pem",
        label: "Certificate revocation list",
        hint: "Absolute PEM file path",
        options: &[],
    },
];

const PROXY: &[Setting] = &[
    Setting {
        key: "proxy",
        label: "Proxy mode",
        hint: "",
        options: &["System", "Direct", "Custom"],
    },
    Setting {
        key: "proxy_url",
        label: "Proxy URL",
        hint: "http://proxy.example:8080",
        options: &[],
    },
    Setting {
        key: "no_proxy",
        label: "Bypass list",
        hint: "Comma-separated hosts, IP addresses or CIDR ranges",
        options: &[],
    },
];

fn settings(section: usize) -> &'static [Setting] {
    match section {
        2 => NETWORK,
        3 => CERTIFICATES,
        4 => PROXY,
        _ => &[],
    }
}

fn key_is(line: &str, key: &str) -> bool {
    !line.trim_start().starts_with('#')
        && line.split_once('=').is_some_and(|(name, _)| {
            let name = name.trim();
            name == key || (key == "no_proxy" && name == "proxy_bypass")
        })
}

#[derive(Default)]
pub(crate) struct SettingsEditor {
    workspace: Option<String>,
    drafts: [SettingsDraft; SECTIONS.len()],
}

#[derive(Default)]
struct SettingsDraft {
    source: String,
    controls: Vec<SettingControl>,
    advanced: bool,
}

enum SettingControl {
    Text(Entity<InputState>),
    Choice(Entity<SelectState<Vec<String>>>),
}

impl SettingControl {
    fn value(&self, cx: &App) -> String {
        match self {
            Self::Text(input) => input.read(cx).value().trim().to_owned(),
            Self::Choice(select) => select
                .read(cx)
                .selected_value()
                .cloned()
                .filter(|value| value != "Default")
                .unwrap_or_default(),
        }
    }
}

impl SettingsDraft {
    fn value(&self, key: &str) -> &str {
        self.source
            .lines()
            .find(|line| key_is(line, key))
            .and_then(|line| line.split_once('='))
            .map_or("", |(_, value)| value.trim())
    }

    fn form_value(&self, key: &str) -> &str {
        let proxy = self.value("proxy");
        let mode = if proxy.is_empty() {
            ""
        } else if proxy.eq_ignore_ascii_case("system") {
            "System"
        } else if proxy.eq_ignore_ascii_case("off") {
            "Direct"
        } else {
            "Custom"
        };
        match key {
            "proxy" => mode,
            "proxy_url" if mode == "Custom" => proxy,
            "proxy_url" => "",
            key => self.value(key),
        }
    }

    fn has_changes(&self, section: usize, cx: &App) -> bool {
        settings(section)
            .iter()
            .zip(&self.controls)
            .any(|(setting, control)| control.value(cx) != self.form_value(setting.key))
    }
}

impl Client {
    pub(crate) fn settings_prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui.active_tool != Some(navigation::Tool::Settings) {
            return;
        }
        let workspace = self.workspace_root();
        if self.settings_editor.workspace != workspace {
            self.settings_editor = SettingsEditor {
                workspace,
                ..Default::default()
            };
        }
        let section = self.ui.settings_section.min(SECTIONS.len() - 1);
        let editor = &mut self.settings_editor.drafts[section];
        let source = self.fields[46].read(cx).value();
        if editor.advanced
            || (!editor.controls.is_empty()
                && (editor.source == source.as_ref() || editor.has_changes(section, cx)))
        {
            return;
        }
        editor.source = source.to_string();
        editor.controls = settings(section)
            .iter()
            .map(|setting| {
                let value = editor.form_value(setting.key);
                if setting.options.is_empty() {
                    let masked = setting.key == "proxy_url"
                        && reqwest::Url::parse(value).is_ok_and(|url| {
                            !url.username().is_empty() || url.password().is_some()
                        });
                    SettingControl::Text(cx.new(|cx| {
                        InputState::new(window, cx)
                            .default_value(value.to_owned())
                            .placeholder(setting.hint)
                            .masked(masked)
                    }))
                } else {
                    let mut options = vec!["Default".to_owned()];
                    options.extend(setting.options.iter().map(|option| (*option).to_owned()));
                    if !value.is_empty() && !options.iter().any(|option| option == value) {
                        options.push(value.to_owned());
                    }
                    let index = options
                        .iter()
                        .position(|option| option == value)
                        .unwrap_or_default();
                    SettingControl::Choice(cx.new(|cx| {
                        SelectState::new(options, Some(IndexPath::default().row(index)), window, cx)
                    }))
                }
            })
            .collect();
    }

    pub(crate) fn settings_action(
        &mut self,
        action: &'static str,
        _index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.ui.active_tool != Some(navigation::Tool::Settings)
            || !self.command_enabled(action, 0)
        {
            return Err("Open Settings when the current operation finishes.".into());
        }
        let section = self.ui.settings_section.min(SECTIONS.len() - 1);
        let editor = &mut self.settings_editor.drafts[section];
        match action {
            "SettingsUI:advanced" => {
                editor.advanced = !editor.advanced;
                Ok(())
            }
            "SettingsUI:discard" => {
                *editor = SettingsDraft::default();
                self.message = format!("{} changes discarded.", SECTIONS[section]);
                Ok(())
            }
            "SettingsUI:apply" => self.apply_network_settings(window, cx),
            _ => Err("Unknown Settings action".into()),
        }
    }

    fn apply_network_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let section = self.ui.settings_section.min(SECTIONS.len() - 1);
        let editor = &self.settings_editor.drafts[section];
        let latest = self.fields[46].read(cx).value();
        let mut changes = Vec::new();
        let mut proxy_mode = String::new();
        for (setting, control) in settings(section).iter().zip(&editor.controls) {
            let mut value = control.value(cx);
            let mut key = setting.key;
            if key == "proxy" {
                proxy_mode = value;
                continue;
            }
            if key == "proxy_url" {
                key = "proxy";
                value = match proxy_mode.as_str() {
                    "System" => "system".into(),
                    "Direct" => "off".into(),
                    "Custom" => {
                        if value.is_empty() {
                            return Err("Enter a URL for the custom proxy.".into());
                        }
                        value
                    }
                    _ => String::new(),
                };
            }
            let original = editor.value(key);
            if value == original
                || (key == "proxy"
                    && matches!(value.as_str(), "system" | "off")
                    && original.eq_ignore_ascii_case(&value))
            {
                continue;
            }
            if value.contains(['\n', '\r', '\0']) {
                return Err(format!("{} must be a single line.", setting.label));
            }
            let before = editor.source.lines().filter(|line| key_is(line, key));
            let now = latest.lines().filter(|line| key_is(line, key));
            if !before.eq(now) {
                return Err(format!(
                    "{} changed in Advanced defaults. Discard the form changes to reload it.",
                    setting.label
                ));
            }
            if key == "proxy" && http::uses_proxy_auth(&latest) {
                return Err(
                    "Change the proxy and its authentication together in Advanced defaults.".into(),
                );
            }
            if !value.is_empty() {
                match key {
                    "timeout_ms" | "connect_timeout_ms"
                        if !value
                            .parse::<u32>()
                            .is_ok_and(|ms| (1..=300_000).contains(&ms)) =>
                    {
                        return Err(format!("{} must be from 1 to 300000.", setting.label));
                    }
                    "redirects"
                        if !matches!(
                            value.to_ascii_lowercase().as_str(),
                            "on" | "off" | "true" | "false"
                        ) && !value.parse::<u8>().is_ok_and(|limit| limit <= 50) =>
                    {
                        return Err("Redirect limit must be from 0 to 50, on, or off.".into());
                    }
                    "no_proxy" => {
                        http::validate_bypass(&value)?;
                    }
                    "proxy" if proxy_mode == "Custom" => {
                        if !reqwest::Url::parse(&value).is_ok_and(|url| {
                            matches!(
                                url.scheme(),
                                "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h"
                            ) && url.host_str().is_some()
                        }) {
                            return Err("Enter a valid HTTP, HTTPS or SOCKS proxy URL.".into());
                        }
                    }
                    _ => {}
                }
            }
            changes.push((key, value));
        }
        if changes.is_empty() {
            self.settings_editor.drafts[section] = SettingsDraft::default();
            self.message = "Session defaults unchanged.".into();
            return Ok(());
        }

        let mut lines: Vec<_> = latest.lines().map(str::to_owned).collect();
        for (key, value) in changes {
            let matched = lines.iter().position(|line| key_is(line, key));
            if lines.iter().filter(|line| key_is(line, key)).count() > 1 {
                return Err(format!(
                    "Resolve the duplicate {key} settings in Advanced defaults."
                ));
            }
            if value.is_empty() && key != "no_proxy" {
                if let Some(index) = matched {
                    lines.remove(index);
                }
            } else {
                let line = format!("{key}={value}");
                if let Some(index) = matched {
                    lines[index] = line;
                } else {
                    lines.push(line);
                }
            }
        }
        let defaults = lines.join("\n");
        http::Network {
            defaults: defaults.clone(),
            requests: Default::default(),
        }
        .settings("")?;
        self.fields[46].update(cx, |field, cx| {
            field.set_value(defaults.clone(), window, cx)
        });
        self.network.defaults = defaults;
        self.settings_editor.drafts[section] = SettingsDraft::default();
        self.message = "Session defaults updated.".into();
        Ok(())
    }

    pub(crate) fn settings_view(&self, window: &Window, cx: &Context<Self>) -> Div {
        let p = &self.data.preferences;
        let palette = theme::Palette::new(p.light, p.nocturne);
        let section = self.ui.settings_section.min(SECTIONS.len() - 1);
        let key = |name| self.button(name, 0, name, false, cx);
        let label = |name: &'static str| settings_label(name);
        let row = || h_flex().gap_2().flex_wrap();
        let body = match section {
            0 => v_flex()
                .gap_3()
                .child(label("Request panel width"))
                .child(row().child(key("Narrower")).child(key("Wider"))),
            1 => v_flex()
                .gap_3()
                .child(label("Theme"))
                .child(
                    row()
                        .child(self.button("Nocturne", 0, "Nocturne", !p.light && p.nocturne, cx))
                        .child(self.button("Dark", 0, "Dark", !p.light && !p.nocturne, cx))
                        .child(self.button("Light", 0, "Light", p.light, cx)),
                )
                .child(label("Zoom"))
                .child(row().child(key("Zoom −")).child(key("Zoom +")))
                .child(label("Hardware Acceleration"))
                .child(self.settings_renderer(window, &palette, cx)),
            2..=4 => self.network_settings(section, &palette, cx),
            5 => v_flex()
                .gap_3()
                .child(label("Workspace and profile"))
                .when_some(self.workspace_root(), |d, path| {
                    d.child(div().text_sm().child(path))
                })
                .child(row().child(key("Save")).child(key("History panel")))
                .when(self.recovering, |d| {
                    d.child(row().child(key("Restore backup")).child(key("Repair")))
                }),
            6 => v_flex().gap_2().children(
                [
                    ("Search commands", "Ctrl+K"),
                    ("Navigate search results", "↑ / ↓"),
                    ("New request", "Ctrl+N"),
                    ("Import", "Ctrl+O"),
                    ("Open Settings", "Ctrl+,"),
                    ("Close tab", "Ctrl+W"),
                    ("Save workspace", "Ctrl+S"),
                    ("Send request", "Ctrl+Enter"),
                    ("Zoom in or out", "Ctrl++ / Ctrl+−"),
                ]
                .map(|(name, shortcut)| {
                    h_flex()
                        .w_full()
                        .gap_3()
                        .py_2()
                        .border_b_1()
                        .border_color(palette.divider)
                        .child(div().flex_1().text_sm().child(name))
                        .child(
                            div()
                                .font_family("Consolas")
                                .text_xs()
                                .text_color(palette.muted)
                                .child(shortcut),
                        )
                }),
            ),
            _ => v_flex()
                .gap_3()
                .child(label(concat!("Insomnium ", env!("CARGO_PKG_VERSION"))))
                .child(div().text_sm().child(include_str!("../LICENSE"))),
        };
        let rail = self
            .accessibility
            .pane(v_flex().w(px(136.)).h_full(), "settings-sections", cx)
            .overflow_y_scroll()
            .flex_none()
            .p_3()
            .gap_1()
            .bg(palette.workspace)
            .border_r_1()
            .border_color(palette.divider)
            .children(SECTIONS.iter().enumerate().map(|(index, name)| {
                self.button("Settings section", index, *name, section == index, cx)
                    .w_full()
                    .when(section == index, |button| button.bg(palette.selected))
            }));
        h_flex()
            .size_full()
            .items_start()
            .min_h_0()
            .bg(palette.editor)
            .text_color(palette.text)
            .child(rail)
            .child(
                self.accessibility
                    .pane(v_flex().flex_1().h_full().min_w_0(), "settings-view", cx)
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(704.))
                            .flex_none()
                            .p_5()
                            .gap_4()
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(SECTIONS[section]),
                            )
                            .child(body),
                    ),
            )
    }

    fn settings_renderer(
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
            .gap_2()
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
                    h_flex()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            self.button("Renderer", usize::from(!software), label, false, cx)
                                .gap_2()
                                .child(track),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette.muted)
                                .child("Restart after saving to apply changes."),
                        ),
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

    fn network_settings(
        &self,
        section: usize,
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Div {
        let editor = &self.settings_editor.drafts[section];
        v_flex().gap_3()
            .child(div().text_sm().text_color(palette.muted).child(match section {
                3 => "Session defaults for TLS. Configure host-scoped client identities in Advanced defaults.",
                4 => "Session defaults for proxy routes. Configure challenge authentication in Advanced defaults.",
                _ => "Session defaults apply to requests without matching overrides.",
            }))
            .when(!editor.advanced, |d| {
                d.children(settings(section).iter().zip(&editor.controls).enumerate().map(|(i, (setting, control))| {
                    let (focus, input, masked) = match control {
                        SettingControl::Text(state) => (
                            state.read(cx).focus_handle(cx),
                            Input::new(state).into_any_element(),
                            setting.key == "proxy_url" && reqwest::Url::parse(editor.value("proxy"))
                                .is_ok_and(|url| !url.username().is_empty() || url.password().is_some()),
                        ),
                        SettingControl::Choice(state) => (
                            state.read(cx).focus_handle(cx),
                            Select::new(state).into_any_element(),
                            false,
                        ),
                    };
                    v_flex().gap_1().child(settings_label(setting.label)).child(
                        self.accessibility.environment_import_field(4096 + section * 16 + i, focus, setting.label.into(), masked)
                            .child(input),
                    )
                })).child(h_flex().gap_2().flex_wrap()
                    .child(self.button("SettingsUI:apply", 0, "Apply session defaults", false, cx))
                    .child(self.button("SettingsUI:discard", 0, "Discard changes", false, cx)))
            })
            .child(h_flex().child(self.button("SettingsUI:advanced", 0, if editor.advanced {
                "Back to form"
            } else {
                "Advanced defaults"
            }, editor.advanced, cx)))
            .when(editor.advanced, |d| {
                d.child(div().text_sm().text_color(palette.muted).child("Enter one key=value per line. Edits apply to this session."))
                    .child(self.accessibility.pane(div().h(px(240.)), "network-defaults", cx)
                        .overflow_y_scroll()
                        .child(self.tool_field(46, cx)))
            })
    }

    pub(crate) fn collection_cookies(&self, cx: &Context<Self>) -> Div {
        let r = self.data.editor_request();
        let p = &self.data.preferences;
        let palette = theme::Palette::new(p.light, p.nocturne);
        let key = |name| self.button(name, 0, name, false, cx);
        v_flex()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(r.collection.clone()),
            )
            .child(div().text_sm().text_color(palette.muted).child(format!(
                "Set, inspect and remove cookies for the URL of {}.",
                if r.name.is_empty() {
                    "the selected request"
                } else {
                    &r.name
                }
            )))
            .child(self.tool_field(32, cx))
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(key("Set cookie"))
                    .child(key("Cookies"))
                    .child(key("Remove cookie"))
                    .child(key("Clear cookies"))
                    .child(key(if p.saved_cookies.contains_key(&r.collection) {
                        "Session only"
                    } else {
                        "Remember cookies"
                    })),
            )
            .when_some(self.ui.cookie_preview.as_deref(), |d, preview| {
                d.child(
                    div()
                        .min_w_0()
                        .p_2()
                        .bg(palette.response)
                        .text_sm()
                        .child(preview.to_owned()),
                )
            })
    }
}

fn settings_label(name: &'static str) -> Div {
    div()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(name)
}

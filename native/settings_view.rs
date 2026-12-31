use super::*;
use gpui_component::{
    IndexPath,
    select::{Select, SelectState},
};

const SECTIONS: [&str; 8] = [
    "",
    "Appearance",
    "Network",
    "Certificates",
    "Proxy",
    "Data & Storage",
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
        label: "Request timeout (s)",
        hint: "Default: 30",
        options: &[],
    },
    Setting {
        key: "connect_timeout_ms",
        label: "Connection timeout (s)",
        hint: "Default: 10",
        options: &[],
    },
    Setting {
        key: "redirects",
        label: "Redirect limit",
        hint: "Default: 10",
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
    search: Option<Entity<InputState>>,
    raw: Option<Entity<InputState>>,
    original: String,
    subscriptions: Vec<Subscription>,
    menu: bool,
    closing: bool,
    error: Option<String>,
    redirect_limit: Option<String>,
}

#[derive(Default)]
struct SettingsDraft {
    source: String,
    controls: Vec<SettingControl>,
    subscriptions: Vec<Subscription>,
    advanced: bool,
    reset_bypass: bool,
}

enum SettingControl {
    Text(Entity<InputState>),
    Choice(Entity<SelectState<Vec<String>>>),
}

fn conflicting_tls_range(minimum: &str, maximum: &str) -> bool {
    minimum == "1.3" && maximum == "1.2"
}

fn milliseconds(seconds: &str) -> Option<u32> {
    let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
    if fraction.len() > 3
        || !fraction.bytes().all(|c| c.is_ascii_digit())
        || whole.is_empty() && fraction.is_empty()
    {
        return None;
    }
    let seconds = if whole.is_empty() {
        0
    } else {
        whole.parse::<u32>().ok()?
    };
    let ms = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<u32>().ok()? * 10_u32.pow(3 - fraction.len() as u32)
    };
    seconds.checked_mul(1000)?.checked_add(ms)
}

impl SettingControl {
    fn setting_value(&self, key: &str, cx: &App) -> String {
        let value = self.value(cx);
        if key.ends_with("timeout_ms") && !value.is_empty() {
            return milliseconds(&value)
                .map(|ms| ms.to_string())
                .unwrap_or_else(|| "invalid".into());
        }
        value
    }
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

    fn bypass_reset(&self) -> bool {
        self.reset_bypass && self.source.lines().any(|line| key_is(line, "no_proxy"))
    }

    fn has_changes(&self, section: usize, cx: &App) -> bool {
        settings(section)
            .iter()
            .zip(&self.controls)
            .any(|(setting, control)| {
                (setting.key == "no_proxy" && self.bypass_reset())
                    || control.setting_value(setting.key, cx) != self.form_value(setting.key)
            })
    }
}

impl Client {
    pub(crate) fn settings_compact(&self, window: &Window) -> bool {
        window.viewport_size().width < window.rem_size() * 54.
    }

    pub(crate) fn settings_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_editor.menu = false;
        if let Some(search) = &self.settings_editor.search {
            search.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    pub(crate) fn settings_keys(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let stroke = &event.keystroke;
        if stroke.modifiers.control && stroke.key == "f" {
            if let Some(search) = &self.settings_editor.search {
                search.read(cx).focus_handle(cx).focus(window);
                return true;
            }
        }
        if stroke.key == "escape" {
            if self.settings_editor.closing {
                self.settings_editor.closing = false;
            } else if self.settings_editor.menu || !self.settings_query(cx).is_empty() {
                self.settings_select(window, cx);
            } else {
                return false;
            }
            cx.notify();
            return true;
        }
        false
    }

    fn settings_query(&self, cx: &App) -> String {
        self.settings_editor
            .search
            .as_ref()
            .map(|s| s.read(cx).value().trim().to_lowercase())
            .unwrap_or_default()
    }
    fn network_changes(&self, cx: &App) -> usize {
        let state = &self.settings_editor;
        let raw = usize::from(
            state
                .raw
                .as_ref()
                .is_some_and(|s| s.read(cx).value().as_ref() != state.original),
        );
        raw + (2..=4)
            .map(|i| {
                let draft = &state.drafts[i];
                settings(i)
                    .iter()
                    .zip(&draft.controls)
                    .filter(|(setting, c)| {
                        (setting.key == "no_proxy" && draft.bypass_reset())
                            || c.setting_value(setting.key, cx) != draft.form_value(setting.key)
                    })
                    .count()
            })
            .sum::<usize>()
    }
    pub(crate) fn settings_pending(&self, cx: &App) -> bool {
        self.network_changes(cx) > 0
    }
    pub(crate) fn settings_confirm_close(&mut self) {
        self.settings_editor.closing = true;
    }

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
        if self.settings_editor.search.is_none() {
            let search = Self::editor(19, "", "Search settings", window, cx);
            self.settings_editor.subscriptions.push(cx.subscribe(
                &search,
                |app, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        app.settings_editor.menu = false;
                        cx.notify();
                    }
                },
            ));
            self.settings_editor.search = Some(search);
        }
        let query = self.settings_query(cx);
        if self.ui.settings_section <= 1 || !query.is_empty() {
            self.appearance_prepare(window, cx);
        }
        if self.ui.settings_section == 5 || !query.is_empty() {
            self.storage_settings_prepare();
        }
        if !(2..=4).contains(&self.ui.settings_section) && query.is_empty() {
            return;
        }
        if self.settings_editor.raw.is_none() {
            let original = self.fields[46].read(cx).value().to_string();
            let raw = Self::editor(46, &original, "key=value", window, cx);
            self.settings_editor.subscriptions.truncate(1);
            self.settings_editor.subscriptions.push(cx.subscribe(
                &raw,
                |app, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        app.settings_editor.error = None;
                        cx.notify();
                    }
                },
            ));
            self.settings_editor.raw = Some(raw);
            self.settings_editor.original = original;
        }
        for section in 2..=4 {
            let source = self.settings_editor.raw.as_ref().unwrap().read(cx).value();
            let editor = &mut self.settings_editor.drafts[section];
            if !editor.controls.is_empty()
                && (editor.source == source.as_ref() || editor.has_changes(section, cx))
            {
                continue;
            }
            editor.reset_bypass = false;
            editor.source = source.to_string();
            editor.subscriptions.clear();
            editor.controls = settings(section)
                .iter()
                .map(|setting| {
                    let value = editor.form_value(setting.key);
                    let seconds;
                    let value = if setting.key.ends_with("timeout_ms")
                        && let Ok(ms) = value.parse::<u32>()
                    {
                        seconds = (f64::from(ms) / 1000.).to_string();
                        seconds.as_str()
                    } else {
                        value
                    };
                    if setting.options.is_empty() {
                        let masked = setting.key == "proxy_url"
                            && reqwest::Url::parse(value).is_ok_and(|url| {
                                !url.username().is_empty() || url.password().is_some()
                            });
                        let input = cx.new(|cx| {
                            InputState::new(window, cx)
                                .default_value(value.to_owned())
                                .placeholder(setting.hint)
                                .masked(masked)
                        });
                        SettingControl::Text(input)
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
                            SelectState::new(
                                options,
                                Some(IndexPath::default().row(index)),
                                window,
                                cx,
                            )
                        }))
                    }
                })
                .collect();
            {
                editor.subscriptions = editor
                    .controls
                    .iter()
                    .map(|control| match control {
                        SettingControl::Text(input) => {
                            cx.subscribe(input, |app, _, event: &InputEvent, cx| {
                                if matches!(event, InputEvent::Change) {
                                    app.settings_editor.error = None;
                                    cx.notify()
                                }
                            })
                        }
                        SettingControl::Choice(select) => {
                            cx.observe(select, |_, _, cx| cx.notify())
                        }
                    })
                    .collect();
            }
        }
    }

    pub(crate) fn settings_action(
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
        match action {
            "SettingsUI:menu" => self.settings_editor.menu = !self.settings_editor.menu,
            "SettingsUI:back" => return self.tab_action("Close tab", 0, window, cx),
            "SettingsUI:clear" => self.settings_select(window, cx),
            "SettingsUI:proxy" | "SettingsUI:compression" => {
                let (section, field) = if action == "SettingsUI:proxy" {
                    (4, 0)
                } else {
                    (2, 4)
                };
                if let SettingControl::Choice(select) =
                    &self.settings_editor.drafts[section].controls[field]
                {
                    select.update(cx, |s, cx| {
                        s.set_selected_index(Some(IndexPath::default().row(index)), window, cx)
                    });
                }
            }
            "SettingsUI:redirects" => {
                if let SettingControl::Text(input) = &self.settings_editor.drafts[2].controls[2] {
                    input.update(cx, |s, cx| {
                        let current = s.value();
                        let off = matches!(current.to_lowercase().as_str(), "false" | "off" | "0");
                        if index == 0 && !off {
                            self.settings_editor.redirect_limit = Some(current.to_string());
                            s.set_value("off", window, cx);
                        } else if index == 1 && off {
                            let limit = self
                                .settings_editor
                                .redirect_limit
                                .take()
                                .unwrap_or_default();
                            s.set_value(limit, window, cx);
                        }
                    });
                }
            }
            "SettingsUI:remove-bypass" => {
                if let SettingControl::Text(input) = &self.settings_editor.drafts[4].controls[2] {
                    let current = input.read(cx).value();
                    let next = current
                        .split(',')
                        .enumerate()
                        .filter_map(|(i, item)| (i != index).then_some(item.trim()))
                        .collect::<Vec<_>>()
                        .join(", ");
                    input.update(cx, |s, cx| s.set_value(next, window, cx));
                }
            }
            "SettingsUI:cancel" => self.settings_editor.closing = false,
            "SettingsUI:advanced" => {
                let editor = &mut self.settings_editor.drafts[index];
                editor.advanced = !editor.advanced;
            }
            "SettingsUI:file" => {
                let Some(SettingControl::Text(input)) =
                    self.settings_editor.drafts[3].controls.get(index)
                else {
                    return Err("Choose a certificate field.".into());
                };
                let input = input.clone();
                let dialog = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Select PEM file".into()),
                });
                self.dialog = true;
                cx.spawn_in(window, async move |this, cx| {
                    let result = dialog.await;
                    let _ = this.update_in(cx, |app, window, cx| {
                        app.dialog = false;
                        match result {
                            Ok(Ok(Some(files))) => {
                                if let Some(path) = files.first() {
                                    if let Some(path) = path.to_str() {
                                        input.update(cx, |s, cx| {
                                            s.set_value(path.to_owned(), window, cx)
                                        });
                                    } else {
                                        app.message = "Invalid certificate file path.".into();
                                    }
                                }
                            }
                            Ok(Ok(None)) => {}
                            Ok(Err(e)) => app.message = e.to_string(),
                            Err(_) => app.message = "File dialog closed unexpectedly.".into(),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            "SettingsUI:reset" => {
                let section = index / 16;
                let i = index % 16;
                let draft = &mut self.settings_editor.drafts[section];
                if settings(section)[i].key == "no_proxy" {
                    draft.reset_bypass = true;
                }
                match &draft.controls[i] {
                    SettingControl::Text(input) => {
                        input.update(cx, |s, cx| s.set_value("", window, cx))
                    }
                    SettingControl::Choice(select) => select.update(cx, |s, cx| {
                        s.set_selected_index(Some(IndexPath::default().row(0)), window, cx)
                    }),
                }
            }
            "SettingsUI:apply" | "SettingsUI:discard" => {
                if action == "SettingsUI:apply" {
                    let mut defaults = self
                        .settings_editor
                        .raw
                        .as_ref()
                        .ok_or("Open Network first.")?
                        .read(cx)
                        .value()
                        .to_string();
                    if self.fields[46].read(cx).value().as_ref() != self.settings_editor.original {
                        return Err(
                            "Session defaults changed. Discard and review the new values.".into(),
                        );
                    }
                    for section in 2..=4 {
                        if !self.settings_editor.drafts[section].has_changes(section, cx) {
                            continue;
                        }
                        match self.merge_network_settings(section, &defaults, cx) {
                            Ok(next) => defaults = next,
                            Err(error) => {
                                self.settings_editor.error = Some(error.clone());
                                return Err(error);
                            }
                        }
                    }
                    let validation = http::validate_session_defaults(&defaults);
                    if let Err(error) = validation {
                        self.settings_editor.error = Some(error.clone());
                        return Err(error);
                    }
                    self.fields[46].update(cx, |s, cx| s.set_value(defaults.clone(), window, cx));
                    self.network.defaults = defaults;
                    self.message = "Session defaults updated.".into();
                } else {
                    self.message = "Network changes discarded.".into();
                }
                let close = self.settings_editor.closing;
                self.settings_editor.closing = false;
                self.settings_editor.error = None;
                self.settings_editor.drafts = Default::default();
                self.settings_editor.raw = None;
                self.settings_editor.redirect_limit = None;
                if close {
                    return self.tab_action("Close tab", 0, window, cx);
                }
            }
            _ => return Err("Unknown Settings action".into()),
        }
        Ok(())
    }
    fn merge_network_settings(
        &self,
        section: usize,
        latest: &str,
        cx: &App,
    ) -> Result<String, String> {
        let editor = &self.settings_editor.drafts[section];
        let mut changes = Vec::new();
        let mut proxy_mode = String::new();
        for (setting, control) in settings(section).iter().zip(&editor.controls) {
            let mut value = control.setting_value(setting.key, cx);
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
            if (value == original && !(key == "no_proxy" && editor.bypass_reset()))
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
            if key == "proxy" && http::uses_proxy_auth(latest) {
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
                        return Err(format!(
                            "{} must be from 0.001 to 300 seconds.",
                            setting.label
                        ));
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
        let mut lines: Vec<_> = latest.lines().map(str::to_owned).collect();
        for (key, value) in changes {
            let matched = lines.iter().position(|line| key_is(line, key));
            if lines.iter().filter(|line| key_is(line, key)).count() > 1 {
                return Err(format!(
                    "Resolve the duplicate {key} settings in Advanced defaults."
                ));
            }
            if value.is_empty() && (key != "no_proxy" || editor.bypass_reset()) {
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
        Ok(defaults)
    }

    fn settings_search(&self, cx: &Context<Self>) -> Div {
        let input = self.settings_editor.search.as_ref().unwrap();
        h_flex()
            .gap_1()
            .child(
                self.accessibility
                    .environment_import_field(
                        4080,
                        input.read(cx).focus_handle(cx),
                        "Search settings".into(),
                        false,
                    )
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(input)),
            )
            .when(!input.read(cx).value().is_empty(), |d| {
                d.child(
                    self.button("SettingsUI:clear", 0, "Clear", false, cx)
                        .text_xs(),
                )
            })
    }
    fn settings_menu(&self, cx: &Context<Self>) -> Div {
        let section = self.ui.settings_section.max(1);
        let selected = if (2..=4).contains(&section) {
            2
        } else {
            section
        };
        let p = theme::Palette::new(&self.data.preferences);
        v_flex().gap_1().children([1, 2, 5, 6, 7].map(|i| {
            let active = i == selected && self.settings_query(cx).is_empty();
            self.button("Settings section", i, SECTIONS[i], active, cx)
                .w_full()
                .justify_start()
                .px_3()
                .h(rems(2.4))
                .border_0()
                .when(active, |b| b.bg(p.selected).text_color(p.accent))
                .when(i == 2 && self.settings_pending(cx), |d| {
                    d.child(div().ml_2().child("•"))
                })
        }))
    }
    pub(crate) fn settings_sidebar(&self, cx: &Context<Self>) -> Div {
        let palette = theme::Palette::new(&self.data.preferences);
        v_flex()
            .size_full()
            .p_3()
            .gap_3()
            .child(
                self.button("SettingsUI:back", 0, "←  Settings", false, cx)
                    .border_0()
                    .justify_start()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(self.settings_search(cx))
            .child(
                self.accessibility
                    .pane(v_flex().flex_1().min_h_0(), "settings-sections", cx)
                    .overflow_y_scroll()
                    .child(self.settings_menu(cx)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(palette.muted)
                    .child(concat!("Insomnium v", env!("CARGO_PKG_VERSION"))),
            )
    }
    pub(crate) fn settings_view(&self, window: &Window, narrow: bool, cx: &Context<Self>) -> Div {
        let palette = theme::Palette::new(&self.data.preferences);
        let section = self.ui.settings_section.clamp(1, 7);
        let query = self.settings_query(cx);
        let q = query.as_str();
        let search = !q.is_empty();
        let compact = self.settings_compact(window);
        let network = (2..=4).contains(&section);
        let mut body = v_flex().w_full().max_w(px(760.)).flex_none().p_4().gap_3();
        let title = |name: &'static str| {
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .child(name)
        };
        let mut found = false;
        if !search && section == 1 || search && Self::appearance_matches(q) {
            body = body
                .child(title("Appearance"))
                .child(self.appearance_view(window, narrow, q, cx));
            found = true;
        }
        let sections = [2, 4, 3];
        let tab_name = |i| match i {
            2 => "HTTP",
            4 => "Proxy",
            _ => "TLS & Certificates",
        };
        if network && !search {
            body = body
                .child(
                    h_flex().gap_3().child(title("Network")).child(
                        div()
                            .text_sm()
                            .text_color(palette.muted)
                            .child("Session only"),
                    ),
                )
                .child(
                    h_flex().flex_wrap().gap_1().children(sections.map(|i| {
                        self.button("Settings section", i, tab_name(i), section == i, cx)
                    })),
                );
        }
        for i in sections {
            if !search && section == i
                || search && settings(i).iter().any(|s| setting_matches(i, s, q))
            {
                if search {
                    body = body.child(title(match i {
                        2 => "Network › HTTP",
                        3 => "Network › TLS & Certificates",
                        _ => "Network › Proxy",
                    }));
                }
                body = body.child(self.network_settings(i, q, &palette, cx));
                found = true;
            }
        }
        if !search && section == 5 || search && Self::storage_settings_matches(q) {
            body = body
                .child(title(SECTIONS[5]))
                .child(self.storage_settings_view(q, cx));
            found = true;
        }
        let shortcuts = SHORTCUTS
            .iter()
            .filter(|(name, key)| {
                q == "shortcuts"
                    || name.to_lowercase().contains(q)
                    || key.to_lowercase().contains(q)
            })
            .collect::<Vec<_>>();
        if !search && section == 6 || search && !shortcuts.is_empty() {
            body =
                body.child(title("Shortcuts"))
                    .child(v_flex().children(shortcuts.into_iter().map(|&(name, key)| {
                        h_flex()
                            .gap_3()
                            .py_2()
                            .border_b_1()
                            .border_color(palette.divider)
                            .child(div().flex_1().text_sm().child(name))
                            .child(
                                div()
                                    .font_family("Consolas")
                                    .text_sm()
                                    .text_color(palette.accent)
                                    .child(key),
                            )
                    })));
            found = true;
        }
        if !search && section == 7 || search && "about version license insomnium".contains(q) {
            body = body
                .child(title("About"))
                .child(concat!("Insomnium ", env!("CARGO_PKG_VERSION")))
                .child(settings_label("License"))
                .child(div().text_sm().child(include_str!("../LICENSE")));
            found = true;
        }
        if !found {
            body = body.child(title("No matching settings")).child(self.button(
                "SettingsUI:clear",
                0,
                "Clear search",
                false,
                cx,
            ));
        }
        let pane = if search {
            "settings-search-results"
        } else {
            [
                "",
                "settings-appearance",
                "settings-http",
                "settings-tls",
                "settings-proxy",
                "settings-storage",
                "settings-keys",
                "settings-about",
            ][section]
        };
        let pending = self.network_changes(cx);
        let state = &self.settings_editor;
        v_flex()
            .size_full()
            .min_h_0()
            .bg(palette.editor)
            .text_color(palette.text)
            .when(compact, |d| {
                d.child(
                    h_flex()
                        .p_2()
                        .gap_2()
                        .child(self.button(
                            "SettingsUI:menu",
                            0,
                            format!(
                                "{}  ▾",
                                if network {
                                    "Network"
                                } else {
                                    SECTIONS[section]
                                }
                            ),
                            state.menu,
                            cx,
                        ))
                        .child(self.settings_search(cx).flex_1().min_w_0()),
                )
            })
            .when(compact && state.menu, |d| {
                d.child(self.settings_menu(cx).bg(palette.sidebar).p_2())
            })
            .child(
                self.accessibility
                    .pane(v_flex().flex_1().min_h_0().min_w_0(), pane, cx)
                    .overflow_y_scroll()
                    .child(body),
            )
            .when(pending > 0 || state.closing, |d| {
                d.child(
                    v_flex()
                        .flex_none()
                        .gap_1()
                        .bg(palette.sidebar)
                        .border_t_1()
                        .border_color(palette.divider)
                        .p_2()
                        .when_some(state.error.clone(), |d, e| {
                            d.child(
                                div()
                                    .text_sm()
                                    .text_color(theme::method(
                                        "DELETE",
                                        self.data.preferences.light,
                                    ))
                                    .child(e),
                            )
                        })
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_2()
                                .child(div().flex_1().text_sm().child(if state.closing {
                                    "Apply Network changes before closing?".to_owned()
                                } else {
                                    format!("Session only · {pending} pending")
                                }))
                                .when(state.closing, |d| {
                                    d.child(self.button(
                                        "SettingsUI:cancel",
                                        0,
                                        "Cancel",
                                        false,
                                        cx,
                                    ))
                                })
                                .child(self.button(
                                    "SettingsUI:discard",
                                    0,
                                    "Discard changes",
                                    false,
                                    cx,
                                ))
                                .child(
                                    self.button(
                                        "SettingsUI:apply",
                                        0,
                                        "Apply session defaults",
                                        false,
                                        cx,
                                    )
                                    .bg(palette.primary)
                                    .text_color(rgb(0xffffff)),
                                ),
                        ),
                )
            })
    }

    fn network_settings(
        &self,
        section: usize,
        q: &str,
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Div {
        let editor = &self.settings_editor.drafts[section];
        let mode = if section == 4 {
            editor
                .controls
                .first()
                .map(|c| c.value(cx))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let advanced = editor.advanced
            && (q.is_empty()
                || matches!(
                    q,
                    "authentication" | "client certificates" | "identity" | "advanced"
                ));
        let mut body = v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(palette.muted)
                    .child(match section {
                        3 => "Client identities apply only to their configured host and port.",
                        4 => "System follows Windows settings. Direct bypasses the proxy.",
                        _ => "Session defaults apply when a request has no override.",
                    }),
            );
        if !advanced {
            for (i, (setting, control)) in
                settings(section).iter().zip(&editor.controls).enumerate()
            {
                if !setting_matches(section, setting, q) {
                    continue;
                }
                let value = control.setting_value(setting.key, cx);
                if setting.key == "proxy" || setting.key == "compression" {
                    let proxy = setting.key == "proxy";
                    let action = if proxy {
                        "SettingsUI:proxy"
                    } else {
                        "SettingsUI:compression"
                    };
                    let selected = if value.is_empty() {
                        setting.options[0]
                    } else {
                        value.as_str()
                    };
                    body = body.child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .pb_2()
                            .border_b_1()
                            .border_color(palette.divider)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(rems(10.))
                                    .child(settings_label(setting.label)),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .children(setting.options.iter().enumerate().map(
                                        |(i, &name)| {
                                            self.button(
                                                action,
                                                i + 1,
                                                match name {
                                                    "on" => "On",
                                                    "off" => "Off",
                                                    _ => name,
                                                },
                                                selected == name,
                                                cx,
                                            )
                                        },
                                    ))
                                    .child(div().w(rems(2.)).when(!value.is_empty(), |d| {
                                        d.child(
                                            self.button(
                                                "SettingsUI:reset",
                                                section * 16 + i,
                                                "↺",
                                                false,
                                                cx,
                                            )
                                            .w_full(),
                                        )
                                    })),
                            ),
                    );
                    continue;
                }
                if setting.key == "redirects" {
                    let off = matches!(value.to_lowercase().as_str(), "false" | "off" | "0");
                    body = body.child(
                        h_flex()
                            .gap_1()
                            .child(div().flex_1().child(settings_label("Follow redirects")))
                            .child(self.button("SettingsUI:redirects", 1, "On", !off, cx))
                            .child(self.button("SettingsUI:redirects", 0, "Off", off, cx))
                            .child(div().w(rems(2.)).when(off, |d| {
                                d.child(
                                    self.button(
                                        "SettingsUI:reset",
                                        section * 16 + i,
                                        "↺",
                                        false,
                                        cx,
                                    )
                                    .w_full(),
                                )
                            })),
                    );
                    if off {
                        continue;
                    }
                }
                if setting.key == "proxy_url" && mode != "Custom"
                    || setting.key == "no_proxy" && mode == "Direct"
                {
                    continue;
                }
                let (focus, input, masked) = match control {
                    SettingControl::Text(state) => (
                        state.read(cx).focus_handle(cx),
                        Input::new(state).into_any_element(),
                        setting.key == "proxy_url"
                            && reqwest::Url::parse(editor.value("proxy")).is_ok_and(|url| {
                                !url.username().is_empty() || url.password().is_some()
                            }),
                    ),
                    SettingControl::Choice(state) => (
                        state.read(cx).focus_handle(cx),
                        Select::new(state).into_any_element(),
                        false,
                    ),
                };
                let id = section * 16 + i;
                let file = matches!(setting.key, "ca_pem" | "crl_pem");
                let invalid = match setting.key {
                    "no_proxy" if http::validate_bypass(&value).is_err() => {
                        Some("Separate hostnames, IPs or CIDR ranges with commas.")
                    }
                    "timeout_ms" | "connect_timeout_ms"
                        if !value.is_empty()
                            && !value
                                .parse::<u32>()
                                .is_ok_and(|ms| (1..=300000).contains(&ms)) =>
                    {
                        Some("Use 0.001–300 seconds, with up to three decimal places.")
                    }
                    "redirects"
                        if !value.is_empty()
                            && !matches!(
                                value.to_lowercase().as_str(),
                                "on" | "off" | "true" | "false"
                            )
                            && !value.parse::<u8>().is_ok_and(|n| n <= 50) =>
                    {
                        Some("Use 0–50, on or off.")
                    }
                    "proxy_url"
                        if !reqwest::Url::parse(&value).is_ok_and(|url| {
                            matches!(
                                url.scheme(),
                                "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h"
                            ) && url.host_str().is_some()
                        }) =>
                    {
                        Some("Enter an HTTP, HTTPS or SOCKS proxy URL.")
                    }
                    _ => None,
                };
                body = body.child(
                    v_flex()
                        .gap_1()
                        .pb_2()
                        .border_b_1()
                        .border_color(palette.divider)
                        .child(
                            h_flex()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(rems(10.))
                                        .child(settings_label(setting.label)),
                                )
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .w(rems(if file || section == 4 { 21. } else { 14. }))
                                        .max_w_full()
                                        .child(
                                            self.accessibility
                                                .environment_import_field(
                                                    4096 + id,
                                                    focus,
                                                    setting.label.into(),
                                                    masked,
                                                )
                                                .flex_1()
                                                .min_w_0()
                                                .child(input),
                                        )
                                        .when(file, |d| {
                                            d.child(self.button(
                                                "SettingsUI:file",
                                                i,
                                                "Browse…",
                                                false,
                                                cx,
                                            ))
                                        })
                                        .child(
                                            div().w(rems(2.)).when(
                                                (!value.is_empty() && setting.key != "proxy_url")
                                                    || (setting.key == "no_proxy"
                                                        && !editor.reset_bypass
                                                        && editor
                                                            .source
                                                            .lines()
                                                            .any(|line| key_is(line, "no_proxy"))),
                                                |d| {
                                                    d.child(
                                                        self.button(
                                                            "SettingsUI:reset",
                                                            id,
                                                            "↺",
                                                            false,
                                                            cx,
                                                        )
                                                        .w_full(),
                                                    )
                                                },
                                            ),
                                        ),
                                ),
                        )
                        .when(setting.key == "no_proxy" && !value.is_empty(), |d| {
                            d.child(h_flex().flex_wrap().gap_1().children(
                                value.split(',').take(128).enumerate().filter_map(
                                    |(index, item)| {
                                        let host = item.trim();
                                        (!host.is_empty()).then(|| {
                                            self.button(
                                                "SettingsUI:remove-bypass",
                                                index,
                                                format!("{host}  ×"),
                                                false,
                                                cx,
                                            )
                                            .text_xs()
                                            .max_w_full()
                                            .truncate()
                                        })
                                    },
                                ),
                            ))
                        })
                        .when_some(invalid, |d, e| {
                            d.child(
                                div()
                                    .text_sm()
                                    .text_color(theme::method(
                                        "DELETE",
                                        self.data.preferences.light,
                                    ))
                                    .child(e),
                            )
                        }),
                );
            }
            if section == 3
                && editor.controls.len() >= 2
                && conflicting_tls_range(
                    &editor.controls[0].value(cx),
                    &editor.controls[1].value(cx),
                )
            {
                body=body.child(div().text_sm().text_color(theme::method("DELETE",self.data.preferences.light)).child("Minimum TLS version exceeds maximum. Adjust either version before applying."));
            }
        }
        if q.is_empty()
            || matches!(
                q,
                "authentication" | "client certificates" | "identity" | "advanced"
            )
        {
            body = body.child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(self.button(
                        "SettingsUI:advanced",
                        section,
                        if advanced {
                            "Back to form"
                        } else {
                            "Advanced defaults"
                        },
                        advanced,
                        cx,
                    ))
                    .when(section == 4, |d| {
                        d.child(
                            div()
                                .text_sm()
                                .text_color(palette.muted)
                                .child("Configure proxy authentication in Advanced defaults."),
                        )
                    }),
            );
        }
        if advanced {
            if section == 3 {
                body =
                    body.child(settings_label("Client certificates"))
                        .child(div().text_sm().child(
                        "Use identity_pem_for=HOST:PORT=PATH or identity_pfx_for=HOST:PORT=PATH.",
                    ));
            } else if section == 4 {
                body=body.child(settings_label("Proxy authentication")).child(div().text_sm().child("Set proxy, proxy_auth, proxy_username and proxy_password together. Use digest, ntlm or negotiate."));
            }
            let raw = self.settings_editor.raw.as_ref().unwrap();
            body = body
                .child(div().text_sm().child(
                    "All Network defaults · one key=value per line. Apply to use this session.",
                ))
                .child(
                    self.accessibility
                        .environment_import_field(
                            4081,
                            raw.read(cx).focus_handle(cx),
                            "Network defaults".into(),
                            false,
                        )
                        .child(Input::new(raw).h(rems(14.))),
                );
        }
        body
    }
}

fn setting_matches(section: usize, s: &Setting, q: &str) -> bool {
    q.is_empty()
        || "network".contains(q)
        || s.label.to_lowercase().contains(q)
        || s.key.contains(q)
        || match section {
            3 => {
                "tls certificates ca pem".contains(q)
                    || matches!(q, "client certificates" | "identity")
            }
            4 => {
                "proxy bypass authentication".contains(q)
                    || s.key == "proxy"
                        && PROXY.iter().any(|field| {
                            field.label.to_lowercase().contains(q) || field.key.contains(q)
                        })
            }
            _ => {
                matches!(q, "http" | "advanced")
                    || s.key == "redirects" && "follow redirects".contains(q)
            }
        }
}

const SHORTCUTS: &[(&str, &str)] = &[
    ("Search commands", "Ctrl+K"),
    ("Navigate search results", "↑ / ↓"),
    ("New request", "Ctrl+N"),
    ("Rename selected item", "F2"),
    ("Duplicate request", "Ctrl+D"),
    ("Reorder in sidebar", "Alt+↑ / ↓"),
    ("Delete selected item", "Del"),
    ("Import", "Ctrl+O"),
    ("Open Settings", "Ctrl+,"),
    ("Close tab", "Ctrl+W"),
    ("Save workspace", "Ctrl+S"),
    ("Send request", "Ctrl+Enter"),
    ("Find in response preview", "Ctrl+F"),
    ("Next / previous match", "Enter / Shift+Enter"),
    ("Restore split view", "Esc"),
    ("Zoom in or out", "Ctrl++ / Ctrl+−"),
    ("Search settings", "Ctrl+F"),
    ("Insert tag · first search result", "Enter"),
    ("Insert tag · expression at cursor", "Enter"),
    ("Cancel template tag", "Esc"),
];

fn settings_label(name: &'static str) -> Div {
    div()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(name)
}

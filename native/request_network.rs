use super::*;

const TIMEOUT: usize = 0;
const VERSION: usize = 1;
const REDIRECTS: usize = 2;
const FIELDS: [(&str, &str, &str); 3] = [
    ("timeout_ms", "Request timeout", "30000"),
    ("http", "HTTP version", "auto"),
    ("redirects", "Redirect limit", "10"),
];
const VERSIONS: [(&str, &str); 3] = [("auto", "Auto"), ("1.1", "HTTP/1.1"), ("2", "HTTP/2")];

#[derive(Default)]
pub(super) struct RequestNetworkEditor {
    owner: Option<(String, EntityId)>,
    advanced: bool,
    editing: Option<usize>,
    input: Option<Entity<InputState>>,
    error: Option<String>,
}

fn setting<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let (name, value) = line.split_once('=')?;
    (name.trim() == key).then(|| value.trim())
}

fn configured<'a>(source: &'a str, key: &str) -> Option<&'a str> {
    source.lines().find_map(|line| setting(line, key))
}

fn replace_override(source: &str, key: &str, value: Option<&str>) -> String {
    let mut output = String::new();
    let mut value = value;
    for line in source.split_inclusive('\n') {
        if setting(line, key).is_none() {
            output.push_str(line);
        } else if let Some(replacement) = value.take() {
            output.push_str(&format!("{key}={replacement}"));
            if line.ends_with("\r\n") {
                output.push_str("\r\n");
            } else if line.ends_with('\n') {
                output.push('\n');
            }
        }
    }
    if let Some(value) = value {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push_str(if source.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            });
        }
        output.push_str(&format!("{key}={value}"));
    }
    output
}

fn exact_route(source: &str) -> String {
    let direct = replace_override(source, "proxy", Some("off"));
    let http1 = replace_override(&direct, "http", Some("1.1"));
    replace_override(&http1, "redirects", Some("off"))
}

fn parsed_value(index: usize, value: &str) -> Option<String> {
    match index {
        TIMEOUT => value
            .parse::<u32>()
            .ok()
            .filter(|value| (1..=300_000).contains(value))
            .map(|value| value.to_string()),
        VERSION => VERSIONS
            .iter()
            .find(|(key, _)| *key == value)
            .map(|(key, _)| (*key).to_owned()),
        REDIRECTS => match value.to_ascii_lowercase().as_str() {
            "on" | "true" => Some("10".into()),
            "off" | "false" => Some("0".into()),
            value => value
                .parse::<u8>()
                .ok()
                .filter(|value| *value <= 50)
                .map(|value| value.to_string()),
        },
        _ => None,
    }
}

fn effective(index: usize, source: &str) -> Option<String> {
    let (key, _, fallback) = FIELDS[index];
    let value = configured(source, key)
        .filter(|value| index == VERSION || !value.is_empty())
        .unwrap_or(fallback);
    parsed_value(index, value)
}

fn display_value(index: usize, value: &str) -> String {
    match index {
        TIMEOUT => format!("{value} ms"),
        VERSION => VERSIONS
            .iter()
            .find(|(key, _)| *key == value)
            .map_or(value, |(_, label)| *label)
            .to_owned(),
        REDIRECTS if value == "0" => "Off (0)".into(),
        _ => value.to_owned(),
    }
}

impl Client {
    fn request_network_owner(&self) -> (String, EntityId) {
        (
            self.data.editor_request().id.clone(),
            self.fields[13].entity_id(),
        )
    }

    fn request_network_merge(&self, local: String, cx: &App) -> Result<String, String> {
        let id = &self.data.editor_request().id;
        http::Network {
            defaults: self.fields[46].read(cx).value().to_string(),
            requests: [(id.clone(), local)].into(),
        }
        .settings(id)
    }

    fn exact_network_error(&self, merged: &str, cx: &App) -> Option<String> {
        if !matches!(self.data.editor_request().kind.as_str(), "HTTP" | "GraphQL")
            || !http::uses_exact_headers(merged)
        {
            return None;
        }
        if !self.fields[34].read(cx).value().trim().is_empty() || http::uses_proxy_auth(merged) {
            return Some("Exact headers require a direct connection without Signing or proxy authentication.".into());
        }
        http::validate_exact_overrides(merged).err()
    }

    pub(super) fn request_network_view(&self, cx: &Context<Self>) -> Div {
        let palette = theme::Palette::new(&self.data.preferences);
        let editor = &self.request_network;
        let owned = editor.owner.as_ref() == Some(&self.request_network_owner());
        let advanced = owned && editor.advanced;
        let kind = self.data.editor_request().kind.as_str();
        let structured = matches!(kind, "HTTP" | "GraphQL" | "SSE" | "WebSocket");
        let websocket = kind == "WebSocket";
        let raw = &self.fields[13];
        let local = raw.read(cx).value();
        let button = |action, index, label| self.button(action, index, label, false, cx).text_xs();
        let mut body = v_flex()
            .gap_2()
            .p_2()
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_2()
                    .child(button("ReqNet:defaults", 0, "Edit session defaults"))
                    .when(structured, |row| {
                        row.child(button(
                            "ReqNet:advanced",
                            0,
                            if advanced {
                                "Back to overrides"
                            } else {
                                "Advanced overrides"
                            },
                        ))
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(palette.muted)
                    .child("Request overrides apply for this session."),
            );
        if advanced || !structured {
            return body.child(
                self.accessibility
                    .field(13, raw.read(cx).focus_handle(cx), kind)
                    .child(Input::new(raw)),
            );
        }
        let merged = self.request_network_merge(local.to_string(), cx);
        if let Err(error) = &merged {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(theme::method("DELETE", self.data.preferences.light))
                    .child(error.clone()),
            );
        }
        let merged = merged.as_deref().ok();
        let exact =
            matches!(kind, "HTTP" | "GraphQL") && merged.is_some_and(http::uses_exact_headers);
        let problem = merged.and_then(|s| self.exact_network_error(s, cx));
        if let Some(error) = &problem {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(theme::method("DELETE", self.data.preferences.light))
                    .child(error.clone()),
            );
            if let Some(settings) = merged
                && !http::uses_proxy_auth(settings)
                && self.fields[34].read(cx).value().trim().is_empty()
                && self
                    .request_network_merge(exact_route(&local), cx)
                    .is_ok_and(|next| self.exact_network_error(&next, cx).is_none())
            {
                body = body.child(button(
                    "ReqNet:direct",
                    0,
                    "Use HTTP/1.1 · Proxy off · Redirects off",
                ));
            }
        }
        for (index, (key, label, _)) in FIELDS.into_iter().enumerate() {
            let custom = configured(&local, key).is_some();
            let editing = owned && editor.editing == Some(index);
            let effective = merged.and_then(|source| effective(index, source));
            let value = match (index, effective.as_deref()) {
                (VERSION, _) if problem.is_some() => "Exact headers need attention".into(),
                (VERSION, Some("auto" | "1.1")) if websocket || exact => "HTTP/1.1".into(),
                (VERSION, Some(_)) if websocket || exact => {
                    "Unsupported (requires HTTP/1.1)".into()
                }
                (REDIRECTS, Some(_)) if websocket => "Off (WebSocket)".into(),
                (REDIRECTS, Some(_)) if exact => {
                    if merged
                        .and_then(|source| configured(source, key))
                        .is_some_and(|value| matches!(value, "0" | "off"))
                    {
                        "Off (0)".into()
                    } else {
                        "Exact headers require redirects off".into()
                    }
                }
                (_, Some(value)) => display_value(index, value),
                (_, None) => "Invalid setting".into(),
            };
            let edit_label = ["Edit timeout", "Edit version", "Edit redirect limit"][index];
            let inherit_label = [
                "Inherit timeout",
                "Inherit version",
                "Inherit redirect limit",
            ][index];
            let mut row = v_flex()
                .w_full()
                .gap_1()
                .border_b_1()
                .border_color(palette.divider)
                .pb_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(label),
                )
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_2()
                        .child(div().text_sm().child(value))
                        .child(div().text_xs().text_color(palette.muted).child(if custom {
                            "Custom"
                        } else {
                            "Inherited"
                        }))
                        .when(!websocket || index != REDIRECTS, |line| {
                            line.child(if editing {
                                button("ReqNet:cancel", index, "Cancel")
                            } else {
                                button("ReqNet:edit", index, edit_label)
                            })
                        })
                        .when(custom, |line| {
                            line.child(button("ReqNet:inherit", index, inherit_label))
                        }),
                );
            if editing && index == VERSION {
                row = row.child(
                    h_flex().flex_wrap().gap_1().children(
                        VERSIONS
                            .iter()
                            .enumerate()
                            .filter(|(_, (value, _))| !(websocket || exact) || *value != "2")
                            .map(|(i, (key, label))| {
                                self.button(
                                    "ReqNet:version",
                                    i,
                                    *label,
                                    effective.as_deref() == Some(*key),
                                    cx,
                                )
                                .text_xs()
                            }),
                    ),
                );
            }
            if let Some(input) = editor.input.as_ref().filter(|_| editing) {
                row = row.child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            self.accessibility
                                .environment_import_field(
                                    8192 + index,
                                    input.read(cx).focus_handle(cx),
                                    label.into(),
                                    false,
                                )
                                .max_w(rems(14.))
                                .child(Input::new(input)),
                        )
                        .child(button("ReqNet:apply", index, "Apply")),
                );
            }
            body = body.child(
                row.id(("request-network-setting", index))
                    .on_key_down(cx.listener(move |app, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape"
                            && app.request_network.editing == Some(index)
                        {
                            cx.stop_propagation();
                            app.dispatch("ReqNet:cancel", index, window, cx);
                        }
                    })),
            );
        }
        if let Some(error) = editor.error.as_ref().filter(|_| owned) {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(theme::method("DELETE", self.data.preferences.light))
                    .child(error.clone()),
            );
        }
        body
    }

    pub(super) fn request_network_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.panel != 11 || !self.request_visible() || !self.command_enabled(action, index) {
            return Err("Open Request network to edit its overrides.".into());
        }
        if action == "ReqNet:defaults" {
            return self.navigate("Network", 0, window, cx);
        }
        let owner = self.request_network_owner();
        if self.request_network.owner.as_ref() != Some(&owner) {
            self.request_network = RequestNetworkEditor {
                owner: Some(owner),
                ..Default::default()
            };
        }
        self.request_network.error = self.change_request_network(action, index, window, cx).err();
        cx.notify();
        Ok(())
    }

    fn change_request_network(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if action == "ReqNet:advanced" {
            self.request_network.advanced = !self.request_network.advanced;
            self.request_network.editing = None;
            self.request_network.input = None;
            if self.request_network.advanced {
                self.fields[13].read(cx).focus_handle(cx).focus(window);
            }
            return Ok(());
        }
        if action == "ReqNet:cancel" {
            self.request_network.editing = None;
            self.request_network.input = None;
            return Ok(());
        }
        let field = if action == "ReqNet:version" {
            VERSION
        } else {
            index
        };
        let (key, _, _) = *FIELDS.get(field).ok_or("Unknown request override.")?;
        let kind = self.data.editor_request().kind.as_str();
        if kind == "gRPC"
            || (kind == "WebSocket" && field == REDIRECTS && action != "ReqNet:inherit")
        {
            return Err("This override is unavailable for the current protocol.".into());
        }
        let source = self.fields[13].read(cx).value();
        let editing = self.request_network.editing == Some(field);
        let hint = if field == TIMEOUT {
            "1 to 300000 ms"
        } else {
            "0 to 50 redirects"
        };
        let value = match action {
            "ReqNet:edit" => {
                self.request_network.editing = Some(field);
                self.request_network.input = None;
                if field != VERSION {
                    let start = configured(&source, key)
                        .and_then(|value| parsed_value(field, value))
                        .or_else(|| {
                            self.request_network_merge(source.to_string(), cx)
                                .ok()
                                .and_then(|source| effective(field, &source))
                        })
                        .unwrap_or_default();
                    let input = Self::editor(19, &start, hint, window, cx);
                    cx.subscribe_in(
                        &input,
                        window,
                        move |app, _, event: &InputEvent, window, cx| {
                            if matches!(event, InputEvent::PressEnter { .. }) {
                                app.dispatch("ReqNet:apply", field, window, cx);
                            }
                        },
                    )
                    .detach();
                    let handle = input.read(cx).focus_handle(cx);
                    window.on_next_frame(move |window, _| {
                        window.on_next_frame(move |window, cx| {
                            handle.focus(window);
                            handle.dispatch_action(&gpui_component::input::SelectAll, window, cx);
                        });
                        window.refresh();
                    });
                    self.request_network.input = Some(input);
                }
                return Ok(());
            }
            "ReqNet:direct"
                if matches!(self.data.editor_request().kind.as_str(), "HTTP" | "GraphQL")
                    && http::uses_exact_headers(
                        &self.request_network_merge(source.to_string(), cx)?,
                    ) =>
            {
                None
            }
            "ReqNet:inherit" => None,
            "ReqNet:version" if editing => Some(
                VERSIONS
                    .get(index)
                    .ok_or("Unknown HTTP version.")?
                    .0
                    .to_owned(),
            ),
            "ReqNet:apply" if editing => {
                let input = self
                    .request_network
                    .input
                    .as_ref()
                    .ok_or("Open the override editor first.")?;
                let value = input.read(cx).value();
                Some(parsed_value(field, value.trim()).ok_or_else(|| format!("Enter {hint}."))?)
            }
            _ => return Err("Open the override editor first.".into()),
        };
        let updated = if action == "ReqNet:direct" {
            exact_route(&source)
        } else {
            replace_override(&source, key, value.as_deref())
        };
        let merged = self.request_network_merge(updated.clone(), cx)?;
        if let Some(error) = self.exact_network_error(&merged, cx) {
            return Err(error);
        }
        let id = self.data.editor_request().id.clone();
        self.fields[13].update(cx, |input, cx| input.set_value(updated.clone(), window, cx));
        self.network.requests.insert(id, updated);
        self.request_network.editing = None;
        self.request_network.input = None;
        Ok(())
    }
}

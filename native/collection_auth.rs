use super::*;
use std::collections::{BTreeSet, HashMap};
use std::time::{Instant, SystemTime};

#[derive(Clone, Debug, Hash)]
pub(crate) struct DefaultAuth {
    pub token: model::SessionToken,
    pub(crate) excluded: BTreeSet<String>,
    signed: BTreeSet<String>,
    pub(crate) template: bool,
}

// Only serialized inside the Windows-protected profile, never in collection YAML.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct SavedAuth {
    collection_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    environment: String,
    origin: String,
    value: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    template: bool,
    prefix: Option<String>,
    refresh: Option<(String, String, String)>,
    expires: Option<SystemTime>,
    excluded: BTreeSet<String>,
}
impl SavedAuth {
    pub(crate) fn collect(workspace: &Workspace) -> Result<Vec<Self>, String> {
        workspace
            .collection_auth
            .iter()
            .map(|(name, auth)| (name, "", auth))
            .chain(workspace.auth_choices.iter().flat_map(|(name, choices)| {
                choices
                    .iter()
                    .map(move |(env, auth)| (name, env.as_str(), auth))
            }))
            .map(|(name, environment, auth)| {
                let collection = workspace
                    .library
                    .items
                    .get(name)
                    .ok_or("Save the collection before its authentication")?;
                let token = &auth.token;
                let expires = token
                    .expires
                    .map(|end| {
                        SystemTime::now()
                            .checked_add(end.saturating_duration_since(Instant::now()))
                            .ok_or("Invalid OAuth expiry")
                    })
                    .transpose()?;
                Ok(Self {
                    collection_id: collection.id.clone(),
                    environment: environment.to_owned(),
                    origin: token.origin.clone(),
                    value: token.value.clone(),
                    template: auth.template,
                    prefix: token.oauth_prefix.clone(),
                    refresh: token
                        .refresh
                        .as_ref()
                        .map(|r| (r.url.clone(), r.client.clone(), r.value.clone())),
                    expires,
                    excluded: auth.excluded.clone(),
                })
            })
            .collect()
    }
    pub(crate) fn restore(self) -> Result<((String, String), DefaultAuth), String> {
        let now = Instant::now();
        let expires = self
            .expires
            .map(|end| {
                now.checked_add(end.duration_since(SystemTime::now()).unwrap_or_default())
                    .ok_or("Invalid saved OAuth expiry")
            })
            .transpose()?;
        if origin(&self.origin).as_ref() != Some(&self.origin)
            || self.environment.contains('/')
            || self.value.is_empty()
            || reqwest::header::HeaderValue::from_str(&self.value).is_err()
        {
            return Err("Invalid protected collection authentication".into());
        }
        let token = model::SessionToken {
            environment_key: String::new(),
            origin: self.origin,
            value: self.value,
            expires,
            oauth_prefix: self.prefix,
            refresh: self
                .refresh
                .map(|(url, client, value)| model::RefreshToken { url, client, value }),
        };
        Ok((
            (self.collection_id, self.environment),
            DefaultAuth {
                token,
                excluded: self.excluded,
                signed: BTreeSet::new(),
                template: self.template,
            },
        ))
    }
}

fn origin(url: &str) -> Option<String> {
    let url = url::Url::parse(url.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.origin().ascii_serialization())
}

impl Workspace {
    pub(crate) fn sync_auth_signing(&mut self, signing: &HashMap<String, String>) {
        if self.collection_auth.is_empty() {
            return;
        }
        let Some(r) = self.requests.get(self.selected) else {
            return;
        };
        for default in self.collection_auth.values_mut() {
            if signing.get(&r.id).is_some_and(|s| !s.trim().is_empty()) {
                default.signed.insert(r.id.clone());
            } else {
                default.signed.remove(&r.id);
            }
        }
    }

    pub(crate) fn set_collection_auth(
        &mut self,
        collection: &str,
        mut token: model::SessionToken,
        signing: &HashMap<String, String>,
    ) {
        let key = collection.to_owned();
        token.environment_key.clear();
        self.auth_choices.remove(collection);
        let mut excluded = self
            .collection_auth
            .remove(&key)
            .map(|d| d.excluded)
            .unwrap_or_default();
        if let Some(ids) = self.preferences.pending_no_auth.remove(&key) {
            excluded.extend(ids);
        }
        let signed = signing
            .iter()
            .filter(|(_, s)| !s.trim().is_empty())
            .map(|(id, _)| id.clone())
            .collect();
        self.collection_auth.insert(
            key,
            DefaultAuth {
                token,
                excluded,
                signed,
                template: false,
            },
        );
    }

    pub(super) fn refresh_for(
        &self,
        scope: Option<&str>,
        id: &str,
        site: &str,
        url: &str,
        client: &str,
    ) -> Result<&str, String> {
        let Some(scope) = scope else {
            return self.cached_refresh(id, site, url, client);
        };
        self.collection_auth
            .get(scope)
            .filter(|d| d.token.origin == site)
            .and_then(|d| d.token.refresh.as_ref())
            .filter(|r| r.url == url && r.client == client)
            .map(|r| r.value.as_str())
            .ok_or_else(|| "Enter a refresh token for this collection and provider.".into())
    }
    pub(super) fn grant_mut(
        &mut self,
        scope: Option<&str>,
        id: &str,
    ) -> Option<&mut model::SessionToken> {
        match scope {
            Some(key) => self.collection_auth.get_mut(key).map(|d| &mut d.token),
            None => self.tokens.get_mut(id),
        }
    }
    pub(crate) fn inherited_auth(
        &self,
        request: &Request,
        url: &str,
    ) -> Option<&model::SessionToken> {
        if request.id.is_empty()
            || self.collection_auth.is_empty()
            || !request.auth.trim().is_empty()
            || !matches!(request.kind.as_str(), "HTTP" | "GraphQL")
        {
            return None;
        }
        let default = self.collection_auth.get(&request.collection)?;
        (!default.excluded.contains(&request.id)
            && !default.signed.contains(&request.id)
            && origin(url)? == default.token.origin)
            .then_some(&default.token)
    }
}

#[derive(Default)]
pub(super) struct AuthUi {
    pub editor: Option<Editor>,
    pub oauth: bool,
    pub usage_page: usize,
    header_override: Option<HeaderOverride>,
}
struct HeaderOverride {
    request: String,
    scope: String,
    value: Entity<InputState>,
}
pub(super) struct Editor {
    pub scope: String,
    original_site: String,
    site: Entity<InputState>,
    token: Entity<InputState>,
    kind: usize,
}
const KINDS: [&str; 3] = ["Bearer Token", "Authorization header", "OAuth 2.0"];
const MODES: [&str; 5] = [
    "Inherit from collection",
    "No Auth",
    "Authorization header",
    "OAuth 2.0",
    ".netrc",
];
impl DefaultAuth {
    fn kind(&self) -> usize {
        if self.token.oauth_prefix.is_some() {
            2
        } else {
            usize::from(!self.token.value.starts_with("Bearer "))
        }
    }
    fn status(&self) -> &'static str {
        if self.token.expires.is_some_and(|end| end <= Instant::now()) {
            "Expired"
        } else {
            KINDS[self.kind()]
        }
    }
}

impl Editor {
    pub fn origin(&self, cx: &App) -> Result<String, String> {
        let raw = self.site.read(cx).value();
        let site = origin(&raw).ok_or("Enter an HTTP or HTTPS origin.")?;
        if raw.trim().trim_end_matches('/') != site
            && !url::Url::parse(raw.trim())
                .is_ok_and(|u| u.path() == "/" && u.query().is_none() && u.fragment().is_none())
        {
            return Err("Use an origin without path, query or fragment.".into());
        }
        Ok(site)
    }
}
impl Client {
    fn header_override(&self) -> Option<&HeaderOverride> {
        let r = self.data.editor_request();
        self.auth_ui
            .header_override
            .as_ref()
            .filter(|draft| draft.request == r.id && draft.scope == r.collection)
    }

    pub(super) fn auth_override_field(&self) -> Option<&Entity<InputState>> {
        if self.managing_collection_auth() {
            return self
                .auth_ui
                .editor
                .as_ref()
                .filter(|e| e.kind != 2)
                .map(|e| &e.token);
        }
        self.header_override().map(|draft| &draft.value)
    }

    pub(super) fn check_request_auth_override(&self) -> Result<(), String> {
        if self.header_override().is_some() {
            return Err("Apply or cancel the Authorization header override before sending.".into());
        }
        Ok(())
    }

    fn managing_collection_auth(&self) -> bool {
        self.ui.active_tool == Some(Tool::Manage) && self.ui.manage_section == 1 && self.panel == 3
    }

    pub(super) fn check_auth_switch(&self, cx: &App) -> Result<(), String> {
        if self.panel == 3 && self.ui.active_tool.is_none() && self.header_override().is_some() {
            return Err(
                "Apply or cancel the Authorization header override before leaving Authorization."
                    .into(),
            );
        }
        let editing = self.auth_ui.editor.as_ref().is_some_and(|e| {
            e.site.read(cx).value().as_str() != e.original_site || e.token.read(cx).text().len() > 0
        });
        let oauth = self.auth_ui.editor.is_some()
            && self.auth_ui.oauth
            && [
                14, 15, 16, 17, 21, 22, 23, 24, 35, 41, 42, 43, 44, 45, 53, 54, 55,
            ]
            .iter()
            .any(|&i| {
                self.fields.0[i]
                    .as_ref()
                    .is_some_and(|field| field.read(cx).text().len() > 0)
            });
        if editing || oauth {
            return Err(
                "Save or cancel your authentication changes before switching environments.".into(),
            );
        }
        Ok(())
    }

    pub(super) fn open_auth_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.data.auth_choices.contains_key(&self.ui.collection)
            || self
                .data
                .library
                .empty_collections
                .contains(&self.ui.collection)
        {
            return Ok(());
        }
        self.change_collection_auth("Auth setup", 0, window, cx)?;
        if let Some(editor) = &self.auth_ui.editor {
            cx.subscribe(&editor.site, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify()
                }
            })
            .detach();
        }
        Ok(())
    }
    pub(super) fn change_collection_auth(
        &mut self,
        action: &str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let r = self
            .data
            .requests
            .get(self.data.selected)
            .ok_or("Choose a collection first")?;
        let scope = r.collection.clone();
        let existing = self.data.collection_auth.get(&scope);
        if self.header_override().is_some()
            && !matches!(action, "Auth cancel override" | "Auth apply override")
        {
            return Err(
                "Apply or cancel the Authorization header override before changing mode.".into(),
            );
        }
        match action {
            "Auth adopt" if self.managing_collection_auth() => {
                let token = self
                    .data
                    .auth_choices
                    .get(&scope)
                    .and_then(|choices| choices.values().nth(index))
                    .ok_or("Choose a saved credential")?
                    .token
                    .clone();
                self.data.set_collection_auth(&scope, token, &self.signing);
                self.auth_ui = Default::default();
            }
            "Auth setup" if self.managing_collection_auth() => {
                if self
                    .auth_ui
                    .editor
                    .as_ref()
                    .is_some_and(|e| e.scope == scope)
                {
                    return Ok(());
                }
                let site = existing
                    .map(|d| d.token.origin.clone())
                    .or_else(|| self.data.input_destination(r).ok().and_then(|s| origin(&s)))
                    .unwrap_or_default();
                let kind = existing.map_or(0, DefaultAuth::kind);
                self.auth_ui = AuthUi {
                    editor: Some(Editor {
                        scope,
                        site: Self::editor(9, &site, "https://api.example.com", window, cx),
                        original_site: site,
                        token: Self::editor(
                            3,
                            "",
                            if existing.is_some() {
                                "Saved · enter a replacement"
                            } else {
                                "Enter token"
                            },
                            window,
                            cx,
                        ),
                        kind,
                    }),
                    oauth: kind == 2,
                    ..Default::default()
                };
                self.ui.drawer = None;
            }
            "Auth type" if index < KINDS.len() => {
                let editor = self
                    .auth_ui
                    .editor
                    .as_mut()
                    .ok_or("Open collection authentication first")?;
                editor.kind = index;
                self.auth_ui.oauth = index == 2;
            }
            "Auth save" => {
                let editor = self
                    .auth_ui
                    .editor
                    .as_ref()
                    .filter(|e| e.scope == scope && e.kind != 2)
                    .ok_or("Reopen collection authentication")?;
                let origin = editor.origin(cx)?;
                let text = editor.token.read(cx).value();
                let raw = text.trim();
                if raw.is_empty()
                    && existing.is_some_and(|d| {
                        d.token.origin == origin
                            && d.token.oauth_prefix.is_none()
                            && (editor.kind == 0) == d.token.value.starts_with("Bearer ")
                    })
                {
                    self.auth_ui = Default::default();
                    self.open_auth_editor(window, cx)?;
                    self.message = "Kept the saved credential.".into();
                    return Ok(());
                }
                if raw.is_empty()
                    || raw.len() > 16384
                    || reqwest::header::HeaderValue::from_str(raw).is_err()
                {
                    return Err("Enter a valid token or Authorization value.".into());
                }
                let value = if editor.kind == 0 {
                    let token = raw.strip_prefix("Bearer ").unwrap_or(raw);
                    if token.is_empty()
                        || (!token.contains("{{")
                            && !token.contains("{%")
                            && token.contains(char::is_whitespace))
                    {
                        return Err("Enter a single Bearer token.".into());
                    }
                    format!("Bearer {token}")
                } else {
                    raw.to_owned()
                };
                self.data.set_collection_auth(
                    &scope,
                    model::SessionToken {
                        environment_key: String::new(),
                        origin,
                        value,
                        refresh: None,
                        expires: None,
                        oauth_prefix: None,
                    },
                    &self.signing,
                );
                self.data.collection_auth.get_mut(&scope).unwrap().template =
                    raw.contains("{{") || raw.contains("{%");
                self.auth_ui = Default::default();
            }
            "Auth clear" => {
                if let Some(default) = self.data.collection_auth.remove(&scope)
                    && !default.excluded.is_empty()
                {
                    self.data
                        .preferences
                        .pending_no_auth
                        .insert(scope, default.excluded);
                }
                self.auth_ui = Default::default();
            }
            "Auth back" => {
                self.auth_ui = Default::default();
                self.open_auth_editor(window, cx)?;
            }
            "Auth cancel override" => self.auth_ui.header_override = None,
            "Auth apply override" => {
                let draft = self
                    .header_override()
                    .ok_or("Choose Authorization header first")?;
                let text = draft.value.read(cx).value();
                let value = text.trim();
                if value.is_empty()
                    || value.len() > 16384
                    || matches!(value, "{{ oauth_token }}" | "{{ netrc }}")
                    || reqwest::header::HeaderValue::from_str(value).is_err()
                {
                    return Err("Enter a valid Authorization header value.".into());
                }
                self.fields[3].update(cx, |field, cx| {
                    field.set_value(value.to_owned(), window, cx)
                });
                self.auth_ui = Default::default();
                self.refresh_on_send = None;
                self.capture(cx);
                self.schedule_save(cx);
            }
            "Auth choice" | "Auth edit override" if index < MODES.len() => {
                let index = if action == "Auth edit override" {
                    2
                } else {
                    index
                };
                if index < 2 {
                    if self.has_request_auth(cx) {
                        return Err("Clear the request’s manual Authorization header or signing settings first.".into());
                    }
                    let pending = &mut self.data.preferences.pending_no_auth;
                    let ids = if let Some(d) = self.data.collection_auth.get_mut(&scope) {
                        &mut d.excluded
                    } else {
                        pending.entry(scope.clone()).or_default()
                    };
                    if index == 1 {
                        ids.insert(r.id.clone());
                    } else {
                        ids.remove(&r.id);
                    }
                    if pending.get(&scope).is_some_and(BTreeSet::is_empty) {
                        pending.remove(&scope);
                    }
                    self.auth_ui = Default::default();
                    self.refresh_on_send = None;
                    self.fields[3].update(cx, |field, cx| field.set_value("", window, cx));
                    self.capture(cx);
                } else {
                    if index == 2 {
                        let value = self.fields[3].read(cx).value();
                        let value = if matches!(value.trim(), "{{ oauth_token }}" | "{{ netrc }}") {
                            ""
                        } else {
                            value.as_str()
                        };
                        let value = Self::editor(3, value, "Enter Authorization value", window, cx);
                        value.update(cx, |field, cx| field.focus(window, cx));
                        self.auth_ui = AuthUi {
                            header_override: Some(HeaderOverride {
                                request: r.id.clone(),
                                scope,
                                value,
                            }),
                            ..Default::default()
                        };
                        self.ui.drawer = None;
                        return Ok(());
                    }
                    self.auth_ui = AuthUi {
                        oauth: index == 3,
                        ..Default::default()
                    };
                    if index == 4 {
                        return self.navigate("Select netrc", 0, window, cx);
                    }
                    return Ok(());
                }
            }
            _ => return Err("Unknown authentication choice".into()),
        }
        if matches!(
            action,
            "Auth save" | "Auth adopt" | "Auth clear" | "Auth choice"
        ) {
            self.save_auth(action == "Auth clear", cx)?;
            if self.managing_collection_auth() {
                self.open_auth_editor(window, cx)?;
            }
        }
        Ok(())
    }
    pub(super) fn save_auth(
        &mut self,
        removed: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.schedule_save(cx);
        if self.recovering {
            self.message = "Authentication is only in memory until you repair this profile.".into();
        } else if self.collections.saving || self.git_ui.busy() {
            self.message = "Authentication changed. Waiting for profile save.".into();
        } else {
            self.flush_collection(cx)?;
            self.message = if removed {
                "Collection authentication removed."
            } else {
                "Authentication saved on this device."
            }
            .into();
            self.notify_saved(cx);
        }
        Ok(())
    }
    fn has_request_auth(&self, cx: &App) -> bool {
        self.fields[34].read(cx).text().len() > 0
            || self.fields[1].read(cx).value().lines().any(|line| {
                line.split_once([':', '='])
                    .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("authorization"))
            })
    }
    pub(super) fn collection_auth_save_scope(&self, cx: &App) -> Option<Div> {
        let editor = self.auth_ui.editor.as_ref()?;
        let collection = &self.data.editor_request().collection;
        let origin = editor
            .origin(cx)
            .unwrap_or_else(|_| "Enter a valid HTTP(S) origin".into());
        Some(
            v_flex()
                .gap_1()
                .text_sm()
                .child(format!("{collection} · {origin} · All environments"))
                .when(self.data.collection_auth.contains_key(collection), |d| {
                    d.child("Saving replaces the credential currently stored for this collection.")
                }),
        )
    }
    pub(super) fn auth_usage(&self, cx: &Context<Self>) -> Div {
        let name = &self.ui.collection;
        let saved = self.data.collection_auth.get(name);
        let site = self
            .auth_ui
            .editor
            .as_ref()
            .and_then(|e| e.origin(cx).ok())
            .or_else(|| saved.map(|s| s.token.origin.clone()));
        let page = self.auth_ui.usage_page;
        let mut counts = [0usize; 4];
        let mut rows = Vec::new();
        let mut n = 0;
        for (i, r) in self
            .data
            .requests
            .iter()
            .enumerate()
            .filter(|(_, r)| &r.collection == name)
        {
            let mode = if !r.auth.trim().is_empty()
                || self
                    .signing
                    .get(&r.id)
                    .is_some_and(|s| !s.trim().is_empty())
                || r.headers.lines().any(|s| {
                    s.split_once(':')
                        .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case("authorization"))
                }) {
                1
            } else if r.lazy || r.headers.contains("{{") || r.headers.contains("{%") {
                3
            } else if !matches!(r.kind.as_str(), "HTTP" | "GraphQL")
                || saved.is_some_and(|d| d.excluded.contains(&r.id))
                || self
                    .data
                    .preferences
                    .pending_no_auth
                    .get(name)
                    .is_some_and(|s| s.contains(&r.id))
            {
                2
            } else if r.url.contains("{{") || r.url.contains("{%") {
                3
            } else if site.is_some() && origin(&r.url) == site {
                0
            } else {
                2
            };
            counts[mode] += 1;
            if n / review::PAGE_SIZE == page {
                rows.push((i, r, mode));
            }
            n += 1;
        }
        let labels = ["Inherit", "Custom", "None", "Check on send"];
        let mut view = v_flex().gap_2().mt_3().text_sm().max_w(px(760.));
        if n == 0 {
            return view;
        }
        view = view
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Request access · preview for this origin"),
            )
            .child(
                h_flex().gap_3().flex_wrap().children(
                    counts
                        .into_iter()
                        .enumerate()
                        .filter(|(i, n)| *i != 3 || *n > 0)
                        .map(|(i, n)| div().child(format!("{}  {n}", labels[i]))),
                ),
            )
            .children(rows.into_iter().map(|(i, r, mode)| {
                h_flex()
                    .gap_2()
                    .child(
                        self.button(
                            "Manage:request",
                            i,
                            format!("{}   {}", r.request_badge(), r.name),
                            false,
                            cx,
                        )
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .justify_start()
                        .border_0(),
                    )
                    .child(labels[mode])
            }));
        if n > review::PAGE_SIZE {
            view = view.child(
                h_flex()
                    .gap_2()
                    .when(page > 0, |d| {
                        d.child(self.button("Manage:usage", page - 1, "Previous", false, cx))
                    })
                    .child(format!("{} / {}", page + 1, n.div_ceil(review::PAGE_SIZE)))
                    .when((page + 1) * review::PAGE_SIZE < n, |d| {
                        d.child(self.button("Manage:usage", page + 1, "Next", false, cx))
                    }),
            )
        }
        view
    }

    pub(super) fn collection_auth_view(&self, cx: &Context<Self>) -> Div {
        let r = self.data.editor_request();
        let scope = r.collection.clone();
        let default = self.data.collection_auth.get(&scope);
        let button = |cmd, label: &'static str| self.button(cmd, 0, label, false, cx);
        let row = || h_flex().flex_wrap().gap_2();
        let panel = v_flex().w_full().gap_2().text_sm();
        if self.managing_collection_auth() {
            if self
                .data
                .library
                .empty_collections
                .contains(&self.ui.collection)
            {
                return panel.child("Add a request to choose an authentication origin.");
            }
            let panel = panel
                .max_w(px(760.))
                .pt_4()
                .child(
                    self.accessibility.auth_status(
                        default
                            .map(|d| format!("{} · {}", d.status(), d.token.origin))
                            .unwrap_or_else(|| "Not set".to_owned()),
                    ),
                )
                .child(
                    "Only sent to the allowed origin. Credentials are encrypted on this device.",
                );
            if let Some(choices) = self.data.auth_choices.get(&scope) {
                return panel
                    .child("Choose a saved credential. This replaces the other saved defaults.")
                    .children(choices.iter().enumerate().map(|(i, (env, auth))| {
                        let name = if env.is_empty() { "Base" } else { env.as_str() };
                        row().child(self.button(
                            "Auth adopt",
                            i,
                            format!("Use {name} · {} · {}", auth.status(), auth.token.origin),
                            false,
                            cx,
                        ))
                    }));
            }
            let Some(e) = &self.auth_ui.editor else {
                return match default {
                    Some(auth) => panel
                        .child(self.accessibility.auth_status(format!(
                            "{} · {}",
                            auth.status(),
                            auth.token.origin
                        )))
                        .child(
                            row()
                                .child(button("Auth setup", "Edit collection auth"))
                                .child(button("Auth clear", "Remove authentication")),
                        ),
                    None => panel
                        .child(self.accessibility.auth_status("Not set".into()))
                        .child(row().child(button("Auth setup", "Set collection auth"))),
                };
            };
            let input = |i, field: &Entity<InputState>| {
                self.accessibility
                    .field(i, field.read(cx).focus_handle(cx), "")
                    .child(Input::new(field).disabled(self.job.is_some()))
            };
            return panel
                .child(
                    row()
                        .child("Authentication type")
                        .child(button("Auth types", KINDS[e.kind])),
                )
                .child("Allowed origin")
                .child(input(69, &e.site))
                .when(self.ui.drawer == Some("Auth types"), |d| {
                    d.child(
                        v_flex().items_start().gap_1().children(
                            KINDS.iter().enumerate().map(|(i, &name)| {
                                self.button("Auth type", i, name, e.kind == i, cx)
                            }),
                        ),
                    )
                })
                .when(e.kind != 2, |d| {
                    d.child(if e.kind == 0 {
                        "Token"
                    } else {
                        "Authorization header value"
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(input(70, &e.token)))
                            .child(self.button("Pick tag", 3, "Insert tag", false, cx)),
                    )
                    .children(self.collection_auth_save_scope(cx))
                })
                .child(
                    row()
                        .when(e.kind != 2, |d| {
                            d.child(button("Auth save", "Save changes"))
                        })
                        .child(button("Auth back", "Discard"))
                        .when(default.is_some(), |d| {
                            d.child(button("Auth clear", "Remove authentication"))
                        }),
                );
        }
        let local = self.has_request_auth(cx);
        let value = self.fields[3].read(cx).value();
        let skip = default
            .map(|d| d.excluded.contains(&r.id))
            .unwrap_or_else(|| {
                self.data
                    .preferences
                    .pending_no_auth
                    .get(&scope)
                    .is_some_and(|ids| ids.contains(&r.id))
            });
        let pending = self.header_override();
        let has_saved_value = !value.trim().is_empty();
        let http = matches!(r.kind.as_str(), "HTTP" | "GraphQL");
        let mode = if pending.is_some() {
            2
        } else if self.auth_ui.oauth || value == "{{ oauth_token }}" {
            3
        } else if value == "{{ netrc }}" {
            4
        } else if !value.is_empty() || local {
            2
        } else {
            usize::from(skip || !http)
        };
        let url = self.fields[9].read(cx).value();
        let templated = url.contains("{{") || url.contains("{%");
        let inherited = !templated && self.data.inherited_auth(r, &url).is_some();
        let mismatch = http
            && !templated
            && !inherited
            && origin(&url).is_some_and(|o| default.is_some_and(|d| o != d.token.origin));
        let source = if self.fields[34].read(cx).text().len() > 0 {
            "Signing settings"
        } else if local {
            "Request Authorization header"
        } else if value == "{{ oauth_token }}" {
            "Request OAuth 2.0"
        } else if value == "{{ netrc }}" {
            "Request .netrc"
        } else if has_saved_value {
            "Saved request Authorization value"
        } else if skip || default.is_none() {
            "No authorization"
        } else if !http {
            "No authorization · Collection auth unavailable for this protocol"
        } else if templated {
            "Collection auth depends on the resolved origin"
        } else if mismatch {
            "No authorization · Collection origin mismatch"
        } else if inherited {
            "Collection authentication"
        } else {
            "No authorization · Check the request URL"
        };
        let status = if let Some(d) = default {
            let state = if local || !value.is_empty() {
                "Request override"
            } else if skip {
                "Disabled for this request"
            } else if mismatch {
                "Origin mismatch"
            } else if d.token.expires.is_some_and(|t| t <= Instant::now()) {
                "Expired · refresh OAuth"
            } else {
                "Restricted to"
            };
            format!("Collection auth · {state} · {}", d.token.origin)
        } else if self.data.auth_choices.contains_key(&scope) {
            "Choose a saved credential in Collection → Authentication".into()
        } else {
            "Collection auth · Not set".into()
        };
        panel
            .child(
                row()
                    .child(button("Auth mode", MODES[mode]))
                    .when(http, |d| d.child(r.collection.clone()).child(button("Manage:auth","Edit collection auth"))),
            )
            .child(format!("Authorization source · {source}"))
            .when(self.ui.drawer == Some("Auth mode"), |d| {
                d.child(
                    v_flex().items_start().gap_1()
                    .when(http, |d| {
                        d.child(if local {
                            "Clear the manual Authorization header or Signing settings before switching to inherited or no authentication."
                        } else if has_saved_value {
                            "Inherit or No Auth immediately clears the saved request authorization. Inherit uses the collection credential for its saved origin."
                        } else {
                            "Inherit uses the collection credential for its saved origin. No Auth excludes this request from collection authentication."
                        })
                    })
                    .children(
                        MODES
                            .iter()
                            .enumerate()
                            .skip(usize::from(!http))
                            .map(|(i, &name)| self.button("Auth choice", i, name, mode == i, cx)),
                    ),
                )
            })
            .when(http, |d| d.child(self.accessibility.auth_status(status)))
            .when(local, |d| {
                d.child("Request headers or signing settings control authorization.")
            })
            .when(pending.is_none() && has_saved_value && mode == 2, |d| {
                d.child(row().child(button("Auth edit override", "Edit Authorization header")))
            })
            .when(
                pending.is_none() && self.data.session_for(r).is_some(),
                |d| d.child(button("Forget token", "Forget token")),
            )
            .when_some(pending, |d, draft| {
                d.child("Enter an Authorization value and apply it before sending.")
                    .child(
                        self.accessibility
                            .environment_import_field(
                                10_003,
                                draft.value.read(cx).focus_handle(cx),
                                "Authorization header".into(),
                                true,
                            )
                            .child(Input::new(&draft.value).disabled(self.job.is_some())),
                    )
                    .child(
                        row()
                            .child(button("Auth apply override", "Apply override"))
                            .child(button("Auth cancel override", "Cancel override")),
                    )
            })
    }
}

use super::{Request, Response, Workspace};
use serde_json::Value;
use std::collections::HashMap;

impl Response {
    pub(crate) fn has_referenceable_status(&self, kind: &str) -> bool {
        let status = self.status.trim();
        if status.is_empty() || matches!(status, "Error" | "Cancelled") {
            return false;
        }
        match kind {
            "gRPC" => matches!(status, "OK (0)" | "Ok (0)"),
            "SSE" | "WebSocket" => !status.rsplit_once(" · ").is_some_and(|(_, terminal)| {
                matches!(
                    terminal,
                    "Disconnected"
                        | "Close acknowledgement timed out"
                        | "Close acknowledgement failed"
                        | "Send timed out"
                        | "Send failed"
                        | "Pong failed"
                        | "Receive failed"
                        | "Reconnect failed"
                        | "Reconnect limit reached"
                )
            }),
            _ => true,
        }
    }
}

#[derive(Clone, Default, Hash)]
pub struct Inputs {
    target: Option<(String, String)>,
    pub values: std::collections::BTreeMap<String, String>,
}

impl Inputs {
    pub fn insert(
        &mut self,
        id: &str,
        destination: &str,
        tag: String,
        value: String,
    ) -> Result<(), String> {
        if self
            .target
            .as_ref()
            .is_some_and(|(owner, url)| owner != id || url != destination)
        {
            return Err("Destination changed. Clear the previous inputs first.".into());
        }
        let bytes = self
            .values
            .iter()
            .filter(|(key, _)| **key != tag)
            .map(|(_, v)| v.len())
            .sum::<usize>();
        if (self.values.len() >= 32 && !self.values.contains_key(&tag))
            || bytes + value.len() > 8 * 1024 * 1024
        {
            return Err("Session inputs exceed 32 entries or 8 MiB".into());
        }
        self.target = Some((id.to_owned(), destination.to_owned()));
        self.values.insert(tag, value);
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Binding<'a> {
    Public(&'a str),
    Private(&'a str),
    Literal(&'a str),
    Output(&'a str, &'a str),
}

#[derive(Eq, Hash, PartialEq)]
pub(crate) enum RunDependency {
    Output(String),
    Response(String, String),
}

#[derive(Default)]
struct Field {
    json: bool,
    quoted: bool,
    escaped: bool,
    output: String,
    locals: Vec<(String, Value)>,
}

impl Field {
    fn literal(&mut self, text: &str) -> Result<(), String> {
        if self.json {
            for ch in text.chars() {
                if self.escaped {
                    self.escaped = false;
                } else if ch == '\\' {
                    self.escaped = true;
                } else if ch == '"' {
                    self.quoted = !self.quoted;
                }
            }
        }
        self.push(text)
    }

    fn push(&mut self, text: &str) -> Result<(), String> {
        if self.output.len() + text.len() > 32 * 1024 * 1024 {
            return Err("Rendered field exceeds 32 MiB".into());
        }
        self.output.push_str(text);
        Ok(())
    }
}

struct Renderer<'a> {
    inputs: &'a Inputs,
    used_input: bool,
    vars: HashMap<&'a str, Binding<'a>>,
    workspace: &'a Workspace,
    request: &'a Request,
    prepared_query: Option<&'a str>,
    prepared_url: Option<&'a str>,
    prepared_headers: Option<&'a str>,
    private: bool,
    budget: usize,
    local_bytes: usize,
    dependencies: Option<&'a mut std::collections::HashSet<RunDependency>>,
}

impl Workspace {
    pub fn oauth_origin(&self, r: &Request) -> Result<String, String> {
        let mut probe = r.clone();
        probe.id.clear();
        probe.body.clear();
        probe.headers.clear();
        probe.auth.clear();
        probe.query.clear();
        oauth_origin(&self.render(&probe)?.url)
    }
    pub fn render(&self, request: &Request) -> Result<Request, String> {
        self.prepare(request).map(|v| v.0)
    }

    pub fn prepare(&self, request: &Request) -> Result<(Request, bool), String> {
        self.prepare_with_inputs(request, &Inputs::default())
    }
    pub fn input_destination(&self, r: &Request) -> Result<String, String> {
        let mut probe = r.clone();
        probe.id.clear();
        probe.headers.clear();
        probe.auth.clear();
        probe.query.clear();
        probe.body.clear();
        let url = self.render(&probe)?.url;
        let parsed = url::Url::parse(url.trim())
            .map_err(|_| "Set a destination URL before binding inputs")?;
        if !matches!(parsed.scheme(), "http" | "https" | "ws" | "wss")
            || parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err("Invalid destination for session inputs".into());
        }
        Ok(url)
    }
    pub fn prepare_with_inputs(
        &self,
        request: &Request,
        inputs: &Inputs,
    ) -> Result<(Request, bool), String> {
        self.render_overlay(request, inputs, &HashMap::new())
    }

    fn variables(&self, request: &Request) -> Result<HashMap<&str, Binding<'_>>, String> {
        let mut vars = HashMap::new();
        let layers = self.layers(request);
        for (n, layer) in layers.iter().enumerate() {
            for (index, line) in layer.lines().map(str::trim_start).enumerate() {
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let (name, value) = line
                    .split_once('=')
                    .filter(|(k, _)| !k.trim().is_empty())
                    .ok_or_else(|| {
                        format!("Expected KEY=value on environment line {}", index + 1)
                    })?;
                vars.insert(
                    name.trim(),
                    if n + 1 == layers.len() {
                        Binding::Private(value)
                    } else {
                        Binding::Public(value)
                    },
                );
            }
        }

        Ok(vars)
    }

    pub(crate) fn script_environment(
        &self,
        request: &Request,
    ) -> Result<HashMap<&str, &str>, String> {
        let vars = self.variables(request)?;
        Ok(vars
            .into_iter()
            .filter_map(|(key, value)| match value {
                Binding::Public(text) => Some((key, text)),
                _ => None,
            })
            .collect())
    }

    fn renderer<'a>(
        &'a self,
        request: &'a Request,
        inputs: &'a Inputs,
    ) -> Result<Renderer<'a>, String> {
        Ok(Renderer {
            inputs,
            used_input: false,
            workspace: self,
            request,
            prepared_query: None,
            prepared_url: None,
            prepared_headers: None,
            vars: self.variables(request)?,
            private: false,
            budget: 4096,
            local_bytes: 4 * 1024 * 1024,
            dependencies: None,
        })
    }

    pub fn render_proto_sources(
        &self,
        request: &Request,
        inputs: &Inputs,
    ) -> Result<(String, bool), String> {
        let mut renderer = self.renderer(request, inputs)?;
        let query = renderer.query(0)?;
        if renderer.used_input {
            renderer.prepared_query = Some(&query);
            let url = renderer.text(&request.url, false, 0)?;
            renderer.check_destination(&url)?;
        }
        let private = renderer.private;
        Ok((query, private))
    }

    pub(crate) fn render_overlay(
        &self,
        request: &Request,
        inputs: &Inputs,
        overlay: &HashMap<&str, &str>,
    ) -> Result<(Request, bool), String> {
        self.render_scoped(request, inputs, overlay, None)
    }

    pub(crate) fn render_scoped(
        &self,
        request: &Request,
        inputs: &Inputs,
        overlay: &HashMap<&str, &str>,
        outputs: Option<&HashMap<String, String>>,
    ) -> Result<(Request, bool), String> {
        self.render_observed(request, inputs, overlay, outputs, None)
    }

    pub(crate) fn render_observed(
        &self,
        request: &Request,
        inputs: &Inputs,
        overlay: &HashMap<&str, &str>,
        outputs: Option<&HashMap<String, String>>,
        dependencies: Option<&mut std::collections::HashSet<RunDependency>>,
    ) -> Result<(Request, bool), String> {
        let mut renderer = self.renderer(request, inputs)?;
        renderer.dependencies = dependencies;
        for (key, value) in outputs.into_iter().flatten() {
            if !matches!(renderer.vars.get(key.as_str()), Some(Binding::Private(_))) {
                renderer.vars.insert(key, Binding::Output(key, value));
            }
        }
        for (&key, &value) in overlay {
            if matches!(renderer.vars.get(key), Some(Binding::Private(_))) {
                return Err("Script overlays cannot replace private values".into());
            }
            renderer.vars.insert(key, Binding::Literal(value));
        }
        let mut out = request.clone();
        out.query = renderer.query(0)?;
        renderer.prepared_query = Some(&out.query);
        out.url = renderer.text(&out.url, false, 0)?;
        renderer.prepared_url = Some(&out.url);
        out.headers = renderer.text(&out.headers, false, 0)?;
        renderer.prepared_headers = Some(&out.headers);
        let manual = out.headers.lines().any(|line| {
            line.split_once(':')
                .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("authorization"))
        });
        out.method = renderer.text(&out.method, false, 0)?;
        let session = if manual {
            None
        } else if matches!(request.auth.as_str(), "{{ oauth_token }}" | "{{ netrc }}") {
            let token = self
                .session_for(request)
                .filter(|t| t.oauth_prefix.is_none() == (request.auth == "{{ netrc }}"))
                .ok_or("Choose session credentials again")?;
            if oauth_origin(&out.url)? != token.origin {
                return Err("URL origin changed. Choose session credentials again.".into());
            }
            Some(token)
        } else {
            self.inherited_auth(request, &out.url)
        };
        if manual {
            out.auth.clear();
        } else if let Some(token) = session {
            renderer.private = true;
            if token
                .expires
                .is_some_and(|time| time <= std::time::Instant::now())
            {
                return Err(super::TOKEN_EXPIRED.into());
            }
            out.auth = match token.oauth_prefix.as_deref() {
                None if request.auth.trim().is_empty()
                    && self
                        .collection_auth
                        .get(&request.collection)
                        .is_some_and(|a| a.template) =>
                {
                    let resolved = renderer.text(&token.value, false, 0)?;
                    if resolved.trim().is_empty()
                        || resolved.len() > 16384
                        || reqwest::header::HeaderValue::from_str(&resolved).is_err()
                        || token.value.starts_with("Bearer ")
                            && resolved
                                .strip_prefix("Bearer ")
                                .is_none_or(|t| t.is_empty() || t.contains(char::is_whitespace))
                    {
                        return Err(
                            "Invalid collection authentication after resolving variables".into(),
                        );
                    }
                    resolved
                }
                None | Some("") => token.value.clone(),
                Some(prefix) => {
                    let raw = token
                        .value
                        .strip_prefix("Bearer ")
                        .ok_or("Choose OAuth credentials again")?;
                    if prefix == "NO_PREFIX" {
                        raw.to_owned()
                    } else {
                        format!("{prefix} {raw}")
                    }
                }
            };
        } else {
            out.auth = renderer.text(&out.auth, false, 0)?;
        }
        let mode = crate::http::editor_mode(&out);
        let json = mode == "json"
            || request.kind == "gRPC"
            || (mode == "graphql"
                && request
                    .body
                    .trim_start()
                    .strip_prefix('{')
                    .is_some_and(|object| object.trim_start().starts_with('"')));
        out.body = if request.kind == "HTTP" && mode == "none" {
            String::new()
        } else if request.kind == "HTTP"
            && request.body.trim_start().starts_with('[')
            && (request.body.contains("{{") || request.body.contains("{%"))
            && mode == "multipart"
        {
            renderer.multipart(&request.body)?
        } else {
            renderer.text(&request.body, json, 0)?
        };
        renderer.check_destination(&out.url)?;
        let private = renderer.private;
        Ok((out, private))
    }
}

fn oauth_origin(url: &str) -> Result<String, String> {
    url::Url::parse(url.trim())
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "https" | "wss")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
        })
        .map(|url| url.origin().ascii_serialization())
        .ok_or_else(|| {
            "Set a secure HTTPS or WSS request URL before using session credentials".into()
        })
}

impl Renderer<'_> {
    fn check_destination(&self, destination: &str) -> Result<(), String> {
        if self.used_input
            && !self
                .inputs
                .target
                .as_ref()
                .is_some_and(|(owner, url)| owner == &self.request.id && url == destination)
        {
            return Err("Session input destination changed. Clear and bind inputs again.".into());
        }
        Ok(())
    }
    fn resolve_binding(
        &mut self,
        binding: Binding<'_>,
        json: bool,
        depth: u8,
    ) -> Result<String, String> {
        self.private |= matches!(binding, Binding::Private(_) | Binding::Output(..));
        match binding {
            Binding::Public(value) | Binding::Private(value) => self.text(value, json, depth + 1),
            Binding::Literal(value) => Ok(value.to_string()),
            Binding::Output(name, value) => {
                if let Some(dependencies) = self.dependencies.as_deref_mut() {
                    dependencies.insert(RunDependency::Output(name.to_owned()));
                }
                Ok(value.to_owned())
            }
        }
    }
    fn multipart(&mut self, body: &str) -> Result<String, String> {
        let mut output = String::from("[");
        for mut part in crate::http::enabled_multipart_parts(body)? {
            for field in [
                Some(&mut part.name),
                Some(&mut part.value),
                Some(&mut part.headers),
                part.filename.as_mut(),
                part.mime.as_mut(),
                part.encoder.as_mut(),
            ]
            .into_iter()
            .flatten()
            {
                if field.contains("{{") || field.contains("{%") {
                    *field = self.text(field, false, 0)?;
                }
            }
            let row = serde_json::to_string(&part).map_err(|_| "Cannot encode multipart part")?;
            if output.len() > 1 {
                output.push(',');
            }
            if output.len() + row.len() + 1 > crate::http::MAX_BODY {
                return Err("Rendered multipart body exceeds 20 MiB".into());
            }
            output.push_str(&row);
        }
        output.push(']');
        Ok(output)
    }

    fn query(&mut self, depth: u8) -> Result<String, String> {
        let query = self.request.query.as_str();
        let start = query.trim_start();
        let json = self.request.kind == "gRPC"
            && start.starts_with('{')
            && !start.starts_with("{{")
            && !start.starts_with("{%");
        self.text(query, json, depth)
    }

    fn text(&mut self, input: &str, json: bool, depth: u8) -> Result<String, String> {
        let mut field = Field {
            json,
            ..Default::default()
        };
        self.fragment(input, &mut field, depth)?;
        Ok(field.output)
    }

    fn fragment(&mut self, mut input: &str, field: &mut Field, depth: u8) -> Result<(), String> {
        if depth > 16 {
            return Err("Recursive environment reference or more than 16 layers".into());
        }
        let mut conditions = crate::templates::Conditions::default();
        while let Some((start, _)) = input
            .match_indices('{')
            .find(|(index, _)| matches!(input.as_bytes().get(index + 1), Some(b'{' | b'%')))
        {
            let prefix = if conditions.active() {
                &input[..start]
            } else {
                ""
            };
            let expression = &input[start + 2..];
            let legacy = input.as_bytes()[start + 1] == b'%';
            self.budget = self
                .budget
                .checked_sub(1)
                .ok_or("Too many template expansions")?;
            field.literal(prefix)?;
            let (value, suffix) = if legacy {
                let (tag, suffix) = crate::templates::split_legacy(expression)?;
                let tag = tag.trim();
                let (command, arguments) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
                if command == "for" {
                    let (body, empty, rest) = crate::templates::blocks::split(suffix)?;
                    let (name, source) = crate::templates::blocks::binding(command, arguments)?;
                    if conditions.active() {
                        let Value::Array(items) = self.local_source(source, field, depth)? else {
                            return Err("Template for requires a JSON array".into());
                        };
                        let count = items.len();
                        self.budget = self
                            .budget
                            .checked_sub(count)
                            .ok_or("Too many template loop iterations")?;
                        if body.len().saturating_mul(count) > 32 * 1024 * 1024 {
                            return Err("Template loop exceeds 32 MiB of repeated input".into());
                        }
                        let mark = field.locals.len();
                        if count == 0 {
                            self.fragment(empty, field, depth + 1)?;
                            field.locals.truncate(mark);
                        }
                        for (index, item) in items.into_iter().enumerate() {
                            field.locals.push((name.to_owned(), item));
                            field.locals.push((
                                "loop".into(),
                                serde_json::json!({
                                    "index":index+1,"index0":index,"length":count,
                                    "first":index==0,"last":index+1==count,
                                    "revindex":count-index,"revindex0":count-index-1
                                }),
                            ));
                            self.fragment(body, field, depth + 1)?;
                            field.locals.truncate(mark);
                        }
                    }
                    input = rest;
                    continue;
                }
                if command == "endfor" {
                    return Err("Unexpected endfor".into());
                }
                if conditions.consume(tag, |name| {
                    self.budget = self
                        .budget
                        .checked_sub(1)
                        .ok_or("Too many template expansions")?;
                    self.typed_lookup(name, field, depth)
                })? || !conditions.active()
                {
                    input = suffix;
                    continue;
                }
                if command == "set" {
                    let (name, rhs) = crate::templates::blocks::binding(command, arguments)?;
                    let value = self.local_source(rhs, field, depth)?;
                    field.locals.push((name.to_owned(), value));
                    input = suffix;
                    continue;
                }
                let value = if let Some(reference) = crate::templates::legacy_response(tag)? {
                    self.response(reference)?
                } else if let Some(arguments) = crate::templates::legacy_request(tag, |key| {
                    self.scoped_lookup(key, field, depth)?
                        .ok_or_else(|| "Unknown environment variable or template".into())
                })? {
                    self.request_value(&arguments, depth)?
                } else {
                    let target = self.inputs.target.as_ref().map(|(_, url)| url.as_str());
                    crate::templates::legacy_builtin(tag, target, |key| {
                        self.scoped_lookup(key, field, depth)?
                            .ok_or_else(|| "Unknown environment variable or template".into())
                    })?
                };
                (value, suffix)
            } else {
                let (key, suffix) = crate::templates::split_template(expression)?;
                if !conditions.active() {
                    input = suffix;
                    continue;
                }
                (self.expression(key, field, depth)?, suffix)
            };
            field.escaped = false;
            if field.quoted {
                let escaped = serde_json::to_string(&value).map_err(|e| e.to_string())?;
                field.push(&escaped[1..escaped.len() - 1])?;
            } else {
                field.push(&value)?;
            }
            input = suffix;
        }
        conditions.finish()?;
        field.literal(input)
    }

    fn local_source(&mut self, source: &str, field: &Field, depth: u8) -> Result<Value, String> {
        // Complete JSON arrays remain literals even when their first item is a string.
        let array_literal = source.starts_with('[')
            && !matches!(crate::templates::quoted_root(source), Ok(Some((_, tail))) if !tail.trim().is_empty() || source[1..].trim_start().starts_with('\''));
        let literal = array_literal
            || source.starts_with('{')
            || matches!(source, "true" | "false" | "null")
            || source.parse::<serde_json::Number>().is_ok();
        let (value, parse_container) = if literal {
            (Value::String(source.to_owned()), false)
        } else {
            let parts = self.expression_parts(source, field, depth)?;
            if parts.len() == 1 && !parts[0].starts_with(['\'', '"']) {
                self.lookup_source(parts[0], field, depth)?
                    .ok_or("Unknown environment variable or template")?
            } else {
                (self.filter_parts_value(&parts, field, depth)?, false)
            }
        };
        let bytes = match &value {
            Value::String(text) => text.len(),
            value => value.to_string().len(),
        };
        if bytes > 1024 * 1024 {
            return Err("Template variable exceeds 1 MiB".into());
        }
        self.local_bytes = self
            .local_bytes
            .checked_sub(bytes)
            .ok_or("Template variables exceed 4 MiB")?;
        if literal {
            return serde_json::from_str(source)
                .map_err(|_| "Expected a valid JSON literal".into());
        }
        if parse_container
            && let Value::String(text) = &value
            && text.trim_start().starts_with(['[', '{'])
            && let Ok(container) = serde_json::from_str(text)
        {
            return Ok(container);
        }
        Ok(value)
    }

    fn expression(&mut self, key: &str, field: &Field, depth: u8) -> Result<String, String> {
        let parts = self.expression_parts(key, field, depth)?;
        self.render_parts(&parts, field, depth)
    }

    fn expression_parts<'a>(
        &mut self,
        key: &'a str,
        field: &Field,
        depth: u8,
    ) -> Result<Vec<&'a str>, String> {
        let key = crate::templates::choose_inline(key, |name| {
            self.budget = self
                .budget
                .checked_sub(1)
                .ok_or("Too many template expansions")?;
            self.typed_lookup(name, field, depth)
        })?
        .unwrap_or(key);
        crate::templates::filter_parts(key)
    }

    fn render_parts(&mut self, parts: &[&str], field: &Field, depth: u8) -> Result<String, String> {
        Ok(match self.filter_parts_value(parts, field, depth)? {
            Value::String(text) => text,
            value => value.to_string(),
        })
    }

    fn filter_parts_value(
        &mut self,
        parts: &[&str],
        field: &Field,
        depth: u8,
    ) -> Result<Value, String> {
        let source = self.lookup_source(parts[0], field, depth)?;
        let mut legacy_text = source.as_ref().is_some_and(|(_, parse)| *parse);
        let mut value = source.map(|(value, _)| value);
        for name in &parts[1..] {
            self.budget = self
                .budget
                .checked_sub(1)
                .ok_or("Too many template filters")?;
            value = crate::templates::filter(value, &mut legacy_text, name)?;
        }
        if parts.len() > 1 && value.is_none() {
            return Ok(Value::String(String::new()));
        }
        value.ok_or_else(|| "Unknown environment variable or template".into())
    }

    fn scoped_lookup(
        &mut self,
        key: &str,
        field: &Field,
        depth: u8,
    ) -> Result<Option<String>, String> {
        Ok(self
            .typed_lookup(key, field, depth)?
            .map(|value| match value {
                Value::String(text) => text,
                value => value.to_string(),
            }))
    }

    fn typed_lookup(
        &mut self,
        key: &str,
        field: &Field,
        depth: u8,
    ) -> Result<Option<Value>, String> {
        Ok(self
            .lookup_source(key, field, depth)?
            .map(|(value, _)| value))
    }

    // Only untyped text sources can be interpreted as legacy JSON containers.
    fn lookup_source(
        &mut self,
        key: &str,
        field: &Field,
        depth: u8,
    ) -> Result<Option<(Value, bool)>, String> {
        if let Some((root, path)) = crate::templates::quoted_root(key)? {
            return Ok(self
                .binding_path(self.vars.get(root.as_str()).copied(), path, field, depth)?
                .map(|value| (value, path.is_empty())));
        }
        let end = key.find(['.', '[']).unwrap_or(key.len());
        if let Some((_, value)) = field
            .locals
            .iter()
            .rev()
            .find(|(name, _)| name == &key[..end])
        {
            return Ok(self
                .property(value, &key[end..], field, depth)?
                .map(|value| (value, false)));
        }
        self.lookup(key, field, depth)
    }

    fn lookup(
        &mut self,
        key: &str,
        field: &Field,
        depth: u8,
    ) -> Result<Option<(Value, bool)>, String> {
        if let Some((kind, arg)) = key.split_once(' ')
            && matches!(
                kind,
                "prompt" | "file" | "file.base64" | "os" | "os.info" | "cookie"
            )
        {
            let alias: String = serde_json::from_str(arg.trim())
                .map_err(|_| "Expected a quoted session input name")?;
            let tag = format!("{kind} {}", Value::String(alias));
            let value = self
                .inputs
                .values
                .get(&tag)
                .ok_or("Bind the requested input in Environment before sending")?;
            self.private = true;
            self.used_input = true;
            return Ok(Some((Value::String(value.clone()), true)));
        }
        let legacy_path = key
            .strip_prefix("_.")
            .filter(|_| !self.vars.contains_key(key) && !self.vars.contains_key("_"));
        let key = legacy_path.unwrap_or(key);
        if let Some(&binding) = self.vars.get(key) {
            return self
                .resolve_binding(binding, false, depth)
                .map(|text| Some((Value::String(text), true)));
        }
        if legacy_path.is_none() {
            if key.starts_with(['\'', '"']) {
                return crate::templates::filter_string(key)
                    .map(|text| Some((Value::String(text), false)));
            }
            if let Some(value) = crate::templates::builtin(key)? {
                return Ok(Some((Value::String(value), true)));
            }
            if let Some(reference) = crate::templates::response_reference(key)? {
                return self
                    .response(reference)
                    .map(|text| Some((Value::String(text), true)));
            }
        }
        if let Some(index) = key.find(['.', '[']) {
            if let Some(&binding) = self.vars.get(&key[..index]) {
                return Ok(self
                    .binding_path(Some(binding), &key[index..], field, depth)?
                    .map(|value| (value, false)));
            }
        }
        if !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
        {
            Ok(None)
        } else {
            Err("Unknown environment variable or template".into())
        }
    }

    fn binding_path(
        &mut self,
        binding: Option<Binding<'_>>,
        path: &str,
        field: &Field,
        depth: u8,
    ) -> Result<Option<Value>, String> {
        let Some(binding) = binding else {
            return self
                .property(&Value::Null, path, field, depth)
                .map(|_| None);
        };
        let raw = self.resolve_binding(binding, !path.is_empty(), depth)?;
        if path.is_empty() {
            return Ok(Some(Value::String(raw)));
        }
        let root = serde_json::from_str(&raw).map_err(|_| "Environment path requires JSON")?;
        self.property(&root, path, field, depth)
    }

    fn response(
        &mut self,
        reference: crate::templates::ResponseReference,
    ) -> Result<String, String> {
        use crate::templates::ResponseField;
        let owner = self
            .workspace
            .requests
            .iter()
            .find(|r| r.id == reference.owner)
            .ok_or("No current request owns this response reference")?;
        let environment = reference
            .environment
            .as_deref()
            .unwrap_or_else(|| self.workspace.active_environment(owner));
        if let Some(dependencies) = self.dependencies.as_deref_mut() {
            dependencies.insert(RunDependency::Response(
                owner.id.clone(),
                environment.to_owned(),
            ));
        }
        if !environment.is_empty()
            && !self
                .workspace
                .preferences
                .environments
                .contains_key(&format!("{}/{environment}", owner.collection))
        {
            return Err("The source request's named environment no longer exists".into());
        }
        let entry = self
            .workspace
            .latest_response(owner, environment, !reference.require_environment)
            .ok_or("No retained response for the request in the selected environment")?;
        self.private = true;
        let entry = self.workspace.history_entry(entry)?;
        let response = &entry.response;
        if !response.has_referenceable_status(&entry.request.kind) {
            return Err("The retained request ended without a response".into());
        }
        match reference.field {
            ResponseField::Raw | ResponseField::Body(_)
                if response.body.len() > 20 * 1024 * 1024 =>
            {
                Err("Referenced response body exceeds 20 MiB".into())
            }
            ResponseField::Raw => Ok(response.body.clone()),
            ResponseField::Body(pointer) => {
                let body: Value = serde_json::from_str(&response.body)
                    .map_err(|_| "Referenced response is not JSON")?;
                if pointer.starts_with('$') {
                    return crate::templates::json_path::select(&body, &pointer);
                }
                Ok(string(
                    body.pointer(&pointer).ok_or("Response pointer not found")?,
                ))
            }
            ResponseField::Header(name) => response_header(&response.headers, &name),
            ResponseField::Url => {
                let raw = entry.request.url.trim();
                let url = url::Url::parse(raw).map_err(|_| "No literal retained request URL")?;
                if raw.len() > 16 * 1024
                    || raw.contains("{{")
                    || raw.contains("{%")
                    || raw.chars().any(char::is_control)
                    || !matches!(url.scheme(), "http" | "https" | "ws" | "wss")
                    || url.host_str().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
                {
                    return Err("No literal retained request URL without credentials".into());
                }
                Ok(raw.to_owned())
            }
            ResponseField::Status => Ok(response.status.clone()),
        }
    }
}

impl Renderer<'_> {
    fn request_value(&mut self, arguments: &[String], depth: u8) -> Result<String, String> {
        let request = self.request;
        let attribute = arguments.first().map(String::as_str).unwrap_or_default();
        let name = arguments.get(1).map(String::as_str).unwrap_or_default();
        let index = arguments.get(2).map(String::as_str).unwrap_or_default();
        if attribute != "folder" && !index.is_empty() {
            return Err("Only request folder metadata accepts a parent index".into());
        }
        match attribute {
            "name" => Ok(request.name.clone()),
            "folder" => {
                let index = if index.is_empty() {
                    0
                } else {
                    index
                        .parse::<usize>()
                        .map_err(|_| "Request folder index must be a nonnegative integer")?
                };
                request
                    .folder
                    .split('/')
                    .filter(|part| !part.is_empty())
                    .rev()
                    .chain(std::iter::once(request.collection.as_str()))
                    .nth(index)
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        "Request folder parent index is outside the current hierarchy".into()
                    })
            }
            "url" => {
                let url = match self.prepared_url {
                    Some(url) => url.to_owned(),
                    None => self.text(&request.url, false, depth + 1)?,
                };
                let mut url = url::Url::parse(url.trim())
                    .map_err(|_| "Request metadata needs an absolute URL")?;
                if !matches!(url.scheme(), "http" | "https" | "ws" | "wss")
                    || !url.username().is_empty()
                    || url.password().is_some()
                {
                    return Err("Request URL metadata needs an HTTP(S) or WebSocket URL without credentials".into());
                }
                let query = match self.prepared_query {
                    Some(query) => query.to_owned(),
                    None => self.query(depth + 1)?,
                };
                let query = query.trim().strip_prefix('?').unwrap_or(query.trim());
                if !query.is_empty() {
                    let query = url
                        .query()
                        .filter(|value| !value.is_empty())
                        .map_or_else(|| query.to_owned(), |inline| format!("{inline}&{query}"));
                    url.set_query(Some(&query));
                }
                url.set_fragment(None);
                Ok(url.to_string())
            }
            "header" => {
                if name.is_empty() || name.chars().any(char::is_control) {
                    return Err("Specify a request header name".into());
                }
                if credential_header(name) {
                    return Err("Credential-bearing request headers cannot be referenced".into());
                }
                for line in self
                    .prepared_headers
                    .unwrap_or(&request.headers)
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                {
                    let (key, value) = line
                        .split_once(':')
                        .ok_or("Invalid request header metadata")?;
                    if self.prepared_headers.is_some() {
                        if key.trim().eq_ignore_ascii_case(name) {
                            return Ok(value.trim().to_owned());
                        }
                        continue;
                    }
                    let key = self.text(key.trim(), false, depth + 1)?;
                    if key.eq_ignore_ascii_case(name) {
                        return self.text(value.trim(), false, depth + 1);
                    }
                }
                Err("Request header was not found".into())
            }
            "parameter" => {
                if name.is_empty() {
                    return Err("Specify a request query parameter name".into());
                }
                if let Some(query) = self.prepared_query {
                    let query = query.trim();
                    for row in query.strip_prefix('?').unwrap_or(query).split('&') {
                        let (key, value) = row.split_once('=').unwrap_or((row, ""));
                        if query_component(key)?.eq_ignore_ascii_case(name) {
                            return query_component(value);
                        }
                    }
                    return Err("Request query parameter was not found".into());
                }
                for (_, row) in request
                    .rows(crate::model::RowKind::Query)?
                    .into_iter()
                    .filter(|(enabled, _)| *enabled)
                {
                    let (key, value) = row.split_once('=').unwrap_or((row, ""));
                    let key = self.text(key, false, depth + 1)?;
                    if query_component(&key)?.eq_ignore_ascii_case(name) {
                        let value = self.text(value, false, depth + 1)?;
                        return query_component(&value);
                    }
                }
                Err("Request query parameter was not found".into())
            }
            "cookie" => {
                if name.is_empty() {
                    return Err("Specify a bound request cookie input name".into());
                }
                self.lookup(
                    &format!("cookie {}", Value::String(name.to_owned())),
                    &Field::default(),
                    depth,
                )?
                .map(|(value, _)| string(&value))
                .ok_or_else(|| "Bind the requested cookie input before rendering".into())
            }
            "oauth2" | "oauth2-identity" | "oauth2-refresh" => {
                Err("Session tokens are available only through the request Auth binding".into())
            }
            _ => Err("Unsupported current request metadata attribute".into()),
        }
    }
}

fn query_component(value: &str) -> Result<String, String> {
    percent_encoding::percent_decode_str(&value.replace('+', " "))
        .decode_utf8()
        .map(|value| value.into_owned())
        .map_err(|_| "Request query parameter metadata is not UTF-8".into())
}

fn credential_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "auth",
        "cookie",
        "token",
        "secret",
        "credential",
        "api-key",
        "api_key",
        "password",
        "session",
    ]
    .iter()
    .any(|part| name.contains(part))
}

fn response_header(headers: &str, name: &str) -> Result<String, String> {
    let name = name.trim().to_ascii_lowercase();
    if name.is_empty()
        || name.len() > 256
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
    {
        return Err("Invalid response header name".into());
    }
    if credential_header(&name) {
        return Err("Credential-bearing response headers cannot be referenced".into());
    }
    let value = headers
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim().eq_ignore_ascii_case(&name).then(|| value.trim())
        })
        .ok_or("Response header was not found")?;
    if value.len() > 64 * 1024 || value.chars().any(|c| c.is_control() && c != '\t') {
        return Err("Invalid retained response header value".into());
    }
    Ok(value.to_owned())
}

fn string(v: &Value) -> String {
    v.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string())
}

impl Renderer<'_> {
    fn property(
        &mut self,
        root: &Value,
        mut path: &str,
        field: &Field,
        depth: u8,
    ) -> Result<Option<Value>, String> {
        use crate::templates::PathIndex;
        let mut current = Some(root);

        while !path.is_empty() {
            if let Some(rest) = path.strip_prefix('.') {
                let end = rest.find(['.', '[']).unwrap_or(rest.len());
                if end == 0 {
                    return Err("Invalid environment property".into());
                }
                current = current.and_then(|v| v.get(&rest[..end]));
                path = &rest[end..];
            } else if let Some(rest) = path.strip_prefix('[') {
                let (part, remaining) = crate::templates::path_index(rest)?;
                path = remaining;
                let part = match part {
                    PathIndex::Literal(value) => value,
                    PathIndex::Variable(name) => {
                        self.budget = self
                            .budget
                            .checked_sub(1)
                            .ok_or("Too many template expansions")?;
                        let value = self
                            .typed_lookup(name, field, depth)?
                            .ok_or("Unknown environment index")?;
                        if current.is_some_and(Value::is_array)
                            && let Value::String(index) = &value
                        {
                            Value::from(
                                serde_json::from_str::<u64>(index)
                                    .map_err(|_| "Invalid environment index")?,
                            )
                        } else {
                            value
                        }
                    }
                };
                current = match part {
                    Value::String(s) => current.and_then(|v| v.get(s.as_str())),
                    Value::Number(n) => n
                        .as_u64()
                        .and_then(|index| current.and_then(|v| v.get(index as usize))),
                    _ => return Err("Invalid environment index".into()),
                };
            } else {
                return Err("Invalid environment path".into());
            }
        }
        Ok(current.cloned())
    }
}

use crate::model::Request;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};
const MAX_EXPORT_BYTES: u64 = 32 * 1024 * 1024;

pub(crate) fn repository_root(folder: &str) -> Result<PathBuf, String> {
    let folder = Path::new(folder.trim());
    if !folder.is_absolute() {
        return Err("Enter the absolute path to an existing Git working directory root".into());
    }
    let canonical = folder
        .canonicalize()
        .map_err(|error| format!("Could not open Git working directory: {error}"))?;
    if !canonical.is_dir() {
        return Err("Git working directory must be a directory".into());
    }
    let result = git_at(folder)
        .args(["--no-optional-locks", "rev-parse", "--show-toplevel"])
        .output()
        .map_err(|error| format!("Could not run Git: {error}"))?;
    if !result.status.success() {
        return Err(format!(
            "Could not locate Git working directory root: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    let reported = std::str::from_utf8(&result.stdout)
        .map_err(|_| "Git working directory root is not UTF-8")?
        .trim_end_matches(['\r', '\n']);
    let root = Path::new(reported)
        .canonicalize()
        .map_err(|error| format!("Could not resolve Git working directory root: {error}"))?;
    if root != canonical {
        return Err("Select the Git working directory root".into());
    }
    Ok(root)
}

pub(crate) fn git_at(folder: &Path) -> Command {
    let mut git = crate::background::command("git");
    git.current_dir(folder);
    for (key, _) in env::vars_os().filter(|(key, _)| {
        key.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
    }) {
        git.env_remove(key);
    }
    #[cfg(test)]
    {
        git.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "NUL");
        for (name, _) in env::vars_os() {
            if matches!(
                name.to_string_lossy().to_ascii_uppercase().as_str(),
                "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY" | "NO_PROXY"
            ) {
                git.env_remove(name);
            }
        }
    }
    git
}

pub(crate) fn regular_file(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    metadata.file_type().is_file()
}

pub(crate) fn validate_public_request(request: &Request) -> Result<(), String> {
    request.validate_rows()?;
    for header in request
        .headers
        .lines()
        .chain(
            request
                .disabled_headers
                .iter()
                .map(|(_, line)| line.as_str()),
        )
        .filter(|line| !line.trim().is_empty())
    {
        validate_public_header(header)?;
    }
    let authority = request
        .url
        .split_once("://")
        .map(|(_, rest)| rest)
        .or_else(|| request.url.strip_prefix("//"));
    if url::Url::parse(&request.url)
        .is_ok_and(|url| !url.username().is_empty() || url.password().is_some())
        || authority.is_some_and(|value| {
            value
                .split(['/', '?', '#', '\\'])
                .next()
                .is_some_and(|value| value.contains('@'))
        })
    {
        return Err("Remove URL credentials before saving YAML".into());
    }
    let url_query = request
        .url
        .split_once('?')
        .map_or("", |(_, query)| query.split('#').next().unwrap_or(""));
    let fragment = request
        .url
        .split_once('#')
        .map_or("", |(_, fragment)| fragment);
    for query in [
        url_query,
        fragment,
        request.query.trim().trim_start_matches('?'),
    ]
    .into_iter()
    .chain(request.disabled_query.iter().map(|(_, line)| line.as_str()))
    {
        if private_pairs(query) {
            return Err("Remove credential query parameters before saving YAML".into());
        }
    }
    if [
        &request.url,
        &request.name,
        &request.folder,
        &request.collection,
        &request.method,
        &request.kind,
        &request.body_mode,
    ]
    .into_iter()
    .any(|value| private_literal(value))
    {
        return Err("Remove local paths and private key material before saving YAML".into());
    }
    let mode = request.body_mode.trim().to_ascii_lowercase();
    let content_type = request
        .headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-type")
                .then(|| value.split(';').next().unwrap_or_default().trim())
        })
        .unwrap_or_default();
    if (matches!(mode.as_str(), "form" | "urlencoded")
        || content_type.eq_ignore_ascii_case("application/x-www-form-urlencoded"))
        && private_pairs(&request.body)
        || request
            .disabled_form
            .iter()
            .any(|(_, line)| private_pairs(line))
    {
        return Err(
            "Remove credential or local path values from form fields before saving YAML".into(),
        );
    }
    if [request.body.as_str(), request.query.as_str()]
        .into_iter()
        .any(|source| match serde_json::from_str::<JsonPrivacy>(source) {
            Ok(value) => value.private,
            Err(_) => private_literal(source) || private_json_fields(source),
        })
    {
        return Err(
            "Remove credential or local path values from request data before saving YAML".into(),
        );
    }
    if mode == "multipart" || content_type.eq_ignore_ascii_case("multipart/form-data") {
        validate_multipart(&request.body)?;
    }
    if (mode == "binary" || content_type.eq_ignore_ascii_case("application/octet-stream"))
        && private_base64(request.body.trim())
    {
        return Err(
            "Remove private key material or local paths from binary attachments before saving YAML"
                .into(),
        );
    }
    Ok(())
}

fn validate_public_header(header: &str) -> Result<(), String> {
    let (name, value) = header
        .split_once(':')
        .ok_or("Expected a Name: Value header before saving YAML")?;
    if sensitive_name(name) || private_literal(value) {
        return Err("Remove credential headers and local paths before saving YAML".into());
    }
    Ok(())
}

fn private_pairs(source: &str) -> bool {
    url::form_urlencoded::parse(source.as_bytes())
        .any(|(key, value)| sensitive_name(&key) || private_literal(&value))
}

#[derive(Default)]
struct JsonPrivacy {
    private: bool,
    count: bool,
}

impl<'de> Deserialize<'de> for JsonPrivacy {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(JsonPrivacy::default())
    }
}

impl<'de> Visitor<'de> for JsonPrivacy {
    type Value = Self;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("JSON request data")
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E: serde::de::Error>(mut self, value: i64) -> Result<Self, E> {
        self.count = value >= 0;
        Ok(self)
    }
    fn visit_u64<E: serde::de::Error>(mut self, _: u64) -> Result<Self, E> {
        self.count = true;
        Ok(self)
    }
    fn visit_str<E: serde::de::Error>(mut self, value: &str) -> Result<Self, E> {
        self.private = private_literal(value);
        Ok(self)
    }
    fn visit_seq<A: SeqAccess<'de>>(mut self, mut entries: A) -> Result<Self, A::Error> {
        while let Some(value) = entries.next_element::<Self>()? {
            self.private |= value.private;
        }
        Ok(self)
    }
    fn visit_map<A: MapAccess<'de>>(mut self, mut entries: A) -> Result<Self, A::Error> {
        while let Some((name, value)) = entries.next_entry::<String, Self>()? {
            let public_count = value.count
                && matches!(
                    name.as_str(),
                    "max_tokens"
                        | "max_completion_tokens"
                        | "token_count"
                        | "input_tokens"
                        | "output_tokens"
                        | "total_tokens"
                );
            self.private |= (sensitive_name(&name) && !public_count) || value.private;
        }
        Ok(self)
    }
}

// Unrendered template values can make a JSON document invalid while its keys remain literal.
pub(crate) fn private_json_fields(mut source: &str) -> bool {
    if !source.trim_start().starts_with(['{', '[']) {
        return false;
    }
    while let Some(start) = source.find('"') {
        let mut strings =
            serde_json::Deserializer::from_str(&source[start..]).into_iter::<String>();
        let Some(Ok(text)) = strings.next() else {
            return true;
        };
        source = &source[start + strings.byte_offset()..];
        if private_literal(&text) || (source.trim_start().starts_with(':') && sensitive_name(&text))
        {
            return true;
        }
    }
    false
}

pub(crate) fn private_literal(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        if let Some((scheme, token)) = line.split_once(char::is_whitespace)
            && (scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("basic"))
            && !token.trim().is_empty()
            && !token.trim().starts_with("{{")
            && !token.trim().contains(char::is_whitespace)
        {
            return true;
        }
        if let Some((name, value)) = line.split_once(['=', ':'])
            && name.len() <= 128
            && !value.trim().is_empty()
            && sensitive_name(name.trim_matches([' ', '\'', '"']))
        {
            return true;
        }
        line.strip_prefix("-----BEGIN ")
            .is_some_and(|name| name.ends_with("PRIVATE KEY-----"))
    }) || text.as_bytes().iter().enumerate().any(|(index, &byte)| {
        (index == 0
            || matches!(
                text.as_bytes()[index - 1],
                b' ' | b'\t' | b'\n' | b'"' | b'\'' | b'=' | b'(' | b'[' | b':' | b';' | b','
            ))
            && (text.as_bytes()[index..].get(..6).is_some_and(|prefix| {
                prefix.eq_ignore_ascii_case(b"file:/") || prefix.eq_ignore_ascii_case(b"file:\\")
            }) || text.as_bytes()[index..].starts_with(b"\\\\")
                || (byte.is_ascii_alphabetic()
                    && matches!(
                        text.as_bytes().get(index + 1..index + 3),
                        Some(b":\\" | b":/")
                    )))
    })
}

fn private_base64(encoded: &str) -> bool {
    encoded.len() as u64 <= MAX_EXPORT_BYTES
        && STANDARD.decode(encoded).is_ok_and(|bytes| {
            let text = String::from_utf8_lossy(&bytes);
            private_literal(&text) || private_json_fields(&text)
        })
}

fn validate_multipart(body: &str) -> Result<(), String> {
    if !body.trim_start().starts_with('[') {
        if body
            .lines()
            .filter_map(|line| line.split_once('='))
            .any(|(name, _)| sensitive_name(name))
        {
            return Err("Remove credential fields from multipart data before saving YAML".into());
        }
        return Ok(());
    }
    #[derive(serde::Deserialize)]
    struct PortablePart {
        name: Option<String>,
        filename: Option<String>,
        value: Option<String>,
        base64: Option<bool>,
        headers: Option<String>,
    }
    let parts: Vec<PortablePart> = serde_json::from_str(body)
        .map_err(|_| "Invalid or duplicate multipart fields before saving YAML")?;
    for part in parts {
        if part.name.as_deref().is_some_and(sensitive_name)
            || part
                .filename
                .as_deref()
                .is_some_and(|name| name.contains(['/', '\\']))
            || (part.base64 == Some(true) && part.value.as_deref().is_some_and(private_base64))
        {
            return Err(
                "Remove credentials and local paths from multipart data before saving YAML".into(),
            );
        }
        if let Some(headers) = part.headers {
            for line in headers.lines().filter(|line| !line.trim().is_empty()) {
                validate_public_header(line)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn sensitive_name(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase().replace('_', "-");
    matches!(
        name.as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "set-cookie2"
            | "apikey"
            | "password"
            | "passwd"
            | "secret"
            | "client-secret"
            | "accesskey"
            | "access-key"
            | "privatekey"
            | "session"
            | "sessionid"
            | "session-id"
            | "x-session-id"
            | "x-apikey"
            | "x-amz-signature"
            | "x-goog-signature"
            | "signature"
            | "private-key"
    ) || name.contains("api-key")
        || name.contains("token")
        || name.contains("credential")
        || name.contains("password")
        || name.contains("secret")
}

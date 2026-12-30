use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{fs::OpenOptions, io::Read, path::Path};
use url::{Host, Url};

#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

const FILE_LIMIT: usize = 64 * 1024;

pub fn load(path: &Path, origin: &str) -> Result<String, String> {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if !matches!(
        name.to_ascii_lowercase().as_str(),
        "_netrc" | ".netrc" | "netrc"
    ) {
        return Err("Select a .netrc, _netrc or netrc file".into());
    }
    let origin = Url::parse(origin).map_err(|_| "Invalid request origin")?;
    if !matches!(origin.scheme(), "https" | "wss")
        || !origin.username().is_empty()
        || origin.password().is_some()
    {
        return Err(
            "Selected netrc requires an HTTPS or WSS origin without URL credentials".into(),
        );
    }
    let host = origin
        .host_str()
        .and_then(machine_host)
        .ok_or("Invalid netrc request host")?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    let file = options
        .open(path)
        .map_err(|_| "Cannot open selected netrc file")?;
    let metadata = file
        .metadata()
        .map_err(|_| "Cannot inspect selected netrc file")?;
    #[cfg(windows)]
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("Choose a regular netrc file rather than a linked file".into());
    }
    if !metadata.is_file() || metadata.len() > FILE_LIMIT as u64 {
        return Err("Choose a regular netrc file up to 64 KiB".into());
    }
    let mut text = String::new();
    file.take(FILE_LIMIT as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|_| "Cannot read UTF-8 netrc")?;
    if text.len() > FILE_LIMIT {
        return Err("Selected file exceeds 64 KiB".into());
    }
    credentials(&text, &host)
}

fn machine_host(value: &str) -> Option<Host<String>> {
    if value.contains(['@', '/', '\\', '?', '#', '%'])
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    if let Ok(ip) = value.parse() {
        return Some(Host::Ipv6(ip));
    }
    let host = Host::parse(value).ok()?;
    match host {
        Host::Domain(value) => {
            let value = value.strip_suffix('.').unwrap_or(&value);
            if value.len() > 253
                || value.split('.').any(|label| {
                    label.is_empty()
                        || label.len() > 63
                        || label.starts_with('-')
                        || label.ends_with('-')
                        || !label
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                })
            {
                return None;
            }
            Some(Host::Domain(value.to_ascii_lowercase()))
        }
        _ => Some(host),
    }
}

fn credentials(text: &str, host: &Host<String>) -> Result<String, String> {
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return Err("Invalid netrc control character".into());
    }
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let tokens = shell_words::split(&text).map_err(|_| "Invalid netrc quoting")?;
    let mut iter = tokens.iter().map(String::as_str).peekable();
    let mut exact = None;
    let mut fallback = None;
    while let Some(key) = iter.next() {
        let machine = match key {
            "machine" => Some(
                iter.next()
                    .and_then(machine_host)
                    .ok_or("Invalid netrc machine hostname")?,
            ),
            "default" => None,
            _ => return Err("Expected machine or default in netrc".into()),
        };
        let (mut login, mut password) = (None, None);
        let mut account_seen = false;
        while let Some(&field) = iter.peek() {
            if matches!(field, "machine" | "default") {
                break;
            }
            iter.next();
            let value = iter.next().ok_or("Incomplete netrc entry")?;
            if value.chars().any(char::is_control) {
                return Err("Invalid netrc value".into());
            }
            match field {
                "login" if login.is_none() => login = Some(value),
                "password" if password.is_none() => password = Some(value),
                "account" if !account_seen => account_seen = true,
                _ => return Err("Unsupported or repeated netrc field".into()),
            }
        }
        let slot = match machine {
            Some(name) if &name == host => &mut exact,
            Some(_) => continue,
            None => &mut fallback,
        };
        if slot.replace((login, password)).is_some() {
            return Err("Ambiguous netrc credentials".into());
        }
    }
    let (Some(login), Some(password)) = exact.or(fallback).ok_or("No matching netrc entry")? else {
        return Err("Matching netrc entry requires login and password".into());
    };
    if login.is_empty() || login.contains(':') {
        return Err("Invalid netrc login".into());
    }
    Ok(format!(
        "Basic {}",
        STANDARD.encode(format!("{login}:{password}"))
    ))
}

use std::{
    collections::HashMap,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{
    Url,
    header::{HeaderName, HeaderValue},
};
use sha2::{Digest, Sha256};

use crate::auth::{exchange_token, https_endpoint};

const CALLBACK: &str = "/oauth/callback";
const CALLBACK_LIMIT: Duration = Duration::from_secs(180);
const CONNECTION_LIMIT: Duration = Duration::from_secs(2);
const MAX_HEADER: usize = 8192;
const MAX_FORM: usize = 16 * 1024;
const MAX_ATTEMPTS: usize = 32;
const POLL: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResponseMode {
    Code,
    FormPost,
    Fragment,
}

pub fn browser(
    mode: ResponseMode,
    settings: &str,
    cancel: &AtomicBool,
) -> Result<crate::auth::Grant, String> {
    check_cancel(cancel)?;
    let settings = parse_settings(settings, mode != ResponseMode::Code)?;
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .map_err(|_| "Could not listen for the OAuth loopback callback")?;
    listener
        .set_nonblocking(true)
        .map_err(|_| "Could not configure the OAuth loopback callback")?;
    let local = listener
        .local_addr()
        .map_err(|_| "Could not determine the OAuth callback address")?;
    let authority = local.to_string();
    let redirect = format!("http://{authority}{CALLBACK}");
    let state = random_pair();
    let verifier = random_pair();
    let authorization = authorization_request(
        settings.authorization,
        settings.client_id,
        settings.scope,
        &redirect,
        &state,
        mode,
        &verifier,
    )?;
    check_cancel(cancel)?;
    open_default_browser(&authorization)?;
    let result = wait_for_callback(listener, &authority, &state, cancel, CALLBACK_LIMIT, mode)?;
    check_cancel(cancel)?;
    let code = match result {
        Callback::Code(code) => code,
        Callback::Token(result) => return Ok(result),
        _ => return Err("Invalid OAuth response".into()),
    };
    exchange_token(
        settings.token.ok_or("Enter token_url")?,
        settings.client_id,
        settings.client_secret,
        settings.credentials_in_body,
        vec![
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &redirect),
            ("code_verifier", &verifier),
        ],
        cancel,
    )
}

struct Settings<'a> {
    authorization: Url,
    token: Option<Url>,
    client_id: &'a str,
    client_secret: Option<&'a str>,
    credentials_in_body: bool,
    scope: Option<&'a str>,
}

fn parse_settings(text: &str, implicit: bool) -> Result<Settings<'_>, String> {
    if text.len() > 16 * 1024 {
        return Err("OAuth browser settings exceed 16 KiB".into());
    }
    let mut values = HashMap::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("Expected OAuth key=value at line {}", index + 1))?;
        let key = key.trim();
        if !matches!(
            key,
            "authorization_url"
                | "token_url"
                | "client_id"
                | "client_secret"
                | "scope"
                | "client_auth"
        ) || (implicit && key == "client_auth")
            || value.chars().any(char::is_control)
            || values.insert(key, value).is_some()
        {
            return Err(format!(
                "Invalid or duplicate OAuth browser setting at line {}",
                index + 1
            ));
        }
    }
    let get = |field| {
        values
            .get(field)
            .copied()
            .filter(|value| !value.trim().is_empty())
    };
    Ok(Settings {
        authorization: https_endpoint(
            get("authorization_url").unwrap_or_default(),
            "authorization_url",
        )?,
        token: if implicit {
            None
        } else {
            Some(https_endpoint(
                get("token_url").unwrap_or_default(),
                "token_url",
            )?)
        },
        client_id: get("client_id").ok_or("Enter the OAuth client_id")?,
        client_secret: get("client_secret"),
        credentials_in_body: crate::auth::credentials_in_body(values.get("client_auth").copied())?,
        scope: get("scope"),
    })
}

fn random_pair() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn authorization_request(
    mut authorization: Url,
    client_id: &str,
    scope: Option<&str>,
    redirect: &str,
    state: &str,
    mode: ResponseMode,
    verifier: &str,
) -> Result<Url, String> {
    if authorization.query_pairs().any(|(name, _)| {
        matches!(
            name.as_ref(),
            "client_id"
                | "response_type"
                | "response_mode"
                | "redirect_uri"
                | "state"
                | "scope"
                | "code_challenge"
                | "code_challenge_method"
        )
    }) {
        return Err("Remove managed OAuth parameters from authorization_url".into());
    }

    let mut query = authorization.query_pairs_mut();
    query.extend_pairs([
        (
            "response_type",
            if mode == ResponseMode::Code {
                "code"
            } else {
                "token"
            },
        ),
        ("client_id", client_id),
        ("redirect_uri", redirect),
        ("state", state),
    ]);
    if mode == ResponseMode::Code {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        query
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
    } else if mode == ResponseMode::FormPost {
        query.append_pair("response_mode", "form_post");
    }
    if let Some(scope) = scope {
        query.append_pair("scope", scope.trim());
    }
    drop(query);
    Ok(authorization)
}

enum Callback {
    Ignore,
    FragmentPage,
    Denied(&'static str),
    Code(String),
    Token(crate::auth::Grant),
}

fn wait_for_callback(
    listener: TcpListener,
    authority: &str,
    state: &str,
    cancel: &AtomicBool,
    timeout: Duration,
    mode: ResponseMode,
) -> Result<Callback, String> {
    let deadline = Instant::now() + timeout;
    let mut attempts = 0;
    loop {
        check_cancel(cancel)?;
        if Instant::now() >= deadline {
            return Err("OAuth browser authorization timed out".into());
        }
        let (mut stream, peer) = match listener.accept() {
            Ok(connection) => connection,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(POLL);
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("Could not accept the OAuth callback".into()),
        };
        attempts += 1;
        if attempts > MAX_ATTEMPTS {
            return Err("Too many invalid OAuth callback attempts".into());
        }
        if !peer.ip().is_loopback() || stream.set_nonblocking(true).is_err() {
            continue;
        }
        match read_callback(&mut stream, authority, state, cancel, deadline, mode)? {
            Callback::FragmentPage => fragment_page(&mut stream),
            Callback::Ignore => respond(&mut stream, false, "Invalid OAuth callback."),
            Callback::Denied(reason) => {
                respond(
                    &mut stream,
                    true,
                    "Authorization was declined. Return to Insomnium.",
                );
                return Err(reason.into());
            }
            result @ (Callback::Code(_) | Callback::Token(_)) => {
                check_cancel(cancel)?;
                respond(
                    &mut stream,
                    true,
                    "Authorization received. Return to Insomnium.",
                );
                return Ok(result);
            }
        }
    }
}

fn read_callback(
    stream: &mut TcpStream,
    authority: &str,
    state: &str,
    cancel: &AtomicBool,
    deadline: Instant,
    mode: ResponseMode,
) -> Result<Callback, String> {
    let deadline = deadline.min(Instant::now() + CONNECTION_LIMIT);
    let mut request = Vec::new();
    let mut buffer = [0; 1024];
    loop {
        check_cancel(cancel)?;
        if Instant::now() >= deadline {
            return Ok(Callback::Ignore);
        }
        match stream.read(&mut buffer) {
            Ok(0) => return Ok(Callback::Ignore),
            Ok(count) => {
                request.extend_from_slice(&buffer[..count]);
                if request.len() > MAX_HEADER + MAX_FORM + 4 {
                    return Ok(Callback::Ignore);
                }
                if let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                    if end > MAX_HEADER {
                        return Ok(Callback::Ignore);
                    }
                    if mode != ResponseMode::Code {
                        let Ok(head) = std::str::from_utf8(&request[..end]) else {
                            return Ok(Callback::Ignore);
                        };
                        if mode == ResponseMode::Fragment {
                            let mut lines = head.split("\r\n");
                            if lines.next() == Some("GET /oauth/callback HTTP/1.1")
                                && request.len() == end + 4
                                && callback_headers(lines, authority)
                                    .is_some_and(|(length, _, _)| length.unwrap_or(0) == 0)
                            {
                                return Ok(Callback::FragmentPage);
                            }
                        }
                        let Some(length) = form_length(head, authority, mode) else {
                            return Ok(Callback::Ignore);
                        };
                        let body = &request[end + 4..];
                        if body.len() < length {
                            continue;
                        }
                        if body.len() != length {
                            return Ok(Callback::Ignore);
                        }
                        return Ok(std::str::from_utf8(body)
                            .ok()
                            .and_then(|s| parse_result(s, state, true))
                            .unwrap_or(Callback::Ignore));
                    }
                    if request.len() != end + 4 {
                        return Ok(Callback::Ignore);
                    }
                    let result = std::str::from_utf8(&request[..end])
                        .ok()
                        .and_then(|request| parse_callback(request, authority, state))
                        .unwrap_or(Callback::Ignore);
                    return Ok(result);
                } else if request.len() > MAX_HEADER + 3 {
                    return Ok(Callback::Ignore);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(POLL),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Ok(Callback::Ignore),
        }
    }
}

fn parse_callback(request: &str, authority: &str, state: &str) -> Option<Callback> {
    let mut lines = request.split("\r\n");
    let mut start = lines.next()?.split(' ');
    let ("GET", target, "HTTP/1.1", None) =
        (start.next()?, start.next()?, start.next()?, start.next())
    else {
        return None;
    };
    let (path, query) = target.split_once('?')?;
    if path != CALLBACK
        || query.contains('#')
        || !query.bytes().all(|byte| (33..=126).contains(&byte))
    {
        return None;
    }
    let (length, _, _) = callback_headers(lines, authority)?;
    if length.unwrap_or(0) != 0 {
        return None;
    }
    parse_result(query, state, false)
}

fn form_length(head: &str, authority: &str, mode: ResponseMode) -> Option<usize> {
    let mut lines = head.split("\r\n");
    if lines.next()? != format!("POST {CALLBACK} HTTP/1.1") {
        return None;
    }
    let (length, mime, origin) = callback_headers(lines, authority)?;
    if mode == ResponseMode::Fragment && origin?.strip_prefix("http://")? != authority {
        return None;
    }
    if !mime?
        .split(';')
        .next()?
        .trim()
        .eq_ignore_ascii_case("application/x-www-form-urlencoded")
    {
        return None;
    }
    length.filter(|n| (1..=MAX_FORM).contains(n))
}

fn callback_headers<'a>(
    lines: impl Iterator<Item = &'a str>,
    authority: &str,
) -> Option<(Option<usize>, Option<&'a str>, Option<&'a str>)> {
    let mut host = None;
    let mut length = None;
    let mut mime = None;
    let mut origin = None;
    for line in lines {
        let (name, value) = line.split_once(':')?;
        let name = HeaderName::from_bytes(name.as_bytes()).ok()?;
        let value = value.trim_matches([' ', '\t']);
        HeaderValue::from_str(value).ok()?;
        match name.as_str() {
            "origin" if origin.replace(value).is_some() => return None,
            "host" if host.replace(value).is_some() => return None,
            "content-type" if mime.replace(value).is_some() => return None,
            "content-length" if length.replace(value).is_some() => return None,
            "transfer-encoding" => return None,
            _ => {}
        }
    }
    if host? != authority {
        return None;
    }
    let length = match length {
        Some(value) if value.bytes().all(|byte| byte.is_ascii_digit()) => Some(value.parse().ok()?),
        Some(_) => return None,
        None => None,
    };
    Some((length, mime, origin))
}

fn parse_result(query: &str, state: &str, implicit: bool) -> Option<Callback> {
    if !query.bytes().all(|b| (33..=126).contains(&b)) {
        return None;
    }
    let mut params = HashMap::new();
    for (index, byte) in query.bytes().enumerate() {
        if byte == b'%'
            && !query
                .as_bytes()
                .get(index + 1..index + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
        {
            return None;
        }
    }
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if key.contains('\u{fffd}')
            || value.contains('\u{fffd}')
            || params.insert(key, value).is_some()
        {
            return None;
        }
    }
    let actual = params.get("state")?;
    if actual.len() != state.len()
        || actual
            .bytes()
            .zip(state.bytes())
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            != 0
    {
        return None;
    }
    if implicit {
        if params.contains_key("code") {
            return None;
        }
        if let Some(error) = params.get("error") {
            if error.is_empty()
                || params.contains_key("access_token")
                || params.contains_key("token_type")
            {
                return None;
            }
            return Some(denied(error));
        }
        let expires = match params.get("expires_in") {
            Some(n) if n.bytes().all(|byte| byte.is_ascii_digit()) => Some(n.parse().ok()?),
            Some(_) => return None,
            None => None,
        };
        let token = crate::auth::bearer(
            params.get("access_token")?.to_string(),
            params.get("token_type")?.to_string(),
            expires,
            Instant::now(),
        )
        .ok()?;
        return Some(Callback::Token(token));
    }
    if params.contains_key("access_token") {
        return None;
    }
    match (params.get("code"), params.get("error")) {
        (Some(code), None)
            if !code.is_empty()
                && code.len() <= 4096
                && code.bytes().all(|byte| (33..=126).contains(&byte)) =>
        {
            Some(Callback::Code(code.to_string()))
        }
        (None, Some(error)) if !error.is_empty() => Some(denied(error)),
        _ => None,
    }
}

fn denied(code: &str) -> Callback {
    Callback::Denied(
        crate::auth::provider_error(code).unwrap_or("OAuth authorization was declined or failed"),
    )
}

fn fragment_page(stream: &mut TcpStream) {
    let nonce = random_pair();
    let page = format!(
        r#"<!doctype html><meta charset="utf-8"><title>Insomnium</title>
<link rel="icon" href="data:,"><p>Completing sign-in…</p>
<noscript>Enable JavaScript and start sign-in again.</noscript>
<script nonce="{nonce}">
(async () => {{
    const result = location.hash.slice(1);
    history.replaceState(null, "", location.pathname);
    if (!result || result.length > {MAX_FORM}) throw Error();
    const response = await fetch(location.pathname, {{
        method: "POST", mode: "same-origin", credentials: "omit", redirect: "error",
        headers: {{"Content-Type": "application/x-www-form-urlencoded"}}, body: result
    }});
    if (!response.ok) throw Error();
    document.querySelector("p").textContent = await response.text();
}})().catch(() => {{
    document.querySelector("p").textContent = "Sign-in failed. Return to Insomnium and try again.";
}});
</script>"#
    );
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; script-src 'nonce-{nonce}'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nCross-Origin-Opener-Policy: same-origin\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{page}",
        page.len()
    );
}

fn respond(stream: &mut TcpStream, accepted: bool, message: &str) {
    let status = if accepted {
        "200 OK"
    } else {
        "400 Bad Request"
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{message}",
        message.len()
    );
}

#[cfg(windows)]
pub(crate) fn open_default_browser(url: &Url) -> Result<(), String> {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            window: *mut std::ffi::c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> *mut std::ffi::c_void;
    }
    let operation = "open\0".encode_utf16().collect::<Vec<_>>();
    let target = url.as_str().encode_utf16().chain([0]).collect::<Vec<_>>();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    if result as isize <= 32 {
        return Err("Windows could not open the default browser".into());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn open_default_browser(_: &Url) -> Result<(), String> {
    Err("Opening the default browser requires Windows".into())
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("OAuth browser authorization canceled".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    fn exchange(address: std::net::SocketAddr, query: &str) -> String {
        let mut stream = TcpStream::connect_timeout(&address, WAIT).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        stream.set_write_timeout(Some(WAIT)).unwrap();
        write!(
            stream,
            "GET {CALLBACK}?{query} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn loopback_callback_rejects_wrong_state_and_handles_code_or_consent_denial() {
        for (query, denial) in [
            ("state=test-callback&code=synthetic%2Bcode", None),
            (
                "state=test-callback&error=access_denied",
                Some("OAuth authorization was declined (access_denied)"),
            ),
        ] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let address = listener.local_addr().unwrap();
            let peer = std::thread::spawn(move || {
                let wrong_state = exchange(address, "state=wrong-encoded&code=ignored");
                assert!(wrong_state.starts_with("HTTP/1.1 400 Bad Request\r\n"));
                let response = exchange(address, query);
                assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
                assert!(!response.contains("synthetic"));
            });
            let result = wait_for_callback(
                listener,
                &address.to_string(),
                "test-callback",
                &AtomicBool::new(false),
                WAIT,
                ResponseMode::Code,
            );
            peer.join().unwrap();
            if let Some(reason) = denial {
                assert!(matches!(result, Err(error) if error == reason));
            } else {
                assert!(matches!(result, Ok(Callback::Code(code)) if code == "synthetic+code"));
            }
        }
    }
}

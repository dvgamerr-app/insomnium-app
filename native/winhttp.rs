use std::{
    cell::UnsafeCell,
    collections::{HashMap, VecDeque},
    ffi::c_void,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use reqwest::{
    Request,
    cookie::CookieStore,
    header::{COOKIE, HeaderMap, HeaderValue},
};
use url::{Host, Url};
use windows::{
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, GetLastError},
        Networking::WinHttp::*,
    },
    core::{PCWSTR, w},
};

use crate::{identity::Scope, model::Response, timeline::Timeline};

pub(super) const HEADER_LIMIT: usize = 64 * 1024;
const CHUNK: usize = 16 * 1024;
const MAX_BODY: usize = 20 * 1024 * 1024;
const CHALLENGE_BODY_LIMIT: usize = 64 * 1024;
const POLL: Duration = Duration::from_millis(25);

pub(super) struct Auth<'a> {
    scheme: u32,
    username: &'a str,
    password: &'a str,
    target: u32,
    origin: Scope,
}

pub(super) fn proxy_auth<'a>(
    settings: &'a str,
    destination: &Url,
) -> Result<(Auth<'a>, Network), String> {
    if destination.scheme() != "https"
        || !destination.username().is_empty()
        || destination.password().is_some()
        || destination.fragment().is_some()
    {
        return Err(
            "Windows proxy authentication requires an HTTPS origin without URL credentials".into(),
        );
    }
    let origin = Scope::from_url(destination).ok_or("Invalid HTTPS origin")?;
    let mut scopes = HashMap::new();
    let mut values = fields(settings, |key, value| {
        if key != "proxy_bypass_for" {
            return Ok(false);
        }
        let (scope, enabled) = super::proxy_bypass_setting(value)?;
        if scopes.len() >= 32 || scopes.insert(scope, enabled).is_some() {
            return Err(
                "Windows proxy authentication allows up to 32 distinct bypass origins".into(),
            );
        }
        Ok(true)
    })?;
    if scopes.get(&origin) == Some(&true) {
        return Err("Windows proxy authentication conflicts with this destination bypass".into());
    }
    let scheme = match values.remove("proxy_auth").map(str::trim) {
        Some("digest") => WINHTTP_AUTH_SCHEME_DIGEST,
        Some("ntlm") => WINHTTP_AUTH_SCHEME_NTLM.0,
        Some("negotiate") => WINHTTP_AUTH_SCHEME_NEGOTIATE.0,
        _ => return Err("Choose proxy_auth=digest, ntlm or negotiate".into()),
    };
    let username = values
        .remove("proxy_username")
        .filter(|value| !value.trim().is_empty() && value.len() <= 4096)
        .ok_or("Windows proxy authentication requires an explicit username")?;
    let password = values
        .remove("proxy_password")
        .filter(|value| !value.is_empty() && value.len() <= 4096)
        .ok_or("Windows proxy authentication requires an explicit password")?;
    let endpoint = values
        .remove("proxy")
        .ok_or("Enter an explicit HTTP proxy URL")?
        .trim();
    let proxy = super::proxy_url(endpoint)?;
    if !endpoint.contains("://")
        || proxy.scheme() != "http"
        || !(matches!(proxy.host(), Some(Host::Domain(_)))
            || (scheme == WINHTTP_AUTH_SCHEME_DIGEST
                && matches!(proxy.host(), Some(Host::Ipv4(_) | Host::Ipv6(_)))))
        || !proxy.username().is_empty()
        || proxy.password().is_some()
    {
        return Err("Windows proxy authentication requires an explicit http:// proxy without URL credentials. NTLM and Negotiate require a hostname".into());
    }
    let proxy = Scope::from_url(&proxy).ok_or("Invalid HTTP proxy authority")?;
    if values.contains_key("no_proxy") && values.contains_key("proxy_bypass") {
        return Err("Duplicate Windows proxy authentication bypass setting".into());
    }
    let bypass = values
        .remove("no_proxy")
        .or_else(|| values.remove("proxy_bypass"));
    let bypass = bypass
        .map(|list| super::validate_bypass(list.trim()))
        .transpose()?
        .or_else(|| super::env_value("NO_PROXY", "no_proxy"));
    if bypass
        .as_deref()
        .is_some_and(|list| super::bypass_matches(list, origin.host()))
    {
        return Err("Windows proxy authentication conflicts with this destination bypass".into());
    }
    let mut filtered = String::from("proxy=off\n");
    for (key, value) in values {
        filtered.push_str(key);
        filtered.push('=');
        filtered.push_str(value);
        filtered.push('\n');
    }
    let mut network = Network::parse(&filtered, destination)?;
    network.proxy = Some(proxy);
    Ok((
        Auth {
            scheme,
            username,
            password,
            target: WINHTTP_AUTH_TARGET_PROXY,
            origin,
        },
        network,
    ))
}

pub(super) fn selected(settings: &str) -> bool {
    settings.lines().any(|line| {
        line.split_once('=').is_some_and(|(key, value)| {
            key.trim() == "scheme" && matches!(value, "ntlm" | "negotiate")
        })
    })
}

impl<'a> Auth<'a> {
    pub(super) fn parse(settings: &'a str, destination: &Url) -> Result<Self, String> {
        let mut values = fields(settings, |_, _| Ok(false))?;
        let scheme = match values.remove("scheme") {
            Some("ntlm") => WINHTTP_AUTH_SCHEME_NTLM.0,
            Some("negotiate") => WINHTTP_AUTH_SCHEME_NEGOTIATE.0,
            _ => return Err("Unsupported Windows authentication scheme".into()),
        };
        let authority = values
            .remove("authority")
            .ok_or("Windows authentication requires authority=HOST:PORT")?;
        let authority = Scope::parse(authority)
            .map_err(|_| "Windows authentication requires authority=HOST:PORT".to_string())?;
        if destination.scheme() != "https"
            || !matches!(destination.host(), Some(Host::Domain(host)) if host.trim_end_matches('.').contains('.'))
            || !destination.username().is_empty()
            || destination.password().is_some()
            || destination.fragment().is_some()
            || Scope::from_url(destination).as_ref() != Some(&authority)
        {
            return Err(
                "Windows authentication requires a named HTTPS origin matching authority=HOST:PORT"
                    .into(),
            );
        }
        let username = values
            .remove("username")
            .filter(|value| !value.trim().is_empty() && value.len() <= 4096)
            .ok_or("Windows authentication requires an explicit username")?;
        let password = values
            .remove("password")
            .filter(|value| !value.is_empty() && value.len() <= 4096)
            .ok_or("Windows authentication requires an explicit password")?;
        if !values.is_empty() {
            return Err("Unsupported Windows authentication setting".into());
        }
        Ok(Self {
            scheme,
            username,
            password,
            target: WINHTTP_AUTH_TARGET_SERVER,
            origin: authority,
        })
    }
}

pub(super) struct Network {
    pub(super) timeout: Duration,
    compression: bool,
    protocols: u32,
    revocation: bool,
    proxy: Option<Scope>,
}

impl Network {
    pub(super) fn parse(settings: &str, destination: &Url) -> Result<Self, String> {
        let mut timeout = Duration::from_secs(30);
        let mut compression = true;
        let mut minimum = 2;
        let mut maximum = 3;
        let mut revocation = false;
        let mut scoped = HashMap::new();
        let values = fields(settings, |key, value| {
            if key != "proxy_bypass_for" {
                return Ok(false);
            }
            let (scope, enabled) = super::proxy_bypass_setting(value)?;
            if scoped.len() >= 32 || scoped.insert(scope, enabled).is_some() {
                return Err(
                    "Windows authentication allows up to 32 distinct proxy bypass origins".into(),
                );
            }
            Ok(true)
        })?;
        let direct = Scope::from_url(destination)
            .and_then(|scope| scoped.get(&scope).copied())
            .unwrap_or(false);
        if values.contains_key("no_proxy") && values.contains_key("proxy_bypass") {
            return Err("Duplicate Windows authentication proxy bypass setting".into());
        }
        for (key, value) in values {
            let value = value.trim();
            match (key, value) {
                ("proxy", "off") | ("redirects", "off" | "false" | "0") | ("http", "auto" | "1.1") => {}
                ("proxy", _) if direct => {}
                ("no_proxy" | "proxy_bypass", value) if direct => {
                    super::validate_bypass(value)?;
                }
                ("timeout_ms", value) => {
                    timeout = Duration::from_millis(value.parse().ok().filter(|time| (1..=300_000).contains(time))
                        .ok_or("timeout_ms must be an integer from 1 to 300000")?);
                }
                ("compression", "on" | "off") => compression = value == "on",
                ("winhttp_revocation", "on") => revocation = true,
                ("tls_min", "1.2" | "1.3") => minimum = if value == "1.2" { 2 } else { 3 },
                ("tls_max", "1.2" | "1.3") => maximum = if value == "1.2" { 2 } else { 3 },
                _ => return Err("Unsupported Network setting for direct Windows authentication. Use proxy=off and redirects=off".into()),
            }
        }
        if minimum > maximum {
            return Err("Minimum TLS version exceeds the maximum TLS version".into());
        }
        let protocols = if minimum == 2 {
            WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2
        } else {
            0
        } | if maximum == 3 {
            WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3
        } else {
            0
        };
        Ok(Self {
            timeout,
            compression,
            protocols,
            revocation,
            proxy: None,
        })
    }
}

fn fields(
    input: &str,
    mut scoped: impl FnMut(&str, &str) -> Result<bool, String>,
) -> Result<HashMap<&str, &str>, String> {
    if input.len() > HEADER_LIMIT {
        return Err("Windows authentication settings exceed 64 KiB".into());
    }
    let mut values = HashMap::new();
    for line in input
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
    {
        let (key, value) = line
            .split_once('=')
            .ok_or("Expected Windows authentication key=value settings")?;
        let key = key.trim();
        if key.is_empty() || value.chars().any(char::is_control) {
            return Err("Invalid Windows authentication setting".into());
        }
        if !scoped(key, value)? && values.insert(key, value).is_some() {
            return Err("Invalid or duplicate Windows authentication setting".into());
        }
    }
    Ok(values)
}

pub(super) fn send(
    wire: Request,
    auth: Auth<'_>,
    network: Network,
    cookies: &dyn CookieStore,
    cancel: &AtomicBool,
    start: Instant,
    original_headers: &[(&str, reqwest::header::HeaderName)],
) -> Result<Response, String> {
    let deadline = start + network.timeout;
    remaining(cancel, deadline)?;
    if wire.method() == reqwest::Method::CONNECT {
        return Err("Windows authentication requires an origin-form HTTP request".into());
    }
    let url = wire.url();
    if url.scheme() != "https"
        || Scope::from_url(url).as_ref() != Some(&auth.origin)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "Windows authentication destination changed from its configured HTTPS scope".into(),
        );
    }
    if network.proxy.is_some()
        && match url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => {
                ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback())
            }
            Some(Host::Domain(name)) => {
                matches!(name.trim_end_matches('.'), "localhost" | "loopback")
            }
            None => false,
        }
    {
        return Err("WinHTTP may bypass the selected proxy for a loopback origin. Choose a non-loopback host or explicitly disable the proxy.".into());
    }
    let host = wide(
        url.host_str()
            .ok_or("Missing Windows authentication host")?,
    );
    let target = wide(&url[url::Position::BeforePath..url::Position::AfterQuery]);
    let method = wide(wire.method().as_str());
    let body = wire
        .body()
        .map(|body| {
            body.as_bytes()
                .ok_or("Windows authentication requires a replayable request body")
        })
        .transpose()?
        .unwrap_or_default();
    if body.len() > MAX_BODY {
        return Err("Windows authentication request body exceeds 20 MiB".into());
    }
    let header_text = request_headers(
        wire.headers(),
        cookies,
        url,
        auth.target == WINHTTP_AUTH_TARGET_PROXY,
        original_headers,
    )?;
    let timeline = Timeline::current(start);
    let proxy_name = network.proxy.as_ref().map(|proxy| wide(&proxy.to_string()));
    let session = Handle::new(
        unsafe {
            WinHttpOpen(
                w!("Insomnium"),
                if proxy_name.is_some() {
                    WINHTTP_ACCESS_TYPE_NAMED_PROXY
                } else {
                    WINHTTP_ACCESS_TYPE_NO_PROXY
                },
                proxy_name
                    .as_ref()
                    .map_or(PCWSTR::null(), |name| PCWSTR(name.as_ptr())),
                PCWSTR::null(),
                WINHTTP_FLAG_ASYNC,
            )
        },
        "open scoped session",
    )?;
    session.option(WINHTTP_OPTION_DISABLE_GLOBAL_POOLING, 1)?;
    session.option(
        WINHTTP_OPTION_CONFIGURE_PASSPORT_AUTH,
        WINHTTP_DISABLE_PASSPORT_AUTH,
    )?;
    session.option(WINHTTP_OPTION_SECURE_PROTOCOLS, network.protocols)?;
    session.option(WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL, 0)?;
    session.option(WINHTTP_OPTION_MAX_RESPONSE_HEADER_SIZE, HEADER_LIMIT as u32)?;
    let timeout = network.timeout.as_millis() as i32;
    os(
        unsafe { WinHttpSetTimeouts(session.0, timeout, timeout.min(10_000), timeout, timeout) },
        "set timeouts",
    )?;
    let connect = Handle::new(
        unsafe {
            WinHttpConnect(
                session.0,
                PCWSTR(host.as_ptr()),
                url.port_or_known_default().ok_or("Missing HTTPS port")?,
                0,
            )
        },
        "set origin",
    )?;
    let request = Handle::new(
        unsafe {
            WinHttpOpenRequest(
                connect.0,
                PCWSTR(method.as_ptr()),
                PCWSTR(target.as_ptr()),
                w!("HTTP/1.1"),
                PCWSTR::null(),
                ptr::null(),
                WINHTTP_OPEN_REQUEST_FLAGS(WINHTTP_FLAG_SECURE.0 | WINHTTP_FLAG_ESCAPE_DISABLE.0),
            )
        },
        "create request",
    )?;
    request.option(
        WINHTTP_OPTION_AUTOLOGON_POLICY,
        WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
    )?;
    request.option(
        WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS,
    )?;
    request.option(
        WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    )?;
    if network.revocation {
        request.option(WINHTTP_OPTION_ENABLE_FEATURE, WINHTTP_ENABLE_SSL_REVOCATION)?;
    }
    if network.compression && !wire.headers().contains_key("accept-encoding") {
        request.option(
            WINHTTP_OPTION_DECOMPRESSION,
            WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE,
        )?;
    }
    if !header_text.is_empty() {
        os(
            unsafe { WinHttpAddRequestHeaders(request.0, &header_text, WINHTTP_ADDREQ_FLAG_ADD) },
            "add headers",
        )?;
    }
    let events = Events::attach(&request, body)?;
    let mut headers = None;
    let mut authenticated = false;
    for attempt in 1..=4 {
        remaining(cancel, deadline)?;
        let payload = &events.state.body;
        if attempt == 1 {
            timeline.request(&wire);
        } else {
            timeline.mark(format_args!("> WinHTTP send attempt {attempt}"));
        }
        let sent = unsafe {
            WinHttpSendRequest(
                request.0,
                None,
                (!payload.is_empty()).then(|| payload.as_ptr().cast()),
                payload.len() as u32,
                payload.len() as u32,
                events.context,
            )
        };
        if events.resend(sent, Event::Sent, cancel, deadline)? {
            timeline.mark("WinHTTP requested a resend during send");
            continue;
        }
        timeline.mark("WinHTTP send completed");
        let received = unsafe { WinHttpReceiveResponse(request.0, ptr::null_mut()) };
        if events.resend(received, Event::Headers, cancel, deadline)? {
            timeline.mark("WinHTTP requested a resend while receiving headers");
            continue;
        }
        let response = response_headers(&request)?;
        timeline.mark(format_args!(
            "< HTTP {} · {} header lines",
            response.1,
            response.2.lines().count()
        ));
        let challenge_status = if auth.target == WINHTTP_AUTH_TARGET_PROXY {
            407
        } else {
            401
        };
        if auth.target == WINHTTP_AUTH_TARGET_PROXY
            && response.1 == 407
            && verified_origin(&request).is_ok()
        {
            return Err("An origin response cannot request proxy credentials inside TLS".into());
        }
        if response.1 == challenge_status && !authenticated {
            let (mut supported, mut first, mut target) = (0, 0, 0);
            let challenge = unsafe {
                WinHttpQueryAuthSchemes(request.0, &mut supported, &mut first, &mut target)
            };
            if challenge.is_err() || target != auth.target || supported & auth.scheme == 0 {
                return Err(
                    "Peer did not offer the selected Windows authentication scheme for this scope"
                        .into(),
                );
            }
            check_challenge_connection(&response.2)?;
            read_body(&request, &events, cancel, deadline, false)?;
            let username = wide(auth.username);
            let password = wide(auth.password);
            os(
                unsafe {
                    WinHttpSetCredentials(
                        request.0,
                        auth.target,
                        auth.scheme,
                        PCWSTR(username.as_ptr()),
                        PCWSTR(password.as_ptr()),
                        ptr::null_mut(),
                    )
                },
                "set explicit scoped credentials",
            )?;
            authenticated = true;
            timeline.mark("Authentication challenge consumed · retrying with scoped credentials");
            continue;
        }
        headers = Some(response);
        break;
    }
    let (status, status_code, mut headers) =
        headers.ok_or("Windows authentication exceeded its resend limit")?;
    if network.proxy.is_some() {
        verified_origin(&request)?;
    }
    let elapsed_to_headers = start.elapsed().as_millis();
    let mut bytes = read_body(&request, &events, cancel, deadline, true)?;
    let received_bytes = bytes.len();
    timeline.mark(format_args!("WinHTTP body read · {received_bytes} bytes"));
    if network.compression
        && wire.headers().contains_key("accept-encoding")
        && super::response_allows_body(wire.method(), status_code)
    {
        super::decode_content(&mut bytes, &mut headers, cancel, deadline)?;
    }
    let set_cookies = headers
        .lines()
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("set-cookie")
                .then(|| HeaderValue::from_str(value.trim()).ok())
                .flatten()
        })
        .collect::<Vec<_>>();
    cookies.set_cookies(&mut set_cookies.iter(), url);
    let (body, binary) = super::response_body(bytes);
    let (timeline, elapsed_ms) = timeline.finish(received_bytes);
    Ok(Response {
        sent: String::new(),
        status,
        headers,
        body,
        elapsed_ms,
        binary,
        network: format!("WinHTTP · HTTP/1.1 · {elapsed_to_headers} ms to headers"),
        timeline,
    })
}

fn verified_origin(request: &Handle) -> Result<(), String> {
    use windows::Win32::Security::Cryptography::{CERT_CONTEXT, CertFreeCertificateContext};
    let mut certificate: *mut CERT_CONTEXT = ptr::null_mut();
    let mut size = std::mem::size_of_val(&certificate) as u32;
    let result = unsafe {
        WinHttpQueryOption(
            request.0,
            WINHTTP_OPTION_SERVER_CERT_CONTEXT,
            Some((&mut certificate as *mut *mut CERT_CONTEXT).cast()),
            &mut size,
        )
    };
    if !certificate.is_null() {
        let _ = unsafe { CertFreeCertificateContext(Some(certificate)) };
    }
    if result.is_err()
        || certificate.is_null()
        || size as usize != std::mem::size_of::<*mut CERT_CONTEXT>()
    {
        return Err("Proxy CONNECT did not establish verified end-to-end TLS to the origin".into());
    }
    Ok(())
}

fn check_challenge_connection(headers: &str) -> Result<(), String> {
    if headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .any(|(name, value)| {
            (name.trim().eq_ignore_ascii_case("connection")
                || name.trim().eq_ignore_ascii_case("proxy-connection"))
                && value
                    .split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case("close"))
        })
    {
        return Err("Windows authentication challenge closed the HTTP connection".into());
    }
    Ok(())
}

fn read_body(
    request: &Handle,
    events: &Events,
    cancel: &AtomicBool,
    deadline: Instant,
    capture: bool,
) -> Result<Vec<u8>, String> {
    let (limit, limit_error) = if capture {
        (MAX_BODY, "Response body exceeds 20 MiB")
    } else {
        (
            CHALLENGE_BODY_LIMIT,
            "Windows authentication challenge body exceeds 64 KiB",
        )
    };
    let mut bytes = Vec::new();
    let mut total = 0;
    loop {
        remaining(cancel, deadline)?;
        os(
            unsafe {
                WinHttpReadData(
                    request.0,
                    events.state.read.get().cast(),
                    CHUNK as u32,
                    ptr::null_mut(),
                )
            },
            "read response",
        )?;
        let count = match events.next(cancel, deadline)? {
            Event::Read(count) if count <= CHUNK => count,
            Event::Error(code) => {
                return Err(format!("WinHTTP read response failed (status {code})"));
            }
            _ => return Err("Unexpected WinHTTP read completion".into()),
        };
        if count == 0 {
            break;
        }
        total += count;
        if total > limit {
            return Err(limit_error.into());
        }
        if capture {
            // The read completion transfers this buffer back from WinHTTP to the caller.
            bytes.extend_from_slice(unsafe {
                std::slice::from_raw_parts(events.state.read.get().cast::<u8>(), count)
            });
        }
    }
    Ok(bytes)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn request_headers(
    headers: &HeaderMap,
    cookies: &dyn CookieStore,
    url: &Url,
    proxy_auth: bool,
    original_headers: &[(&str, reqwest::header::HeaderName)],
) -> Result<Vec<u16>, String> {
    use std::fmt::Write as _;
    if proxy_auth && headers.get_all("authorization").iter().count() > 1 {
        return Err(
            "Windows proxy authentication allows only one origin Authorization header".into(),
        );
    }
    let mut remaining: HashMap<_, VecDeque<_>> = HashMap::new();
    let mut text = String::new();
    for (name, value) in headers {
        if name.as_str() == "authorization" && !proxy_auth
            || matches!(
                name.as_str(),
                "proxy-authorization"
                    | "host"
                    | "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "upgrade"
                    | "trailer"
                    | "expect"
            )
        {
            return Err("Windows authentication does not allow authentication, Host or framing header overrides".into());
        }
        value
            .to_str()
            .map_err(|_| "Windows authentication requires ASCII request header values")?;
        remaining.entry(name).or_default().push_back(value);
    }
    for (spelling, name) in original_headers {
        let value = remaining
            .get_mut(name)
            .and_then(VecDeque::pop_front)
            .ok_or("Original Windows authentication headers do not match the prepared request")?;
        let value = value
            .to_str()
            .map_err(|_| "Windows authentication requires ASCII request header values")?;
        let _ = write!(text, "{spelling}: {value}\r\n");
    }
    for name in headers.keys() {
        for value in remaining.remove(name).unwrap_or_default() {
            let value = value
                .to_str()
                .map_err(|_| "Windows authentication requires ASCII request header values")?;
            let _ = write!(text, "{name}: {value}\r\n");
        }
    }
    if !headers.contains_key(COOKIE)
        && let Some(cookie) = cookies.cookies(url)
    {
        let value = cookie
            .to_str()
            .map_err(|_| "Invalid Windows authentication cookie header")?;
        let _ = write!(text, "Cookie: {value}\r\n");
    }
    if text.len() > HEADER_LIMIT {
        return Err("Windows authentication request headers exceed 64 KiB".into());
    }
    Ok(text.encode_utf16().collect())
}

fn response_headers(request: &Handle) -> Result<(String, u16, String), String> {
    let mut size = 0;
    let first = unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            PCWSTR::null(),
            None,
            &mut size,
            ptr::null_mut(),
        )
    };
    if first
        .as_ref()
        .err()
        .is_none_or(|error| error_code(error) != ERROR_INSUFFICIENT_BUFFER.0)
    {
        return Err("Could not size WinHTTP response headers".into());
    }
    if size < 2 || size as usize > HEADER_LIMIT * 2 || size % 2 != 0 {
        return Err("Invalid or oversized WinHTTP response headers".into());
    }
    let mut buffer = vec![0_u16; size as usize / 2];
    os(
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_RAW_HEADERS_CRLF,
                PCWSTR::null(),
                Some(buffer.as_mut_ptr().cast()),
                &mut size,
                ptr::null_mut(),
            )
        },
        "query response headers",
    )?;
    let raw = String::from_utf16(
        buffer
            .get(..size as usize / 2)
            .ok_or("Inconsistent WinHTTP response header size")?,
    )
    .map_err(|_| "Invalid UTF-16 WinHTTP response headers")?;
    let mut lines = raw.trim_end_matches(['\0', '\r', '\n']).split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_once(' '))
        .ok_or("Invalid WinHTTP status line")?
        .1;
    let code = status
        .split_whitespace()
        .next()
        .and_then(|code| code.parse::<u16>().ok())
        .and_then(|code| reqwest::StatusCode::from_u16(code).ok())
        .ok_or("Invalid WinHTTP status code")?;
    Ok((
        status.to_owned(),
        code.as_u16(),
        lines.collect::<Vec<_>>().join("\n"),
    ))
}

fn remaining(cancel: &AtomicBool, deadline: Instant) -> Result<Duration, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Windows authentication request cancelled".into());
    }
    deadline
        .checked_duration_since(Instant::now())
        .filter(|time| !time.is_zero())
        .ok_or_else(|| "Windows authentication request timed out".into())
}

struct Handle(*mut c_void);

impl Handle {
    fn new(handle: *mut c_void, context: &str) -> Result<Self, String> {
        if handle.is_null() {
            return Err(format!(
                "WinHTTP {context} failed (status {})",
                unsafe { GetLastError() }.0
            ));
        }
        Ok(Self(handle))
    }

    fn option(&self, option: u32, value: u32) -> Result<(), String> {
        os(
            unsafe { WinHttpSetOption(Some(self.0), option, Some(&value.to_ne_bytes())) },
            "set request policy",
        )
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn error_code(error: &windows::core::Error) -> u32 {
    error.code().0 as u32 & 0xffff
}

fn os(result: windows::core::Result<()>, context: &str) -> Result<(), String> {
    result.map_err(|error| format!("WinHTTP {context} failed (status {})", error_code(&error)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Event {
    Sent,
    Headers,
    Read(usize),
    Error(u32),
}

struct Context {
    sender: mpsc::Sender<Event>,
    body: Vec<u8>,
    read: UnsafeCell<[u8; CHUNK]>,
}

// WinHTTP owns the read buffer only until the corresponding completion notification.
unsafe impl Sync for Context {}

struct Events {
    receiver: mpsc::Receiver<Event>,
    state: Arc<Context>,
    context: usize,
}

impl Events {
    fn attach(request: &Handle, body: &[u8]) -> Result<Self, String> {
        let (sender, receiver) = mpsc::channel();
        let state = Arc::new(Context {
            sender,
            body: body.to_vec(),
            read: UnsafeCell::new([0; CHUNK]),
        });
        let flags = WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING
            | WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE
            | WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE
            | WINHTTP_CALLBACK_STATUS_READ_COMPLETE
            | WINHTTP_CALLBACK_STATUS_REQUEST_ERROR;
        let previous =
            unsafe { WinHttpSetStatusCallback(request.0, Some(status_callback), flags, 0) };
        if previous.is_some_and(|callback| callback as usize == usize::MAX) {
            return Err("Could not register WinHTTP completion callback".into());
        }
        let context = Arc::into_raw(Arc::clone(&state)) as usize;
        let set = unsafe {
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_CONTEXT_VALUE,
                Some(&context.to_ne_bytes()),
            )
        };
        if let Err(error) = os(set, "set completion context") {
            unsafe { drop(Arc::from_raw(context as *const Context)) };
            return Err(error);
        }
        Ok(Self {
            receiver,
            state,
            context,
        })
    }

    fn next(&self, cancel: &AtomicBool, deadline: Instant) -> Result<Event, String> {
        loop {
            let wait = remaining(cancel, deadline)?.min(POLL);
            match self.receiver.recv_timeout(wait) {
                Ok(event) => {
                    remaining(cancel, deadline)?;
                    return Ok(event);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("WinHTTP lost its completion callback".into());
                }
            }
        }
    }

    fn resend(
        &self,
        result: windows::core::Result<()>,
        expected: Event,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<bool, String> {
        let event = match result {
            Ok(()) => self.next(cancel, deadline)?,
            Err(error) => Event::Error(error_code(&error)),
        };
        match event {
            Event::Error(ERROR_WINHTTP_RESEND_REQUEST) => Ok(true),
            Event::Error(code) => Err(format!("WinHTTP request failed (status {code})")),
            event if event == expected => Ok(false),
            _ => Err("Unexpected WinHTTP request completion".into()),
        }
    }
}

unsafe extern "system" fn status_callback(
    _: *mut c_void,
    context: usize,
    status: u32,
    data: *mut c_void,
    length: u32,
) {
    if context == 0 {
        return;
    }
    let pointer = context as *const Context;
    if status == WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING {
        // The native handle releases its context only after its last callback.
        unsafe { drop(Arc::from_raw(pointer)) };
        return;
    }
    let event = match status {
        WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE => Event::Sent,
        WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE => Event::Headers,
        WINHTTP_CALLBACK_STATUS_READ_COMPLETE => Event::Read(length as usize),
        WINHTTP_CALLBACK_STATUS_REQUEST_ERROR
            if !data.is_null()
                && length as usize >= std::mem::size_of::<WINHTTP_ASYNC_RESULT>() =>
        {
            Event::Error(unsafe { (*data.cast::<WINHTTP_ASYNC_RESULT>()).dwError })
        }
        _ => return,
    };
    let _ = unsafe { &*pointer }.sender.send(event);
}

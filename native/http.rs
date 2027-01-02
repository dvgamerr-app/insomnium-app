use std::{
    collections::{BTreeMap, HashSet},
    env,
    fmt::Write as _,
    fs::{self, OpenOptions},
    io::Read,
    net::{IpAddr, SocketAddr},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{
    Certificate, Client, ClientBuilder, Method, Proxy, RequestBuilder, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
    multipart,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

use crate::{
    identity::{self, Choices, Scope, Slot},
    model::{Request, Response},
};

#[path = "http_ordered.rs"]
mod http_ordered;
#[path = "tls.rs"]
pub(crate) mod tls;
#[path = "winhttp.rs"]
mod winhttp;

pub(crate) const MAX_BODY: usize = 20 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Default)]
pub struct Network {
    pub defaults: String,
    pub requests: std::collections::HashMap<String, String>,
}
impl Network {
    pub fn settings(&self, id: &str) -> Result<String, String> {
        let local = self
            .requests
            .get(id)
            .map(String::as_str)
            .unwrap_or_default();
        if local.len() > 32768 || self.defaults.len() > 32768 {
            return Err("HTTP settings exceed 32 KiB".into());
        }
        let local_keys = network_keys(local, "request")?;
        network_keys(&self.defaults, "default")?;
        // A proxy override must never inherit credentials for a different proxy.
        let local_proxy = local_keys.contains(&NetworkKey::Setting("proxy"));
        if uses_proxy_auth(local) && !local_proxy {
            return Err("Set the proxy URL in the same Network layer as its credentials".into());
        }
        let mut result = String::new();
        for line in self.defaults.lines() {
            let key = network_key(line)?;
            let overridden = key.is_some_and(|key| {
                if local_keys.contains(&key)
                    || local_proxy
                        && matches!(
                            key,
                            NetworkKey::Setting("proxy_auth" | "proxy_username" | "proxy_password")
                        )
                {
                    true
                } else if let NetworkKey::IdentityPassword(scope) = key {
                    local_keys.contains(&NetworkKey::IdentityFile(scope))
                } else {
                    false
                }
            });
            if !overridden {
                result.push_str(line);
                result.push('\n');
            }
        }
        result.push_str(local);
        Ok(result)
    }
}

#[derive(Eq, Hash, PartialEq)]
enum NetworkKey<'a> {
    Setting(&'a str),
    Resolve(String),
    IdentityFile(Scope),
    IdentityPassword(Scope),
    ConnectTo(Scope),
    ProxyBypass(Scope),
}

fn network_key(line: &str) -> Result<Option<NetworkKey<'_>>, String> {
    let line = line.trim_start();
    if line.starts_with('#') {
        return Ok(None);
    }
    let Some((name, value)) = line.split_once('=') else {
        return Ok(None);
    };
    let name = name.trim();
    if let Some((scope, slot, _)) = identity::scoped_setting(name, value)? {
        return Ok(Some(if slot == Slot::Password {
            NetworkKey::IdentityPassword(scope)
        } else {
            NetworkKey::IdentityFile(scope)
        }));
    }
    Ok(match name {
        "proxy_bypass" => Some(NetworkKey::Setting("no_proxy")),
        "connect_to" => Some(NetworkKey::ConnectTo(connect_to_setting(value)?.0)),
        "proxy_bypass_for" => Some(NetworkKey::ProxyBypass(proxy_bypass_setting(value)?.0)),
        "resolve" => value
            .split_once('=')
            .and_then(|(host, _)| host_name(host.trim()))
            .map(NetworkKey::Resolve),
        key => Some(NetworkKey::Setting(key)),
    })
}

fn network_keys<'a>(settings: &'a str, layer: &str) -> Result<HashSet<NetworkKey<'a>>, String> {
    let mut keys = HashSet::new();
    for (index, line) in settings.lines().enumerate() {
        if layer == "default"
            && line.split_once('=').is_some_and(|(name, value)| {
                name.trim() == "identity_pem" && !value.trim().is_empty()
            })
        {
            return Err(
                "Session default client identities require an explicit HOST:PORT scope".into(),
            );
        }
        if let Some(key) = network_key(line)? {
            if !keys.insert(key) {
                return Err(format!(
                    "Duplicate HTTP {layer} setting at line {}",
                    index + 1
                ));
            }
        }
    }
    Ok(keys)
}

#[path = "http_proxy.rs"]
mod http_proxy;
pub(crate) use http_proxy::uses_auth as uses_proxy_auth;

pub(crate) fn uses_exact_headers(settings: &str) -> bool {
    settings.lines().any(|line| {
        line.split_once('=')
            .is_some_and(|(key, _)| key.trim() == "header_order")
    })
}

pub(crate) fn validate_exact_settings(settings: &str, destination: &Url) -> Result<(), String> {
    http_ordered::Options::parse(settings, destination, &AtomicBool::new(false)).map(|_| ())
}

pub(crate) fn uses_platform_auth(signing: &str) -> bool {
    winhttp::selected(signing)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SendMode {
    Interactive,
    RawGraphql,
    Schema,
    Suite,
}

pub(crate) fn request_url(request: &Request) -> Result<Url, String> {
    url_with_query(&request.url, &request.query)
}

pub(crate) fn url_with_query(raw: &str, query: &str) -> Result<Url, String> {
    let mut url = Url::parse(raw.trim()).map_err(|_| "Invalid request URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("Request URL must use HTTP or HTTPS".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Use the Auth field for credentials".into());
    }
    url.set_fragment(None);

    let query = query.trim();
    let query = query.strip_prefix('?').unwrap_or(query);
    if !query.is_empty() {
        let query = match url.query() {
            Some(existing) if !existing.is_empty() => format!("{existing}&{query}"),
            _ => query.to_owned(),
        };
        url.set_query(Some(&query));
    }
    Ok(url)
}

struct TransferPolicy {
    retries: u32,
    delay: Duration,
    limit: Option<usize>,
}

impl TransferPolicy {
    fn parse(settings: &str) -> Result<(Self, String), String> {
        if settings.len() > 32 * 1024 {
            return Err("HTTP settings exceed 32 KiB".into());
        }
        let mut remaining = String::new();
        let mut policy = Self {
            retries: 0,
            delay: Duration::ZERO,
            limit: None,
        };
        let mut seen = HashSet::new();
        for line in settings.lines() {
            if let Some((key, value)) = line.split_once('=')
                && matches!(
                    key.trim(),
                    "retry" | "retry_delay_ms" | "max_response_bytes"
                )
            {
                let key = key.trim();
                if !seen.insert(key) {
                    return Err(format!("Duplicate HTTP setting {key}"));
                }
                let number = value
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| format!("Expected an integer for {key}"))?;
                match key {
                    "retry" if number <= 10 => policy.retries = number,
                    "retry_delay_ms" if number <= 300_000 => {
                        policy.delay = Duration::from_millis(number.into())
                    }
                    "max_response_bytes" if (1..=MAX_BODY).contains(&(number as usize)) => {
                        policy.limit = Some(number as usize)
                    }
                    _ => return Err(format!("HTTP setting {key} is out of range")),
                }
            } else {
                remaining.push_str(line);
                remaining.push('\n');
            }
        }
        Ok((policy, remaining))
    }

    async fn execute(
        &self,
        client: &Client,
        wire: reqwest::Request,
        cancel: &AtomicBool,
        deadline: Instant,
        retries: &mut String,
        timeline: &crate::timeline::Timeline,
    ) -> Result<reqwest::Response, String> {
        let mut remaining = self.retries;
        loop {
            check_cancel(cancel)?;
            if Instant::now() >= deadline {
                return Err("HTTP request timed out".into());
            }
            if remaining == 0 {
                return client
                    .execute(wire)
                    .await
                    .map_err(|e| e.without_url().to_string());
            }
            let attempt = wire
                .try_clone()
                .ok_or("Retries require a replayable request body")?;
            let result = client.execute(attempt).await;
            check_cancel(cancel)?;
            let mut wait = if self.delay.is_zero() {
                Duration::from_secs(1 << (self.retries - remaining))
            } else {
                self.delay
            };
            let reason = match result {
                Ok(response) => {
                    let status = response.status().as_u16();
                    if !matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 522 | 524) {
                        return Ok(response);
                    }
                    if let Some(value) = response.headers().get("retry-after") {
                        let Ok(value) = value.to_str() else {
                            return Ok(response);
                        };
                        let requested = if let Ok(seconds) = value.trim().parse::<u64>() {
                            Duration::from_secs(seconds)
                        } else if let Ok(date) = time::OffsetDateTime::parse(
                            value.trim(),
                            &time::format_description::well_known::Rfc2822,
                        ) {
                            (date - time::OffsetDateTime::now_utc())
                                .try_into()
                                .unwrap_or_default()
                        } else {
                            return Ok(response);
                        };
                        wait = wait.max(requested);
                    }
                    if wait >= deadline.saturating_duration_since(Instant::now()) {
                        return Ok(response);
                    }
                    status.to_string()
                }
                Err(error)
                    if error.is_timeout()
                        && wait < deadline.saturating_duration_since(Instant::now()) =>
                {
                    "timeout".into()
                }
                Err(error) => return Err(error.without_url().to_string()),
            };
            remaining -= 1;
            let _ = write!(
                retries,
                "\nRetry {} after {reason} · {} ms",
                self.retries - remaining,
                wait.as_millis()
            );
            timeline.mark(format_args!("< {reason} · retry scheduled"));
            tokio::time::sleep(wait).await;
            timeline.mark(format_args!(
                "> Retry {} · Retry delay ended",
                self.retries - remaining
            ));
        }
    }
}

pub fn send_with_client(
    request: &Request,
    cancel: &AtomicBool,
    settings: &str,
    source: SendMode,
    signing: &str,
) -> Result<Response, String> {
    check_cancel(cancel)?;
    let (policy, transport_settings) = TransferPolicy::parse(settings)?;
    let settings = transport_settings.as_str();
    let raw_graphql = source == SendMode::RawGraphql;
    let source = if raw_graphql {
        SendMode::Interactive
    } else {
        source
    };
    let method = Method::from_bytes(request.method.trim().as_bytes())
        .map_err(|_| "Invalid HTTP method".to_string())?;
    let mut url = request_url(request)?;
    let proxy_auth = uses_proxy_auth(settings);
    let platform_requested = uses_platform_auth(signing);
    let ordered = uses_exact_headers(settings);
    if ordered && (proxy_auth || !signing.trim().is_empty()) {
        return Err("Exact header order requires direct HTTP/1.1 without challenge authentication or Signing".into());
    }
    let mut rows = Vec::new();
    let mut headers = request_headers(&request.headers, &request.auth, |spelling, name, _| {
        rows.push((spelling, name.clone()));
    })?;
    let mode = body_mode(
        request,
        headers
            .get(CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default(),
    );
    if mode == "xml" {
        validate_body_size(&request.body)?;
        roxmltree::Document::parse_with_options(
            &request.body,
            roxmltree::ParsingOptions {
                allow_dtd: false,
                nodes_limit: 250_000,
            },
        )
        .map_err(|err| format!("Invalid XML body at {}", err.pos()))?;
    }
    let digest_signing = !headers.contains_key(AUTHORIZATION)
        && signing.lines().any(|line| {
            line.split_once('=')
                .is_some_and(|(name, value)| name.trim() == "scheme" && value == "digest")
        });
    let interactive = matches!(source, SendMode::Interactive | SendMode::Schema);
    if proxy_auth
        && (!matches!(source, SendMode::Interactive | SendMode::Suite)
            || method == Method::CONNECT
            || !signing.trim().is_empty())
    {
        return Err("Proxy authentication requires Send or a confirmed suite with a replayable body. Clear Signing and use Auth for origin credentials.".into());
    }
    let proxy_digest = if proxy_auth && url.scheme() == "http" {
        Some(http_proxy::DigestRoute::parse(
            settings,
            &url,
            request,
            interactive,
        )?)
    } else {
        None
    };
    if platform_requested && !matches!(source, SendMode::Interactive | SendMode::Suite) {
        return Err("Windows authentication requires Send or a confirmed suite".into());
    }
    let platform = if proxy_auth && url.scheme() == "https" {
        if !matches!(source, SendMode::Interactive | SendMode::Suite) {
            return Err("Proxy CONNECT authentication requires Send or a confirmed suite".into());
        }
        Some(winhttp::proxy_auth(settings, &url)?)
    } else if platform_requested && !headers.contains_key(AUTHORIZATION) {
        Some((
            winhttp::Auth::parse(signing, &url)?,
            winhttp::Network::parse(settings, &url)?,
        ))
    } else {
        None
    };
    let interleaved = http_ordered::interleaved(&rows);
    let exact = if ordered {
        Some(http_ordered::Options::parse(settings, &url, cancel)?)
    } else if interleaved {
        if proxy_auth || !signing.trim().is_empty() || platform.is_some() {
            return Err("Interleaved duplicate headers cannot be preserved with this authentication route. Group duplicate headers together or select a compatible direct HTTP/1.1 route.".into());
        }
        Some(http_ordered::Options::for_interleaved(
            settings, &url, cancel,
        )?)
    } else {
        None
    };
    if policy.retries > 0
        && (proxy_auth
            || !signing.trim().is_empty()
            || exact.is_some()
            || source != SendMode::Interactive
            || method == Method::CONNECT)
    {
        return Err("Retries require interactive Send without Signing, proxy challenges, CONNECT or exact header routing".into());
    }
    if policy.limit.is_some_and(|limit| limit < MAX_BODY)
        && (exact.is_some() || platform.is_some() || digest_signing || proxy_digest.is_some())
    {
        return Err("Custom response limits require the standard HTTP route without challenge authentication".into());
    }
    if (exact.is_some() || platform_requested || platform.is_some())
        && request.headers.len() > winhttp::HEADER_LIMIT
    {
        return Err("Request headers exceed 64 KiB".into());
    }
    let (client, timeout, trace, tunnel, compression) = if let Some(route) = &proxy_digest {
        let (client, timeout, trace, tunnel) = route.client(&url, cancel, None)?;
        (client, timeout, trace, tunnel, false)
    } else if let Some(timeout) = platform
        .as_ref()
        .map(|(_, option)| option.timeout)
        .or_else(|| exact.as_ref().map(|option| option.timeout))
    {
        let encoder = Client::builder()
            .no_proxy()
            .build()
            .map_err(|error| error.without_url().to_string())?;
        (encoder, timeout, RedirectTrace::default(), None, false)
    } else {
        configured_client(
            settings,
            cancel,
            interactive,
            request,
            !signing.trim().is_empty(),
            digest_signing,
            &url,
        )?
    };

    let graphql = (mode == "graphql")
        .then(|| graphql_envelope(&request.body, !raw_graphql))
        .transpose()?;
    if method == Method::GET {
        if let Some(operation) = &graphql {
            url.query_pairs_mut()
                .extend_pairs(graphql_parameters(operation));
        }
    }

    let multipart = if mode == "multipart" {
        if headers.contains_key("content-length") || headers.contains_key("transfer-encoding") {
            return Err("Multipart body length and framing are generated automatically".into());
        }
        if exact.is_some() && headers.get_all(CONTENT_TYPE).iter().count() > 1 {
            return Err("Multipart generates one Content-Type header. Remove the duplicate Content-Type rows to preserve the other header positions.".into());
        }
        headers.remove(CONTENT_TYPE);
        Some(multipart_body(&request.body, cancel)?)
    } else {
        None
    };
    let start = Instant::now();
    let is_get = method == Method::GET;
    let mut builder = client.request(method.clone(), url).headers(headers.clone());
    if let Some((payload, content_type)) = multipart {
        builder = builder.header(CONTENT_TYPE, content_type).body(payload);
    } else if let Some(operation) = graphql {
        if !is_get {
            builder = with_content_type(builder, &headers, "application/json")
                .body(operation.to_string());
        }
    } else {
        builder = match mode {
            "none" => builder,
            "binary" => {
                let encoded = request.body.trim();
                if encoded.len() > MAX_BODY.div_ceil(3) * 4 {
                    return Err("Binary request body exceeds 20 MiB".into());
                }
                let body = STANDARD
                    .decode(encoded)
                    .map_err(|_| "Invalid Base64 request body".to_string())?;
                if body.len() > MAX_BODY {
                    return Err("Binary request body exceeds 20 MiB".into());
                }
                with_content_type(builder, &headers, "application/octet-stream").body(body)
            }
            "json" => {
                validate_body_size(&request.body)?;
                serde_json::from_str::<Value>(&request.body).map_err(|error| {
                    format!(
                        "Invalid JSON body at line {}, column {}",
                        error.line(),
                        error.column()
                    )
                })?;
                with_content_type(builder, &headers, "application/json").body(request.body.clone())
            }
            "xml" => {
                with_content_type(builder, &headers, "application/xml").body(request.body.clone())
            }
            "form" => {
                validate_body_size(&request.body)?;
                with_content_type(builder, &headers, "application/x-www-form-urlencoded")
                    .body(request.body.clone())
            }
            _ if request.body.is_empty() => builder,
            _ => {
                validate_body_size(&request.body)?;
                with_content_type(builder, &headers, "text/plain; charset=utf-8")
                    .body(request.body.clone())
            }
        };
    }
    check_cancel(cancel)?;
    let mut wire = builder.build().map_err(|e| e.without_url().to_string())?;
    let limit = policy.limit.unwrap_or(if source == SendMode::Interactive {
        crate::large_body::MAX_DOWNLOAD
    } else {
        MAX_BODY
    });
    if platform.is_some() || exact.is_some() {
        let cookies = if request.file_cookies.is_empty() {
            if interactive {
                crate::cookies::jar(&request.collection)
            } else {
                Arc::new(crate::cookies::Jar::default())
            }
        } else {
            crate::cookies::file_jar(&request.file_cookies, wire.url())?
        };
        if let Some(options) = exact {
            return options.send(wire, cookies.as_ref(), cancel, start, &rows, limit);
        }
        if let Some((auth, network)) = platform {
            return winhttp::send(
                wire,
                auth,
                network,
                cookies.as_ref(),
                cancel,
                start,
                &rows,
                limit,
            );
        }
    }
    let mut timeline = crate::timeline::Timeline::current(start);
    timeline.enabled = source == SendMode::Interactive;
    if timeline.enabled {
        trace.lock().unwrap_or_else(|e| e.into_inner()).timeline = Some(timeline.clone());
    }
    // This current-thread runtime serves only this exchange, including its connector tasks.
    let _observer = (source == SendMode::Interactive)
        .then(|| tracing::subscriber::set_default(TcpObserver(trace.clone())));
    timeline.capture(|| {
        run_exchange(cancel, start + timeout, async {
            let mut retries = String::new();
            let (response, verified_body) = if let Some(proxy) = proxy_digest {
                timeline.request(&wire);
                timeline.mark("Proxy authentication exchange");
                proxy.execute(&client, wire, cancel, timeout).await?
            } else if let Some((username, password)) = crate::signing::apply(&mut wire, signing)? {
                timeline.request(&wire);
                timeline.mark("Digest authentication exchange");
                crate::digest::execute(&client, wire, username, password, cancel, timeout).await?
            } else {
                if compression {
                    wire.headers_mut()
                        .entry("accept-encoding")
                        .or_insert(HeaderValue::from_static("gzip,deflate,br"));
                }
                timeline.request(&wire);
                let response = policy
                    .execute(
                        &client,
                        wire,
                        cancel,
                        start + timeout,
                        &mut retries,
                        &timeline,
                    )
                    .await;
                (
                    response.map_err(|error| {
                        let hops = redirect_timeline(&trace);
                        if hops.is_empty() {
                            error
                        } else {
                            format!("{error}\n{hops}")
                        }
                    })?,
                    None,
                )
            };
            if timeline.enabled {
                let status = response.status();
                let reason = status
                    .canonical_reason()
                    .filter(|reason| reason.len() <= 10);
                timeline.mark(format_args!(
                    "< {:?} {}{}{} · {}",
                    response.version(),
                    status.as_u16(),
                    if reason.is_some() { " " } else { "" },
                    reason.unwrap_or_default(),
                    crate::timeline::header_count(response.headers().len()),
                ));
                if response.headers().contains_key("set-cookie") {
                    timeline.mark("< set-cookie: [redacted]");
                }
                if verified_body.is_some() {
                    timeline.mark("Verified response body");
                }
            }
            check_cancel(cancel)?;
            let status = response.status().to_string();
            let mut network = format!(
                "{:?} · peer {} · {} ms to {}",
                response.version(),
                response
                    .remote_addr()
                    .filter(|_| tunnel.is_none())
                    .map(|v| v.to_string())
                    .or_else(|| tunnel
                        .as_ref()
                        .map(|tunnel| format!("via connect_to {}", tunnel.target)))
                    .unwrap_or_else(|| "unknown".into()),
                start.elapsed().as_millis(),
                if verified_body.is_some() {
                    "verified body"
                } else {
                    "headers"
                }
            );
            let hops = redirect_timeline(&trace);
            if !hops.is_empty() {
                network.push('\n');
                network.push_str(&hops);
            }
            network.push_str(&retries);
            let mut headers = String::new();
            for (name, value) in response.headers() {
                if !headers.is_empty() {
                    headers.push('\n');
                }
                let _ = write!(
                    headers,
                    "{name}: {}",
                    String::from_utf8_lossy(value.as_bytes())
                );
            }

            let allows_body = response_allows_body(&method, response.status().as_u16());
            let received = if let Some(verified) = verified_body {
                verified
            } else {
                let mut body = hyper::Response::<reqwest::Body>::from(response).into_body();
                read_body(&mut body, cancel, start + timeout, limit).await?
            };
            received.describe_trailers(&mut network);
            let mut bytes = received.bytes;
            timeline.mark(format_args!("< Response body · {} bytes", bytes.len()));
            if compression && allows_body {
                let encoded =
                    timeline.enabled && headers.lines().any(|h| h.starts_with("content-encoding:"));
                decode_content(&mut bytes, &mut headers, cancel, start + timeout, limit)?;
                if encoded && !headers.lines().any(|h| h.starts_with("content-encoding:")) {
                    timeline.mark(format_args!("Decoded · {} bytes", bytes.len()));
                }
            }
            let size = bytes.len();
            let (body, binary, large) = bytes.finish()?;
            let (timeline, elapsed_ms) = timeline.finish(size);
            Ok(Response {
                large,
                timeline,
                sent: String::new(),
                network,
                binary,
                status,
                headers,
                body,
                elapsed_ms,
            })
        })
    })
}

pub(crate) fn response_body(bytes: Vec<u8>) -> (String, bool) {
    match String::from_utf8(bytes) {
        Ok(text) => (text, false),
        Err(error) => {
            let bytes = error.into_bytes();
            let prefix = "Base64:\n";
            let mut body = String::with_capacity(prefix.len() + bytes.len().div_ceil(3) * 4);
            body.push_str(prefix);
            STANDARD.encode_string(bytes, &mut body);
            (body, true)
        }
    }
}

pub(crate) struct ReceivedBody {
    pub(crate) bytes: crate::large_body::Buffer,
    pub(crate) trailers: HeaderMap,
}

impl ReceivedBody {
    fn describe_trailers(&self, network: &mut String) {
        if !self.trailers.is_empty() {
            network.push_str("\nResponse trailers");
            for (name, value) in &self.trailers {
                let _ = write!(network, "\n{name}: ");
                if crate::git::sensitive_name(name.as_str())
                    || matches!(
                        name.as_str(),
                        "authentication-info" | "proxy-authentication-info"
                    )
                {
                    network.push_str("[redacted]");
                } else {
                    network.push_str(&String::from_utf8_lossy(value.as_bytes()));
                }
            }
        }
    }
}

pub(crate) async fn read_body<B: hyper::body::Body<Data = hyper::body::Bytes> + Unpin>(
    stream: &mut B,
    cancel: &AtomicBool,
    deadline: Instant,
    limit: usize,
) -> Result<ReceivedBody, String> {
    use http_body_util::BodyExt;
    let mut bytes = crate::large_body::Buffer::default();
    if let Some(size) = stream.size_hint().exact() {
        if size > limit as u64 {
            return Err(format!("Response body exceeds {limit} bytes"));
        }
        if size > MAX_BODY as u64 {
            bytes.spill()?;
        }
    }
    let mut trailers = None;
    let mut first_chunk = true;
    let timeline = crate::timeline::Timeline::active();
    while let Some(frame) = stream.frame().await {
        check_cancel(cancel)?;
        if Instant::now() >= deadline {
            return Err("HTTP request timed out".into());
        }
        let frame = frame.map_err(|_| "Incomplete HTTP response body")?;
        if trailers.is_some() {
            return Err("Unexpected HTTP frame after trailers".into());
        }
        if let Some(chunk) = frame.data_ref() {
            if first_chunk && !chunk.is_empty() {
                if let Some(timeline) = &timeline {
                    timeline.mark("< First body data");
                }
                first_chunk = false;
            }
            bytes.append(chunk, limit)?;
            if let Some(trace) = &timeline {
                trace
                    .received
                    .store(bytes.len(), std::sync::atomic::Ordering::Relaxed);
            }
        } else if let Ok(fields) = frame.into_trailers() {
            if fields
                .iter()
                .map(|(k, v)| k.as_str().len() + v.as_bytes().len() + 4)
                .sum::<usize>()
                > 64 * 1024
            {
                return Err("HTTP trailers exceed 64 KiB".into());
            }
            trailers = Some(fields);
        }
    }
    check_cancel(cancel)?;
    Ok(ReceivedBody {
        bytes,
        trailers: trailers.unwrap_or_default(),
    })
}

fn run_exchange(
    cancel: &AtomicBool,
    deadline: Instant,
    operation: impl std::future::Future<Output = Result<Response, String>>,
) -> Result<Response, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "Cannot start HTTP worker")?;
    let result = runtime.block_on(async {
        tokio::pin!(operation);
        let mut poll = tokio::time::interval(Duration::from_millis(20));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            check_cancel(cancel)?;
            if Instant::now() >= deadline {
                return Err("HTTP request timed out".into());
            }
            tokio::select! {
                biased;
                _=poll.tick()=>{},
                response=&mut operation=>{check_cancel(cancel)?;return response;}
            }
        }
    });
    runtime.shutdown_background();
    result
}

fn response_allows_body(method: &Method, status: u16) -> bool {
    method != Method::HEAD && !matches!(status, 100..=199 | 204 | 205 | 304)
}

fn decode_content(
    bytes: &mut crate::large_body::Buffer,
    headers: &mut String,
    cancel: &AtomicBool,
    deadline: Instant,
    limit: usize,
) -> Result<(), String> {
    let encodings: Vec<_> = headers
        .lines()
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-encoding")
                .then_some(value.trim())
        })
        .collect();
    if let [encoding] = encodings.as_slice() {
        let decoder: Option<Box<dyn std::io::Read>> = if encoding.eq_ignore_ascii_case("gzip") {
            Some(Box::new(flate2::read::MultiGzDecoder::new(
                std::mem::take(bytes).reader()?,
            )))
        } else if encoding.eq_ignore_ascii_case("br") {
            Some(Box::new(brotli::Decompressor::new(
                std::mem::take(bytes).reader()?,
                8192,
            )))
        } else if encoding.eq_ignore_ascii_case("deflate") {
            Some(Box::new(flate2::read::ZlibDecoder::new(
                std::mem::take(bytes).reader()?,
            )))
        } else {
            None
        };
        if let Some(mut decoder) = decoder {
            let mut decoded = crate::large_body::Buffer::default();
            let mut chunk = [0; 16 * 1024];
            loop {
                check_cancel(cancel)?;
                if Instant::now() >= deadline {
                    return Err("HTTP request timed out".into());
                }
                let count = decoder
                    .read(&mut chunk)
                    .map_err(|_| "Invalid compressed HTTP response body")?;
                check_cancel(cancel)?;
                if Instant::now() >= deadline {
                    return Err("HTTP request timed out".into());
                }
                if count == 0 {
                    break;
                }
                decoded.append(&chunk[..count], limit)?;
            }
            drop(decoder);
            *bytes = decoded;
            *headers = headers
                .lines()
                .filter(|line| {
                    line.split_once(':').is_none_or(|(name, _)| {
                        !name.eq_ignore_ascii_case("content-encoding")
                            && !name.eq_ignore_ascii_case("content-length")
                    })
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
    }
    Ok(())
}

fn configured_client(
    settings: &str,
    cancel: &AtomicBool,
    interactive: bool,
    request: &Request,
    signed: bool,
    digest_signing: bool,
    destination: &Url,
) -> Result<(Client, Duration, RedirectTrace, Option<ConnectTunnel>, bool), String> {
    let (builder, timeout, trace, tunnel, compression) = network_builder(
        settings,
        cancel,
        interactive,
        &request.collection,
        signed,
        destination,
    )?;
    let builder = if request.file_cookies.is_empty() {
        builder
    } else {
        builder.cookie_provider(crate::cookies::file_jar(
            &request.file_cookies,
            destination,
        )?)
    };
    let builder = if interactive {
        let https = destination.scheme() == "https";
        let literal = destination.domain().is_none();
        let tunneled = trace.lock().unwrap_or_else(|e| e.into_inner()).tunnel;
        let started = trace.clone();
        let ready = trace.clone();
        let layer = tower::ServiceBuilder::new()
            .map_request(move |target| {
                if literal && !tunneled {
                    connection_event(&started, "DNS skipped · IP address");
                }
                target
            })
            .map_response(move |connection| {
                if https {
                    connection_event(
                        &ready,
                        if tunneled {
                            "TLS negotiated · includes proxy negotiation"
                        } else {
                            "TLS negotiated"
                        },
                    );
                }
                connection
            })
            .into_inner();
        builder.connector_layer(layer)
    } else {
        builder
    };
    // Automatic decoding strips representation headers even on HEAD and 304.
    let client = builder
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .timeout(timeout)
        .build()
        .map_err(|error| error.without_url().to_string())?;
    Ok((
        client,
        timeout,
        trace,
        tunnel,
        compression && !digest_signing,
    ))
}

pub(crate) fn sse_client(
    settings: &str,
    cancel: &AtomicBool,
    collection: &str,
    destination: &Url,
) -> Result<(reqwest::Client, Duration, Option<ConnectTunnel>), String> {
    let (builder, timeout, _, tunnel, _) =
        network_builder(settings, cancel, true, collection, false, destination)?;
    let client = builder
        .build()
        .map_err(|error| error.without_url().to_string())?;
    Ok((client, timeout, tunnel))
}

pub(crate) fn ws_client(
    settings: &str,
    cancel: &AtomicBool,
    collection: &str,
    destination: &Url,
) -> Result<(reqwest::Client, Duration, Option<ConnectTunnel>), String> {
    if settings.lines().any(|line| {
        line.split_once('=')
            .is_some_and(|(key, value)| key.trim() == "http" && value.trim() == "2")
    }) {
        return Err("WebSocket Upgrade requires HTTP/1.1".into());
    }
    let (builder, timeout, _, tunnel, _) =
        network_builder(settings, cancel, true, collection, false, destination)?;
    let client = builder
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| error.without_url().to_string())?;
    Ok((client, timeout, tunnel))
}

struct TransportOptions<'a> {
    client: ClientBuilder,
    timeout: Duration,
    connect_timeout: Duration,
    redirects: usize,
    compression: bool,
    proxy: Option<&'a str>,
    bypass: Option<String>,
    scoped_bypass: BTreeMap<Scope, bool>,
    preference: IpPreference,
    overrides: BTreeMap<String, Vec<SocketAddr>>,
    routes: BTreeMap<Scope, Option<Scope>>,
    identities: Choices<'a>,
    ca: Option<&'a str>,
    crl: Option<&'a str>,
}
fn parse_transport<'a>(
    settings: &'a str,
    cancel: &AtomicBool,
    mut client: ClientBuilder,
    defaults: bool,
) -> Result<TransportOptions<'a>, String> {
    if settings.len() > 32 * 1024 {
        return Err("HTTP settings exceed 32 KiB".into());
    }
    let mut timeout = REQUEST_TIMEOUT;
    let mut connect_timeout = Duration::from_secs(10);
    let mut redirects = 10;
    let mut compression = true;
    let mut seen = HashSet::new();
    let mut proxy = None;
    let mut bypass = None;
    let mut scoped_bypass = BTreeMap::new();
    let mut preference = IpPreference::Auto;
    let mut overrides = BTreeMap::new();
    let mut routes = BTreeMap::new();
    let mut identities = Choices::default();
    let mut ca = None;
    let mut crl = None;
    let mut proxy_auth = None;
    let mut proxy_user = None;
    let mut proxy_password = None;
    let mut tls_min = "";
    let mut tls_max = "";
    for (index, line) in settings.lines().enumerate() {
        check_cancel(cancel)?;
        let line = line.trim_start();
        if line.trim_end().is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("HTTP setting at line {} must use key=value", index + 1))?;
        let key = key.trim();
        if identities.set(key, value)? {
            continue;
        }
        let value = value.trim();
        let unique_key = if key == "proxy_bypass" {
            "no_proxy"
        } else {
            key
        };
        if !matches!(key, "resolve" | "connect_to" | "proxy_bypass_for") && !seen.insert(unique_key)
        {
            return Err(format!("Duplicate HTTP setting at line {}", index + 1));
        }
        match key {
            "http" => {
                client = match value {
                    "1.1" => client.http1_only(),
                    "2" => client.http2_prior_knowledge(),
                    "auto" => client,
                    _ => return Err("http must be auto, 1.1 or 2".into()),
                }
            }
            "compression" => {
                client = match value {
                    "off" => {
                        compression = false;
                        client.no_gzip().no_brotli().no_deflate()
                    }
                    "on" => client,
                    _ => return Err("compression must be on or off".into()),
                }
            }
            "tls_min" | "tls_max" => {
                let version = match value {
                    "1.2" => reqwest::tls::Version::TLS_1_2,
                    "1.3" => reqwest::tls::Version::TLS_1_3,
                    _ => return Err("Expected TLS 1.2 or 1.3".into()),
                };
                client = if key == "tls_min" {
                    tls_min = value;
                    client.min_tls_version(version)
                } else {
                    tls_max = value;
                    client.max_tls_version(version)
                };
            }
            "proxy" => proxy = Some(value),
            "no_proxy" | "proxy_bypass" => bypass = Some(validate_bypass(value)?),
            "proxy_bypass_for" => {
                let (scope, enabled) = proxy_bypass_setting(value)?;
                if scoped_bypass.len() >= 32 || scoped_bypass.insert(scope, enabled).is_some() {
                    return Err("HTTP proxy_bypass_for allows up to 32 distinct origins".into());
                }
            }
            "ip" => preference = IpPreference::parse(value)?,
            "resolve" => {
                if overrides.len() >= 32 {
                    return Err("HTTP settings allow up to 32 host overrides".into());
                }
                let (hostname, addresses) = resolve_setting(value)?;
                if overrides.insert(hostname, addresses).is_some() {
                    return Err("Duplicate hostname in HTTP resolve settings".into());
                }
            }
            "connect_to" => {
                let (origin, target) = connect_to_setting(value)?;
                if routes.len() >= 32 || routes.insert(origin, target).is_some() {
                    return Err("HTTP connect_to allows up to 32 distinct origins".into());
                }
            }
            "connect_timeout_ms" => {
                connect_timeout = Duration::from_millis(
                    value
                        .parse()
                        .ok()
                        .filter(|ms| (1..=300_000).contains(ms))
                        .ok_or("connect_timeout_ms must be between 1 and 300000")?,
                );
            }
            "timeout_ms" if !value.is_empty() => {
                timeout = Duration::from_millis(
                    value
                        .parse::<u64>()
                        .ok()
                        .filter(|value| (1..=300_000).contains(value))
                        .ok_or_else(|| {
                            "timeout_ms must be an integer from 1 to 300000".to_string()
                        })?,
                );
            }
            "redirects" if !value.is_empty() => {
                redirects = match value.to_ascii_lowercase().as_str() {
                    "on" | "true" => 10,
                    "off" | "false" => 0,
                    value => value
                        .parse::<usize>()
                        .ok()
                        .filter(|value| *value <= 50)
                        .ok_or_else(|| {
                            "redirects must be on, off, or an integer from 0 to 50".to_string()
                        })?,
                };
            }

            "ca_pem" if !value.is_empty() => ca = Some(value),
            "crl_pem" if !value.is_empty() => crl = Some(value),
            "proxy_auth" if defaults => proxy_auth = Some(value),
            "proxy_username" if defaults => proxy_user = Some(value),
            "proxy_password" if defaults => proxy_password = Some(value),
            "timeout_ms" | "redirects" | "ca_pem" | "crl_pem" => {}
            _ => return Err(format!("Unknown HTTP setting at line {}", index + 1)),
        }
    }

    if tls_min == "1.3" && tls_max == "1.2" {
        return Err("Minimum TLS version exceeds maximum.".into());
    }
    if defaults {
        let endpoint = proxy
            .filter(|v| {
                !v.is_empty() && !v.eq_ignore_ascii_case("system") && !v.eq_ignore_ascii_case("off")
            })
            .map(proxy_url)
            .transpose()?;
        if proxy_auth.is_some() || proxy_user.is_some() || proxy_password.is_some() {
            if !matches!(proxy_auth, Some("digest" | "ntlm" | "negotiate")) {
                return Err("Choose proxy_auth=digest, ntlm or negotiate.".into());
            }
            if proxy_user.is_none_or(str::is_empty)
                || proxy_password.is_none()
                || endpoint.is_none_or(|url| {
                    !matches!(url.scheme(), "http" | "https")
                        || !url.username().is_empty()
                        || url.password().is_some()
                })
            {
                return Err("Set an explicit HTTP(S) proxy without embedded credentials, proxy_username and proxy_password together.".into());
            }
        }
    }
    Ok(TransportOptions {
        client,
        timeout,
        connect_timeout,
        redirects,
        compression,
        proxy,
        bypass,
        scoped_bypass,
        preference,
        overrides,
        routes,
        identities,
        ca,
        crl,
    })
}

pub(crate) fn validate_exact_overrides(source: &str) -> Result<(), String> {
    let (_, settings) = TransferPolicy::parse(source)?;
    http_ordered::Options::validate_defaults(&settings, &AtomicBool::new(false))
}

pub(crate) fn validate_session_defaults(source: &str) -> Result<(), String> {
    network_keys(source, "default")?;
    let (_, settings) = TransferPolicy::parse(source)?;
    if uses_exact_headers(&settings) {
        return http_ordered::Options::validate_defaults(&settings, &AtomicBool::new(false));
    }
    parse_transport(
        &settings,
        &AtomicBool::new(false),
        ClientBuilder::new(),
        true,
    )?;
    Ok(())
}

fn network_builder(
    settings: &str,
    cancel: &AtomicBool,
    interactive: bool,
    collection: &str,
    signed: bool,
    destination: &Url,
) -> Result<
    (
        ClientBuilder,
        Duration,
        RedirectTrace,
        Option<ConnectTunnel>,
        bool,
    ),
    String,
> {
    let client = ClientBuilder::new();
    let client = if interactive {
        client.cookie_provider(crate::cookies::jar(collection))
    } else {
        client.cookie_provider(Arc::new(crate::cookies::Jar::default()))
    };

    let TransportOptions {
        mut client,
        timeout,
        connect_timeout,
        redirects,
        compression,
        proxy,
        bypass,
        scoped_bypass,
        preference,
        overrides,
        mut routes,
        identities,
        ca,
        crl,
    } = parse_transport(settings, cancel, client, false)?;
    if let Some(value) = ca {
        let bytes = read_pem(value, "CA certificate bundle", cancel)?;
        let certs = Certificate::from_pem_bundle(&bytes)
            .map_err(|_| "Invalid CA PEM certificate bundle".to_string())?;
        if certs.is_empty() {
            return Err("CA PEM bundle contains no certificates".into());
        }
        for certificate in certs {
            client = client.add_root_certificate(certificate);
        }
    }
    if let Some(value) = crl {
        let bytes = read_pem(value, "certificate revocation list", cancel)?;
        let crls = reqwest::tls::CertificateRevocationList::from_pem_bundle(&bytes)
            .map_err(|_| "Invalid certificate revocation list PEM bundle")?;
        if crls.is_empty() || crls.len() > 32 {
            return Err("Certificate revocation list bundle must contain 1–32 lists".into());
        }
        client = client.add_crls(crls);
    }
    let identity = identities.select(destination)?;
    let route = Scope::from_url(destination).and_then(|origin| {
        routes
            .remove(&origin)
            .flatten()
            .map(|target| (origin, target))
    });
    let tunnel = if let Some((origin, target)) = route {
        if proxy.is_some_and(|value| {
            !value.is_empty() && !matches!(value.to_ascii_lowercase().as_str(), "system" | "off")
        }) {
            return Err(
                "connect_to uses a direct connection and cannot be combined with an explicit proxy"
                    .into(),
            );
        }
        if let Some(ip) = ip_address(target.host()) {
            if !preference.permits(ip) {
                return Err("connect_to target conflicts with the selected IP family".into());
            }
        }
        let candidates = overrides.get(target.host()).cloned();
        let (tunnel, route_proxy) = ConnectTunnel::start(
            origin,
            target,
            candidates,
            preference,
            timeout.min(Duration::from_secs(10)),
        )?;
        client = client.no_proxy().proxy(route_proxy);
        Some(tunnel)
    } else {
        None
    };
    if tunnel.is_none() {
        let scoped_direct = Scope::from_url(destination)
            .and_then(|scope| scoped_bypass.get(&scope).copied())
            .unwrap_or(false);
        client = configure_proxy(
            client,
            proxy,
            bypass.as_deref(),
            preference,
            destination,
            scoped_direct,
            identity.is_some(),
        )?;
        preference.check_literal(destination)?;
    }
    if let Some(identity) = identity {
        client = client.identity(identity.load(cancel)?);
    }
    let trace = Arc::new(Mutex::new(ExchangeTrace {
        tunnel: tunnel.is_some()
            || proxy.is_some_and(|v| {
                !v.is_empty() && !v.eq_ignore_ascii_case("off") && !v.eq_ignore_ascii_case("system")
            }),
        ..Default::default()
    }));
    if interactive || preference != IpPreference::Auto || !overrides.is_empty() {
        client = client.dns_resolver(Arc::new(HttpResolver {
            preference,
            overrides: Arc::new(overrides),
            trace: trace.clone(),
        }));
    }
    let hops = Arc::clone(&trace);
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        let target = attempt.url();
        let decision = if signed {
            "stopped (signed request)"
        } else if redirects == 0 {
            "stopped (redirects disabled)"
        } else if !target.username().is_empty() || target.password().is_some() {
            "stopped (credentials in destination)"
        } else if attempt
            .previous()
            .first()
            .is_some_and(|url| url.origin() != target.origin())
        {
            "stopped (different origin)"
        } else if attempt.previous().len() > redirects {
            "stopped (hop limit)"
        } else {
            "followed"
        };
        let mut hops = hops.lock().unwrap_or_else(|e| e.into_inner());
        let status = attempt.status().as_u16();
        hops.redirects.push((status, decision));
        if let Some(timeline) = &hops.timeline {
            timeline.mark(format_args!("< HTTP {status} · redirect {decision}"));
        }
        match decision {
            "followed" => attempt.follow(),
            "stopped (hop limit)" => attempt.error("too many redirects"),
            _ => attempt.stop(),
        }
    });
    let client = client
        .connect_timeout(timeout.min(connect_timeout))
        .redirect(policy);
    Ok((client, timeout, trace, tunnel, compression))
}

#[derive(Default)]
pub(crate) struct ExchangeTrace {
    tunnel: bool,
    redirects: Vec<(u16, &'static str)>,
    timeline: Option<crate::timeline::Timeline>,
}
type RedirectTrace = Arc<Mutex<ExchangeTrace>>;

fn connection_event(trace: &RedirectTrace, label: &'static str) {
    let events = trace.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(timeline) = &events.timeline {
        timeline.mark(label);
    }
}

// hyper-util exposes the successful socket boundary as a DEBUG event before rustls starts.
struct TcpObserver(RedirectTrace);
impl tracing::Subscriber for TcpObserver {
    fn enabled(&self, meta: &tracing::Metadata<'_>) -> bool {
        meta.is_event()
            && meta.target() == "hyper_util::client::legacy::connect::http"
            && *meta.level() == tracing::Level::DEBUG
    }
    fn event(&self, event: &tracing::Event<'_>) {
        if !self.enabled(event.metadata()) {
            return;
        }
        event.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                if field.name() != "message" {
                    return;
                }
                let message = format!("{value:?}");
                if message.starts_with("connecting to ") {
                    connection_event(&self.0, "Connecting TCP");
                } else if message.starts_with("connected to ") {
                    connection_event(&self.0, "TCP connected");
                }
            },
        );
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

fn redirect_timeline(trace: &RedirectTrace) -> String {
    let trace = trace
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut lines = String::new();
    for (index, (status, decision)) in trace.redirects.iter().enumerate() {
        let _ = writeln!(lines, "Redirect {} · HTTP {status} · {decision}", index + 1);
    }
    lines
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IpPreference {
    Auto,
    PreferIpv4,
    PreferIpv6,
    Ipv4,
    Ipv6,
}

impl IpPreference {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "" | "auto" => Ok(Self::Auto),
            "prefer_ipv4" => Ok(Self::PreferIpv4),
            "prefer_ipv6" => Ok(Self::PreferIpv6),
            "ipv4" => Ok(Self::Ipv4),
            "ipv6" => Ok(Self::Ipv6),
            _ => Err("ip must be auto, prefer_ipv4, prefer_ipv6, ipv4 or ipv6".into()),
        }
    }

    fn permits(self, ip: IpAddr) -> bool {
        match self {
            Self::Ipv4 => ip.is_ipv4(),
            Self::Ipv6 => ip.is_ipv6(),
            _ => true,
        }
    }

    fn check_literal(self, url: &Url) -> Result<(), String> {
        let address = match url.host() {
            Some(url::Host::Ipv4(ip)) => IpAddr::V4(ip),
            Some(url::Host::Ipv6(ip)) => IpAddr::V6(ip),
            _ => return Ok(()),
        };
        if self.permits(address) {
            Ok(())
        } else {
            Err("HTTP URL or proxy address conflicts with the selected IP family".into())
        }
    }

    fn order(self, addresses: &mut Vec<SocketAddr>) {
        addresses.retain(|address| self.permits(address.ip()));
        match self {
            Self::PreferIpv4 => addresses.sort_by_key(SocketAddr::is_ipv6),
            Self::PreferIpv6 => addresses.sort_by_key(SocketAddr::is_ipv4),
            _ => {}
        }
    }
}

struct HttpResolver {
    trace: RedirectTrace,
    preference: IpPreference,
    overrides: Arc<BTreeMap<String, Vec<SocketAddr>>>,
}

impl Resolve for HttpResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_ascii_lowercase();
        let addresses = self.overrides.get(&host).cloned();
        let preference = self.preference;
        let trace = self.trace.clone();
        Box::pin(async move {
            let mut addresses = match addresses {
                Some(addresses) => {
                    connection_event(&trace, "DNS skipped · configured address");
                    addresses
                }
                None => {
                    connection_event(&trace, "DNS lookup");
                    let result = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
                    connection_event(&trace, "DNS resolved");
                    result
                }
            };
            preference.order(&mut addresses);
            if addresses.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "No addresses match the selected HTTP IP family",
                )
                .into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

fn host_name(raw: &str) -> Option<String> {
    let url::Host::Domain(name) = url::Host::parse(raw).ok()? else {
        return None;
    };
    let labels = name.strip_suffix('.').unwrap_or(&name);
    if labels.is_empty()
        || labels.len() > 253
        || !labels.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return None;
    }
    Some(name)
}

fn ip_address(raw: &str) -> Option<IpAddr> {
    let raw = raw
        .strip_prefix('[')
        .and_then(|raw| raw.strip_suffix(']'))
        .unwrap_or(raw);
    raw.parse().ok()
}

pub(crate) fn connect_to_setting(value: &str) -> Result<(Scope, Option<Scope>), String> {
    let usage = "Use connect_to=HOST:PORT=TARGET:PORT (bracket IPv6 addresses)";
    let (source, target) = value.split_once('=').ok_or(usage)?;
    let source = Scope::parse(source).map_err(|_| usage)?;
    let target = if target.trim().is_empty() {
        None
    } else {
        Some(Scope::parse(target).map_err(|_| usage)?)
    };
    Ok((source, target))
}

pub(crate) fn proxy_bypass_setting(value: &str) -> Result<(Scope, bool), String> {
    let usage = "Use proxy_bypass_for=HOST:PORT=on or off (bracket IPv6 addresses)";
    let (origin, enabled) = value.split_once('=').ok_or(usage)?;
    let origin = Scope::parse(origin).map_err(|_| usage)?;
    match enabled.trim() {
        "on" => Ok((origin, true)),
        "off" => Ok((origin, false)),
        _ => Err(usage.into()),
    }
}

pub(crate) struct ConnectTunnel {
    runtime: Option<tokio::runtime::Runtime>,
    target: Scope,
}

impl Drop for ConnectTunnel {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl ConnectTunnel {
    fn start(
        origin: Scope,
        target: Scope,
        addresses: Option<Vec<SocketAddr>>,
        preference: IpPreference,
        timeout: Duration,
    ) -> Result<(Self, Proxy), String> {
        let error = "Could not start the local connect_to transport";
        let listener =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).map_err(|_| error)?;
        listener.set_nonblocking(true).map_err(|_| error)?;
        let local = listener.local_addr().map_err(|_| error)?;
        let access = uuid::Uuid::new_v4().simple().to_string();
        let proxy = Proxy::all(format!("socks5h://{local}"))
            .map_err(|_| error)?
            .basic_auth("insomnium", &access);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|_| error)?;
        let listener = {
            let _entered = runtime.enter();
            TcpListener::from_std(listener).map_err(|_| error)?
        };
        let destination = target.clone();
        runtime.spawn(async move {
            let permits = Arc::new(tokio::sync::Semaphore::new(4));
            while let Ok((mut socket, _)) = listener.accept().await {
                let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                    continue;
                };
                let origin = origin.clone();
                let destination = destination.clone();
                let addresses = addresses.clone();
                let access = access.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let upstream = tokio::time::timeout(timeout, async {
                        if !socks_origin(&mut socket, &origin, access.as_bytes()).await? {
                            return Ok::<_, std::io::Error>(None);
                        }
                        let mut addresses = match addresses {
                            Some(mut known) => {
                                for addr in &mut known {
                                    addr.set_port(destination.port());
                                }
                                known
                            }
                            None => {
                                let host = destination.host().trim_matches(['[', ']']);
                                tokio::net::lookup_host((host, destination.port()))
                                    .await?
                                    .collect()
                            }
                        };
                        preference.order(&mut addresses);
                        match TcpStream::connect(addresses.as_slice()).await {
                            Ok(upstream) => {
                                socket.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
                                Ok(Some(upstream))
                            }
                            Err(error) => {
                                socket.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
                                Err(error)
                            }
                        }
                    })
                    .await;
                    if let Ok(Ok(Some(mut upstream))) = upstream {
                        let _ = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await;
                    }
                });
            }
        });
        Ok((
            Self {
                runtime: Some(runtime),
                target,
            },
            proxy,
        ))
    }
}

async fn socks_origin(
    socket: &mut TcpStream,
    origin: &Scope,
    access: &[u8],
) -> std::io::Result<bool> {
    let mut bytes = [0; 255];
    if socket.read_u8().await? != 5 {
        return Ok(false);
    }
    let count = socket.read_u8().await? as usize;
    socket.read_exact(&mut bytes[..count]).await?;
    if !bytes[..count].contains(&2) {
        socket.write_all(&[5, 255]).await?;
        return Ok(false);
    }
    socket.write_all(&[5, 2]).await?;
    if socket.read_u8().await? != 1 {
        return Ok(false);
    }
    let count = socket.read_u8().await? as usize;
    socket.read_exact(&mut bytes[..count]).await?;
    let user_matches = &bytes[..count] == b"insomnium";
    let count = socket.read_u8().await? as usize;
    socket.read_exact(&mut bytes[..count]).await?;
    if !user_matches || &bytes[..count] != access {
        socket.write_all(&[1, 1]).await?;
        return Ok(false);
    }
    socket.write_all(&[1, 0]).await?;
    let mut request = [0; 4];
    socket.read_exact(&mut request).await?;
    if request[..3] != [5, 1, 0] {
        return Ok(false);
    }
    let host_matches = match request[3] {
        1 => {
            let mut ip = [0; 4];
            socket.read_exact(&mut ip).await?;
            ip_address(origin.host()) == Some(IpAddr::from(ip))
        }
        3 => {
            let count = socket.read_u8().await? as usize;
            socket.read_exact(&mut bytes[..count]).await?;
            origin
                .host()
                .as_bytes()
                .eq_ignore_ascii_case(&bytes[..count])
        }
        4 => {
            let mut ip = [0; 16];
            socket.read_exact(&mut ip).await?;
            ip_address(origin.host()) == Some(IpAddr::from(ip))
        }
        _ => return Ok(false),
    };
    let matched = socket.read_u16().await? == origin.port() && host_matches;
    if !matched {
        socket.write_all(&[5, 2, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    }
    Ok(matched)
}

pub(crate) fn resolve_setting(value: &str) -> Result<(String, Vec<SocketAddr>), String> {
    let (host, addresses) = value
        .split_once('=')
        .ok_or("Use resolve=hostname=IP[,IP] for HTTP address overrides")?;
    let host = host_name(host.trim()).ok_or("HTTP resolve requires a valid DNS hostname")?;
    let mut result = Vec::new();
    for raw in addresses.split(',') {
        if result.len() >= 16 {
            return Err("HTTP resolve allows up to 16 addresses per hostname".into());
        }
        let ip =
            ip_address(raw.trim()).ok_or("HTTP resolve values must be IPv4 or IPv6 addresses")?;
        let address = SocketAddr::new(ip, 0);
        if result.contains(&address) {
            return Err("Duplicate IP address in HTTP resolve setting".into());
        }
        result.push(address);
    }
    Ok((host, result))
}

pub(crate) fn validate_bypass(list: &str) -> Result<String, String> {
    let mut normalized = Vec::new();
    if list.is_empty() {
        return Ok(String::new());
    }
    for raw in list.split(',') {
        if normalized.len() >= 128 {
            return Err("HTTP no_proxy allows up to 128 entries".into());
        }
        let entry = raw.trim();
        let parsed = if entry == "*" {
            entry.to_owned()
        } else if let Some((address, prefix)) = entry.split_once('/') {
            let ip = ip_address(address).ok_or("HTTP no_proxy requires a valid IP before /")?;
            let maximum = if ip.is_ipv4() { 32 } else { 128 };
            let prefix = prefix
                .parse::<u8>()
                .ok()
                .filter(|value| *value <= maximum)
                .ok_or("Invalid CIDR prefix in HTTP no_proxy")?;
            format!("{ip}/{prefix}")
        } else if let Some(address) = ip_address(entry) {
            address.to_string()
        } else {
            let domain = entry.strip_prefix('.').unwrap_or(entry);
            let domain = host_name(domain)
                .ok_or("HTTP no_proxy requires a valid hostname, IP, CIDR, or *")?;
            domain.strip_suffix('.').unwrap_or(&domain).to_owned()
        };
        normalized.push(parsed);
    }
    Ok(normalized.join(","))
}

pub(crate) fn bypass_matches(list: &str, host: &str) -> bool {
    let ip = ip_address(host);
    let host = host.strip_suffix('.').unwrap_or(host);
    list.split(',').map(str::trim).any(|entry| {
        if entry == "*" {
            return true;
        }
        if let Some(ip) = ip {
            let Some((network, prefix)) = entry.split_once('/') else {
                return ip_address(entry) == Some(ip);
            };
            let Ok(prefix) = prefix.parse::<u32>() else {
                return false;
            };
            return match (ip, ip_address(network)) {
                (IpAddr::V4(ip), Some(IpAddr::V4(network))) if prefix <= 32 => {
                    prefix == 0 || (u32::from(ip) ^ u32::from(network)) >> (32 - prefix) == 0
                }
                (IpAddr::V6(ip), Some(IpAddr::V6(network))) if prefix <= 128 => {
                    prefix == 0 || (u128::from(ip) ^ u128::from(network)) >> (128 - prefix) == 0
                }
                _ => false,
            };
        }
        let domain = entry.strip_prefix('.').unwrap_or(entry);
        let domain = domain
            .strip_suffix('.')
            .unwrap_or(domain)
            .to_ascii_lowercase();
        !domain.is_empty()
            && (host == domain
                || host
                    .strip_suffix(&domain)
                    .is_some_and(|prefix| prefix.ends_with('.')))
    })
}

fn configure_proxy(
    client: ClientBuilder,
    proxy: Option<&str>,
    bypass: Option<&str>,
    preference: IpPreference,
    destination: &Url,
    scoped_direct: bool,
    identity: bool,
) -> Result<ClientBuilder, String> {
    if scoped_direct || proxy.is_some_and(|value| value.eq_ignore_ascii_case("off")) {
        return Ok(client.no_proxy());
    }
    let explicit = proxy.filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("system"));
    let from_env = bypass
        .is_none()
        .then(|| env_value("NO_PROXY", "no_proxy"))
        .flatten();
    if bypass.or(from_env.as_deref()).is_some_and(|list| {
        destination
            .host_str()
            .is_some_and(|host| bypass_matches(list, host))
    }) {
        return Ok(client.no_proxy());
    }
    if !identity && explicit.is_none() && bypass.is_none() {
        return Ok(client);
    }
    let from_env = || {
        if destination.scheme() == "https" {
            env_value("HTTPS_PROXY", "https_proxy").or_else(|| env_value("ALL_PROXY", "all_proxy"))
        } else if env::var_os("REQUEST_METHOD").is_none() {
            env_value("HTTP_PROXY", "http_proxy").or_else(|| env_value("ALL_PROXY", "all_proxy"))
        } else {
            None
        }
    };
    let proxy = explicit.map(str::to_owned).or_else(from_env);
    let client = client.no_proxy();
    let Some(proxy) = proxy else {
        return Ok(client);
    };
    let url = proxy_url(&proxy)?;
    // An origin identity would also be available to the TLS connection to an HTTPS proxy.
    if identity && url.scheme() == "https" {
        return Err("Client identities cannot be used through an HTTPS proxy; bypass the destination or select a direct connection".into());
    }
    preference.check_literal(&url)?;
    let route = if destination.scheme() == "https" {
        Proxy::https(url)
    } else {
        Proxy::http(url)
    };
    Ok(client.proxy(route.map_err(|_| "Invalid proxy route")?))
}

fn env_value(primary: &str, alternate: &str) -> Option<String> {
    env::var(primary)
        .or_else(|_| env::var(alternate))
        .ok()
        .filter(|value| !value.trim().is_empty())
}

pub(crate) fn proxy_url(value: &str) -> Result<Url, String> {
    let url = if value.contains("://") {
        Url::parse(value.trim())
    } else {
        Url::parse(&format!("http://{}", value.trim()))
    };
    let url = url
        .ok()
        .filter(|url| {
            matches!(
                url.scheme(),
                "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h"
            ) && url.host_str().is_some()
                && matches!(url.path(), "" | "/")
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or("Proxy must be an HTTP, HTTPS, SOCKS4, SOCKS4a or SOCKS5 URL with a host")?;
    if matches!(url.scheme(), "socks4" | "socks4a")
        && (!url.username().is_empty() || url.password().is_some())
    {
        return Err("SOCKS4 and SOCKS4a proxy credentials are unsupported".into());
    }
    Ok(url)
}

pub(crate) fn read_pem(path: &str, label: &str, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    const PEM_LIMIT: u64 = 1024 * 1024;
    check_cancel(cancel)?;
    let failure = |error: std::io::Error| format!("Could not read {label} PEM ({})", error.kind());
    let path = std::path::absolute(path).map_err(failure)?;
    crate::files::validate_path(&path)
        .map_err(|_| format!("Choose a valid local {label} PEM file"))?;
    if !crate::files::local_drive(&path) {
        return Err(format!("{label} PEM must be on local media"));
    }
    let ancestors: Vec<_> = path.ancestors().collect();
    for ancestor in ancestors.into_iter().rev() {
        check_cancel(cancel)?;
        let metadata = fs::symlink_metadata(ancestor).map_err(failure)?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(format!("{label} PEM cannot use a linked file or directory"));
        }
        if ancestor == path && (!metadata.is_file() || metadata.len() > PEM_LIMIT) {
            return Err(format!("{label} PEM must be a regular file of up to 1 MiB"));
        }
    }
    check_cancel(cancel)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(&path)
        .map_err(failure)?;
    check_cancel(cancel)?;
    let metadata = file.metadata().map_err(failure)?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(format!("{label} PEM cannot use a linked file"));
    }
    if !metadata.is_file() || metadata.len() > PEM_LIMIT {
        return Err(format!("{label} PEM must be a regular file of up to 1 MiB"));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    let mut file = file.take(PEM_LIMIT + 1);
    let mut chunk = [0; 64 * 1024];
    loop {
        check_cancel(cancel)?;
        let count = file.read(&mut chunk).map_err(failure)?;
        check_cancel(cancel)?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    if bytes.len() as u64 > PEM_LIMIT {
        return Err(format!("{label} PEM exceeds 1 MiB"));
    }
    Ok(bytes)
}
fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Request cancelled".into());
    }
    Ok(())
}

fn request_headers<'a>(
    lines: &'a str,
    auth: &str,
    on_row: impl FnMut(&'a str, &HeaderName, &HeaderValue),
) -> Result<HeaderMap, String> {
    let mut headers = parse_headers(lines, on_row)?;
    if !auth.trim().is_empty() && !headers.contains_key(AUTHORIZATION) {
        let mut value = HeaderValue::from_str(auth.trim())
            .map_err(|_| "Invalid Authorization value".to_string())?;
        value.set_sensitive(true);
        headers
            .try_insert(AUTHORIZATION, value)
            .map_err(|_| "Too many request headers")?;
    }
    Ok(headers)
}

fn parse_headers<'a>(
    lines: &'a str,
    mut on_row: impl FnMut(&'a str, &HeaderName, &HeaderValue),
) -> Result<HeaderMap, String> {
    let mut headers = HeaderMap::new();
    for (index, line) in lines.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let invalid = || format!("Invalid request header at line {}", index + 1);
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        let spelling = name.trim();
        let name = HeaderName::from_bytes(spelling.as_bytes()).map_err(|_| invalid())?;
        if name.as_str() == "proxy-authorization" {
            return Err("Configure proxy credentials in Network".into());
        }
        let mut value = HeaderValue::from_str(value.trim()).map_err(|_| invalid())?;
        if name == AUTHORIZATION || name.as_str() == "cookie" {
            value.set_sensitive(true);
        }
        on_row(spelling, &name, &value);
        headers
            .try_append(name, value)
            .map_err(|_| "Too many request headers")?;
    }
    Ok(headers)
}

fn with_content_type(
    builder: RequestBuilder,
    headers: &HeaderMap,
    value: &'static str,
) -> RequestBuilder {
    if headers.contains_key(CONTENT_TYPE) {
        return builder;
    }
    builder.header(CONTENT_TYPE, value)
}

pub(crate) fn editor_mode(request: &Request) -> &'static str {
    let mime = request
        .headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value)
        .unwrap_or_default();
    body_mode(request, mime)
}

fn body_mode(request: &Request, mime: &str) -> &'static str {
    if request.kind.eq_ignore_ascii_case("graphql") {
        return "graphql";
    }
    match request.body_mode.trim().to_ascii_lowercase().as_str() {
        "none" => return "none",
        "text" | "raw" => return "text",
        "json" => return "json",
        "xml" => return "xml",
        "form" | "urlencoded" => return "form",
        "multipart" => return "multipart",
        "binary" => return "binary",
        "graphql" => return "graphql",
        _ => {}
    }
    match mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "application/json" => "json",
        "application/x-www-form-urlencoded" => "form",
        "multipart/form-data" => "multipart",
        "application/octet-stream" => "binary",
        mime if mime.ends_with("+json") => "json",
        _ => "text",
    }
}

fn validate_body_size(body: &str) -> Result<(), String> {
    if body.len() > MAX_BODY {
        return Err("Request body exceeds 20 MiB".into());
    }
    Ok(())
}

pub(crate) fn graphql_parameters(
    operation: &Value,
) -> impl Iterator<Item = (&'static str, String)> + '_ {
    ["query", "operationName", "variables", "extensions"]
        .into_iter()
        .filter_map(|name| {
            let value = operation.get(name).filter(|value| !value.is_null())?;
            Some((
                name,
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned),
            ))
        })
}

pub(crate) fn graphql_envelope(body: &str, validate: bool) -> Result<Value, String> {
    validate_body_size(body)?;
    let body = body.trim();
    if body.is_empty() {
        return Err("GraphQL operation is empty".into());
    }
    let operation = match serde_json::from_str::<Value>(body) {
        Ok(object @ Value::Object(_)) => object,
        _ => json!({ "query": body }),
    };
    crate::graphql::validate_operation(&operation, validate)?;
    Ok(operation)
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MultipartPart {
    pub(crate) name: String,
    pub(crate) value: String,
    pub(crate) filename: Option<String>,
    pub(crate) mime: Option<String>,
    #[serde(default)]
    pub(crate) base64: bool,
    #[serde(default)]
    pub(crate) headers: String,
    pub(crate) encoder: Option<String>,
    #[serde(default)]
    pub(crate) disabled: bool,
}

pub(crate) fn enabled_multipart_parts(body: &str) -> Result<Vec<MultipartPart>, String> {
    fn disabled_only<'de, D: serde::Deserializer<'de>>(de: D) -> Result<(), D::Error> {
        if <bool as serde::Deserialize>::deserialize(de)? {
            Ok(())
        } else {
            Err(serde::de::Error::custom("Multipart row is enabled"))
        }
    }
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Row {
        Disabled {
            #[serde(rename = "disabled", deserialize_with = "disabled_only")]
            _disabled: (),
        },
        Enabled(MultipartPart),
    }
    struct Rows;

    impl<'de> serde::de::Visitor<'de> for Rows {
        type Value = (usize, Vec<MultipartPart>);

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an array of up to 256 multipart parts")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut parts = Vec::new();
            for count in 0..256 {
                match seq.next_element::<Row>()? {
                    Some(Row::Enabled(part)) if !part.disabled => parts.push(part),
                    Some(_) => {}
                    None => return Ok((count, parts)),
                }
            }
            if seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                return Err(serde::de::Error::custom(
                    "Expected at most 256 multipart parts",
                ));
            }
            Ok((256, parts))
        }
    }

    if body.len() > 64 * 1024 * 1024 {
        return Err("Multipart source exceeds 64 MiB".into());
    }
    let mut parser = serde_json::Deserializer::from_str(body);
    let invalid = |error: serde_json::Error| {
        format!(
            "Invalid multipart array at line {} (expected up to 256 parts)",
            error.line()
        )
    };
    let (count, parts) =
        serde::de::Deserializer::deserialize_seq(&mut parser, Rows).map_err(invalid)?;
    parser.end().map_err(invalid)?;
    if count == 0 {
        return Err("Expected 1–256 multipart parts".into());
    }
    if parts.is_empty() {
        return Err("Enable at least one multipart part".into());
    }
    Ok(parts)
}

pub(crate) fn multipart_bytes(body: &str) -> Result<(Vec<u8>, String), String> {
    multipart_body(body, &AtomicBool::new(false))
}

fn multipart_body(body: &str, cancel: &AtomicBool) -> Result<(Vec<u8>, String), String> {
    let boundary = format!("insomnium-{}", uuid::Uuid::new_v4().simple());
    let mut output = Vec::new();
    let mut append =
        |name: &str, filename: Option<&str>, headers: &[u8], data: &[u8]| -> Result<(), String> {
            let escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
            let mut line = format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"",
                escape(name)
            );
            if let Some(filename) = filename {
                let _ = write!(line, "; filename=\"{}\"", escape(filename));
            }
            for chunk in [line.as_bytes(), b"\r\n", headers, b"\r\n", data, b"\r\n"] {
                if chunk.len() > MAX_BODY - output.len() {
                    return Err("Serialized multipart body exceeds 20 MiB".into());
                }
                output.extend_from_slice(chunk);
            }
            Ok(())
        };
    if body.trim_start().starts_with('[') {
        let parts = enabled_multipart_parts(body)?;
        let mut total = 0;
        for p in parts {
            check_cancel(cancel)?;
            if p.name.is_empty()
                || p.name.chars().any(char::is_control)
                || p.filename
                    .as_deref()
                    .is_some_and(|f| f.contains(['/', '\\']) || f.chars().any(char::is_control))
            {
                return Err("Invalid multipart field name or filename".into());
            }
            let bytes = if p.base64 {
                if p.value.len() > (MAX_BODY - total).div_ceil(3) * 4 {
                    return Err("Multipart payload exceeds 20 MiB".into());
                }
                STANDARD
                    .decode(&p.value)
                    .map_err(|_| "Invalid Base64 part")?
            } else {
                p.value.into_bytes()
            };
            if p.headers.len()
                + p.name.len()
                + p.filename.as_ref().map_or(0, String::len)
                + p.mime.as_ref().map_or(0, String::len)
                > MAX_BODY - total
            {
                return Err("Multipart payload exceeds 20 MiB".into());
            }
            let mut fields = Vec::new();
            if let Some(mime) = &p.mime {
                if mime.chars().any(char::is_control)
                    || multipart::Part::bytes(Vec::new()).mime_str(mime).is_err()
                {
                    return Err("Invalid multipart MIME type".into());
                }
                fields.extend_from_slice(format!("Content-Type: {mime}\r\n").as_bytes());
            }
            let headers = parse_headers(&p.headers, |name, _, value| {
                fields.extend_from_slice(name.as_bytes());
                fields.extend_from_slice(b": ");
                fields.extend_from_slice(value.as_bytes());
                fields.extend_from_slice(b"\r\n");
            })?;
            if [
                "content-disposition",
                "content-length",
                "transfer-encoding",
                "trailer",
            ]
            .iter()
            .any(|name| headers.contains_key(*name))
            {
                return Err("Multipart framing headers are generated automatically".into());
            }
            if headers.get_all(CONTENT_TYPE).iter().count() > 1
                || (p.mime.is_some() && headers.contains_key(CONTENT_TYPE))
            {
                return Err("Multipart part has multiple Content-Type values".into());
            }
            let transfer = HeaderName::from_static("content-transfer-encoding");
            if headers.get_all(&transfer).iter().count() > 1 {
                return Err("Multipart part has multiple Content-Transfer-Encoding values".into());
            }
            let bytes = if let Some(encoder) = p.encoder {
                if headers.contains_key(&transfer) {
                    return Err(
                        "Specify either a multipart encoder or a Content-Transfer-Encoding header"
                            .into(),
                    );
                }
                let (bytes, encoding) = encode_part(bytes, &encoder, MAX_BODY - total, cancel)?;
                fields.extend_from_slice(
                    format!("Content-Transfer-Encoding: {encoding}\r\n").as_bytes(),
                );
                bytes
            } else {
                bytes
            };
            total += bytes.len();
            append(&p.name, p.filename.as_deref(), &fields, &bytes)?;
        }
    } else {
        validate_body_size(body)?;
        let mut count = 0;
        for (index, line) in body.lines().enumerate() {
            check_cancel(cancel)?;
            if line.trim().is_empty() {
                continue;
            }
            let (name, value) = line
                .split_once('=')
                .filter(|(name, _)| !name.trim().is_empty())
                .ok_or_else(|| {
                    format!("Multipart field at line {} requires name=value", index + 1)
                })?;
            let name = name.trim().to_owned();
            if name.chars().any(char::is_control) {
                return Err(format!(
                    "Invalid multipart field name at line {}",
                    index + 1
                ));
            }
            count += 1;
            if count > 256 {
                return Err("Expected 1–256 multipart parts".into());
            }
            append(&name, None, &[], value.as_bytes())?;
        }
        if count == 0 {
            return Err("Expected 1–256 multipart parts".into());
        }
    }
    let end = format!("--{boundary}--\r\n");
    if end.len() > MAX_BODY - output.len() {
        return Err("Serialized multipart body exceeds 20 MiB".into());
    }
    output.extend_from_slice(end.as_bytes());
    Ok((output, format!("multipart/form-data; boundary={boundary}")))
}

fn encode_part(
    bytes: Vec<u8>,
    encoder: &str,
    remaining: usize,
    cancel: &AtomicBool,
) -> Result<(Vec<u8>, &'static str), String> {
    let limit = || "Multipart payload exceeds 20 MiB".to_string();
    match encoder.trim().to_ascii_lowercase().as_str() {
        "binary" => Ok((bytes, "binary")),
        "8bit" => Ok((bytes, "8bit")),
        "7bit" if bytes.is_ascii() => Ok((bytes, "7bit")),
        "7bit" => Err("Multipart 7bit encoder requires ASCII bytes".into()),
        "base64" => {
            let len = bytes.len().div_ceil(3) * 4 + bytes.len().div_ceil(57).saturating_sub(1) * 2;
            if len > remaining {
                return Err(limit());
            }
            let mut encoded = Vec::with_capacity(len);
            for (index, chunk) in bytes.chunks(57).enumerate() {
                if index % 1024 == 0 {
                    check_cancel(cancel)?;
                }
                if index != 0 {
                    encoded.extend_from_slice(b"\r\n");
                }
                let mut line = [0; 76];
                let size = STANDARD
                    .encode_slice(chunk, &mut line)
                    .map_err(|_| "Unable to encode multipart Base64")?;
                encoded.extend_from_slice(&line[..size]);
            }
            Ok((encoded, "base64"))
        }
        "quoted-printable" => {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            let mut encoded = Vec::new();
            let mut column = 0;
            for (index, &byte) in bytes.iter().enumerate() {
                if index % 4096 == 0 {
                    check_cancel(cancel)?;
                }
                let literal = matches!(byte, b'!'..=b'<' | b'>'..=b'~');
                let width = if literal { 1 } else { 3 };
                let wrap = column + width > 75;
                if encoded.len() + width + if wrap { 3 } else { 0 } > remaining {
                    return Err(limit());
                }
                if wrap {
                    encoded.extend_from_slice(b"=\r\n");
                    column = 0;
                }
                if literal {
                    encoded.push(byte);
                } else {
                    encoded.extend_from_slice(&[
                        b'=',
                        HEX[(byte >> 4) as usize],
                        HEX[(byte & 15) as usize],
                    ]);
                }
                column += width;
            }
            Ok((encoded, "quoted-printable"))
        }
        _ => Err(
            "Unsupported multipart encoder. Use binary, 7bit, 8bit, base64, or quoted-printable."
                .into(),
        ),
    }
}

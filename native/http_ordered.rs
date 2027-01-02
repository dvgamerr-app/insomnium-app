use super::{
    IpPreference, MAX_BODY, REQUEST_TIMEOUT, check_cancel, network_keys, resolve_setting, tls,
};
use crate::model::Response;
use http_body_util::Full;
use hyper::{body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use reqwest::{
    Method, Request, Url,
    cookie::CookieStore,
    header::{ACCEPT_ENCODING, COOKIE, HOST, HeaderName, HeaderValue, SET_COOKIE},
};
use std::{
    cell::Cell,
    fmt::Write as _,
    net::SocketAddr,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use url::Position;

#[path = "ordered_rows.rs"]
mod ordered_rows;
type Rows<'a> = &'a [(&'a str, HeaderName)];
pub(super) use ordered_rows::interleaved;

pub(super) struct Options<'a> {
    pub timeout: Duration,
    compression: bool,
    automatic: bool,
    tls: tls::Settings<'a>,
    preference: IpPreference,
    addresses: Option<Vec<SocketAddr>>,
}

impl<'a> Options<'a> {
    pub fn parse(settings: &'a str, url: &Url, cancel: &'a AtomicBool) -> Result<Self, String> {
        Self::parse_route(settings, Some(url), cancel, false)
    }

    pub fn for_interleaved(
        settings: &'a str,
        url: &Url,
        cancel: &'a AtomicBool,
    ) -> Result<Self, String> {
        Self::parse_route(settings, Some(url), cancel, true).map_err(|error| {
            format!("Interleaved duplicate headers cannot be preserved: {error}. Group duplicate headers together or configure a compatible direct HTTP/1.1 route.")
        })
    }

    pub(super) fn validate_defaults(
        settings: &'a str,
        cancel: &'a AtomicBool,
    ) -> Result<(), String> {
        Self::parse_route(settings, None, cancel, false).map(|_| ())
    }

    fn parse_route(
        settings: &'a str,
        url: Option<&Url>,
        cancel: &'a AtomicBool,
        automatic: bool,
    ) -> Result<Self, String> {
        if settings.len() > 32768
            || url.is_some_and(|url| {
                !matches!(url.scheme(), "http" | "https")
                    || url.host().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
            })
        {
            return Err("Invalid HTTP(S) destination or oversized Network settings".into());
        }
        network_keys(settings, "request")?;
        let mut result = Self {
            timeout: REQUEST_TIMEOUT,
            compression: true,
            automatic,
            tls: tls::Settings::new(cancel),
            preference: IpPreference::Auto,
            addresses: None,
        };
        let (mut exact, mut direct, mut no_redirect) = (false, false, false);
        let mut http1 = false;
        let mut resolutions = 0;
        for line in settings
            .lines()
            .map(str::trim_start)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            let (key, value) = line
                .split_once('=')
                .ok_or("Expected key=value in Network")?;
            let key = key.trim();
            if result.tls.set(key, value)? {
                continue;
            }
            match (key, value.trim()) {
                ("proxy", v) if v == "off" || (automatic && v.eq_ignore_ascii_case("off")) => {
                    direct = true;
                }
                ("redirects", v)
                    if v == "off"
                        || v == "0"
                        || (automatic
                            && (v.eq_ignore_ascii_case("off")
                                || v.eq_ignore_ascii_case("false")
                                || v.parse::<usize>() == Ok(0))) =>
                {
                    no_redirect = true;
                }
                ("header_order", "exact") => exact = true,
                ("http", "auto") => {}
                ("http", "1.1") => http1 = true,
                ("ip", value) => result.preference = IpPreference::parse(value)?,
                ("resolve", value) => {
                    resolutions += 1;
                    if resolutions > 32 {
                        return Err("HTTP settings allow up to 32 host overrides".into());
                    }
                    let (hostname, addresses) = resolve_setting(value)?;
                    if url.and_then(Url::host_str).is_some_and(|host| {
                        host.trim_end_matches('.')
                            .eq_ignore_ascii_case(hostname.trim_end_matches('.'))
                    }) {
                        if result.addresses.is_some() {
                            return Err("Conflicting HTTP resolve settings for the URL host".into());
                        }
                        result.addresses = Some(addresses);
                    }
                }
                ("compression", v @ ("on" | "off")) => result.compression = v == "on",
                ("timeout_ms", v) => {
                    result.timeout = Duration::from_millis(
                        v.parse()
                            .ok()
                            .filter(|v| (1..=300000).contains(v))
                            .ok_or("Expected timeout_ms from 1 to 300000")?,
                    )
                }
                _ => return Err("Unsupported Network setting for exact HTTP/1.1 headers".into()),
            }
        }
        if automatic
            && (!direct
                || !no_redirect
                || (!http1 && url.is_some_and(|url| url.scheme() == "https")))
        {
            return Err("set proxy=off and redirects=off, and use http=1.1 for HTTPS".into());
        }
        if !automatic && (!exact || !direct || !no_redirect) {
            return Err(
                "Exact header ordering requires header_order=exact, proxy=off and redirects=off"
                    .into(),
            );
        }
        result.tls.validate()?;
        if let Some(url) = url {
            result.preference.check_literal(url)?;
        }
        if let Some(addresses) = &mut result.addresses {
            result.preference.order(addresses);
            if addresses.is_empty() {
                return Err("Pinned HTTP addresses conflict with the selected IP family".into());
            }
        }
        Ok(result)
    }
    pub fn send(
        &self,
        wire: Request,
        jar: &dyn CookieStore,
        cancel: &AtomicBool,
        start: Instant,
        rows: Rows<'_>,
        limit: usize,
    ) -> Result<Response, String> {
        let deadline = start + self.timeout;
        crate::timeline::Timeline::current(start).capture(|| {
            super::run_exchange(
                cancel,
                deadline,
                self.exchange(wire, jar, cancel, start, deadline, rows, limit),
            )
        })
    }

    async fn exchange(
        &self,
        wire: Request,
        jar: &dyn CookieStore,
        cancel: &AtomicBool,
        start: Instant,
        deadline: Instant,
        rows: Rows<'_>,
        limit: usize,
    ) -> Result<Response, String> {
        let timeline = crate::timeline::Timeline::current(start);
        let url = wire.url();
        if wire.method() == Method::CONNECT
            || [
                "connection",
                "proxy-authorization",
                "proxy-connection",
                "content-length",
                "transfer-encoding",
                "upgrade",
                "trailer",
                "expect",
            ]
            .iter()
            .any(|k| wire.headers().contains_key(*k))
        {
            return Err("Exact HTTP/1.1 requires an origin request without connection or framing overrides. Remove the overrides or group duplicate headers together when exact ordering is unnecessary.".into());
        }
        let authority = &url[Position::BeforeHost..Position::AfterPort];
        let mut supplied_host = wire.headers().get_all(HOST).iter();
        let host = supplied_host.next();
        if supplied_host.next().is_some()
            || host
                .is_some_and(|value| !value.as_bytes().eq_ignore_ascii_case(authority.as_bytes()))
        {
            return Err("Exact HTTP/1.1 allows only one Host header matching the URL authority. Remove conflicting Host rows or use the URL authority.".into());
        }
        let body = wire
            .body()
            .map(|b| b.as_bytes().ok_or("Expected an in-memory body"))
            .transpose()?
            .unwrap_or_default();
        if body.len() > MAX_BODY {
            return Err("HTTP body exceeds 20 MiB".into());
        }
        let mut request = hyper::Request::builder()
            .method(wire.method())
            .uri(&url[Position::BeforePath..Position::AfterQuery])
            .body(Full::new(Bytes::copy_from_slice(body)))
            .map_err(|_| "Invalid HTTP/1.1 target")?;
        let headers = request.headers_mut();
        *headers = wire.headers().clone();
        if host.is_none() {
            headers.insert(
                HOST,
                HeaderValue::from_str(authority).map_err(|_| "Invalid HTTP authority")?,
            );
        }
        if !headers.contains_key(COOKIE)
            && let Some(cookie) = jar.cookies(url)
        {
            headers.insert(COOKIE, cookie);
        }
        if self.compression && !headers.contains_key(ACCEPT_ENCODING) {
            let encoding = if self.automatic {
                "gzip,deflate,br"
            } else {
                "gzip, deflate"
            };
            headers.insert(ACCEPT_ENCODING, HeaderValue::from_static(encoding));
        }
        let tls = self.tls.for_endpoint(url)?;
        check_cancel(cancel)?;
        let host = url
            .host_str()
            .ok_or("Missing HTTP host")?
            .trim_matches(['[', ']']);
        let port = url
            .port_or_known_default()
            .filter(|v| *v != 0)
            .ok_or("Missing HTTP port")?;
        let addresses = if let Some(pinned) = &self.addresses {
            timeline.mark("Using configured addresses");
            pinned
                .iter()
                .map(|address| SocketAddr::new(address.ip(), port))
                .collect::<Vec<_>>()
        } else if let Ok(ip) = host.parse() {
            self.preference.check_literal(url)?;
            timeline.mark("DNS skipped · IP address");
            vec![SocketAddr::new(ip, port)]
        } else {
            timeline.mark("DNS lookup");
            let mut addresses = tokio::net::lookup_host((host, port))
                .await
                .map_err(|error| format!("HTTP address lookup failed ({})", error.kind()))?
                .collect();
            self.preference.order(&mut addresses);
            if addresses.is_empty() {
                return Err("No addresses match the selected HTTP IP family".into());
            }
            timeline.mark(format_args!("DNS resolved · {} addresses", addresses.len()));
            addresses
        };
        check_cancel(cancel)?;
        timeline.mark("Connecting TCP");
        let socket = TcpStream::connect(addresses.as_slice())
            .await
            .map_err(|e| format!("HTTP connection failed ({})", e.kind()))?;
        timeline.mark("TCP connected");
        let peer = socket
            .peer_addr()
            .map_err(|_| "Missing HTTP peer address")?;
        let mut stream: Box<dyn Transport> = if let Some(mut tls) = tls {
            Arc::make_mut(&mut tls.config).alpn_protocols = vec![b"http/1.1".to_vec()];
            timeline.mark("Negotiating TLS");
            let stream = tokio_rustls::TlsConnector::from(tls.config)
                .connect(tls.name, socket)
                .await
                .map_err(|_| "HTTP/1.1 TLS negotiation or certificate validation failed")?;
            timeline.mark("TLS negotiated");
            Box::new(stream)
        } else {
            Box::new(socket)
        };
        let (client, mut bridge) = tokio::io::duplex(32768);
        let (mut sender, connection) = http1::Builder::new()
            .max_buf_size(65536)
            .handshake(TokioIo::new(client))
            .await
            .map_err(|_| "HTTP/1.1 handshake failed")?;
        let unclean_eof = Cell::new(false);
        let receive = async {
            timeline.request(&wire);
            let mut response = sender
                .send_request(request)
                .await
                .map_err(|_| "HTTP/1.1 request or response failed")?;
            let first = start.elapsed().as_millis();
            timeline.mark(format_args!(
                "< {:?} {} · headers",
                response.version(),
                response.status().as_u16(),
            ));
            let allows_body =
                super::response_allows_body(wire.method(), response.status().as_u16());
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
            let received = super::read_body(response.body_mut(), cancel, deadline, limit).await?;
            timeline.mark(format_args!(
                "< Body received ({} bytes)",
                received.bytes.len()
            ));
            let mut network = format!(
                "{:?} · peer {peer} · {first} ms to headers",
                response.version()
            );
            received.describe_trailers(&mut network);
            let mut bytes = received.bytes;
            // Hyper verifies fixed lengths and complete chunks. EOF-delimited bodies need a clean close.
            if unclean_eof.get()
                && allows_body
                && !response.headers().contains_key("content-length")
                && !response
                    .headers()
                    .get("transfer-encoding")
                    .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"chunked"))
            {
                return Err("Incomplete close-delimited HTTP response".into());
            }
            if self.compression && allows_body {
                super::decode_content(&mut bytes, &mut headers, cancel, deadline, limit)?;
            }
            check_cancel(cancel)?;
            if Instant::now() >= deadline {
                return Err("HTTP request timed out".into());
            }
            jar.set_cookies(&mut response.headers().get_all(SET_COOKIE).iter(), url);
            let body_len = bytes.len();
            let (body, binary, large) = bytes.finish()?;
            let (timeline, elapsed_ms) = timeline.finish(body_len);
            Ok(Response {
                large,
                body,
                binary,
                headers,
                status: response.status().to_string(),
                network,
                timeline,
                elapsed_ms,
                ..Default::default()
            })
        };
        tokio::select! {
            biased;
            result=receive=>result,
            Err(error)=relay(&mut bridge,&mut stream,rows,&unclean_eof)=>Err(error),
            Err(_)=connection=>Err("HTTP/1.1 exchange failed".into()),
        }
    }
}

trait Transport: AsyncRead + AsyncWrite + Unpin {}
impl<T: AsyncRead + AsyncWrite + Unpin> Transport for T {}

// Hyper owns all HTTP framing. Reorder only the first header block of this single-use connection.
async fn relay(
    bridge: &mut tokio::io::DuplexStream,
    stream: &mut Box<dyn Transport>,
    rows: Rows<'_>,
    unclean_eof: &Cell<bool>,
) -> Result<(), String> {
    let mut head = Vec::new();
    let mut buf = [0; 8192];
    let end = loop {
        let n = bridge
            .read(&mut buf)
            .await
            .map_err(|_| "Cannot read serialized HTTP headers")?;
        if n == 0 {
            return Err("Incomplete HTTP headers".into());
        }
        let offset = head.len().saturating_sub(3);
        head.extend_from_slice(&buf[..n]);
        if let Some(i) = head[offset..].windows(4).position(|p| p == b"\r\n\r\n") {
            break offset + i + 4;
        }
        if head.len() > 65536 {
            return Err("Request headers exceed 64 KiB".into());
        }
    };
    let sorted = ordered_rows::reorder(&head[..end], rows)?;
    stream
        .write_all(&sorted)
        .await
        .map_err(|_| "Cannot send HTTP headers")?;
    stream
        .write_all(&head[end..])
        .await
        .map_err(|_| "Cannot send HTTP body")?;
    let (mut from_client, mut to_client) = tokio::io::split(bridge);
    let (mut from_peer, mut to_peer) = tokio::io::split(stream);
    let download = async {
        loop {
            match from_peer.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => to_client
                    .write_all(&buf[..n])
                    .await
                    .map_err(|_| "Cannot forward HTTP response")?,
                Err(_) => {
                    unclean_eof.set(true);
                    break;
                }
            }
        }
        to_client
            .shutdown()
            .await
            .map_err(|_| "Cannot finish HTTP response".to_string())
    };
    tokio::select! {
        result=download=>result,
        Err(_)=tokio::io::copy(&mut from_client,&mut to_peer)=>Err("Cannot forward HTTP request".into()),
    }
}

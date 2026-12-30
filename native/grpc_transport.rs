use std::{
    collections::BTreeMap,
    io::{self, IoSlice},
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use crate::http::tls::{Settings, TransportSecurity};
use crate::{
    http::{
        bypass_matches, connect_to_setting, proxy_bypass_setting, proxy_url, resolve_setting,
        validate_bypass,
    },
    identity::Scope,
};
use hyper_util::{
    client::legacy::connect::{
        HttpConnector,
        dns::{GaiResolver, Name},
        proxy::Tunnel,
    },
    client::proxy::matcher::Matcher,
    rt::TokioIo,
};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{oneshot, watch},
};
use tokio_rustls::TlsConnector;
use tonic::{
    codegen::{
        Service,
        http::{
            HeaderValue,
            uri::{Scheme, Uri},
        },
    },
    transport::{Channel, Endpoint},
};
use url::Url;

const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);
const CLIENT_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const SETTINGS: u8 = 4;
const GOAWAY: u8 = 7;
// The transport needs room for Base64 and per-field overhead before enforcing decoded metadata limits.
const PEER_HEADER_LIST_LIMIT: u32 = 360 * 1024;

pub(super) struct GrpcEndpoint {
    endpoint: Endpoint,
    origin: String,
    tls: Option<TransportSecurity>,
    destination: Scope,
    addresses: Option<Vec<SocketAddr>>,
    proxy: Option<ProxyRoute>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct DialKey {
    pub(super) origin: String,
    tls_key: Option<[u8; 32]>,
    destination: Scope,
    addresses: Option<Vec<SocketAddr>>,
    proxy: Option<(String, Option<[u8; 32]>)>,
}

#[derive(Clone)]
struct ProxyRoute {
    uri: Uri,
    auth: Option<HeaderValue>,
}

#[derive(Clone)]
pub(super) struct ReadyChannel {
    pub(super) channel: Channel,
    live: Arc<AtomicBool>,
}

impl ReadyChannel {
    pub(super) fn is_live(&self) -> bool {
        self.live.load(Ordering::Acquire)
    }

    pub(super) fn same_transport(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.live, &other.live)
    }
}

pub(super) struct DialOverrides<'a> {
    tls: Settings<'a>,
    routes: BTreeMap<Scope, Option<Scope>>,
    addresses: BTreeMap<String, Vec<SocketAddr>>,
    proxy: Option<Matcher>,
    bypass: String,
    scoped_bypass: BTreeMap<Scope, bool>,
}

impl<'a> DialOverrides<'a> {
    pub(super) fn overrides(&self, url: &Url) -> bool {
        Scope::from_url(url).is_some_and(|scope| {
            self.routes.contains_key(&scope) || self.addresses.contains_key(scope.host())
        })
    }

    pub(super) fn parse(settings: &'a str, cancel: &'a AtomicBool) -> Result<Self, String> {
        if settings.len() > 32 * 1024 {
            return Err("gRPC Network settings exceed 32 KiB".into());
        }
        let mut overrides = Self {
            routes: BTreeMap::new(),
            addresses: BTreeMap::new(),
            proxy: None,
            bypass: String::new(),
            scoped_bypass: BTreeMap::new(),
            tls: Settings::new(cancel),
        };
        let mut proxy = None;
        let mut bypass = None;
        for (index, line) in settings.lines().enumerate() {
            let line = line.trim_start();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = line.split_once('=').ok_or_else(|| {
                format!(
                    "gRPC Network setting at line {} must use key=value",
                    index + 1
                )
            })?;
            if overrides.tls.set(key.trim(), value)? {
                continue;
            }
            let value = value.trim_end();
            match key.trim() {
                "resolve" => {
                    let (host, addresses) = resolve_setting(value)?;
                    if overrides.addresses.len() == 32
                        || overrides.addresses.insert(host, addresses).is_some()
                    {
                        return Err("gRPC resolve supports up to 32 distinct host overrides".into());
                    }
                }
                "connect_to" => {
                    let (origin, target) = connect_to_setting(value)?;
                    if overrides.routes.len() == 32
                        || overrides.routes.insert(origin, target).is_some()
                    {
                        return Err(
                            "gRPC connect_to supports up to 32 distinct origin overrides".into(),
                        );
                    }
                }
                "proxy" => {
                    if proxy.is_some() {
                        return Err("Duplicate gRPC proxy setting".into());
                    }
                    let value = value.trim();
                    proxy = Some(if value.eq_ignore_ascii_case("off") {
                        None
                    } else {
                        let url = proxy_url(value)?;
                        if !value.contains("://") || url.scheme() != "http" {
                            return Err("gRPC proxy must be an explicit http:// URL or off".into());
                        }
                        Some(url)
                    });
                }
                "no_proxy" | "proxy_bypass" => {
                    if bypass.is_some() {
                        return Err("Duplicate gRPC no_proxy setting".into());
                    }
                    bypass = Some(validate_bypass(value.trim())?);
                }
                "proxy_bypass_for" => {
                    let (scope, enabled) = proxy_bypass_setting(value)?;
                    if overrides.scoped_bypass.len() == 32
                        || overrides.scoped_bypass.insert(scope, enabled).is_some()
                    {
                        return Err(
                            "gRPC proxy_bypass_for supports up to 32 distinct origins".into()
                        );
                    }
                }
                _ => {
                    return Err(format!(
                        "Unsupported gRPC Network setting at line {}. Use routing, explicit HTTP proxy, TLS or scoped identity settings.",
                        index + 1
                    ));
                }
            }
        }
        if let Some(Some(url)) = proxy {
            let builder = Matcher::builder().all(url.as_str());
            if Matcher::builder()
                .all(url.as_str())
                .build()
                .intercept(&Uri::from_static("https://proxy-check.invalid/"))
                .is_none()
            {
                return Err("Invalid gRPC HTTP proxy URL".into());
            }
            overrides.proxy = Some(builder.build());
            overrides.bypass = bypass.unwrap_or_default();
        }
        overrides.tls.validate()?;
        Ok(overrides)
    }

    fn proxy(&self, origin: &Uri, scope: &Scope) -> Option<ProxyRoute> {
        if self.scoped_bypass.get(scope) == Some(&true)
            || bypass_matches(&self.bypass, scope.host())
        {
            return None;
        }
        let proxy = self.proxy.as_ref()?.intercept(origin)?;
        Some(ProxyRoute {
            uri: proxy.uri().clone(),
            auth: proxy.basic_auth().cloned(),
        })
    }
}

impl GrpcEndpoint {
    pub(super) fn for_discovered_ip(
        url: &Url,
        ip: std::net::IpAddr,
        overrides: &DialOverrides<'_>,
    ) -> Result<Self, String> {
        let mut endpoint = Self::new(url, overrides)?;
        endpoint.addresses = Some(vec![SocketAddr::new(ip, endpoint.destination.port())]);
        Ok(endpoint)
    }

    pub(super) fn new(url: &Url, overrides: &DialOverrides<'_>) -> Result<Self, String> {
        let origin_text = url.origin().ascii_serialization();
        let origin: Uri = origin_text
            .parse()
            .map_err(|error| format!("Invalid gRPC endpoint: {error}"))?;
        let scope = Scope::from_url(url).ok_or("Missing gRPC endpoint host or port")?;
        let tls = overrides.tls.for_endpoint(url)?;
        let proxy = overrides.proxy(&origin, &scope);
        let destination = overrides
            .routes
            .get(&scope)
            .and_then(Option::as_ref)
            .cloned()
            .unwrap_or(scope);
        let addresses = overrides.addresses.get(destination.host()).cloned();
        // The connector owns TLS; Tonic still sets the original HTTP/2 authority and scheme.
        let mut dial = origin.clone().into_parts();
        dial.scheme = Some(Scheme::HTTP);
        dial.authority = Some(
            destination
                .to_string()
                .parse()
                .map_err(|_| "Invalid gRPC dial authority")?,
        );
        let dial =
            Uri::from_parts(dial).map_err(|error| format!("Invalid gRPC dial URI: {error}"))?;
        let endpoint = Endpoint::from(dial)
            .origin(origin)
            .http2_max_header_list_size(PEER_HEADER_LIST_LIMIT);
        Ok(Self {
            endpoint,
            origin: origin_text,
            tls,
            destination,
            addresses,
            proxy,
        })
    }

    pub(super) fn key(&self) -> DialKey {
        DialKey {
            origin: self.origin.clone(),
            tls_key: self.tls.as_ref().map(|tls| tls.key),
            destination: self.destination.clone(),
            addresses: self.addresses.clone(),
            proxy: self.proxy.as_ref().map(|route| {
                (
                    route.uri.to_string(),
                    route
                        .auth
                        .as_ref()
                        .map(|value| Sha256::digest(value.as_bytes()).into()),
                )
            }),
        }
    }

    pub(super) fn dial_target(&self) -> String {
        self.destination.to_string()
    }

    pub(super) fn proxy_target(&self) -> Option<&str> {
        self.proxy
            .as_ref()?
            .uri
            .authority()
            .map(tonic::codegen::http::uri::Authority::as_str)
    }

    pub(super) fn resolved_addresses(&self) -> Option<Vec<String>> {
        self.addresses.as_ref().map(|addresses| {
            addresses
                .iter()
                .map(|address| address.ip().to_string())
                .collect()
        })
    }

    pub(super) async fn connect_ready(self) -> Result<ReadyChannel, String> {
        self.connect_observed(None).await
    }

    pub(super) async fn connect_live(self) -> Result<(Channel, watch::Receiver<Outbound>), String> {
        let (updates, state) = watch::channel(Outbound::default());
        let connection = self.connect_observed(Some(updates)).await?;
        Ok((connection.channel, state))
    }

    async fn connect_observed(
        self,
        updates: Option<watch::Sender<Outbound>>,
    ) -> Result<ReadyChannel, String> {
        let mut updates = updates;
        let (signal, mut ready) = oneshot::channel();
        let mut signal = Some(signal);
        let live = Arc::new(AtomicBool::new(true));
        let connection = async move {
            let socket_live = live.clone();
            let connector = tower::service_fn(move |uri: Uri| {
                let tls = self.tls.clone();
                let addresses = self.addresses.clone();
                let proxy = self.proxy.clone();
                let port = self.destination.port();
                let signal = signal.take();
                let updates = updates.take();
                let live = socket_live.clone();
                async move {
                    // A new transport generation needs a new endpoint selection and readiness gate.
                    let signal = signal.ok_or_else(|| {
                        io::Error::other("gRPC channel lost its acknowledged HTTP/2 connection")
                    })?;
                    match dial_socket(uri, tls, addresses, proxy, port).await {
                        Ok(io) => Ok(TokioIo::new(SettingsIo::new(io, signal, live, updates))),
                        Err(error) => {
                            let _ =
                                signal.send(Err(io::Error::new(error.kind(), error.to_string())));
                            Err(error)
                        }
                    }
                }
            });
            let channel = match self.endpoint.connect_with_connector(connector).await {
                Ok(channel) => channel,
                Err(error) => {
                    let detail = match ready.try_recv() {
                        Ok(Err(detail)) => detail.to_string(),
                        _ => error.to_string(),
                    };
                    return Err(format!("Could not connect to gRPC endpoint: {detail}"));
                }
            };
            ready
                .await
                .map_err(|_| {
                    "gRPC endpoint closed before acknowledging peer HTTP/2 SETTINGS".to_string()
                })?
                .map_err(|error| format!("gRPC HTTP/2 preface: {error}"))?;
            if !live.load(Ordering::Acquire) {
                return Err("gRPC endpoint closed after acknowledging peer HTTP/2 SETTINGS".into());
            }
            Ok(ReadyChannel { channel, live })
        };
        tokio::time::timeout(CONNECTION_TIMEOUT, connection)
            .await
            .map_err(|_| {
                "gRPC endpoint did not acknowledge peer HTTP/2 SETTINGS within 5 seconds"
                    .to_string()
            })?
    }
}

async fn dial_socket(
    uri: Uri,
    tls: Option<TransportSecurity>,
    addresses: Option<Vec<SocketAddr>>,
    proxy: Option<ProxyRoute>,
    port: u16,
) -> io::Result<Box<dyn Socket>> {
    let tcp = if let Some(proxy) = proxy {
        connect_proxy(proxy, uri, addresses, port).await?
    } else {
        connect_direct(uri, addresses).await?
    };
    let Some(tls) = tls else {
        return Ok(Box::new(tcp));
    };
    let stream = TlsConnector::from(tls.config)
        .connect(tls.name, tcp)
        .await?;
    if stream.get_ref().1.alpn_protocol() != Some(b"h2") {
        return Err(io::Error::other(
            "gRPC TLS endpoint did not negotiate ALPN h2",
        ));
    }
    Ok(Box::new(stream))
}

async fn connect_direct(
    uri: Uri,
    addresses: Option<Vec<SocketAddr>>,
) -> io::Result<tokio::net::TcpStream> {
    let mut connector = HttpConnector::new_with_resolver(tower::service_fn(move |name: Name| {
        let addresses = addresses.clone();
        async move {
            let addresses = match addresses {
                Some(addresses) => addresses,
                None => GaiResolver::new().call(name).await?.collect(),
            };
            Ok::<_, io::Error>(addresses.into_iter())
        }
    }));
    connector.set_nodelay(true);
    connector
        .call(uri)
        .await
        .map(TokioIo::into_inner)
        .map_err(io::Error::other)
}

async fn connect_proxy(
    proxy: ProxyRoute,
    destination: Uri,
    addresses: Option<Vec<SocketAddr>>,
    port: u16,
) -> io::Result<tokio::net::TcpStream> {
    let mut connector = HttpConnector::new();
    connector.set_nodelay(true);
    let incoming = tower::service_fn(move |uri| {
        let future = connector.call(uri);
        async move {
            future
                .await
                .map(|tcp| TokioIo::new(ConnectHandshake(tcp.into_inner())))
        }
    });
    let mut tunnel = Tunnel::new(proxy.uri, incoming);
    if let Some(auth) = proxy.auth {
        tunnel = tunnel.with_auth(auth);
    }
    let targets = match addresses {
        Some(addresses) => addresses
            .into_iter()
            .map(|address| {
                format!("http://{}", SocketAddr::new(address.ip(), port))
                    .parse::<Uri>()
                    .map_err(|_| io::Error::other("Invalid gRPC CONNECT destination"))
            })
            .collect::<io::Result<Vec<_>>>()?,
        None => vec![destination],
    };
    let mut failure = io::Error::other("No gRPC CONNECT destination");
    for target in targets {
        match tunnel.call(target).await {
            Ok(socket) => return Ok(socket.into_inner().0),
            Err(error) => failure = io::Error::other(format!("gRPC HTTP CONNECT failed ({error})")),
        }
    }
    Err(failure)
}

struct ConnectHandshake(tokio::net::TcpStream);

impl AsyncRead for ConnectHandshake {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if output.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        // The tunnel helper discards bytes past the headers, including coalesced HTTP/2 SETTINGS.
        let mut byte = [0];
        let mut buffer = ReadBuf::new(&mut byte);
        std::task::ready!(Pin::new(&mut self.0).poll_read(cx, &mut buffer))?;
        output.put_slice(buffer.filled());
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for ConnectHandshake {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

trait Socket: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Socket for T {}

struct SettingsIo {
    io: Box<dyn Socket>,
    ready: Option<oneshot::Sender<io::Result<()>>>,
    peer: InitialSettings,
    outbound: FrameHeaders,
    inbound: FrameHeaders,
    preface: usize,
    ack_pending: bool,
    live: Arc<AtomicBool>,
    outbound_data: Option<LiveData>,
}

impl SettingsIo {
    fn new(
        io: Box<dyn Socket>,
        ready: oneshot::Sender<io::Result<()>>,
        live: Arc<AtomicBool>,
        updates: Option<watch::Sender<Outbound>>,
    ) -> Self {
        Self {
            io,
            ready: Some(ready),
            peer: InitialSettings::default(),
            outbound: FrameHeaders::default(),
            inbound: FrameHeaders::default(),
            preface: CLIENT_PREFACE.len(),
            ack_pending: false,
            live,
            outbound_data: updates.map(LiveData::new),
        }
    }

    fn wrote(&mut self, bytes: &[u8]) {
        let preface = self.preface.min(bytes.len());
        self.preface -= preface;
        let bytes = &bytes[preface..];
        if let Some(data) = &mut self.outbound_data {
            data.wrote(bytes);
        }
        if self.ready.is_none() || self.ack_pending {
            return;
        }
        if self.outbound.observe(bytes, |header| {
            header[3] == SETTINGS
                && header[4] & 1 != 0
                && payload_length(header) == 0
                && stream_id(header) == 0
        }) {
            if self.peer.complete {
                self.ack_pending = true;
            } else if let Some(ready) = self.ready.take() {
                self.retire();
                let _ = ready.send(Err(io::Error::other(
                    "HTTP/2 SETTINGS acknowledgment preceded the server preface",
                )));
            }
        }
    }

    fn retire(&self) {
        self.live.store(false, Ordering::Release);
    }
}

impl Drop for SettingsIo {
    fn drop(&mut self) {
        self.retire();
    }
}

impl AsyncRead for SettingsIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        let had_capacity = buffer.remaining() != 0;
        match Pin::new(&mut *self.io).poll_read(cx, buffer) {
            Poll::Ready(Ok(())) => {
                let bytes = &buffer.filled()[before..];
                if self.ready.is_some()
                    && let Err(error) = self.peer.observe(bytes)
                {
                    self.retire();
                    buffer.set_filled(before);
                    if let Some(ready) = self.ready.take() {
                        let _ = ready.send(Err(io::Error::new(error.kind(), error.to_string())));
                    }
                    return Poll::Ready(Err(error));
                }
                if (had_capacity && bytes.is_empty())
                    || (self.live.load(Ordering::Relaxed)
                        && self.inbound.observe(bytes, |header| {
                            header[3] == GOAWAY && stream_id(header) == 0
                        }))
                {
                    self.retire();
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(error)) => {
                self.retire();
                Poll::Ready(Err(error))
            }
            result => result,
        }
    }
}

impl AsyncWrite for SettingsIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut *self.io).poll_write(cx, bytes) {
            Poll::Ready(Ok(written)) => {
                self.wrote(&bytes[..written]);
                Poll::Ready(Ok(written))
            }
            Poll::Ready(Err(error)) => {
                self.retire();
                Poll::Ready(Err(error))
            }
            result => result,
        }
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffers: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut *self.io).poll_write_vectored(cx, buffers) {
            Poll::Ready(Ok(written)) => {
                let mut remaining = written;
                for bytes in buffers {
                    let consumed = remaining.min(bytes.len());
                    self.wrote(&bytes[..consumed]);
                    remaining -= consumed;
                    if remaining == 0 {
                        break;
                    }
                }
                Poll::Ready(Ok(written))
            }
            Poll::Ready(Err(error)) => {
                self.retire();
                Poll::Ready(Err(error))
            }
            result => result,
        }
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut *self.io).poll_flush(cx);
        if matches!(result, Poll::Ready(Err(_))) {
            self.retire();
        }
        if matches!(result, Poll::Ready(Ok(())))
            && let Some(data) = &self.outbound_data
        {
            data.flushed();
        }
        if self.ack_pending
            && let Poll::Ready(flushed) = &result
        {
            self.ack_pending = false;
            if let Some(ready) = self.ready.take() {
                let acknowledgment = match flushed {
                    Ok(()) if self.live.load(Ordering::Acquire) => Ok(()),
                    Ok(()) => Err(io::Error::other(
                        "HTTP/2 transport retired during readiness",
                    )),
                    Err(error) => Err(io::Error::new(
                        error.kind(),
                        "Could not flush the HTTP/2 SETTINGS acknowledgment",
                    )),
                };
                let _ = ready.send(acknowledgment);
            }
        }
        result
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.retire();
        Pin::new(&mut *self.io).poll_shutdown(cx)
    }
}

#[derive(Default)]
struct InitialSettings {
    header: [u8; 9],
    received: usize,
    complete: bool,
}

impl InitialSettings {
    fn observe(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        if self.complete {
            return Ok(());
        }
        if self.received < self.header.len() {
            let count = (self.header.len() - self.received).min(bytes.len());
            self.header[self.received..self.received + count].copy_from_slice(&bytes[..count]);
            self.received += count;
            if self.received < self.header.len() {
                return Ok(());
            }
            bytes = &bytes[count..];
            let length = payload_length(&self.header);
            if self.header[3] != SETTINGS
                || self.header[4] & 1 != 0
                || stream_id(&self.header) != 0
                || length > 16_384
                || !length.is_multiple_of(6)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Server preface must begin with a valid non-ACK HTTP/2 SETTINGS frame",
                ));
            }
        }
        let end = self.header.len() + payload_length(&self.header);
        self.received += (end - self.received).min(bytes.len());
        self.complete = self.received == end;
        Ok(())
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Outbound {
    pub(super) messages: usize,
    pub(super) eof: bool,
}

struct LiveData {
    frames: FrameHeaders,
    stream: Option<u32>,
    envelope: [u8; 5],
    prefix: usize,
    remaining: usize,
    parsed_messages: usize,
    written: Outbound,
    updates: watch::Sender<Outbound>,
}

impl LiveData {
    fn new(updates: watch::Sender<Outbound>) -> Self {
        Self {
            frames: FrameHeaders::default(),
            stream: None,
            envelope: [0; 5],
            prefix: 0,
            remaining: 0,
            parsed_messages: 0,
            written: Outbound::default(),
            updates,
        }
    }

    fn wrote(&mut self, bytes: &[u8]) {
        let mut frames = std::mem::take(&mut self.frames);
        frames.walk(bytes, |header, payload, finished| {
            let id = stream_id(header);
            if header[3] == 1 && self.stream.is_none() && id != 0 {
                self.stream = Some(id);
            }
            if self.stream == Some(id) && finished && header[3] == 1 {
                self.written.eof |= header[4] & 1 != 0;
            }
            if self.stream == Some(id) && header[3] == 0 && header[4] & 8 == 0 {
                if let Some(payload) = payload {
                    self.message_bytes(payload);
                }
                if finished {
                    self.written.messages = self.parsed_messages;
                    self.written.eof |= header[4] & 1 != 0;
                }
            }
            false
        });
        self.frames = frames;
    }

    fn message_bytes(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.remaining == 0 {
                let count = (self.envelope.len() - self.prefix).min(bytes.len());
                self.envelope[self.prefix..self.prefix + count].copy_from_slice(&bytes[..count]);
                self.prefix += count;
                bytes = &bytes[count..];
                if self.prefix == self.envelope.len() {
                    self.prefix = 0;
                    self.remaining =
                        u32::from_be_bytes(self.envelope[1..].try_into().unwrap()) as usize;
                    if self.remaining == 0 {
                        self.parsed_messages += 1;
                    }
                }
            } else {
                let count = self.remaining.min(bytes.len());
                self.remaining -= count;
                bytes = &bytes[count..];
                if self.remaining == 0 {
                    self.parsed_messages += 1;
                }
            }
        }
    }

    fn flushed(&self) {
        self.updates.send_if_modified(|previous| {
            let changed = *previous != self.written;
            *previous = self.written;
            changed
        });
    }
}

#[derive(Default)]
struct FrameHeaders {
    header: [u8; 9],
    header_bytes: usize,
    payload: usize,
}

impl FrameHeaders {
    fn observe(&mut self, bytes: &[u8], matches: impl Fn(&[u8; 9]) -> bool) -> bool {
        self.walk(bytes, |header, payload, _| {
            payload.is_none() && matches(header)
        })
    }

    fn walk(
        &mut self,
        mut bytes: &[u8],
        mut observe: impl FnMut(&[u8; 9], Option<&[u8]>, bool) -> bool,
    ) -> bool {
        while !bytes.is_empty() {
            if self.payload != 0 {
                let skipped = self.payload.min(bytes.len());
                self.payload -= skipped;
                if observe(&self.header, Some(&bytes[..skipped]), self.payload == 0) {
                    return true;
                }
                bytes = &bytes[skipped..];
                continue;
            }
            let count = (self.header.len() - self.header_bytes).min(bytes.len());
            self.header[self.header_bytes..self.header_bytes + count]
                .copy_from_slice(&bytes[..count]);
            self.header_bytes += count;
            bytes = &bytes[count..];
            if self.header_bytes == self.header.len() {
                self.header_bytes = 0;
                self.payload = payload_length(&self.header);
                if observe(&self.header, None, self.payload == 0) {
                    return true;
                }
            }
        }
        false
    }
}

fn payload_length(header: &[u8; 9]) -> usize {
    usize::from(header[0]) << 16 | usize::from(header[1]) << 8 | usize::from(header[2])
}

fn stream_id(header: &[u8; 9]) -> u32 {
    u32::from_be_bytes([header[5] & 0x7f, header[6], header[7], header[8]])
}

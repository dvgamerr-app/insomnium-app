use std::{
    collections::VecDeque,
    fmt::Write as _,
    future::{Future, poll_fn},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel},
    },
    task::Poll,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{
    Method, StatusCode, Url,
    header::{
        ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue,
        PROXY_AUTHORIZATION,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use tungstenite::{
    Error as WsError, Message, WebSocket,
    client::IntoClientRequest,
    protocol::{CloseFrame, Role, WebSocketConfig, frame::coding::CloseCode},
};

use crate::model::{Request, Response};

#[path = "ws_compression.rs"]
mod ws_compression;
#[path = "ws_transport.rs"]
mod ws_transport;

const PAYLOAD_LIMIT: usize = 2 * 1024 * 1024;
const PREVIEW_LIMIT: usize = 8 * 1024 * 1024;
const PREVIEW_EVENTS: usize = 100;
const HISTORY_LIMIT: usize = 20 * 1024 * 1024;
const HISTORY_EVENTS: usize = 10_000;
const HISTORY_MARKER_BYTES: usize = 64;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_TIME: Duration = Duration::from_millis(50);
const SSE_RETRY_MIN: u64 = 50;
const SSE_RETRY_MAX: u64 = 30_000;
const LAST_EVENT_ID: HeaderName = HeaderName::from_static("last-event-id");
const SSE_IDLE_TIMEOUT: HeaderName = HeaderName::from_static("x-insomnium-sse-idle-timeout-ms");
const WS_PENDING_LIMIT: usize = 16;
const WS_QUEUE_TIMEOUT: HeaderName =
    HeaderName::from_static("x-insomnium-websocket-queue-timeout-ms");
const WS_SEND_TIMEOUT: HeaderName =
    HeaderName::from_static("x-insomnium-websocket-send-timeout-ms");
static WS_EPOCH: OnceLock<Instant> = OnceLock::new();

pub fn ws_clock_ms() -> u64 {
    WS_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub struct Sender {
    queue: SyncSender<String>,
    open: Arc<Mutex<bool>>,
    retained: Arc<Mutex<Retained>>,
}

impl Sender {
    pub fn snapshot(&self) -> String {
        self.retained.lock().unwrap().snapshot()
    }

    pub fn try_send(&self, command: String) -> Result<(), TrySendError<String>> {
        let open = self.open.lock().unwrap();
        if *open {
            self.queue.try_send(command)
        } else {
            Err(TrySendError::Disconnected(command))
        }
    }
}

pub struct Gate {
    open: Arc<Mutex<bool>>,
    retained: Arc<Mutex<Retained>>,
}

impl Gate {
    fn close(&self) {
        *self.open.lock().unwrap() = false;
    }
}

pub fn command_channel() -> (Sender, Receiver<String>, Gate) {
    let (queue, receiver) = sync_channel(WS_PENDING_LIMIT);
    let open = Arc::new(Mutex::new(true));
    let retained = Arc::new(Mutex::new(Retained::default()));
    (
        Sender {
            queue,
            open: open.clone(),
            retained: retained.clone(),
        },
        receiver,
        Gate { open, retained },
    )
}

pub fn live_with_settings(
    request: &Request,
    cancel: &AtomicBool,
    commands: Receiver<String>,
    gate: Gate,
    settings: &str,
    progress: impl Fn(String),
) -> Result<Response, String> {
    let start = Instant::now();
    let timeline = crate::timeline::Timeline::current(start);
    let mut history = Transcript::new(&progress, &gate.retained);
    let result = (|| {
        let (url, headers) = prepare_stream(request, cancel)?;
        match request.kind.as_str() {
            "WebSocket" => websocket(
                request,
                url,
                headers,
                settings,
                cancel,
                &commands,
                &mut history,
                &timeline,
            ),
            "SSE" => sse(
                request,
                url,
                headers,
                settings,
                cancel,
                &mut history,
                &timeline,
            ),
            _ => Err("Only WebSocket and SSE requests support live sessions".into()),
        }
    })();
    gate.close();
    let (status, headers) = if request.kind == "WebSocket" {
        discard_pending(&commands, cancel, &mut history);
        match result {
            Err(error) if !history.retained.lock().unwrap().entries.is_empty() => {
                history.record(json!({"type":"error","data":error}));
                let status = if cancelled(cancel) {
                    "Cancelled"
                } else {
                    "Error"
                };
                (status.into(), HeaderMap::new())
            }
            other => other?,
        }
    } else {
        result?
    };
    let body = history.retained.lock().unwrap().snapshot();
    let preview = history.retained.lock().unwrap().preview();
    progress(preview);
    let (timeline, elapsed_ms) = timeline.finish(body.len());
    Ok(Response {
        large: None,
        timeline,
        sent: String::new(),
        binary: false,
        status,
        headers: display_headers(&headers),
        body,
        elapsed_ms,
        network: String::new(),
    })
}

fn prepare_stream(request: &Request, cancel: &AtomicBool) -> Result<(Url, HeaderMap), String> {
    if cancelled(cancel) {
        return Err("Request cancelled".into());
    }
    Ok((
        url_with_query(&request.url, &request.query)?,
        parse_headers(request)?,
    ))
}

pub(crate) fn url_with_query(raw: &str, query: &str) -> Result<Url, String> {
    let mut url = Url::parse(raw.trim()).map_err(|_| "Invalid stream URL".to_string())?;
    if !url.username().is_empty() || url.password().is_some() || url.host_str().is_none() {
        return Err("Enter a stream URL with a host and put credentials in Auth".into());
    }
    url.set_fragment(None);
    let query = query.trim();
    let query = query.strip_prefix('?').unwrap_or(query);
    if !query.is_empty() {
        let query = match url.query().filter(|query| !query.is_empty()) {
            Some(existing) => format!("{existing}&{query}"),
            None => query.to_owned(),
        };
        url.set_query(Some(&query));
    }

    Ok(url)
}

pub fn filter_transcript(body: &str, filter: &str) -> String {
    let filter = filter.trim().to_lowercase();
    if filter.is_empty() {
        return body.to_owned();
    }
    body.split_inclusive('\n')
        .enumerate()
        .filter(|(index, line)| {
            let marker = line.strip_suffix('\n').unwrap_or(line);
            let omitted = *index == 0
                && marker.len() <= HISTORY_MARKER_BYTES
                && serde_json::from_str::<Value>(marker).is_ok_and(|value| {
                    value.as_object().is_some_and(|fields| fields.len() == 2)
                        && value["type"] == "omitted"
                        && value["count"]
                            .as_u64()
                            .is_some_and(|count| count > 0 && usize::try_from(count).is_ok())
                        && value.to_string() == marker
                });
            omitted || line.to_lowercase().contains(&filter)
        })
        .map(|(_, line)| line)
        .collect()
}

fn parse_headers(request: &Request) -> Result<HeaderMap, String> {
    if request.headers.len().saturating_add(request.auth.len()) > 64 * 1024 {
        return Err("Stream headers exceed 64 KiB".into());
    }
    let mut headers = HeaderMap::new();
    for (index, line) in request.headers.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let invalid = || format!("Invalid request header at line {}", index + 1);
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        let name = HeaderName::from_bytes(name.trim().as_bytes()).map_err(|_| invalid())?;
        if name == PROXY_AUTHORIZATION {
            return Err("Configure proxy credentials in Network".into());
        }
        let mut value = HeaderValue::from_str(value.trim()).map_err(|_| invalid())?;
        value.set_sensitive(matches!(name.as_str(), "authorization" | "cookie"));
        headers.append(name, value);
    }
    if !request.auth.trim().is_empty() && !headers.contains_key(AUTHORIZATION) {
        let mut value = HeaderValue::from_str(request.auth.trim())
            .map_err(|_| "Invalid Authorization value".to_string())?;
        value.set_sensitive(true);
        headers.insert(AUTHORIZATION, value);
    }
    Ok(headers)
}

fn display_headers(headers: &HeaderMap) -> String {
    let mut output = String::new();
    for (name, value) in headers {
        let _ = writeln!(
            output,
            "{name}: {}",
            String::from_utf8_lossy(value.as_bytes())
        );
    }
    output
}

fn cancelled(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Relaxed)
}

#[derive(Default)]
struct Retained {
    entries: VecDeque<String>,
    bytes: usize,
    omitted: usize,
}

fn omission_bytes(count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    b"{\"count\":,\"type\":\"omitted\"}\n".len() + count.ilog10() as usize + 1
}

struct Transcript<'a> {
    retained: &'a Mutex<Retained>,
    dirty: bool,
    last_emit: Option<Instant>,
    progress: &'a dyn Fn(String),
}

impl<'a> Transcript<'a> {
    fn new(progress: &'a dyn Fn(String), retained: &'a Mutex<Retained>) -> Self {
        Self {
            retained,
            dirty: false,
            last_emit: None,
            progress,
        }
    }

    fn record(&mut self, entry: Value) {
        let data = entry.get("data").and_then(Value::as_str);
        let line = if let Some(data) = data.filter(|data| data_exceeds_preview(data)) {
            let encoded = STANDARD.encode(data);
            encode_transcript_data(entry, encoded)
        } else {
            let line = entry.to_string();
            if let Some(data) = data.filter(|_| line.len() + 1 > PREVIEW_LIMIT) {
                let encoded = STANDARD.encode(data);
                encode_transcript_data(entry, encoded)
            } else {
                line
            }
        };
        self.dirty = true;
        self.retained.lock().unwrap().push(line);
    }

    fn update(&mut self) {
        if self.dirty
            && self
                .last_emit
                .is_none_or(|last| last.elapsed() >= POLL_TIME)
        {
            let preview = self.retained.lock().unwrap().preview();
            (self.progress)(preview);
            self.last_emit = Some(Instant::now());
            self.dirty = false;
        }
    }
}

fn data_exceeds_preview(data: &str) -> bool {
    // Each byte expands to at most six JSON bytes, plus two quotes and one newline.
    let mut size = data.len() + 3;
    if data.len() <= (PREVIEW_LIMIT - 3) / 6 {
        return false;
    }
    for byte in data.bytes() {
        size += match byte {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 1,
            0..=0x1f => 5,
            _ => 0,
        };
        if size > PREVIEW_LIMIT {
            return true;
        }
    }
    false
}

fn encode_transcript_data(mut entry: Value, data: String) -> String {
    entry["data"] = data.into();
    entry["encoding"] = "base64".into();
    entry.to_string()
}

impl Retained {
    fn push(&mut self, line: String) {
        let size = line.len() + 1;
        let omitted_if_alone = self.omitted.saturating_add(self.entries.len());
        if size + omission_bytes(omitted_if_alone) > HISTORY_LIMIT
            && self.bytes + size + omission_bytes(self.omitted) > HISTORY_LIMIT
        {
            // A row that will not fit must not evict otherwise retainable data.
            self.omitted = self.omitted.saturating_add(1);
        } else {
            self.bytes += size;
            self.entries.push_back(line);
        }
        while self.entries.len() > HISTORY_EVENTS
            || self.bytes + omission_bytes(self.omitted) > HISTORY_LIMIT
        {
            if let Some(entry) = self.entries.pop_front() {
                self.bytes -= entry.len() + 1;
                self.omitted = self.omitted.saturating_add(1);
            }
        }
    }

    fn snapshot(&self) -> String {
        self.render(0, self.bytes)
    }
    fn preview(&self) -> String {
        if self.entries.len() <= PREVIEW_EVENTS
            && self.bytes + omission_bytes(self.omitted) <= PREVIEW_LIMIT
        {
            return self.snapshot();
        }
        let mut bytes = 0;
        let mut start = self.entries.len();
        for entry in self.entries.iter().rev().take(PREVIEW_EVENTS) {
            let next = start - 1;
            let omitted = self.omitted.saturating_add(next);
            if bytes + entry.len() + 1 + omission_bytes(omitted) > PREVIEW_LIMIT {
                break;
            }
            bytes += entry.len() + 1;
            start = next;
        }
        self.render(start, bytes)
    }
    fn render(&self, start: usize, bytes: usize) -> String {
        let omitted = self.omitted.saturating_add(start);
        let mut output = String::with_capacity(bytes + omission_bytes(omitted));
        if omitted != 0 {
            let _ = writeln!(output, "{}", json!({"type":"omitted", "count":omitted}));
        }
        for entry in self.entries.range(start..) {
            output.push_str(entry);
            output.push('\n');
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_base64_encodes_only_data_that_exceeds_the_json_preview_budget() {
        let retained = Mutex::new(Retained::default());
        let mut transcript = Transcript::new(&|_| {}, &retained);
        let plain = "é".repeat(PAYLOAD_LIMIT / 2);
        let escaped = "\0".repeat(PAYLOAD_LIMIT);
        assert!(!data_exceeds_preview(&plain));
        assert!(data_exceeds_preview(&escaped));
        transcript.record(json!({"type":"event","data":plain}));
        transcript.record(json!({"type":"event","data":escaped}));
        let retained = retained.lock().unwrap();
        let snapshot = retained.snapshot();
        assert_eq!(snapshot, retained.preview());
        let mut rows = snapshot
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap());
        let ordinary = rows.next().unwrap();
        assert!(ordinary.get("encoding").is_none());
        assert!(ordinary["data"].as_str() == Some(plain.as_str()));
        let compact = rows.next().unwrap();
        assert_eq!(compact["encoding"], "base64");
        assert!(STANDARD.decode(compact["data"].as_str().unwrap()).unwrap() == escaped.as_bytes());
        assert!(rows.next().is_none());
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Command {
    Text {
        data: String,
    },
    Binary {
        data: String,
    },
    Ping {
        #[serde(default)]
        data: String,
    },
    Close {
        #[serde(default = "normal_close")]
        code: u16,
        #[serde(default)]
        reason: String,
    },
}

fn normal_close() -> u16 {
    1000
}

fn command(value: Value) -> Result<(Message, Value), &'static str> {
    match serde_json::from_value(value).map_err(|_| "Invalid WebSocket command")? {
        Command::Text { data } if data.len() <= PAYLOAD_LIMIT => Ok((
            Message::Text(data.clone().into()),
            json!({"direction":"out","type":"text","data":data}),
        )),
        Command::Binary { data } => {
            if data.len() > PAYLOAD_LIMIT.div_ceil(3) * 4 {
                return Err("WebSocket binary message exceeds 2 MiB");
            }
            let bytes = STANDARD
                .decode(&data)
                .map_err(|_| "Invalid WebSocket binary Base64")?;
            if bytes.len() > PAYLOAD_LIMIT {
                return Err("WebSocket binary message exceeds 2 MiB");
            }
            Ok((
                Message::Binary(bytes.into()),
                json!({"direction":"out","type":"binary","encoding":"base64","data":data}),
            ))
        }
        Command::Ping { data } if data.len() <= 125 => Ok((
            Message::Ping(data.clone().into_bytes().into()),
            json!({"direction":"out","type":"ping","data":data}),
        )),
        Command::Close { code, reason }
            if CloseCode::from(code).is_allowed() && reason.len() <= 123 =>
        {
            Ok((
                Message::Close(Some(CloseFrame {
                    code: code.into(),
                    reason: reason.clone().into(),
                })),
                json!({"direction":"out","type":"close","code":code,"reason":reason}),
            ))
        }
        Command::Text { .. } => Err("WebSocket text message exceeds 2 MiB"),
        Command::Ping { .. } => Err("WebSocket Ping payload exceeds 125 bytes"),
        Command::Close { .. } => Err("Invalid WebSocket close code or reason"),
    }
}

struct Ticket {
    sequence: u64,
    queued_ms: u64,
}

struct Packet {
    ticket: Option<Ticket>,
    value: Value,
}

fn packet(raw: &str) -> Result<Packet, (Option<u64>, &'static str)> {
    if raw.len() > PAYLOAD_LIMIT * 6 + 1024 {
        return Err((None, "WebSocket command exceeds the supported size"));
    }
    let mut fields = serde_json::from_str::<serde_json::Map<String, Value>>(raw)
        .map_err(|_| (None, "Invalid WebSocket command"))?;
    let sequence = fields.remove("sequence");
    let queued = fields.remove("queued_ms");
    let ticket = match (sequence, queued) {
        (None, None) => None,
        (Some(sequence), Some(queued)) => {
            let sequence = sequence.as_u64().filter(|sequence| *sequence > 0);
            match (sequence, queued.as_u64()) {
                (Some(sequence), Some(queued_ms)) => Some(Ticket {
                    sequence,
                    queued_ms,
                }),
                _ => return Err((sequence, "Invalid WebSocket queue metadata")),
            }
        }
        (sequence, _) => {
            return Err((
                sequence.and_then(|value| value.as_u64()),
                "WebSocket commands require both sequence and queued_ms",
            ));
        }
    };
    Ok(Packet {
        ticket,
        value: Value::Object(fields),
    })
}

fn ws_timeout(
    headers: &mut HeaderMap,
    name: &HeaderName,
    default: Duration,
) -> Result<Duration, String> {
    if headers.get_all(name).iter().count() > 1 {
        return Err(format!("Duplicate WebSocket setting {name}"));
    }
    match headers.remove(name) {
        None => Ok(default),
        Some(value) => value
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|millis| (10..=60_000).contains(millis))
            .map(Duration::from_millis)
            .ok_or_else(|| format!("{name} must be an integer from 10 to 60000 milliseconds")),
    }
}

fn acknowledge(
    history: &mut Transcript<'_>,
    sequence: Option<u64>,
    outcome: &str,
    queue_ms: Option<u64>,
    send_ms: Option<u64>,
    reason: Option<&str>,
) {
    if sequence.is_none() {
        if let Some(reason) = reason {
            history.record(json!({"type":"error","data":reason}));
        }
        return;
    }
    let mut entry = json!({"type":"ack","sequence":sequence,"outcome":outcome});
    if let Some(queue_ms) = queue_ms {
        entry["queue_ms"] = queue_ms.into();
    }
    if let Some(send_ms) = send_ms {
        entry["send_ms"] = send_ms.into();
    }
    if let Some(reason) = reason {
        entry["reason"] = reason.into();
    }
    history.record(entry);
}

fn discard_pending(commands: &Receiver<String>, cancel: &AtomicBool, history: &mut Transcript<'_>) {
    #[derive(Deserialize)]
    struct Queued {
        sequence: u64,
        queued_ms: u64,
    }
    let outcome = if cancelled(cancel) {
        "cancelled"
    } else {
        "closed"
    };
    let retired = ws_clock_ms();
    for _ in 0..WS_PENDING_LIMIT {
        let Ok(raw) = commands.try_recv() else {
            break;
        };
        if raw.len() <= PAYLOAD_LIMIT * 6 + 1024 {
            if let Ok(ticket) = serde_json::from_str::<Queued>(&raw) {
                acknowledge(
                    history,
                    Some(ticket.sequence),
                    outcome,
                    retired.checked_sub(ticket.queued_ms),
                    None,
                    None,
                );
            }
        }
    }
}

fn send_outcome(error: &WsError, cancel: &AtomicBool) -> &'static str {
    if cancelled(cancel) {
        "cancelled"
    } else {
        match error {
            WsError::Io(error) if error.kind() == std::io::ErrorKind::TimedOut => "send_timeout",
            WsError::ConnectionClosed | WsError::AlreadyClosed => "closed",
            _ => "send_failed",
        }
    }
}

fn websocket(
    request: &Request,
    url: Url,
    mut headers: HeaderMap,
    settings: &str,
    cancel: &AtomicBool,
    commands: &Receiver<String>,
    history: &mut Transcript<'_>,
    timeline: &crate::timeline::Timeline,
) -> Result<(String, HeaderMap), String> {
    let secure = match url.scheme() {
        "ws" => false,
        "wss" => true,
        _ => return Err("WebSocket URL must use ws or wss".into()),
    };
    if request.body.len() > PAYLOAD_LIMIT {
        return Err("WebSocket initial message exceeds 2 MiB".into());
    }
    let compression = ws_compression::Options::parse(&mut headers)?;
    let offered = compression.is_some();
    let queue_timeout = ws_timeout(&mut headers, &WS_QUEUE_TIMEOUT, Duration::from_secs(30))?;
    let send_timeout = ws_timeout(&mut headers, &WS_SEND_TIMEOUT, IO_TIMEOUT)?;
    let mut last_sequence = 0;
    let mut handshake = url
        .as_str()
        .into_client_request()
        .map_err(|_| "Invalid WebSocket handshake URL".to_string())?;
    for (name, value) in &headers {
        if matches!(
            name.as_str(),
            "host"
                | "connection"
                | "upgrade"
                | "sec-websocket-key"
                | "sec-websocket-version"
                | "sec-websocket-extensions"
        ) {
            return Err(format!("WebSocket handshake manages the {name} header"));
        }
        handshake.headers_mut().append(name, value.clone());
    }
    if offered {
        ws_compression::Options::offer(handshake.headers_mut());
    }
    let http_url = websocket_http_url(url, secure)?;
    timeline.mark("> WebSocket upgrade");
    let (headers, transport) = ws_transport::connect(
        http_url,
        handshake.into_parts().0.headers,
        settings,
        &request.collection,
        cancel,
    )?;
    timeline.mark("< HTTP 101 · WebSocket upgrade");
    let config = WebSocketConfig::default()
        .max_message_size(Some(PAYLOAD_LIMIT))
        .max_frame_size(Some(PAYLOAD_LIMIT));
    let wire = ws_compression::Wire::new(transport, &headers, compression, cancel)
        .map_err(|error| format!("WebSocket handshake failed: {error}"))?;
    let mut socket = WebSocket::from_raw_socket(wire, Role::Client, Some(config));
    let mut closing = None;
    let mut outcome = StatusCode::SWITCHING_PROTOCOLS.to_string();
    if socket.get_ref().negotiated() {
        outcome.push_str(" · permessage-deflate");
    }
    if !cancelled(cancel) && !request.body.is_empty() {
        if let Err(error) = ws_compression::send(
            &mut socket,
            Message::Text(request.body.clone().into()),
            Instant::now() + send_timeout,
        ) {
            return Err(format!("Could not send initial WebSocket message: {error}"));
        }
        history.record(json!({"direction":"out","type":"text","data":request.body}));
    }
    loop {
        history.update();
        if cancelled(cancel) {
            if closing.is_none() {
                match ws_compression::disconnect(&mut socket) {
                    Ok(()) | Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => {}
                    Err(error) => history.record(json!({"type":"error","data":format!("Could not close WebSocket: {error}")})),
                }
            }
            outcome.push_str(" · Disconnected");
            break;
        }
        if closing.is_some_and(|start: Instant| start.elapsed() >= IO_TIMEOUT) {
            outcome.push_str(" · Close acknowledgement timed out");
            break;
        }
        if closing.is_none() {
            match commands.try_recv() {
                Ok(raw) => {
                    let dequeued = ws_clock_ms();
                    match packet(&raw) {
                        Ok(packet) => {
                            let sequence = packet.ticket.as_ref().map(|ticket| ticket.sequence);
                            let queue_ms = packet
                                .ticket
                                .as_ref()
                                .and_then(|ticket| dequeued.checked_sub(ticket.queued_ms));
                            if sequence.is_some_and(|value| value <= last_sequence)
                                || (sequence.is_some() && queue_ms.is_none())
                            {
                                acknowledge(
                                    history,
                                    sequence,
                                    "invalid",
                                    queue_ms,
                                    None,
                                    Some("Invalid WebSocket queue sequence or timestamp"),
                                );
                            } else if queue_ms
                                .is_some_and(|value| value >= queue_timeout.as_millis() as u64)
                            {
                                last_sequence = sequence.unwrap_or(last_sequence);
                                acknowledge(
                                    history,
                                    sequence,
                                    "queue_timeout",
                                    queue_ms,
                                    None,
                                    None,
                                );
                            } else {
                                last_sequence = sequence.unwrap_or(last_sequence);
                                match command(packet.value) {
                                    Ok((message, mut entry)) => {
                                        let close = message.is_close();
                                        let started = Instant::now();
                                        let result = ws_compression::send(
                                            &mut socket,
                                            message,
                                            started + send_timeout,
                                        );
                                        let send_ms = Some(started.elapsed().as_millis() as u64);
                                        if let Err(error) = result {
                                            let failure = send_outcome(&error, cancel);
                                            let detail = format!("WebSocket send failed: {error}");
                                            acknowledge(
                                                history,
                                                sequence,
                                                failure,
                                                queue_ms,
                                                send_ms,
                                                Some(&detail),
                                            );
                                            outcome.push_str(match failure {
                                                "cancelled" => " · Disconnected",
                                                "send_timeout" => " · Send timed out",
                                                _ => " · Send failed",
                                            });
                                            break;
                                        }
                                        if let Some(sequence) = sequence {
                                            entry["sequence"] = sequence.into();
                                        }
                                        history.record(entry);
                                        acknowledge(
                                            history, sequence, "sent", queue_ms, send_ms, None,
                                        );
                                        if close {
                                            closing = Some(Instant::now());
                                        }
                                    }
                                    Err(error) => acknowledge(
                                        history,
                                        sequence,
                                        "invalid",
                                        queue_ms,
                                        None,
                                        Some(error),
                                    ),
                                }
                            }
                        }
                        Err((sequence, error)) => {
                            acknowledge(history, sequence, "invalid", None, None, Some(error))
                        }
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    match ws_compression::disconnect(&mut socket) {
                        Ok(()) | Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => {}
                        Err(error) => history.record(json!({"type":"error","data":format!("Could not close WebSocket: {error}")})),
                    }
                    outcome.push_str(" · Disconnected");
                    break;
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        match ws_compression::receive(&mut socket) {
            Ok(Message::Text(data)) => history.record(json!({"direction":"in","type":"text","data":data.as_str()})),
            Ok(Message::Binary(data)) => history.record(json!({"direction":"in","type":"binary","encoding":"base64","data":STANDARD.encode(data)})),
            Ok(Message::Ping(data)) => {
                history.record(json!({"direction":"in","type":"ping","encoding":"base64","data":STANDARD.encode(data)}));
                if let Err(error) = ws_compression::flush(&mut socket, send_timeout) {
                    history.record(json!({"type":"error","data":format!("WebSocket Pong failed: {error}")}));
                    outcome.push_str(" · Pong failed");
                    break;
                }
            }
            Ok(Message::Pong(data)) => history.record(json!({"direction":"in","type":"pong","encoding":"base64","data":STANDARD.encode(data)})),
            Ok(Message::Close(frame)) => {
                let (code, reason) = frame.as_ref().map_or((None, ""), |frame| (Some(u16::from(frame.code)), frame.reason.as_str()));
                history.record(json!({"direction":"in","type":"close","code":code,"reason":reason}));
                match ws_compression::flush(&mut socket, send_timeout) {
                    Ok(()) | Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => outcome.push_str(" · Closed"),
                    Err(error) => {
                        history.record(json!({"type":"error","data":format!("WebSocket close acknowledgement failed: {error}")}));
                        outcome.push_str(" · Close acknowledgement failed");
                    }
                }
                break;
            }
            Ok(_) => {}
            Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => { outcome.push_str(" · Closed"); break; }
            Err(WsError::Io(error)) if matches!(error.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {}
            Err(_) if cancelled(cancel) => continue,
            Err(error) => {
                history.record(json!({"type":"error","data":format!("WebSocket receive failed: {error}")}));
                outcome.push_str(" · Receive failed");
                break;
            }
        }
    }
    Ok((outcome, headers))
}

fn websocket_http_url(mut url: Url, secure: bool) -> Result<Url, String> {
    url.set_scheme(if secure { "https" } else { "http" })
        .map_err(|_| "Could not map WebSocket URL to HTTP".to_string())?;
    Ok(url)
}

fn sse(
    request: &Request,
    url: Url,
    mut headers: HeaderMap,
    settings: &str,
    cancel: &AtomicBool,
    history: &mut Transcript<'_>,
    timeline: &crate::timeline::Timeline,
) -> Result<(String, HeaderMap), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("SSE URL must use HTTP or HTTPS".into());
    }
    let idle_timeout = sse_idle_timeout(&mut headers)?;
    headers
        .entry(ACCEPT)
        .or_insert(HeaderValue::from_static("text/event-stream"));
    if request.body.len() > PAYLOAD_LIMIT {
        return Err("SSE request body exceeds 2 MiB".into());
    }
    let method = Method::from_bytes(request.method.trim().as_bytes())
        .map_err(|_| "Invalid HTTP method".to_string())?;
    let reconnect = sse_reconnect(&request.body, &method)?;
    let mut resume_id = String::new();
    if reconnect.is_some() {
        if headers.get_all(&LAST_EVENT_ID).iter().count() > 1 {
            return Err("SSE reconnect accepts only one Last-Event-ID header".into());
        }
        if let Some(value) = headers.remove(&LAST_EVENT_ID) {
            resume_id = std::str::from_utf8(value.as_bytes())
                .ok()
                .filter(|value| value.len() <= 4096)
                .ok_or("SSE Last-Event-ID must be UTF-8 and at most 4096 bytes")?
                .to_owned();
        }
    }
    let (client, header_timeout, _tunnel) =
        crate::http::sse_client(settings, cancel, &request.collection, &url)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("Could not start SSE runtime: {error}"))?;
    runtime.block_on(async {
        let mut last_response = None;
        let mut reconnects = 0;
        let mut delay = reconnect.as_ref().map_or(0, |settings| settings.retry_ms);
        loop {
            if cancelled(cancel) {
                return sse_finish(last_response, "Disconnected");
            }
            let mut builder = client.request(method.clone(), url.clone()).headers(headers.clone());
            if reconnect.is_some() && !resume_id.is_empty() {
                let mut id = match HeaderValue::from_bytes(resume_id.as_bytes()) {
                    Ok(id) => id,
                    Err(_) if last_response.is_some() => {
                        history.record(json!({"type":"error","data":"SSE event ID cannot be sent as a Last-Event-ID header"}));
                        return sse_finish(last_response, "Reconnect failed");
                    }
                    Err(_) => return Err("SSE event ID cannot be sent as a Last-Event-ID header".into()),
                };
                id.set_sensitive(true);
                builder = builder.header(&LAST_EVENT_ID, id);
            } else if reconnect.is_none() && !request.body.is_empty() {
                builder = builder.body(request.body.clone());
            }

            timeline.mark("> SSE request");
            let response = wait_or_cancel(
                tokio::time::timeout(header_timeout, builder.send()), cancel, || history.update(),
            ).await;
            let end = match response {
                None => return sse_finish(last_response, "Disconnected"),
                Some(Err(_)) => SseEnd::Interrupted("SSE response headers timed out".into()),
                Some(Ok(Err(error))) if interrupted_http_transport(&error) => {
                    SseEnd::Interrupted(error.without_url().to_string())
                }
                Some(Ok(Err(error))) => SseEnd::Failed(error.without_url().to_string()),
                Some(Ok(Ok(response))) => {
                    let status = response.status();
                    timeline.mark(format_args!("< HTTP {} · SSE response", status.as_u16()));
                    let received_headers = response.headers().clone();
                    if status == StatusCode::NO_CONTENT {
                        return Ok((status.to_string(), received_headers));
                    }
                    if status != StatusCode::OK {
                        SseEnd::Failed(format!("SSE endpoint returned HTTP {status}"))
                    } else if !received_headers.get(CONTENT_TYPE).and_then(|value| value.to_str().ok())
                        .and_then(|value| value.split(';').next())
                        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
                    {
                        SseEnd::Failed("Expected an SSE response with Content-Type text/event-stream".into())
                    } else {
                        last_response = Some((status, received_headers));
                        let mut parser = SseParser {
                            id: resume_id.clone(),
                            committed_id: resume_id,
                            ..SseParser::default()
                        };
                        let end = read_sse(response, &mut parser, history, idle_timeout, reconnect.is_some(), cancel).await;
                        resume_id = parser.committed_id;
                        if let Some(retry) = parser.retry_ms {
                            delay = retry.clamp(SSE_RETRY_MIN, SSE_RETRY_MAX);
                        }
                        end
                    }
                }
            };
            let max_reconnects = reconnect.as_ref().map_or(0, |settings| settings.max_reconnects);
            let (reason, terminal) = match end {
                SseEnd::Cancelled => return sse_finish(last_response, "Disconnected"),
                SseEnd::Failed(error) => {
                    if last_response.is_none() { return Err(error); }
                    history.record(json!({"type":"error","data":error}));
                    return sse_finish(last_response, "Receive failed");
                }
                SseEnd::Closed => ("EOF", "Closed"),
                SseEnd::Interrupted(error) => {
                    if reconnects == max_reconnects && last_response.is_none() {
                        return Err(error);
                    }
                    history.record(json!({"type":"error","data":error}));
                    ("transport interrupted", "Receive failed")
                }
            };
            if reconnects == max_reconnects {
                let suffix = if reconnect.is_some() {
                    "Reconnect limit reached"
                } else {
                    terminal
                };
                return sse_finish(last_response, suffix);
            }

            reconnects += 1;
            history.record(json!({"type":"reconnect","attempt":reconnects,"milliseconds":delay,"reason":reason}));
            history.update();
            if wait_or_cancel(tokio::time::sleep(Duration::from_millis(delay)), cancel, || history.update()).await.is_none() {
                return sse_finish(last_response, "Disconnected");
            }
        }
    })
}

struct SseReconnect {
    max_reconnects: usize,
    retry_ms: u64,
}

fn sse_reconnect(body: &str, method: &Method) -> Result<Option<SseReconnect>, String> {
    let mut lines = body.trim_start().lines();
    if lines.next().map(str::trim) != Some("reconnect=on") {
        return Ok(None);
    }
    if method != Method::GET {
        return Err("SSE automatic reconnect is available only for GET".into());
    }
    let (mut max_reconnects, mut retry_ms) = (None, None);
    for line in lines {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or("Expected key=value in SSE reconnect settings")?;
        match key.trim() {
            "max_reconnects" if max_reconnects.is_none() => {
                max_reconnects = Some(
                    value
                        .trim()
                        .parse::<usize>()
                        .ok()
                        .filter(|value| (1..=10).contains(value))
                        .ok_or("SSE max_reconnects must be an integer from 1 to 10")?,
                );
            }
            "retry_ms" if retry_ms.is_none() => {
                retry_ms = Some(
                    value
                        .trim()
                        .parse::<u64>()
                        .ok()
                        .filter(|value| (SSE_RETRY_MIN..=SSE_RETRY_MAX).contains(value))
                        .ok_or("SSE retry_ms must be an integer from 50 to 30000")?,
                );
            }
            _ => return Err("Unknown or duplicate SSE reconnect setting".into()),
        }
    }
    Ok(Some(SseReconnect {
        max_reconnects: max_reconnects.unwrap_or(3),
        retry_ms: retry_ms.unwrap_or(1000),
    }))
}

enum SseEnd {
    Cancelled,
    Closed,
    Interrupted(String),
    Failed(String),
}

fn sse_idle_timeout(headers: &mut HeaderMap) -> Result<Option<Duration>, String> {
    if headers.get_all(&SSE_IDLE_TIMEOUT).iter().count() > 1 {
        return Err("Duplicate SSE idle timeout header".into());
    }
    let Some(value) = headers.remove(&SSE_IDLE_TIMEOUT) else {
        return Ok(None);
    };
    value
        .to_str()
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| (50..=300_000).contains(value))
        .map(|value| Some(Duration::from_millis(value)))
        .ok_or_else(|| "SSE idle timeout must be an integer from 50 to 300000 milliseconds".into())
}

async fn read_sse(
    mut response: reqwest::Response,
    parser: &mut SseParser,
    history: &mut Transcript<'_>,
    idle_timeout: Option<Duration>,
    reconnect: bool,
    cancel: &AtomicBool,
) -> SseEnd {
    loop {
        history.update();
        let read = async {
            if let Some(timeout) = idle_timeout {
                tokio::time::timeout(timeout, response.chunk()).await
            } else {
                Ok(response.chunk().await)
            }
        };
        match wait_or_cancel(read, cancel, || history.update()).await {
            None => return SseEnd::Cancelled,
            Some(Err(_)) => return SseEnd::Interrupted("SSE read timed out while idle".into()),
            Some(Ok(Ok(None))) => return SseEnd::Closed,
            Some(Ok(Ok(Some(bytes)))) => {
                if let Err(error) = parser.feed(&bytes, history, cancel) {
                    return SseEnd::Failed(error.into());
                }
            }
            Some(Ok(Err(error))) => {
                let terminal =
                    error.is_decode() && !(reconnect && interrupted_http_transport(&error));
                let error = error.without_url().to_string();
                return if terminal {
                    SseEnd::Failed(error)
                } else {
                    SseEnd::Interrupted(error)
                };
            }
        }
    }
}

fn interrupted_http_transport(error: &reqwest::Error) -> bool {
    use std::{
        error::Error as _,
        io::{Error, ErrorKind},
    };

    // Reqwest wraps transport failures in both header and body errors.
    let mut source = error.source();
    let mut interrupted = error.is_connect() || error.is_timeout();
    let mut in_transport = false;
    while let Some(cause) = source {
        if cause.is::<rustls::Error>() {
            return false;
        }
        if let Some(hyper) = cause.downcast_ref::<hyper::Error>() {
            interrupted |= hyper.is_incomplete_message() || hyper.is_closed() || hyper.is_timeout();
            in_transport = true;
        }
        if let Some(io) = cause.downcast_ref::<Error>() {
            interrupted |= in_transport
                && matches!(
                    io.kind(),
                    ErrorKind::UnexpectedEof
                        | ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::BrokenPipe
                        | ErrorKind::TimedOut
                );
            source = io
                .get_ref()
                .map(|inner| inner as _)
                .or_else(|| cause.source());
        } else {
            source = cause.source();
        }
    }
    interrupted
}

fn sse_finish(
    response: Option<(StatusCode, HeaderMap)>,
    suffix: &str,
) -> Result<(String, HeaderMap), String> {
    response
        .map(|(status, headers)| (format!("{status} · {suffix}"), headers))
        .ok_or_else(|| "Request cancelled".into())
}
async fn wait_or_cancel<T>(
    op: impl Future<Output = T>,
    cancel: &AtomicBool,
    mut tick: impl FnMut(),
) -> Option<T> {
    let mut op = std::pin::pin!(op);
    let mut interval = tokio::time::interval(POLL_TIME);
    poll_fn(|context| {
        if cancelled(cancel) {
            return Poll::Ready(None);
        }
        if let Poll::Ready(output) = op.as_mut().poll(context) {
            return Poll::Ready(Some(output));
        }
        if interval.poll_tick(context).is_ready() {
            tick();
            context.waker().wake_by_ref();
        }
        Poll::Pending
    })
    .await
}

#[derive(Default)]
struct SseParser {
    line: Vec<u8>,
    event: String,
    data: String,
    id: String,
    committed_id: String,
    retry_ms: Option<u64>,
    first_line_read: bool,
    skip_lf: bool,
}

impl SseParser {
    fn feed(
        &mut self,
        bytes: &[u8],
        history: &mut Transcript<'_>,
        cancel: &AtomicBool,
    ) -> Result<(), &'static str> {
        for &byte in bytes {
            if self.skip_lf {
                self.skip_lf = false;
                if byte == b'\n' {
                    continue;
                }
            }
            if matches!(byte, b'\n' | b'\r') {
                if cancelled(cancel) {
                    return Ok(());
                }
                self.skip_lf = byte == b'\r';
                self.dispatch_line(history)?;
                self.line.clear();
            } else {
                if self.line.len() >= PAYLOAD_LIMIT {
                    let line = if self.first_line_read {
                        self.line.as_slice()
                    } else {
                        self.line
                            .strip_prefix(b"\xef\xbb\xbf")
                            .unwrap_or(&self.line)
                    };
                    if !line.strip_prefix(b"data:").is_some_and(|value| {
                        value.strip_prefix(b" ").unwrap_or(value).len() < PAYLOAD_LIMIT
                    }) {
                        return Err("SSE line exceeds 2 MiB");
                    }
                }
                self.line.push(byte);
            }
        }
        Ok(())
    }

    fn dispatch_line(&mut self, history: &mut Transcript<'_>) -> Result<(), &'static str> {
        let line = if self.first_line_read {
            self.line.as_slice()
        } else {
            self.first_line_read = true;
            self.line
                .strip_prefix(&[0xef, 0xbb, 0xbf])
                .unwrap_or(&self.line)
        };
        let line = String::from_utf8_lossy(line);
        if line.is_empty() {
            self.committed_id.clone_from(&self.id);
            if !self.data.is_empty() {
                self.data.pop();
                let event = if self.event.is_empty() {
                    "message"
                } else {
                    &self.event
                };
                history.record(json!({"type":"event","event":event,"id":self.id,"data":self.data}));
                self.data.clear();
            }
            self.event.clear();
            return Ok(());
        }
        let (name, raw) = line.split_once(':').unwrap_or((&line, ""));
        let value = raw.strip_prefix(' ').unwrap_or(raw);
        match name {
            "" => history.record(json!({"type":"comment","data":value})),
            "event" => {
                if value.len() > 4096 {
                    return Err("SSE event name exceeds 4096 bytes");
                }
                self.event = value.to_owned();
            }
            "id" if !value.contains('\0') => {
                if value.len() > 4096 {
                    return Err("SSE event ID exceeds 4096 bytes");
                }
                self.id = value.to_owned();
                history.record(json!({"type":"id","data":value}));
            }
            "retry" if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) => {
                let milliseconds = value.parse::<u64>().unwrap_or(u64::MAX);
                self.retry_ms = Some(milliseconds);
                history.record(json!({"type":"retry","milliseconds":milliseconds}));
            }
            "data" => {
                // Dispatch removes the final LF, leaving only separators between data lines.
                if self.data.len() + value.len() > PAYLOAD_LIMIT {
                    return Err("SSE event data exceeds 2 MiB");
                }
                self.data.push_str(value);
                self.data.push('\n');
            }
            _ => {}
        }
        Ok(())
    }
}

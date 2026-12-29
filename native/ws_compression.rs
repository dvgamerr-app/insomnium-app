use std::{
    io::{self, Cursor, Read, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use tungstenite::{
    Bytes, Error, Message, WebSocket,
    protocol::frame::{
        Frame, FrameHeader,
        coding::{Data, OpCode},
    },
};

use super::{
    PAYLOAD_LIMIT, POLL_TIME,
    ws_transport::{Transport, WriteBudget},
};

const EXTENSIONS: HeaderName = HeaderName::from_static("sec-websocket-extensions");
const ENABLE: HeaderName = HeaderName::from_static("x-insomnium-websocket-compression");
const THRESHOLD: HeaderName =
    HeaderName::from_static("x-insomnium-websocket-compression-threshold");
const COMPRESSED_LIMIT: usize = PAYLOAD_LIMIT + 64 * 1024;
const FRAGMENT_LIMIT: usize = 4096;
const RECEIVE_FRAMES_PER_TURN: usize = 32;
const OUTBOUND_FRAGMENT_SIZE: usize = 16 * 1024;
const SYNC_TAIL: [u8; 4] = [0x00, 0x00, 0xff, 0xff];
const FINAL_BLOCK: [u8; 5] = [0x01, 0x00, 0x00, 0xff, 0xff];

pub(super) struct Options {
    threshold: usize,
}

impl Options {
    pub(super) fn parse(headers: &mut HeaderMap) -> Result<Option<Self>, String> {
        fn take(headers: &mut HeaderMap, name: &HeaderName) -> Result<Option<HeaderValue>, String> {
            if headers.get_all(name).iter().count() > 1 {
                return Err(format!("Duplicate WebSocket option {name}"));
            }
            Ok(headers.remove(name))
        }

        let enabled = take(headers, &ENABLE)?;
        let threshold = take(headers, &THRESHOLD)?;
        let enabled = match enabled.as_ref().map(HeaderValue::to_str).transpose() {
            Ok(None | Some("off")) => false,
            Ok(Some("on")) => true,
            _ => return Err("WebSocket compression option must be on or off".into()),
        };
        if !enabled {
            if threshold.is_some() {
                return Err("Enable WebSocket compression before setting a threshold".into());
            }
            return Ok(None);
        }
        let threshold = match threshold {
            Some(value) => value
                .to_str()
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|value| *value <= PAYLOAD_LIMIT)
                .ok_or("WebSocket compression threshold must be 0 to 2097152 bytes")?,
            None => 1024,
        };
        Ok(Some(Self { threshold }))
    }

    pub(super) fn offer(headers: &mut HeaderMap) {
        headers.insert(EXTENSIONS, HeaderValue::from_static(
            "permessage-deflate; client_max_window_bits; client_no_context_takeover; server_no_context_takeover"
        ));
    }
}

pub(super) struct Wire<'a> {
    transport: Transport<'a>,
    cancel: &'a AtomicBool,
    threshold: Option<usize>,
    staged: Vec<u8>,
    ready: Vec<u8>,
    ready_offset: usize,
    prepared: Option<Deflate>,
    fragments: Option<Fragments>,
    plain_fragments: usize,
    read_deadline: Instant,
    read_frames_left: usize,
}

struct Fragments {
    opcode: OpCode,
    count: usize,
    payload: Vec<u8>,
}

impl<'a> Wire<'a> {
    pub(super) fn new(
        transport: Transport<'a>,
        headers: &HeaderMap,
        options: Option<Options>,
        cancel: &'a AtomicBool,
    ) -> io::Result<Self> {
        let mut extensions = headers.get_all(EXTENSIONS).iter();
        let first = extensions.next();
        if extensions.next().is_some() {
            return Err(invalid(
                "WebSocket peer returned duplicate extension headers",
            ));
        }
        if options.is_none() && first.is_some() {
            return Err(invalid(
                "WebSocket peer returned an extension that was not offered",
            ));
        }
        let prepared = first
            .map(|header| {
                let header = header
                    .to_str()
                    .map_err(|_| invalid("Invalid WebSocket extension header"))?;
                Deflate::negotiate(header)
            })
            .transpose()?;
        Ok(Self {
            transport,
            cancel,
            threshold: options.map(|options| options.threshold),
            staged: Vec::new(),
            ready: Vec::new(),
            ready_offset: 0,
            prepared,
            fragments: None,
            plain_fragments: 0,
            read_deadline: Instant::now(),
            read_frames_left: 0,
        })
    }

    pub(super) fn negotiated(&self) -> bool {
        self.prepared.is_some()
    }
    fn next_frame(&mut self) -> io::Result<bool> {
        let mut cursor = Cursor::new(&self.staged);
        let Some((mut header, length)) = FrameHeader::parse(&mut cursor).map_err(ws_invalid)?
        else {
            return Ok(false);
        };
        let header_len = cursor.position() as usize;
        if header.mask.is_some() || header.rsv2 || header.rsv3 || header.len(length) != header_len {
            return Err(invalid("Malformed WebSocket server frame"));
        }
        if matches!(header.opcode, OpCode::Control(_))
            && (header.rsv1 || !header.is_final || length > 125)
        {
            return Err(invalid("Malformed WebSocket control frame"));
        }
        let compressed = header.rsv1
            || (header.opcode == OpCode::Data(Data::Continue) && self.fragments.is_some());
        let limit = if compressed {
            COMPRESSED_LIMIT
        } else {
            PAYLOAD_LIMIT
        };
        if header.rsv1 && self.prepared.is_none() {
            return Err(invalid("WebSocket compression was not negotiated"));
        }
        let length = usize::try_from(length)
            .ok()
            .filter(|length| *length <= limit)
            .ok_or_else(|| invalid("WebSocket frame exceeds the wire limit"))?;
        let end = header_len + length;
        let payload = match self.staged.get(header_len..end) {
            Some(payload) => payload,
            None => return Ok(false),
        };
        match header.opcode {
            OpCode::Data(Data::Text | Data::Binary) => {
                if self.fragments.is_some() || self.plain_fragments != 0 {
                    return Err(invalid(
                        "WebSocket new message interrupted a fragmented message",
                    ));
                }
                if header.rsv1 {
                    let codec = self
                        .prepared
                        .as_mut()
                        .ok_or_else(|| invalid("WebSocket compression was not negotiated"))?;
                    if header.is_final {
                        let message = codec.inflate(payload, self.cancel)?;
                        header.rsv1 = false;
                        header
                            .format(message.len() as u64, &mut self.ready)
                            .map_err(ws_invalid)?;
                        self.ready.extend_from_slice(&message);
                    } else {
                        self.fragments = Some(Fragments {
                            opcode: header.opcode,
                            count: 1,
                            payload: payload.to_vec(),
                        });
                    }
                } else {
                    self.plain_fragments = usize::from(!header.is_final);
                    self.ready.extend_from_slice(&self.staged[..end]);
                }
            }
            OpCode::Data(Data::Continue) => {
                if header.rsv1 {
                    return Err(invalid("WebSocket continuation frame set RSV1"));
                }
                if let Some(fragments) = &mut self.fragments {
                    if fragments.count >= FRAGMENT_LIMIT
                        || fragments.payload.len() + length > COMPRESSED_LIMIT
                    {
                        return Err(invalid(
                            "WebSocket compressed fragments exceed the wire limit",
                        ));
                    }
                    fragments.count += 1;
                    fragments.payload.extend_from_slice(payload);
                    if header.is_final {
                        let fragments = self
                            .fragments
                            .take()
                            .ok_or_else(|| invalid("Missing WebSocket fragments"))?;
                        let message = self
                            .prepared
                            .as_mut()
                            .ok_or_else(|| invalid("WebSocket compression was not negotiated"))?
                            .inflate(&fragments.payload, self.cancel)?;
                        header.opcode = fragments.opcode;
                        header
                            .format(message.len() as u64, &mut self.ready)
                            .map_err(ws_invalid)?;
                        self.ready.extend_from_slice(&message);
                    }
                } else {
                    if self.plain_fragments == 0 {
                        return Err(invalid("Unexpected WebSocket continuation frame"));
                    }
                    if self.plain_fragments >= FRAGMENT_LIMIT {
                        return Err(invalid("WebSocket fragments exceed the frame limit"));
                    }
                    self.plain_fragments = if header.is_final {
                        0
                    } else {
                        self.plain_fragments + 1
                    };
                    self.ready.extend_from_slice(&self.staged[..end]);
                }
            }
            OpCode::Control(_) => {
                self.ready.extend_from_slice(&self.staged[..end]);
            }
            _ => return Err(invalid("Malformed WebSocket opcode or control frame")),
        }
        self.staged.drain(..end);
        Ok(true)
    }
}

impl Read for Wire<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        loop {
            if self.cancel.load(Ordering::Relaxed) || Instant::now() >= self.read_deadline {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            if self.ready_offset < self.ready.len() {
                let length = output.len().min(self.ready.len() - self.ready_offset);
                output[..length]
                    .copy_from_slice(&self.ready[self.ready_offset..self.ready_offset + length]);
                self.ready_offset += length;
                return Ok(length);
            }
            self.ready.clear();
            self.ready_offset = 0;
            if self.read_frames_left == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            if self.next_frame()? {
                self.read_frames_left -= 1;
            } else {
                let mut bytes = [0; 16 * 1024];
                let count = self.transport.read_until(&mut bytes, self.read_deadline)?;
                if count == 0 {
                    if !self.staged.is_empty()
                        || self.fragments.is_some()
                        || self.plain_fragments != 0
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Incomplete WebSocket frame",
                        ));
                    }
                    return Ok(0);
                }
                self.staged.extend_from_slice(&bytes[..count]);
            }
        }
    }
}

impl Write for Wire<'_> {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        self.transport.write(input)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.transport.flush()
    }
}

pub(super) fn receive(socket: &mut WebSocket<Wire<'_>>) -> Result<Message, Error> {
    let wire = socket.get_mut();
    wire.read_deadline = Instant::now() + POLL_TIME;
    wire.read_frames_left = RECEIVE_FRAMES_PER_TURN;
    socket.read()
}

pub(super) fn send(
    socket: &mut WebSocket<Wire<'_>>,
    message: Message,
    deadline: Instant,
) -> Result<(), Error> {
    with_deadline(socket, deadline, false, |socket| {
        write_message(socket, message)
    })
}

pub(super) fn flush(socket: &mut WebSocket<Wire<'_>>, timeout: Duration) -> Result<(), Error> {
    with_deadline(socket, Instant::now() + timeout, false, WebSocket::flush)
}

pub(super) fn disconnect(socket: &mut WebSocket<Wire<'_>>) -> Result<(), Error> {
    with_deadline(socket, Instant::now() + POLL_TIME, true, |socket| {
        socket.close(None)
    })
}

fn with_deadline<'a>(
    socket: &mut WebSocket<Wire<'a>>,
    deadline: Instant,
    ignore_cancel: bool,
    operation: impl FnOnce(&mut WebSocket<Wire<'a>>) -> Result<(), Error>,
) -> Result<(), Error> {
    let budget = WriteBudget {
        deadline,
        ignore_cancel,
    };
    let transport = &mut socket.get_mut().transport;
    transport.check_budget(budget)?;
    transport.set_budget(Some(budget));
    let result = operation(socket);
    let transport = &mut socket.get_mut().transport;
    transport.set_budget(None);
    result?;
    transport.check_budget(budget)?;
    Ok(())
}
fn write_message(socket: &mut WebSocket<Wire<'_>>, message: Message) -> Result<(), Error> {
    let Some(threshold) = socket.get_ref().threshold else {
        return socket.send(message);
    };
    let (opcode, payload) = match message {
        Message::Text(text) => (OpCode::Data(Data::Text), Bytes::from(text)),
        Message::Binary(bytes) => (OpCode::Data(Data::Binary), bytes),
        control => return socket.send(control),
    };
    let compressed =
        !payload.is_empty() && payload.len() >= threshold && socket.get_ref().negotiated();
    let payload = if compressed {
        let cancel = socket.get_ref().cancel;
        let codec = socket
            .get_mut()
            .prepared
            .as_mut()
            .ok_or_else(|| invalid("WebSocket compression was not negotiated"))?;
        Bytes::from(codec.deflate(&payload, cancel)?)
    } else {
        payload
    };
    if payload.is_empty() {
        return socket.send(Message::Frame(Frame::message(payload, opcode, true)));
    }
    let fragments = payload.len().div_ceil(OUTBOUND_FRAGMENT_SIZE);
    for index in 0..fragments {
        if socket.get_ref().cancel.load(Ordering::Relaxed) {
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        let start = index * OUTBOUND_FRAGMENT_SIZE;
        let end = (start + OUTBOUND_FRAGMENT_SIZE).min(payload.len());
        let mut frame = Frame::message(
            payload.slice(start..end),
            if index == 0 {
                opcode
            } else {
                OpCode::Data(Data::Continue)
            },
            index + 1 == fragments,
        );
        frame.header_mut().rsv1 = index == 0 && compressed;
        socket.write(Message::Frame(frame))?;
    }
    socket.flush()
}

struct Deflate {
    compressor: Compress,
    client_reset: bool,
    server_reset: bool,
    window: u8,
    dictionary: Vec<u8>,
}

impl Deflate {
    fn negotiate(header: &str) -> io::Result<Self> {
        let mut params = header.trim().split(';').map(str::trim);
        if !params
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("permessage-deflate"))
        {
            return Err(invalid("WebSocket peer returned an unsupported extension"));
        }
        let mut client_reset = false;
        let mut server_reset = false;
        let mut client_bits = None;
        let mut server_bits = None;
        for param in params {
            let (name, value) = match param.split_once('=') {
                Some((name, value)) => (name.trim(), Some(value.trim())),
                None => (param, None),
            };
            match name.to_ascii_lowercase().as_str() {
                "client_no_context_takeover" if !client_reset && value.is_none() => {
                    client_reset = true
                }
                "server_no_context_takeover" if !server_reset && value.is_none() => {
                    server_reset = true
                }
                "client_max_window_bits" if client_bits.is_none() => {
                    client_bits = Some(window_bits(value)?)
                }
                "server_max_window_bits" if server_bits.is_none() => {
                    server_bits = Some(window_bits(value)?)
                }
                _ => {
                    return Err(invalid(
                        "WebSocket peer returned invalid permessage-deflate parameters",
                    ));
                }
            }
        }
        Ok(Self {
            compressor: Compress::new_with_window_bits(
                Compression::fast(),
                false,
                client_bits.unwrap_or(15),
            ),
            client_reset,
            server_reset,
            window: server_bits.unwrap_or(15),
            dictionary: Vec::new(),
        })
    }

    fn deflate(&mut self, data: &[u8], cancel: &AtomicBool) -> io::Result<Vec<u8>> {
        if self.client_reset {
            self.compressor.reset();
        }
        let mut output = Vec::new();
        let mut offset = 0;
        let mut chunk = [0; 16 * 1024];
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let before = (self.compressor.total_in(), self.compressor.total_out());
            self.compressor
                .compress(&data[offset..], &mut chunk, FlushCompress::Sync)
                .map_err(|_| invalid("Could not compress WebSocket message"))?;
            let read = (self.compressor.total_in() - before.0) as usize;
            let wrote = (self.compressor.total_out() - before.1) as usize;
            offset += read;
            if output.len() + wrote > COMPRESSED_LIMIT {
                return Err(invalid(
                    "Compressed WebSocket payload exceeds the wire limit",
                ));
            }
            output.extend_from_slice(&chunk[..wrote]);
            if offset == data.len() && wrote < chunk.len() {
                let size = output
                    .strip_suffix(&SYNC_TAIL)
                    .ok_or_else(|| invalid("Missing WebSocket DEFLATE sync marker"))?
                    .len();
                output.truncate(size);
                return Ok(output);
            }
            if read == 0 && wrote == 0 {
                return Err(invalid("WebSocket compression made no progress"));
            }
        }
    }

    fn inflate(&mut self, data: &[u8], cancel: &AtomicBool) -> io::Result<Vec<u8>> {
        if self.server_reset {
            self.dictionary.clear();
        }
        let mut compressed = Vec::with_capacity(data.len() + SYNC_TAIL.len() + FINAL_BLOCK.len());
        compressed.extend_from_slice(data);
        compressed.extend_from_slice(&SYNC_TAIL);
        // Finish a private inflater to check that the message ends on a complete DEFLATE block.
        compressed.extend_from_slice(&FINAL_BLOCK);
        let mut inflater = Decompress::new_with_window_bits(false, self.window);
        let mut output = Vec::new();
        let mut offset = 0;
        let mut chunk = [0; 16 * 1024];
        let mut segments = 0;
        self.seed_dictionary(&mut inflater, &[])?;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let before = (inflater.total_in(), inflater.total_out());
            let result = inflater
                .decompress(&compressed[offset..], &mut chunk, FlushDecompress::None)
                .map_err(|_| invalid("Invalid compressed WebSocket payload"))?;
            let read = (inflater.total_in() - before.0) as usize;
            let wrote = (inflater.total_out() - before.1) as usize;
            offset += read;
            if output.len() + wrote > PAYLOAD_LIMIT {
                return Err(invalid("Decompressed WebSocket payload exceeds 2 MiB"));
            }
            output.extend_from_slice(&chunk[..wrote]);

            if result == Status::StreamEnd {
                if offset == compressed.len() {
                    if !self.server_reset {
                        self.dictionary = history(&self.dictionary, &output, 1 << self.window);
                    }
                    return Ok(output);
                }
                if offset > data.len() || read == 0 && wrote == 0 || segments >= FRAGMENT_LIMIT {
                    return Err(invalid(
                        "Invalid DEFLATE block boundary in WebSocket message",
                    ));
                }
                segments += 1;
                inflater.reset(false);
                self.seed_dictionary(&mut inflater, &output)?;
            } else if read == 0 && wrote == 0 {
                return Err(invalid("Truncated compressed WebSocket payload"));
            }
        }
    }

    fn seed_dictionary(&self, inflater: &mut Decompress, output: &[u8]) -> io::Result<()> {
        let dictionary = history(&self.dictionary, output, 1 << self.window);
        if !dictionary.is_empty() {
            inflater
                .set_dictionary(&dictionary)
                .map_err(|_| invalid("Invalid WebSocket DEFLATE dictionary"))?;
        }
        Ok(())
    }
}

fn history(previous: &[u8], current: &[u8], limit: usize) -> Vec<u8> {
    let current = &current[current.len().saturating_sub(limit)..];
    let previous = &previous[previous.len().saturating_sub(limit - current.len())..];
    [previous, current].concat()
}

fn window_bits(value: Option<&str>) -> io::Result<u8> {
    value
        .and_then(|value| {
            value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .or(Some(value))
        })
        .and_then(|value| value.parse::<u8>().ok())
        .filter(|value| (9..=15).contains(value))
        .ok_or_else(|| invalid("WebSocket DEFLATE window must be between 9 and 15 bits"))
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn ws_invalid(error: Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

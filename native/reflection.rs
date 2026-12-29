use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use prost::{
    Message,
    bytes::Buf as _,
    encoding::{DecodeContext, WireType, decode_key, decode_varint, skip_field},
};
use prost_reflect::DescriptorPool;
use prost_types::FileDescriptorProto;
use tonic::{
    Code, Status,
    client::Grpc,
    codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder, Streaming},
    codegen::http::uri::PathAndQuery,
    metadata::MetadataMap,
    transport::Channel,
};

use crate::grpc::CheckedChannel;

const V1: &str = "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo";
const V1_ALPHA: &str = "/grpc.reflection.v1alpha.ServerReflection/ServerReflectionInfo";
const FILE_LIMIT: usize = 1024;
const FILE_SIZE_LIMIT: usize = 2 * 1024 * 1024;
const SCHEMA_LIMIT: usize = 8 * 1024 * 1024;
const WIRE_LIMIT: usize = 32 * 1024 * 1024;
const QUERY_LIMIT: usize = 4096;
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(20);

pub async fn discover(
    channel: Channel,
    metadata: &MetadataMap,
    service: Option<&str>,
    cancel: &AtomicBool,
) -> Result<DescriptorPool, String> {
    use futures_util::future::{Either, select};
    if cancel.load(Ordering::Relaxed) {
        return Err("Request cancelled".into());
    }
    let discovery = std::pin::pin!(discover_inner(channel, metadata, service, cancel));
    let cancelled = std::pin::pin!(async {
        while !cancel.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    });
    match tokio::time::timeout(DISCOVERY_TIMEOUT, select(cancelled, discovery)).await {
        Ok(Either::Left(_)) => Err("Request cancelled".into()),
        Ok(Either::Right((result, _))) => result,
        Err(_) => Err("gRPC reflection discovery timed out".into()),
    }
}

async fn discover_inner(
    channel: Channel,
    metadata: &MetadataMap,
    service: Option<&str>,
    cancel: &AtomicBool,
) -> Result<DescriptorPool, String> {
    if service.is_some_and(|name| !valid_service(name)) {
        return Err("Invalid requested gRPC reflection service name".into());
    }
    let mut client = ReflectionClient {
        grpc: Grpc::new(CheckedChannel(channel, None)).max_decoding_message_size(SCHEMA_LIMIT),
        metadata,
        path: V1,
        cancel,
        stream: None,
        deadline: Instant::now() + DISCOVERY_TIMEOUT,
        wire_budget: Arc::new(AtomicUsize::new(WIRE_LIMIT)),
        sent: 0,
    };
    let first = match service {
        Some(service) => Query::Symbol(service.to_owned()),
        None => Query::ListServices(String::new()),
    };
    let first = match client.query(first.clone()).await {
        Err(error) if error.code() == Code::Unimplemented => {
            client.stream = None;
            client.path = V1_ALPHA;
            client.query(first).await
        }
        result => result,
    }
    .map_err(display_error)?;

    let mut files = Files::default();
    match (service, first) {
        (Some(name), Reply::Descriptor(files_reply)) => {
            files.add(files_reply)?;
            if !files.services.contains(name) {
                return Err("gRPC reflection schema did not describe the requested service".into());
            }
        }
        (None, Reply::Services(services)) => {
            if services.items.len() > FILE_LIMIT {
                return Err("gRPC reflection exceeds 1024 advertised services".into());
            }
            let services = services
                .items
                .into_iter()
                .map(|item| item.name)
                .collect::<BTreeSet<_>>();
            for name in services {
                if !valid_service(&name) {
                    return Err("gRPC reflection returned an invalid service name".into());
                }
                if !files.services.contains(&name) {
                    let reply = client
                        .query(Query::Symbol(name.clone()))
                        .await
                        .map_err(display_error)?;
                    files.add(descriptors(reply)?)?;
                    if !files.services.contains(&name) {
                        return Err(format!(
                            "gRPC reflection did not describe advertised service {name}"
                        ));
                    }
                }
            }
        }
        _ => return Err("gRPC reflection returned an unexpected response kind".into()),
    }
    while let Some(name) = files.pending.pop_first() {
        let reply = client
            .query(Query::Filename(name.clone()))
            .await
            .map_err(display_error)?;
        files.add(descriptors(reply)?)?;
        if !files.entries.contains_key(&name) {
            return Err(format!("gRPC reflection did not return dependency {name}"));
        }
    }
    client.finish().await.map_err(display_error)?;
    client.check_cancel().map_err(display_error)?;
    let wire = DescriptorSetWire {
        files: files.entries.into_values().collect(),
    }
    .encode_to_vec();
    let pool = DescriptorPool::decode(wire.as_slice())
        .map_err(|error| format!("Invalid gRPC reflection descriptor set: {error}"))?;
    client.check_cancel().map_err(display_error)?;
    Ok(pool)
}

fn descriptors(reply: Reply) -> Result<DescriptorReply, String> {
    match reply {
        Reply::Descriptor(files) => Ok(files),
        _ => Err("gRPC reflection returned an unexpected response kind".into()),
    }
}

fn valid_service(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 1024
        && name.split('.').all(|part| {
            let mut chars = part.bytes();
            chars
                .next()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
                && chars.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
}

fn valid_file(name: &str) -> bool {
    name.len() <= 1024
        && name.ends_with(".proto")
        && name.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        })
}

#[derive(Default)]
struct Files {
    entries: BTreeMap<String, Vec<u8>>,
    services: BTreeSet<String>,
    pending: BTreeSet<String>,
    bytes: usize,
}

impl Files {
    fn add(&mut self, reply: DescriptorReply) -> Result<(), String> {
        if reply.files.is_empty() {
            return Err("gRPC reflection returned no file descriptors".into());
        }
        if reply.files.len() > FILE_LIMIT {
            return Err("gRPC reflection returned over 1024 file descriptors".into());
        }
        for raw in reply.files {
            if raw.len() > FILE_SIZE_LIMIT {
                return Err("A gRPC reflection file descriptor exceeds 2 MiB".into());
            }
            let file = FileDescriptorProto::decode(raw.as_slice())
                .map_err(|error| format!("Invalid gRPC reflection file descriptor: {error}"))?;
            let name = file.name();
            if !valid_file(name) {
                return Err("gRPC reflection returned an invalid file name".into());
            }
            if let Some(previous) = self.entries.get(name) {
                if previous != &raw {
                    return Err(format!(
                        "gRPC reflection returned conflicting descriptors for {name}"
                    ));
                }
                continue;
            }
            if self.entries.len() >= FILE_LIMIT || self.bytes + raw.len() > SCHEMA_LIMIT {
                return Err("gRPC reflection schema exceeds 1024 files or 8 MiB".into());
            }
            self.pending.remove(name);
            let mut dependencies = BTreeSet::new();
            for dependency in &file.dependency {
                if !valid_file(dependency) || dependency == name || !dependencies.insert(dependency)
                {
                    return Err(
                        "gRPC reflection returned an invalid or duplicate dependency file name"
                            .into(),
                    );
                }
                if !self.entries.contains_key(dependency) {
                    self.pending.insert(dependency.clone());
                    if self.pending.len() + self.entries.len() + 1 > FILE_LIMIT {
                        return Err("gRPC reflection schema exceeds 1024 files".into());
                    }
                }
            }
            for service in &file.service {
                let full_name = if file.package().is_empty() {
                    service.name().to_owned()
                } else {
                    format!("{}.{}", file.package(), service.name())
                };
                if !valid_service(&full_name) {
                    return Err(
                        "gRPC reflection descriptor contains an invalid service name".into(),
                    );
                }
                self.services.insert(full_name);
                if self.services.len() > FILE_LIMIT {
                    return Err("gRPC reflection schema exceeds 1024 services".into());
                }
            }
            self.bytes += raw.len();
            self.entries.insert(name.to_owned(), raw);
        }
        Ok(())
    }
}

struct ReflectionClient<'a> {
    grpc: Grpc<CheckedChannel>,
    metadata: &'a MetadataMap,
    path: &'static str,
    cancel: &'a AtomicBool,
    stream: Option<ReflectionStream>,
    deadline: Instant,
    wire_budget: Arc<AtomicUsize>,
    sent: usize,
}

struct ReflectionStream {
    requests: tokio::sync::mpsc::Sender<ReflectionRequest>,
    replies: Streaming<ReflectionResponse>,
}

impl ReflectionClient<'_> {
    fn check_cancel(&self) -> Result<(), Status> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Status::cancelled("Request cancelled"));
        }
        Ok(())
    }

    fn count_query(&mut self) -> Result<(), Status> {
        self.check_cancel()?;
        if self.sent == QUERY_LIMIT {
            return Err(Status::resource_exhausted(
                "Reflection exceeds 4096 queries",
            ));
        }
        self.sent += 1;
        Ok(())
    }

    async fn query(&mut self, query: Query) -> Result<Reply, Status> {
        self.count_query()?;
        let message = ReflectionRequest {
            query: Some(query.clone()),
        };
        if let Some(stream) = &mut self.stream {
            let sent = stream.requests.send(message.clone()).await.is_ok();
            if let Some(reply) = stream.replies.message().await? {
                if !sent {
                    return Err(Status::data_loss(
                        "Reflection returned an unsolicited response",
                    ));
                }
                return reply.validate(&query);
            }
            // Some servers close after each reply; reflection requests are read-only.
            self.stream = None;
            self.count_query()?;
        }
        let mut stream = self.open(message).await?;
        let reply = stream
            .replies
            .message()
            .await?
            .ok_or_else(|| Status::data_loss("Reflection returned no response"))?;
        self.stream = Some(stream);
        reply.validate(&query)
    }

    async fn open(&mut self, message: ReflectionRequest) -> Result<ReflectionStream, Status> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Status::deadline_exceeded("Reflection discovery timed out"));
        }
        self.grpc
            .ready()
            .await
            .map_err(|_| Status::unavailable("Reflection endpoint is unavailable"))?;
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        sender
            .try_send(message)
            .map_err(|_| Status::internal("Could not queue reflection request"))?;
        let stream = futures_util::stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|message| (message, receiver))
        });
        let mut request = tonic::Request::new(stream);
        *request.metadata_mut() = self.metadata.clone();
        request.set_timeout(remaining);
        let replies = self
            .grpc
            .streaming(
                request,
                PathAndQuery::from_static(self.path),
                ReflectionCodec(self.wire_budget.clone()),
            )
            .await?
            .into_inner();
        Ok(ReflectionStream {
            requests: sender,
            replies,
        })
    }

    async fn finish(&mut self) -> Result<(), Status> {
        if let Some(ReflectionStream {
            requests,
            mut replies,
        }) = self.stream.take()
        {
            drop(requests);
            if replies.message().await?.is_some() {
                return Err(Status::data_loss(
                    "Reflection returned an unsolicited response",
                ));
            }
        }
        Ok(())
    }
}

fn display_error(error: Status) -> String {
    format!("gRPC reflection {:?}: {}", error.code(), error.message())
}

// HTTP/2 method paths differ between reflection versions, but these message fields share wire tags.
#[derive(Clone, PartialEq, Message)]
struct ReflectionRequest {
    #[prost(oneof = "Query", tags = "3, 4, 7")]
    query: Option<Query>,
}

#[derive(Clone, PartialEq, prost::Oneof)]
enum Query {
    #[prost(string, tag = "3")]
    Filename(String),
    #[prost(string, tag = "4")]
    Symbol(String),
    #[prost(string, tag = "7")]
    ListServices(String),
}

#[derive(Clone, PartialEq, Message)]
struct ReflectionResponse {
    #[prost(message, optional, tag = "2")]
    request: Option<ReflectionRequest>,
    #[prost(oneof = "Reply", tags = "4, 5, 6, 7")]
    reply: Option<Reply>,
}

#[derive(Clone, PartialEq, prost::Oneof)]
enum Reply {
    #[prost(message, tag = "4")]
    Descriptor(DescriptorReply),
    #[prost(message, tag = "5")]
    Extensions(UnsupportedReply),
    #[prost(message, tag = "6")]
    Services(ServicesReply),
    #[prost(message, tag = "7")]
    Error(ErrorReply),
}

impl ReflectionResponse {
    fn validate(self, expected: &Query) -> Result<Reply, Status> {
        if self
            .request
            .is_some_and(|request| request.query.as_ref() != Some(expected))
        {
            return Err(Status::data_loss("Reflection echoed a mismatched request"));
        }
        match (expected, self.reply) {
            (_, Some(Reply::Error(error))) => {
                if !(1..=16).contains(&error.code) {
                    return Err(Status::data_loss(
                        "Reflection returned an invalid error status",
                    ));
                }
                if error.message.len() > 4096 {
                    return Err(Status::data_loss(
                        "Reflection returned an oversized error message",
                    ));
                }
                Err(Status::new(Code::from_i32(error.code), error.message))
            }
            (Query::ListServices(_), Some(reply @ Reply::Services(_))) => Ok(reply),
            (Query::Filename(_) | Query::Symbol(_), Some(reply @ Reply::Descriptor(_))) => {
                Ok(reply)
            }
            (_, None) => Err(Status::data_loss("Reflection returned no response payload")),
            _ => Err(Status::data_loss(
                "Reflection returned an unexpected response kind",
            )),
        }
    }
}

#[derive(Clone, PartialEq, Message)]
struct UnsupportedReply {}

#[derive(Clone, PartialEq, Message)]
struct DescriptorReply {
    #[prost(bytes = "vec", repeated, tag = "1")]
    files: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct ServicesReply {
    #[prost(message, repeated, tag = "1")]
    items: Vec<Service>,
}

#[derive(Clone, PartialEq, Message)]
struct Service {
    #[prost(string, tag = "1")]
    name: String,
}

#[derive(Clone, PartialEq, Message)]
struct ErrorReply {
    #[prost(int32, tag = "1")]
    code: i32,
    #[prost(string, tag = "2")]
    message: String,
}

#[derive(Clone, PartialEq, Message)]
struct DescriptorSetWire {
    #[prost(bytes = "vec", repeated, tag = "1")]
    files: Vec<Vec<u8>>,
}

#[derive(Clone)]
struct ReflectionCodec(Arc<AtomicUsize>);

impl Codec for ReflectionCodec {
    type Encode = ReflectionRequest;
    type Decode = ReflectionResponse;
    type Encoder = Self;
    type Decoder = Self;

    fn encoder(&mut self) -> Self::Encoder {
        self.clone()
    }
    fn decoder(&mut self) -> Self::Decoder {
        self.clone()
    }
}

impl Encoder for ReflectionCodec {
    type Item = ReflectionRequest;
    type Error = Status;

    fn encode(&mut self, message: Self::Item, buf: &mut EncodeBuf<'_>) -> Result<(), Status> {
        message
            .encode(buf)
            .map_err(|error| Status::internal(error.to_string()))
    }
}

impl Decoder for ReflectionCodec {
    type Item = ReflectionResponse;
    type Error = Status;

    fn decode(&mut self, buf: &mut DecodeBuf<'_>) -> Result<Option<Self::Item>, Status> {
        let size = buf.remaining();
        self.0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |remaining| {
                remaining.checked_sub(size)
            })
            .map_err(|_| Status::resource_exhausted("Reflection responses exceed 32 MiB"))?;
        let bytes = buf.copy_to_bytes(size);
        validate_wire(&bytes)?;
        ReflectionResponse::decode(bytes)
            .map(Some)
            .map_err(|error| Status::data_loss(error.to_string()))
    }
}

fn validate_wire(mut bytes: &[u8]) -> Result<(), Status> {
    let mut echoes = 0;
    let mut replies = 0;
    while !bytes.is_empty() {
        let (tag, wire) = decode_key(&mut bytes).map_err(wire_error)?;
        match tag {
            2 => {
                echoes += 1;
                if echoes > 1 {
                    return Err(Status::data_loss(
                        "Reflection returned multiple echoed requests",
                    ));
                }
                let nested = delimited(wire, &mut bytes)?;
                limited_fields(nested, 3..=7, 1, 1024)?;
            }
            4..=7 => {
                replies += 1;
                if replies > 1 {
                    return Err(Status::data_loss(
                        "Reflection returned duplicate response payloads",
                    ));
                }
                let nested = delimited(wire, &mut bytes)?;
                match tag {
                    4 => limited_fields(nested, 1..=1, FILE_LIMIT, FILE_SIZE_LIMIT)?,
                    6 => limited_fields(nested, 1..=1, FILE_LIMIT, 2048)?,
                    7 if nested.len() > 8192 => {
                        return Err(Status::data_loss(
                            "Reflection returned an oversized error message",
                        ));
                    }
                    _ => {}
                }
            }
            _ => skip_field(wire, tag, &mut bytes, DecodeContext::default()).map_err(wire_error)?,
        }
    }
    Ok(())
}

fn limited_fields(
    mut bytes: &[u8],
    tags: std::ops::RangeInclusive<u32>,
    limit: usize,
    max_size: usize,
) -> Result<(), Status> {
    let mut count = 0;
    while !bytes.is_empty() {
        let (tag, wire) = decode_key(&mut bytes).map_err(wire_error)?;
        if tags.contains(&tag) {
            let field = delimited(wire, &mut bytes)?;
            count += 1;
            if count > limit || field.len() > max_size {
                return Err(Status::resource_exhausted(
                    "Reflection response fields exceed count or size limits",
                ));
            }
        } else {
            skip_field(wire, tag, &mut bytes, DecodeContext::default()).map_err(wire_error)?;
        }
    }
    Ok(())
}

fn delimited<'a>(wire: WireType, bytes: &mut &'a [u8]) -> Result<&'a [u8], Status> {
    if wire != WireType::LengthDelimited {
        return Err(Status::data_loss(
            "Reflection response field has the wrong wire type",
        ));
    }
    let length = decode_varint(bytes).map_err(wire_error)?;
    if length > bytes.len() as u64 {
        return Err(Status::data_loss(
            "Reflection response field exceeds its wire frame",
        ));
    }
    let (nested, remaining) = bytes.split_at(length as usize);
    *bytes = remaining;
    Ok(nested)
}

fn wire_error(error: prost::DecodeError) -> Status {
    Status::data_loss(error.to_string())
}

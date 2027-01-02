use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    error::Error as _,
    fmt::Write as _,
    future::{Future as _, poll_fn},
    io::Read as _,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, TryRecvError},
    },
    task::{Context, Poll, ready},
    time::{Duration, Instant},
};

use base64::{
    Engine as _, alphabet,
    engine::{
        DecodePaddingMode,
        general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD, STANDARD_NO_PAD},
    },
};
use futures_util::{StreamExt as _, stream::FuturesUnordered};
use http_body::{Body as _, Frame};
use prost::Message;
use prost_reflect::{
    DescriptorPool, DeserializeOptions, DynamicMessage, Kind, MapKey, MessageDescriptor,
    MethodDescriptor, ReflectMessage, SerializeOptions, Value as ProtoValue,
};
use protox::{
    Compiler,
    file::{File, FileResolver, GoogleFileResolver},
};
use serde::{
    Serialize, Serializer,
    ser::{SerializeMap as _, SerializeSeq as _},
};
use tonic::{
    Status,
    client::Grpc,
    codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder, Streaming},
    codegen::{
        BoxFuture, Bytes, Service,
        http::{self, HeaderMap, HeaderValue, StatusCode, uri::PathAndQuery},
    },
    metadata::{Ascii, Binary, KeyAndValueRef, MetadataKey, MetadataMap, MetadataValue},
    transport::Channel,
};
use url::Url;

use crate::model::{Request, Response};

#[path = "grpc_dns.rs"]
mod grpc_dns;
#[path = "grpc_policy.rs"]
mod grpc_policy;
#[path = "grpc_session.rs"]
mod grpc_session;
#[path = "grpc_transport.rs"]
mod grpc_transport;
#[path = "orca.rs"]
mod orca;

use grpc_policy::{
    Health, Hedge, JsonMode, MAX_MESSAGE_BYTES, Policy, PolicyInput, Pushback, SCHEMA_TIMEOUT,
    SchemaSource,
};
use grpc_session::Checkout;
pub(crate) use grpc_session::{Owner, Session};
use grpc_transport::{DialOverrides, GrpcEndpoint};

const SCHEMA_NAME: &str = "request.proto";
const SCHEMA_LIMIT: usize = 8 * 1024 * 1024;
const SOURCE_FILE_LIMIT: usize = 2 * 1024 * 1024;
const SOURCE_COUNT_LIMIT: usize = 256;
const SCHEMA_ITEMS_LIMIT: usize = 4096;
const STREAM_MESSAGE_LIMIT: usize = 100;
const PER_CALL_REPLAY_LIMIT: usize = 1024 * 1024;
const TOTAL_REPLAY_LIMIT: usize = 16 * 1024 * 1024;
const DNS_CONFIG_LOOKUP_LIMIT: Duration = Duration::from_secs(3);
static REPLAY_BYTES: AtomicUsize = AtomicUsize::new(0);
const STATUS_DETAILS_COPY: &str = "x-insomnium-grpc-status-details-bin";
const LEGACY_BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

pub fn editor_summary(source: &str) -> String {
    let Ok((schema, policy)) = grpc_policy::decode(source) else {
        return "Check schema or policy in Params".into();
    };
    let mode = match policy.json_mode() {
        JsonMode::ProtoJson => "ProtoJSON",
        JsonMode::Legacy | JsonMode::LegacyReflection => "Legacy Long",
    };
    let origin = match schema {
        SchemaSource::Reflection => "Server reflection".to_owned(),
        SchemaSource::Single(_) => "Inline .proto".to_owned(),
        SchemaSource::Files { files, .. } => format!("Proto files ({})", files.len()),
    };
    format!("{origin} · {mode}")
}

pub fn set_json_mode(source: &str, legacy: bool) -> Result<String, String> {
    grpc_policy::set_json_mode(source, legacy, SCHEMA_NAME)
}

pub fn send(
    request: &Request,
    cancel: &AtomicBool,
    settings: &str,
    owner: &Owner,
) -> Result<Response, String> {
    let started = Instant::now();
    let timeline = crate::timeline::Timeline::current(started);
    check_cancel(cancel)?;
    owner.check()?;
    let url = parse_url(&request.url)?;
    let (service_name, method_name) = service_path(&url)
        .filter(|(_, method)| method.is_some())
        .ok_or("Expected gRPC path /package.Service/Method")?;
    let method_name = method_name.ok_or("Expected gRPC method name")?;
    let path: PathAndQuery = url
        .path()
        .parse()
        .map_err(|_| "Invalid gRPC method path".to_string())?;
    let metadata = metadata(request)?;
    let network = DialOverrides::parse(settings, cancel)?;
    let (source, policy) = grpc_policy::decode(&request.query)?;
    let schema_deadline = started + SCHEMA_TIMEOUT;
    let policy = select_policy(
        policy,
        &url,
        service_name,
        method_name,
        !metadata.is_empty(),
        &network,
        owner,
        cancel,
        schema_deadline,
    )?;
    let schema_time = schema_deadline.saturating_duration_since(Instant::now());
    run_with_timeout(Some(owner), cancel, schema_time + policy.timeout, async {
        timeline.mark("Resolving gRPC method");
        let (method, reflected_channel) = resolve_method(
            source,
            &url,
            service_name,
            method_name,
            &metadata,
            &network,
            &policy.discovered,
            owner,
            cancel,
            schema_deadline,
        )
        .await?;
        let (method, profile) = prepare_json_method(method, policy.json_mode)?;
        let server_streaming = method.is_server_streaming();
        if policy.retry.is_some() && method.is_client_streaming() {
            return Err("gRPC retryPolicy requires a single request message".into());
        }
        if policy.hedge.is_some() && (method.is_client_streaming() || server_streaming) {
            return Err("gRPC hedgingPolicy applies only to unary calls".into());
        }
        check_cancel(cancel)?;
        let body = request.body.trim();
        if body.len() > MAX_MESSAGE_BYTES {
            return Err("gRPC JSON request exceeds 20 MiB".into());
        }
        let input = if method.is_client_streaming() {
            RequestMessages::Stream(stream_messages(
                body,
                method.input(),
                policy.request_limit,
                cancel,
                policy.json_mode,
            )?)
        } else {
            let message = parse_message(
                if body.is_empty() { "{}" } else { body },
                method.input(),
                policy.json_mode,
            )
            .map_err(|error| format!("Invalid gRPC message JSON: {error}"))?;
            if message.encoded_len() > policy.request_limit {
                return Err("Encoded gRPC request exceeds the configured message limit".into());
            }
            RequestMessages::Single(message)
        };

        let (replay, replay_disabled) = match &input {
            RequestMessages::Single(message)
                if policy.retry.is_some() || policy.hedge.is_some() =>
            {
                match ReplayReservation::new(message.encoded_len()) {
                    Ok(reservation) => (Some(reservation), None),
                    Err(reason) => (None, Some(reason)),
                }
            }
            _ => (None, None),
        };
        let deadline = Instant::now() + policy.timeout;
        let observations = OrcaObservations::default();
        tokio::time::timeout(policy.timeout, with_orca(&policy, &network, owner, cancel, &observations, async {
            let mut connections = Vec::new();
            timeline.mark("Selecting gRPC channel");
            let (mut client, mut route) = match reflected_channel.filter(|_| policy.reuse_reflected_channel) {
                Some(channel) => {
                    let mut client = grpc_client(channel.connection.channel, &policy);
                    ready(&mut client).await?;
                    let origin = url.origin().ascii_serialization();
                    let endpoint = GrpcEndpoint::new(&url, &network)?;
                    connections.push(serde_json::json!({"endpoint":origin,"dialTarget":endpoint.dial_target(),"resolveOverride":endpoint.resolved_addresses(),"proxy":endpoint.proxy_target(),"outcome":"ready","peerSettingsAcknowledged":true,"reused":channel.reused}));
                    (client, origin)
                }
                None => select_channel(&policy, &network, owner, cancel, &mut connections, true).await?,
            };
            timeline.mark("> gRPC call");
            let mut attempts = Vec::new();
            let time_left = || deadline.saturating_duration_since(Instant::now());
            let result = match input {
                RequestMessages::Single(message) if replay.is_some() && policy.hedge.is_some() => {
                    let hedge = policy.hedge.as_ref().ok_or("gRPC hedging policy is missing")?;
                    let call = HedgedCall { policy: &policy, network: &network, owner, hedge, cancel, deadline, message, metadata, path, output: method.output(), profile: &profile };
                    let (result, winner) = call.run(client, route, &mut attempts, &mut connections).await?;
                    route = winner;
                    result
                }
                RequestMessages::Single(message) if replay.is_some() && policy.retry.is_some() => {
                    let retry = policy.retry.as_ref().ok_or("gRPC retry policy is missing")?;
                    let mut attempt = 1;
                    let mut backoff_attempt = 1;
                    loop {
                        check_cancel(cancel)?;
                        ready(&mut client).await?;
                        let mut call = grpc_request(message.clone(), replay_metadata(&metadata, attempt - 1), time_left());
                        let headers = server_streaming.then(InitialHeaders::default);
                        if let Some(headers) = &headers {
                            call.extensions_mut().insert(headers.clone());
                        }
                        match client.server_streaming(call, path.clone(), DynamicCodec(method.output())).await {
                            Ok(response) => {
                                let result = if server_streaming {
                                    capture_stream(response, cancel, None, &profile).await?
                                } else {
                                    committed_unary(response, &profile).await?
                                };
                                attempts.push(serde_json::json!({"attempt":attempt,"endpoint":route,"status":result.status,"committed":true}));
                                break result;
                            }
                            Err(status) => {
                                check_cancel(cancel)?;
                                if headers.is_some_and(|headers| headers.0.load(Ordering::Relaxed)) {
                                    let result = status_result(status);
                                    attempts.push(serde_json::json!({"attempt":attempt,"endpoint":route,"status":result.status,"committed":true}));
                                    break result;
                                }
                                let throttle = policy.retry_failure(&status);
                                let eligible = retry.delay(attempt, &status, &mut backoff_attempt).filter(|delay| *delay < time_left());
                                let delay = eligible.filter(|_| throttle.is_none_or(|(allowed, _)| allowed));
                                let orca = delay.and_then(|_| policy.observe_orca(
                                    &route, orca::Reading::from_metadata(status.metadata()), Instant::now()
                                ));
                                attempts.push(serde_json::json!({
                                    "attempt":attempt, "endpoint":route, "status":status_label(&status),
                                    "retryDelayMs":delay.map(|delay| delay.as_millis()),
                                    "retryThrottled":eligible.is_some() && delay.is_none(),
                                    "retryTokens":throttle.map(|(_, tokens)| tokens),
                                    "orcaReport":orca,
                                }));
                                if let Some(delay) = delay {
                                    policy.health(&route, status_health(&status), Instant::now());
                                    tokio::time::sleep(delay).await;
                                    match select_channel(&policy, &network, owner, cancel, &mut connections, true).await {
                                        Ok((next_client, next_route)) => {
                                            client = next_client;
                                            route = next_route;
                                        }
                                        Err(error) => {
                                            attempts.push(serde_json::json!({"retryConnectionError":error}));
                                            let mut result = status_result(status);
                                            result.health = Health::Neutral;
                                            break result;
                                        }
                                    }
                                    attempt += 1;
                                } else {
                                    break status_result(status);
                                }
                            }
                        }
                    }
                }
                RequestMessages::Single(message) => {
                    let call = grpc_request(message, metadata, time_left());
                    let codec = DynamicCodec(method.output());
                    let response = client.server_streaming(call, path, codec).await;
                    if server_streaming {
                        capture_result(response, cancel, &profile).await?
                    } else {
                        capture_unary_result(response, &profile).await?
                    }
                }
                RequestMessages::Stream(messages) => {
                    let call = grpc_request(futures_util::stream::iter(messages), metadata, time_left());
                    let codec = DynamicCodec(method.output());
                    let response = client.streaming(call, path, codec).await;
                    if server_streaming {
                        capture_result(response, cancel, &profile).await?
                    } else {
                        capture_unary_result(response, &profile).await?
                    }
                }
            };
            check_cancel(cancel)?;
            let now = Instant::now();
            let orca = policy.observe_orca(&route, result.orca, now);
            let ejected = policy.health(&route, result.health, now);
            if attempts.is_empty() {
                attempts.push(serde_json::json!({"attempt":1,"endpoint":route,"status":result.status}));
            }
            timeline.mark("< gRPC call ended");
            let (timeline, elapsed_ms) = timeline.finish(result.body.len());
            Ok(Response {
                large: None,
                timeline,
                sent: String::new(),
                network: serde_json::json!({
                    "protocol":"gRPC","loadBalancing":policy.balance(), "endpoint":route,
                    "deadlineMs":policy.timeout.as_millis(),"connections":connections,
                    "attempts":attempts, "requestCompression":policy.sent_compression.map(|value| format!("{value:?}")),
                    "endpointEjected":ejected,"healthPolicy":policy.health_policy(),"orcaReport":orca,
                    "orcaOob":observations.entries(),
                    "hedging":policy.hedge.is_some() && replay.is_some(),"replayDisabled":replay_disabled,
                    "dnsServiceConfig":policy.dns_service_config,
                    "dnsEndpoints":policy.discovered,
                }).to_string(),
                binary: false,
                status: result.status,
                headers: result.headers,
                body: result.body,
                elapsed_ms,
            })
        })).await.map_err(|_| "gRPC request deadline expired".to_string())?
    })
}

struct ReplayReservation(usize);

impl ReplayReservation {
    fn new(message_bytes: usize) -> Result<Self, &'static str> {
        let bytes = message_bytes.saturating_add(5);
        if bytes > PER_CALL_REPLAY_LIMIT {
            return Err("per-call-byte-limit");
        }
        REPLAY_BYTES
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |reserved| {
                let updated = reserved.saturating_add(bytes);
                (updated <= TOTAL_REPLAY_LIMIT).then_some(updated)
            })
            .map_err(|_| "in-flight-byte-limit")?;
        Ok(Self(bytes))
    }
}

impl Drop for ReplayReservation {
    fn drop(&mut self) {
        REPLAY_BYTES.fetch_sub(self.0, Ordering::Relaxed);
    }
}

pub fn interactive(
    request: &Request,
    cancel: &AtomicBool,
    rx: Receiver<String>,
    settings: &str,
    owner: &Owner,
    mut progress: impl FnMut(String) + Send,
) -> Result<Response, String> {
    let started = Instant::now();
    let timeline = crate::timeline::Timeline::current(started);
    check_cancel(cancel)?;
    owner.check()?;
    let url = parse_url(&request.url)?;
    let (service, method) =
        service_path(&url).ok_or("Expected gRPC path /package.Service/Method")?;
    let method = method.ok_or("Expected gRPC method name")?;
    let path: PathAndQuery = url
        .path()
        .parse()
        .map_err(|_| "Invalid gRPC method path".to_string())?;
    let metadata = metadata(request)?;
    let network = DialOverrides::parse(settings, cancel)?;
    let (source, policy) = grpc_policy::decode(&request.query)?;
    let schema_deadline = started + SCHEMA_TIMEOUT;
    let policy = select_policy(
        policy,
        &url,
        service,
        method,
        !metadata.is_empty(),
        &network,
        owner,
        cancel,
        schema_deadline,
    )?;
    let schema_time = schema_deadline.saturating_duration_since(Instant::now());
    run_with_timeout(Some(owner), cancel, schema_time + policy.timeout, async {
        timeline.mark("Resolving gRPC method");
        let (method, _) = resolve_method(source, &url, service, method, &metadata, &network, &policy.discovered, owner, cancel, schema_deadline).await?;
        let (method, profile) = prepare_json_method(method, policy.json_mode)?;
        if !method.is_client_streaming() {
            return Err("Live gRPC requires a client-streaming or bidirectional method. Use Send for this method.".into());
        }
        if policy.retry.is_some() || policy.hedge.is_some() {
            return Err("Remove retryPolicy or hedgingPolicy for this method before starting a live gRPC stream".into());
        }
        let deadline = Instant::now() + policy.timeout;
        let observations = OrcaObservations::default();
        tokio::time::timeout(policy.timeout, with_orca(&policy, &network, owner, cancel, &observations, async {
            let mut connections = Vec::new();
            timeline.mark("Selecting gRPC channel");
            let (mut client, route, acknowledgments) =
                select_channel_inner(&policy, &network, owner, cancel, &mut connections, false, true).await?;
            timeline.mark("> gRPC stream");
            let acknowledgments = acknowledgments.ok_or("Live gRPC transport did not provide acknowledgments")?;
            let (sender, queue) = tokio::sync::mpsc::channel(1);
            let outgoing = futures_util::stream::unfold(queue, |mut queue| async move {
                queue.recv().await.map(|message| (message, queue))
            });
            let terminal_status = LiveTerminalStatus::default();
            let mut call = grpc_request(outgoing, metadata, deadline.saturating_duration_since(Instant::now()));
            call.extensions_mut().insert(terminal_status.clone());
            let codec = DynamicCodec(method.output());
            let mut sent = Vec::new();
            let result = {
            let mut receive = std::pin::pin!(async {
                let response = client.streaming(call, path, codec).await;
                if method.is_server_streaming() {
                    match response {
                        Ok(response) => capture_stream(response, cancel, Some(&mut progress), &profile).await,
                        Err(status) => Ok(status_result(status)),
                    }
                } else {
                    capture_unary_result(response, &profile).await
                }
            });
            let mut feed = std::pin::pin!(feed_live_messages(rx, sender, acknowledgments.clone(), method.input(), policy.request_limit, cancel, policy.json_mode, &mut sent));
            let mut input_closed = false;
            poll_fn(|context| {
                if !input_closed {
                    if let Poll::Ready(result) = feed.as_mut().poll(context) {
                        match result {
                            Ok(()) => input_closed = true,
                            Err(error) => return Poll::Ready(Err(error)),
                        }
                    }
                }
                receive.as_mut().poll(context)
            }).await?
            };
            check_cancel(cancel)?;
            let now = Instant::now();
            let orca = policy.observe_orca(&route, result.orca, now);
            let ejected = policy.health(&route, result.health, now);
            let acknowledged = *acknowledgments.borrow();
            timeline.mark(format_args!(
                "< gRPC acknowledged {} messages",
                acknowledged.messages,
            ));
            sent.truncate(acknowledged.messages);
            let retain_sent = match result.completion {
                RpcCompletion::CaptureLimit => true,
                RpcCompletion::Status => terminal_status.0.load(Ordering::Relaxed),
                RpcCompletion::LocalFailure => false,
            };
            let (timeline, elapsed_ms) = timeline.finish(result.body.len());
            Ok(Response {
                large: None,
                timeline,
                sent: if retain_sent {
                    format!("[{}]", sent.join(","))
                } else {
                    String::new()
                },
                network: serde_json::json!({
                    "protocol":"gRPC","interactive":true,"loadBalancing":policy.balance(),
                    "endpoint":route,"deadlineMs":policy.timeout.as_millis(),
                    "connections":connections,"attempts":[{"attempt":1,"endpoint":route,"status":result.status}],
                    "outboundAcknowledged":acknowledged.messages,
                    "outboundEof":acknowledged.eof,
                    "dnsServiceConfig":policy.dns_service_config,
                    "dnsEndpoints":policy.discovered,
                    "endpointEjected":ejected,"healthPolicy":policy.health_policy(),"orcaReport":orca,
                    "orcaOob":observations.entries(),
                }).to_string(),
                binary: false,
                status: result.status,
                headers: result.headers,
                body: result.body,
                elapsed_ms,
            })
        })).await.map_err(|_| "Live gRPC deadline expired".to_string())?
    }).inspect(|response| progress(response.body.clone()))
}

fn select_policy(
    input: PolicyInput,
    url: &Url,
    service: &str,
    method: &str,
    has_metadata: bool,
    network: &DialOverrides<'_>,
    owner: &Owner,
    cancel: &AtomicBool,
    schema_deadline: Instant,
) -> Result<Policy, String> {
    let deadline = schema_deadline.min(Instant::now() + DNS_CONFIG_LOOKUP_LIMIT);
    let discovered = discover_endpoints(&input, url, network, Some(owner), cancel, deadline)?;
    let records = if input.wants_dns() && matches!(url.host(), Some(url::Host::Domain(_))) {
        Some(grpc_dns::service_config_txt(url, cancel, deadline))
    } else {
        None
    };
    check_cancel(cancel)?;
    input.select(
        url,
        service,
        method,
        has_metadata,
        records,
        discovered,
        owner.policy_id()?,
    )
}

fn discover_endpoints(
    input: &PolicyInput,
    url: &Url,
    network: &DialOverrides<'_>,
    owner: Option<&Owner>,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Vec<std::net::IpAddr>, String> {
    if !input.wants_dns_endpoints()
        || network.overrides(url)
        || !matches!(url.host(), Some(url::Host::Domain(_)))
    {
        return Ok(Vec::new());
    }
    let ips = grpc_dns::endpoint_ips(url, cancel, deadline)?;
    if let Some(owner) = owner {
        let keys = ips
            .iter()
            .map(|ip| {
                GrpcEndpoint::for_discovered_ip(url, *ip, network).map(|endpoint| endpoint.key())
            })
            .collect::<Result<Vec<_>, _>>()?;
        owner.reconcile_routes(&url.origin().ascii_serialization(), &keys, cancel)?;
    }
    if ips.is_empty() {
        return Err("gRPC DNS lookup returned no endpoint addresses".into());
    }
    Ok(ips)
}

async fn feed_live_messages(
    rx: Receiver<String>,
    sender: tokio::sync::mpsc::Sender<DynamicMessage>,
    mut acknowledgments: tokio::sync::watch::Receiver<grpc_transport::Outbound>,
    descriptor: MessageDescriptor,
    per_message_limit: usize,
    cancel: &AtomicBool,
    mode: JsonMode,
    sent: &mut Vec<String>,
) -> Result<(), String> {
    let mut clock = tokio::time::interval(Duration::from_millis(25));
    let mut count = 0;
    let mut input_bytes = 0;
    let mut wire_bytes = 0;
    loop {
        check_cancel(cancel)?;
        let body = match rx.try_recv() {
            Ok(body) if body.is_empty() => return Ok(()),
            Ok(body) => body,
            Err(TryRecvError::Disconnected) => return Ok(()),
            Err(TryRecvError::Empty) => {
                clock.tick().await;
                continue;
            }
        };
        count += 1;
        if count > STREAM_MESSAGE_LIMIT {
            return Err("Live gRPC request stream exceeds 100 messages".into());
        }
        input_bytes += body.len();
        if input_bytes > MAX_MESSAGE_BYTES {
            return Err("Live gRPC request JSON exceeds 20 MiB".into());
        }
        let message = parse_message(&body, descriptor.clone(), mode)
            .map_err(|error| format!("Invalid live gRPC message {count}: {error}"))?;
        let size = message.encoded_len();
        if size > per_message_limit {
            return Err(format!(
                "Encoded live gRPC message {count} exceeds the configured limit"
            ));
        }
        wire_bytes += 5 + size;
        if wire_bytes > MAX_MESSAGE_BYTES {
            return Err("Encoded live gRPC request stream exceeds 20 MiB".into());
        }
        // Keep pending input until the final local write count determines its delivery.
        sent.push(body);
        let delivery = async {
            sender.send(message).await.map_err(|_| ())?;
            acknowledgments
                .wait_for(|state| state.messages >= count)
                .await
                .map(|_| ())
                .map_err(|_| ())
        };
        match tokio::time::timeout(Duration::from_secs(30), delivery).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Ok(()),
            Err(_) => {
                return Err(
                    "Live gRPC transport did not acknowledge the queued message within 30 seconds"
                        .into(),
                );
            }
        }
    }
}

async fn resolve_method(
    source: SchemaSource<'_>,
    url: &Url,
    service: &str,
    method: &str,
    metadata: &MetadataMap,
    network: &DialOverrides<'_>,
    discovered: &[std::net::IpAddr],
    owner: &Owner,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<(MethodDescriptor, Option<Checkout>), String> {
    if Instant::now() >= deadline {
        return Err("gRPC schema lookup timed out".into());
    }
    let (pool, channel) = match source {
        SchemaSource::Reflection => {
            let (pool, channel) = tokio::time::timeout_at(deadline.into(), async {
                let channel = if discovered.is_empty() {
                    owner
                        .connect(GrpcEndpoint::new(url, network)?, cancel, true)
                        .await?
                } else {
                    connect_discovered(url, discovered, network, Some(owner), cancel).await?
                };
                let pool = crate::reflection::discover(
                    channel.connection.channel.clone(),
                    metadata,
                    Some(service),
                    cancel,
                )
                .await?;
                Ok::<_, String>((pool, channel))
            })
            .await
            .map_err(|_| "gRPC reflection schema lookup timed out".to_string())??;
            (pool, Some(channel))
        }
        source => (inline_pool(source, cancel)?, None),
    };
    if Instant::now() >= deadline {
        return Err("gRPC schema lookup timed out".into());
    }
    let descriptor = pool
        .get_service_by_name(service)
        .ok_or_else(|| format!("Schema has no service named {service}"))?
        .methods()
        .find(|descriptor| descriptor.name() == method)
        .ok_or_else(|| format!("Schema has no method named {method} in {service}"))?;
    Ok((descriptor, channel))
}

async fn connect_discovered(
    url: &Url,
    discovered: &[std::net::IpAddr],
    network: &DialOverrides<'_>,
    owner: Option<&Owner>,
    cancel: &AtomicBool,
) -> Result<Checkout, String> {
    let mut last = "No gRPC DNS endpoint was available".to_string();
    for ip in discovered {
        check_cancel(cancel)?;
        let endpoint = GrpcEndpoint::for_discovered_ip(url, *ip, network)?;
        let result = match owner {
            Some(owner) => owner.connect(endpoint, cancel, true).await,
            None => endpoint.connect_ready().await.map(|connection| Checkout {
                connection,
                reused: false,
            }),
        };
        match result {
            Ok(channel) => return Ok(channel),
            Err(error) => last = error,
        }
    }
    Err(last)
}

struct JsonProfile {
    mode: JsonMode,
    original: Option<DescriptorPool>,
}

fn prepare_json_method(
    method: MethodDescriptor,
    mode: JsonMode,
) -> Result<(MethodDescriptor, JsonProfile), String> {
    if mode == JsonMode::ProtoJson {
        return Ok((
            method,
            JsonProfile {
                mode,
                original: None,
            },
        ));
    }
    let service = method.parent_service().full_name();
    let name = method.name();
    let original = method.input().parent_pool().clone();
    let mut files: Vec<_> = original.file_descriptor_protos().cloned().collect();
    for file in &mut files {
        for message in &mut file.message_type {
            let reflect_maps = mode == JsonMode::LegacyReflection
                && !(file.package.as_deref() == Some("google.protobuf")
                    && message.name.as_deref() == Some("Struct"));
            preserve_legacy_presence(
                message,
                file.syntax.as_deref() == Some("proto3"),
                reflect_maps,
            );
        }
    }
    let wire =
        DescriptorPool::from_file_descriptor_set(prost_types::FileDescriptorSet { file: files })
            .map_err(|error| format!("Could not prepare Legacy gRPC descriptors: {error}"))?;
    let method = wire
        .get_service_by_name(service)
        .and_then(|service| service.methods().find(|method| method.name() == name))
        .ok_or("Legacy gRPC method is missing from the wire schema")?;
    Ok((
        method,
        JsonProfile {
            mode,
            original: Some(original),
        },
    ))
}

// Single-member presence groups preserve protobuf.js oneof and explicit default values.
fn preserve_legacy_presence(
    message: &mut prost_types::DescriptorProto,
    proto3: bool,
    reflect_maps: bool,
) {
    use prost_types::{
        OneofDescriptorProto,
        field_descriptor_proto::{Label, Type},
    };
    for nested in &mut message.nested_type {
        preserve_legacy_presence(nested, proto3, reflect_maps);
    }
    if let Some(options) = &mut message.options
        && options.map_entry == Some(true)
    {
        if !reflect_maps {
            return;
        }
        // Reflected legacy maps expose repeated entry messages, preserving entry presence and order.
        options.map_entry = Some(false);
    }
    let original = std::mem::take(&mut message.oneof_decl);
    let original_indices: Vec<_> = message
        .field
        .iter()
        .map(|field| field.oneof_index)
        .collect();
    let mut names: std::collections::BTreeSet<_> = original
        .iter()
        .filter_map(|group| group.name.clone())
        .chain(message.field.iter().filter_map(|field| field.name.clone()))
        .chain(
            message
                .nested_type
                .iter()
                .filter_map(|nested| nested.name.clone()),
        )
        .chain(
            message
                .enum_type
                .iter()
                .filter_map(|kind| kind.name.clone()),
        )
        .chain(
            message
                .enum_type
                .iter()
                .flat_map(|kind| kind.value.iter().filter_map(|value| value.name.clone())),
        )
        .chain(
            message
                .extension
                .iter()
                .filter_map(|field| field.name.clone()),
        )
        .collect();
    let add = |message: &mut prost_types::DescriptorProto, index: usize, declaration| {
        message.field[index].oneof_index = Some(message.oneof_decl.len() as i32);
        message.oneof_decl.push(declaration);
    };
    let mut new_group = |index| {
        let mut name = format!("insomnium_legacy_{index}");
        while !names.insert(name.clone()) {
            name.push('_');
        }
        OneofDescriptorProto {
            name: Some(name),
            ..Default::default()
        }
    };
    let mut groups = vec![Vec::new(); original.len()];
    for (index, group) in original_indices.iter().enumerate() {
        if let Some(group) = group.and_then(|group| groups.get_mut(group as usize)) {
            group.push(index);
        }
    }
    let mut synthetic = Vec::new();
    for (declaration, fields) in original.into_iter().zip(groups) {
        let Some((&first, rest)) = fields.split_first() else {
            continue;
        };
        if message.field[first].proto3_optional == Some(true) {
            synthetic.push((first, declaration));
            continue;
        }
        add(message, first, declaration);
        for &index in rest {
            add(message, index, new_group(index));
        }
    }
    if proto3 {
        for (index, original_group) in original_indices.iter().enumerate() {
            let field = &message.field[index];
            if original_group.is_none()
                && field.label == Some(Label::Optional as i32)
                && !matches!(field.r#type(), Type::Message | Type::Group)
            {
                add(message, index, new_group(index));
            }
        }
    }
    for (index, declaration) in synthetic {
        add(message, index, declaration);
    }
}

fn grpc_request<T>(message: T, metadata: MetadataMap, timeout: Duration) -> tonic::Request<T> {
    let mut request = tonic::Request::new(message);
    *request.metadata_mut() = metadata;
    request.set_timeout(timeout);
    request
}

fn replay_metadata(metadata: &MetadataMap, previous_attempts: usize) -> MetadataMap {
    let mut metadata = metadata.clone();
    metadata.remove("grpc-previous-rpc-attempts");
    if previous_attempts > 0 {
        metadata.insert(
            "grpc-previous-rpc-attempts",
            MetadataValue::from(previous_attempts as u32),
        );
    }
    metadata
}

type RpcClient = Grpc<CheckedChannel>;
const METADATA_ROWS: usize = 128;
const METADATA_BYTES: usize = 256 * 1024;

#[derive(Clone, Default)]
struct LiveTerminalStatus(Arc<AtomicBool>);

#[derive(Clone, Default)]
struct InitialHeaders(Arc<AtomicBool>);

struct LiveInbound {
    terminal: LiveTerminalStatus,
    prefix: [u8; 5],
    prefix_len: usize,
    remaining: usize,
}

impl LiveInbound {
    fn data(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.remaining != 0 {
                let count = self.remaining.min(bytes.len());
                self.remaining -= count;
                bytes = &bytes[count..];
                continue;
            }
            let count = (self.prefix.len() - self.prefix_len).min(bytes.len());
            self.prefix[self.prefix_len..self.prefix_len + count].copy_from_slice(&bytes[..count]);
            self.prefix_len += count;
            bytes = &bytes[count..];
            if self.prefix_len == self.prefix.len() {
                self.remaining = u32::from_be_bytes(self.prefix[1..].try_into().unwrap()) as usize;
                self.prefix_len = 0;
            }
        }
    }

    fn trailers(&self, has_status: bool) {
        // A terminal status cannot complete an unfinished frame.
        if has_status && self.prefix_len == 0 && self.remaining == 0 {
            self.terminal.0.store(true, Ordering::Relaxed);
        }
    }
}

#[derive(Clone)]
pub(crate) struct CheckedChannel(pub(crate) Channel, pub(crate) Option<usize>);

impl Service<http::Request<tonic::body::Body>> for CheckedChannel {
    type Response = http::Response<CheckedBody>;
    type Error = Box<dyn std::error::Error + Send + Sync>;
    type Future = BoxFuture<Self::Response, Self::Error>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, mut request: http::Request<tonic::body::Body>) -> Self::Future {
        let live = request.extensions_mut().remove::<LiveTerminalStatus>();
        let initial = request.extensions_mut().remove::<InitialHeaders>();
        let gzip_limit = self.1;
        let response = self.0.call(request);
        Box::pin(async move {
            let (mut parts, body) = response.await?.into_parts();
            if let Some(initial) = &initial {
                initial.0.store(true, Ordering::Relaxed);
            }
            check_peer_metadata(&mut parts.headers)?;
            let content_type = parts
                .headers
                .get(http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default();
            let media_type = content_type
                .split(';')
                .next()
                .unwrap_or_default()
                .trim_ascii();
            let grpc_media = media_type.eq_ignore_ascii_case("application/grpc")
                || media_type
                    .get(..17)
                    .is_some_and(|head| head.eq_ignore_ascii_case("application/grpc+"));
            let terminal =
                body.is_end_stream() || parts.headers.contains_key("grpc-status") || !grpc_media;
            if terminal {
                let has_status = normalize_terminal_metadata(&mut parts.headers, parts.status);
                // A valid trailers-only response has no initial metadata or data frames.
                if has_status
                    && grpc_media
                    && body.is_end_stream()
                    && let Some(initial) = &initial
                {
                    initial.0.store(false, Ordering::Relaxed);
                }
                if has_status && let Some(live) = &live {
                    live.0.store(true, Ordering::Relaxed);
                }
            } else {
                // Only this boundary may populate the internal details copy.
                parts.headers.remove(STATUS_DETAILS_COPY);
            }
            let code = parts.status;
            let gzip = gzip_limit
                .filter(|_| {
                    !terminal
                        && parts
                            .headers
                            .get("grpc-encoding")
                            .is_some_and(|v| v == "gzip")
                })
                .map(|limit| GzipFrames {
                    limit,
                    pending: Bytes::new(),
                    message: Vec::new(),
                });
            Ok(http::Response::from_parts(
                parts,
                CheckedBody {
                    body,
                    gzip,
                    code,
                    done: terminal,
                    live: live.map(|terminal| LiveInbound {
                        terminal,
                        prefix: [0; 5],
                        prefix_len: 0,
                        remaining: 0,
                    }),
                },
            ))
        })
    }
}

// Tonic reads only the first gzip member. Reframe negotiated gzip messages before its codec.
struct GzipFrames {
    limit: usize,
    pending: Bytes,
    message: Vec<u8>,
}

impl GzipFrames {
    fn next_message(&mut self) -> Result<Option<Bytes>, Status> {
        let take = (5 - self.message.len().min(5)).min(self.pending.len());
        self.message.extend_from_slice(&self.pending.split_to(take));
        if self.message.len() < 5 {
            return Ok(None);
        }
        let flag = self.message[0];
        if flag > 1 {
            return Err(Status::internal("Invalid gRPC compression flag"));
        }
        let size = u32::from_be_bytes(self.message[1..5].try_into().unwrap()) as usize;
        if size > self.limit {
            return Err(Status::out_of_range(
                "gRPC message exceeds the configured receive limit",
            ));
        }
        let remaining = 5 + size - self.message.len();
        self.message
            .extend_from_slice(&self.pending.split_to(remaining.min(self.pending.len())));
        if self.message.len() < 5 + size {
            return Ok(None);
        }
        let message = std::mem::take(&mut self.message);
        if flag == 0 {
            return Ok(Some(message.into()));
        }
        let mut decoded = vec![0; 5];
        flate2::read::MultiGzDecoder::new(&message[5..])
            .take(self.limit as u64 + 1)
            .read_to_end(&mut decoded)
            .map_err(|_| Status::internal("Invalid or incomplete gRPC gzip message"))?;
        let length = decoded.len() - 5;
        if length > self.limit {
            return Err(Status::out_of_range(
                "Decoded gRPC message exceeds the configured receive limit",
            ));
        }
        decoded[1..5].copy_from_slice(&(length as u32).to_be_bytes());
        Ok(Some(decoded.into()))
    }
}

pub(crate) struct CheckedBody {
    body: tonic::body::Body,
    gzip: Option<GzipFrames>,
    code: StatusCode,
    done: bool,
    live: Option<LiveInbound>,
}

impl CheckedBody {
    fn poll_message(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Status>>> {
        let Some(gzip) = &mut self.gzip else {
            return Pin::new(&mut self.body).poll_frame(cx);
        };
        loop {
            if let Some(message) = gzip.next_message()? {
                return Poll::Ready(Some(Ok(Frame::data(message))));
            }
            match ready!(Pin::new(&mut self.body).poll_frame(cx)) {
                Some(Ok(frame)) if frame.is_data() => {
                    gzip.pending = frame.into_data().expect("data frame");
                }
                Some(Err(error)) => return Poll::Ready(Some(Err(error))),
                _ if !gzip.message.is_empty() => {
                    return Poll::Ready(Some(Err(Status::internal("Truncated gRPC message"))));
                }
                other => return Poll::Ready(other),
            }
        }
    }
}

impl http_body::Body for CheckedBody {
    type Data = tonic::codegen::Bytes;
    type Error = Status;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if self.done {
            return Poll::Ready(None);
        }
        match self.poll_message(cx) {
            Poll::Ready(Some(Ok(mut frame))) => {
                if let Some(trailers) = frame.trailers_mut() {
                    self.done = true;
                    if let Err(status) = check_peer_metadata(trailers) {
                        return Poll::Ready(Some(Err(status)));
                    }
                    let has_status = normalize_terminal_metadata(trailers, self.code);
                    if let Some(live) = &self.live {
                        live.trailers(has_status);
                    }
                } else if let Some(data) = frame.data_ref()
                    && let Some(live) = &mut self.live
                {
                    live.data(data);
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(error))) => {
                self.done = true;
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => {
                self.done = true;
                let mut trailers = HeaderMap::new();
                normalize_terminal_metadata(&mut trailers, self.code);
                Poll::Ready(Some(Ok(Frame::trailers(trailers))))
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.done
    }
}

fn check_peer_metadata(headers: &mut HeaderMap) -> Result<(), Status> {
    let mut rows = 0;
    let mut bytes = 0;
    let mut split_headers = Vec::new();
    let mut add = |name: &http::HeaderName, size: usize| {
        rows += 1;
        bytes += name.as_str().len() + size;
        if rows > METADATA_ROWS || bytes > METADATA_BYTES {
            return Err(Status::resource_exhausted(
                "gRPC peer metadata exceeds 128 rows or 256 KiB",
            ));
        }
        Ok(())
    };
    for name in headers.keys() {
        let binary = name.as_str().ends_with("-bin");
        let combined = binary
            && headers
                .get_all(name)
                .iter()
                .any(|value| value.as_bytes().contains(&b','));
        let mut items = Vec::new();
        for value in headers.get_all(name) {
            if binary {
                for part in value.as_bytes().split(|&byte| byte == b',') {
                    let part = part.trim_ascii();
                    let size = STANDARD
                        .decode(part)
                        .or_else(|_| STANDARD_NO_PAD.decode(part))
                        .map_or_else(|_| part.len(), |value| value.len());
                    add(name, size)?;
                    if combined {
                        items.push(
                            HeaderValue::from_bytes(part)
                                .map_err(|_| Status::data_loss("Invalid gRPC binary metadata"))?,
                        );
                    }
                }
            } else {
                add(name, value.as_bytes().len())?;
            }
        }
        if combined {
            split_headers.push((name.clone(), items));
        }
    }
    for (name, items) in split_headers {
        headers.remove(&name);
        for item in items {
            headers.append(&name, item);
        }
    }
    Ok(())
}

fn normalize_terminal_metadata(headers: &mut HeaderMap, http_status: StatusCode) -> bool {
    headers.remove(STATUS_DETAILS_COPY);
    // Tonic assumes status details contain valid Base64 and removes them on error.
    let details: Vec<_> = headers
        .get_all("grpc-status-details-bin")
        .iter()
        .map(|value| STANDARD.encode(decode_peer_binary(value.as_bytes())))
        .collect();
    headers.remove("grpc-status-details-bin");
    for value in &details {
        if let Ok(value) = HeaderValue::from_str(value) {
            headers.append(STATUS_DETAILS_COPY, value);
        }
    }
    let raw_code = headers
        .get("grpc-status")
        .and_then(|value| value.to_str().ok());
    let code = raw_code
        .and_then(parse_status_number)
        .map(tonic::Code::from_i32);
    let has_status = code.is_some();
    let message = if code.is_some() {
        headers
            .get_all("grpc-message")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .map(decode_status_message)
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        format!(
            "Received HTTP status code {} without a valid grpc-status",
            http_status.as_u16()
        )
    };
    let code = code.unwrap_or_else(|| match http_status.as_u16() {
        400 => tonic::Code::Internal,
        401 => tonic::Code::Unauthenticated,
        403 => tonic::Code::PermissionDenied,
        404 => tonic::Code::Unimplemented,
        429 | 502 | 503 | 504 => tonic::Code::Unavailable,
        _ => tonic::Code::Unknown,
    });
    headers.insert("grpc-status", HeaderValue::from_static(code_as_ascii(code)));
    headers.remove("grpc-message");
    if !message.is_empty() {
        let encoded = percent_encoding::percent_encode(
            message.as_bytes(),
            percent_encoding::NON_ALPHANUMERIC,
        );
        if let Ok(value) = HeaderValue::from_str(&encoded.to_string()) {
            headers.insert("grpc-message", value);
        }
    }
    if code != tonic::Code::Ok {
        headers.remove("grpc-encoding");
    }
    has_status
}

fn code_as_ascii(code: tonic::Code) -> &'static str {
    const VALUES: [&str; 17] = [
        "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16",
    ];
    VALUES[code as usize]
}

fn parse_status_number(value: &str) -> Option<i32> {
    let value = value.trim_ascii();
    if value.is_empty() {
        return Some(0);
    }
    let digits = value.get(2..).unwrap_or_default();
    let number = match value.get(..2) {
        Some("0x" | "0X") => u32::from_str_radix(digits, 16).ok()? as f64,
        Some("0b" | "0B") => u32::from_str_radix(digits, 2).ok()? as f64,
        Some("0o" | "0O") => u32::from_str_radix(digits, 8).ok()? as f64,
        _ => value.parse::<f64>().ok()?,
    };
    (number.is_finite()
        && number.fract() == 0.0
        && number >= i32::MIN as f64
        && number <= i32::MAX as f64)
        .then_some(number as i32)
}

fn decode_status_message(value: &str) -> String {
    let mut bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    while let Some((&first, rest)) = bytes.split_first() {
        if first != b'%' {
            decoded.push(first);
            bytes = rest;
            continue;
        }
        let Some(escape) = rest
            .get(..2)
            .filter(|escape| escape.iter().all(u8::is_ascii_hexdigit))
            .and_then(|escape| std::str::from_utf8(escape).ok())
            .and_then(|escape| u8::from_str_radix(escape, 16).ok())
        else {
            return value.into();
        };
        if b";/?:@&=+$,#".contains(&escape) {
            decoded.extend_from_slice(&bytes[..3]);
        } else {
            decoded.push(escape);
        }
        bytes = &bytes[3..];
    }
    String::from_utf8(decoded).unwrap_or_else(|_| value.into())
}

fn decode_peer_binary(value: &[u8]) -> Vec<u8> {
    let mut encoded: Vec<_> = value
        .iter()
        .copied()
        .take_while(|byte| *byte != b'=')
        .filter_map(|byte| match byte {
            b'-' => Some(b'+'),
            b'_' => Some(b'/'),
            b'+' | b'/' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => Some(byte),
            _ => None,
        })
        .collect();
    if encoded.len() % 4 == 1 {
        encoded.pop();
    }
    LEGACY_BASE64.decode(encoded).unwrap_or_default()
}

fn grpc_client(channel: Channel, policy: &Policy) -> RpcClient {
    let gzip_limit = policy
        .accepted_compression
        .contains(&tonic::codec::CompressionEncoding::Gzip)
        .then_some(policy.response_limit);
    let mut client = Grpc::new(CheckedChannel(channel, gzip_limit))
        .max_decoding_message_size(policy.response_limit)
        .max_encoding_message_size(policy.request_limit);
    if let Some(encoding) = policy.sent_compression {
        client = client.send_compressed(encoding);
    }
    for &encoding in &policy.accepted_compression {
        client = client.accept_compressed(encoding);
    }
    client
}

async fn ready(client: &mut RpcClient) -> Result<(), String> {
    client
        .ready()
        .await
        .map_err(|error| format!("gRPC endpoint is unavailable: {error}"))
}

#[derive(Default)]
struct OrcaObservations(RefCell<BTreeMap<String, (u32, &'static str)>>);

impl OrcaObservations {
    fn observe(&self, route: &str, outcome: &'static str) {
        let mut records = self.0.borrow_mut();
        let entry = records.entry(route.into()).or_default();
        if outcome == "accepted" {
            entry.0 = entry.0.saturating_add(1);
        }
        entry.1 = outcome;
    }

    fn entries(&self) -> Vec<serde_json::Value> {
        self.0.borrow().iter().map(|(endpoint, (reports, outcome))| {
            serde_json::json!({"endpoint":endpoint,"reportsAccepted":reports,"outcome":outcome})
        }).collect()
    }
}

async fn with_orca<T>(
    policy: &Policy,
    network: &DialOverrides<'_>,
    owner: &Owner,
    cancel: &AtomicBool,
    observations: &OrcaObservations,
    operation: impl std::future::Future<Output = T>,
) -> T {
    let Some(interval) = policy.orca_interval() else {
        return operation.await;
    };
    let watch = async {
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut workers = FuturesUnordered::new();
        let mut active = BTreeSet::new();
        let mut unsupported = BTreeSet::new();
        let budget = Duration::from_millis(500).min(policy.timeout / 4);
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    for (route, sample_interval) in policy.orca_probes() {
                        let origin = route.origin().ascii_serialization();
                        if unsupported.contains(&origin) || !active.insert(origin.clone()) {
                            continue;
                        }
                        workers.push(async move {
                            let connection = tokio::time::timeout(budget, async {
                                let endpoint = policy_endpoint(policy, &route, network)?;
                                owner.connect(endpoint, cancel, true).await
                            }).await;
                            let outcome = match connection {
                                Ok(Ok(checkout)) => match orca::watch(
                                    checkout.connection.channel, sample_interval, |reading| {
                                        observations.observe(&origin, policy.observe_oob(&origin, reading));
                                    },
                                ).await {
                                    Ok(()) => "ended",
                                    Err(status) if status.code() == tonic::Code::Unimplemented => "unsupported",
                                    Err(status) if status.code() == tonic::Code::DataLoss => "malformed",
                                    Err(_) => "unavailable",
                                },
                                Ok(Err(_)) => "unavailable",
                                Err(_) => "timed-out",
                            };
                            (origin, outcome)
                        });
                    }
                }
                Some((origin, outcome)) = workers.next() => {
                    observations.observe(&origin, outcome);
                    active.remove(&origin);
                    if outcome == "unsupported" {
                        unsupported.insert(origin);
                    }
                }
            }
        }
    };
    tokio::select! {
        biased;
        result = operation => result,
        () = watch => unreachable!(),
    }
}

async fn select_channel(
    policy: &Policy,
    network: &DialOverrides<'_>,
    owner: &Owner,
    cancel: &AtomicBool,
    connections: &mut Vec<serde_json::Value>,
    reusable: bool,
) -> Result<(RpcClient, String), String> {
    select_channel_inner(policy, network, owner, cancel, connections, reusable, false)
        .await
        .map(|(client, origin, _)| (client, origin))
}

async fn select_channel_inner(
    policy: &Policy,
    network: &DialOverrides<'_>,
    owner: &Owner,
    cancel: &AtomicBool,
    connections: &mut Vec<serde_json::Value>,
    reusable: bool,
    live: bool,
) -> Result<
    (
        RpcClient,
        String,
        Option<tokio::sync::watch::Receiver<grpc_transport::Outbound>>,
    ),
    String,
> {
    policy.refresh_outliers(Instant::now());
    let routes = policy.routes();
    loop {
        let mut last_error = None;
        for url in &routes {
            check_cancel(cancel)?;
            let origin = url.origin().ascii_serialization();
            if connections.len() == 64 {
                connections.remove(0);
            }
            if policy.ejected(&origin, Instant::now()) {
                connections
                    .push(serde_json::json!({"endpoint":origin,"outcome":"outlier-ejected"}));
                continue;
            }
            let endpoint = policy_endpoint(policy, url, network)?;
            let dial_target = endpoint.dial_target();
            let resolve_override = endpoint.resolved_addresses();
            let proxy = endpoint.proxy_target().map(str::to_owned);
            let dial_key = endpoint.key();
            let result = async {
                if live {
                    owner.check()?;
                    let (channel, acknowledgments) = endpoint.connect_live().await?;
                    owner.check()?;
                    let mut client = grpc_client(channel, policy);
                    ready(&mut client).await?;
                    return Ok((client, false, Some(acknowledgments)));
                }
                let channel = owner.connect(endpoint, cancel, reusable).await?;
                let mut client = grpc_client(channel.connection.channel.clone(), policy);
                if let Err(error) = ready(&mut client).await {
                    owner.discard(dial_key, &channel.connection);
                    return Err(error);
                }
                Ok::<_, String>((client, channel.reused, None))
            }
            .await;
            match result {
                Ok((client, reused, acknowledgments)) => {
                    connections.push(serde_json::json!({"endpoint":origin,"dialTarget":dial_target,"resolveOverride":resolve_override,"proxy":proxy,"outcome":"ready","peerSettingsAcknowledged":true,"reused":reused}));
                    return Ok((client, origin, acknowledgments));
                }
                Err(error) => {
                    check_cancel(cancel)?;
                    owner.check()?;
                    policy.forget_orca(&origin);
                    let ejected = policy.health(&origin, Health::TransportFailure, Instant::now());
                    connections.push(serde_json::json!({"endpoint":origin,"dialTarget":dial_target,"resolveOverride":resolve_override,"proxy":proxy,"outcome":"unavailable","ejected":ejected}));
                    last_error = Some(error);
                }
            }
        }
        if !policy.wait_for_ready {
            return Err(last_error.unwrap_or_else(|| "No gRPC endpoint is available".into()));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn policy_endpoint(
    policy: &Policy,
    route: &Url,
    network: &DialOverrides<'_>,
) -> Result<GrpcEndpoint, String> {
    match (&policy.discovery_origin, route.host()) {
        (Some(origin), Some(url::Host::Ipv4(ip))) => {
            GrpcEndpoint::for_discovered_ip(origin, ip.into(), network)
        }
        (Some(origin), Some(url::Host::Ipv6(ip))) => {
            GrpcEndpoint::for_discovered_ip(origin, ip.into(), network)
        }
        (Some(_), _) => Err("Invalid gRPC DNS endpoint address".into()),
        (None, _) => GrpcEndpoint::new(route, network),
    }
}

struct HedgedCall<'a, 'settings> {
    policy: &'a Policy,
    network: &'a DialOverrides<'settings>,
    owner: &'a Owner,
    hedge: &'a Hedge,
    cancel: &'a AtomicBool,
    deadline: Instant,
    message: DynamicMessage,
    metadata: MetadataMap,
    path: PathAndQuery,
    output: MessageDescriptor,
    profile: &'a JsonProfile,
}

impl HedgedCall<'_, '_> {
    async fn run(
        &self,
        client: RpcClient,
        origin: String,
        attempts: &mut Vec<serde_json::Value>,
        connections: &mut Vec<serde_json::Value>,
    ) -> Result<(RpcResult, String), String> {
        let mut initial = Some((client, origin.clone()));
        let mut next = Some(Instant::now());
        let mut previous = None;
        let mut inflight = FuturesUnordered::new();
        let mut started = 0;
        loop {
            check_cancel(self.cancel)?;
            if started > 0 && (started >= self.hedge.attempts || !self.policy.hedge_allowed()) {
                next = None;
            }
            if next.is_none() && inflight.is_empty() {
                return previous.ok_or_else(|| "No gRPC hedge attempt completed".into());
            }
            let mut timer = std::pin::pin!(tokio::time::sleep_until(
                next.unwrap_or(self.deadline).into()
            ));
            let completed = poll_fn(|context| {
                if let Poll::Ready(Some(result)) = inflight.poll_next_unpin(context) {
                    return Poll::Ready(Some(result));
                }
                if next.is_some() && timer.as_mut().poll(context).is_ready() {
                    return Poll::Ready(None);
                }
                Poll::Pending
            })
            .await;
            check_cancel(self.cancel)?;
            let Some((index, route, result, mut attempt_connections)) = completed else {
                started += 1;
                attempts.push(serde_json::json!({"attempt":started,"hedged":started > 1,"outcome":"in-flight"}));
                inflight.push(self.attempt(started, initial.take()));
                next = Some(Instant::now() + self.hedge.delay);
                continue;
            };
            connections.append(&mut attempt_connections);
            if connections.len() > 64 {
                connections.drain(..connections.len() - 64);
            }
            let fallback_origin = route.clone().unwrap_or_else(|| origin.clone());
            let status = match result {
                Ok(response) => {
                    drop(inflight);
                    mark_cancelled_hedges(attempts, index);
                    let result = committed_unary(response, self.profile).await?;
                    attempts[index - 1] = serde_json::json!({"attempt":index,"hedged":index > 1,"endpoint":route,"status":result.status,"committed":true});
                    return Ok((result, fallback_origin));
                }
                Err(status) => status,
            };
            let non_fatal = self.hedge.non_fatal(&status);
            let pushback = Hedge::pushback(&status);
            let tokens = if non_fatal || matches!(pushback, Pushback::Stop) {
                self.policy.hedge_failure()
            } else {
                None
            };
            attempts[index - 1] = serde_json::json!({
                "attempt":index,"hedged":index > 1,"endpoint":route,"status":status_label(&status),
                "retryTokens":tokens,
                "pushback":match pushback { Pushback::Stop => Some("stop".into()), Pushback::Wait(delay) => Some(delay.as_millis().to_string()), Pushback::None => None },
            });
            let mut result = status_result(status);
            if route.is_none() {
                result.health = Health::Neutral;
            }
            if !non_fatal {
                mark_cancelled_hedges(attempts, index);
                return Ok((result, fallback_origin));
            }
            if let Some(route) = route {
                let now = Instant::now();
                let reading = std::mem::take(&mut result.orca);
                attempts[index - 1]["orcaReport"] =
                    serde_json::json!(self.policy.observe_orca(&route, reading, now));
                self.policy.health(&route, result.health, now);
            }
            previous = Some((
                RpcResult {
                    health: Health::Neutral,
                    orca: orca::Reading::Missing,
                    ..result
                },
                fallback_origin,
            ));
            if next.is_some() {
                next = match pushback {
                    Pushback::None => Some(Instant::now()),
                    Pushback::Wait(delay) => Some(Instant::now() + delay),
                    Pushback::Stop => None,
                };
            }
        }
    }

    async fn attempt(
        &self,
        index: usize,
        initial: Option<(RpcClient, String)>,
    ) -> (
        usize,
        Option<String>,
        Result<tonic::Response<Streaming<DynamicMessage>>, Status>,
        Vec<serde_json::Value>,
    ) {
        let mut connections = Vec::new();
        let selected = match initial {
            Some(client) => Ok(client),
            None => {
                select_channel(
                    self.policy,
                    self.network,
                    self.owner,
                    self.cancel,
                    &mut connections,
                    false,
                )
                .await
            }
        };
        let (mut client, route) = match selected {
            Ok(client) => client,
            Err(error) => return (index, None, Err(Status::unavailable(error)), connections),
        };
        let timeout = self.deadline.saturating_duration_since(Instant::now());
        let result = if timeout.is_zero() {
            Err(Status::deadline_exceeded("gRPC hedging deadline expired"))
        } else {
            let metadata = replay_metadata(&self.metadata, index - 1);
            let call = grpc_request(self.message.clone(), metadata, timeout);
            client
                .server_streaming(call, self.path.clone(), DynamicCodec(self.output.clone()))
                .await
        };
        (index, Some(route), result, connections)
    }
}

fn mark_cancelled_hedges(attempts: &mut [serde_json::Value], winner: usize) {
    for (index, attempt) in attempts.iter_mut().enumerate() {
        if index + 1 != winner && attempt["outcome"] == "in-flight" {
            attempt["outcome"] = serde_json::json!("cancelled");
        }
    }
}

async fn committed_unary(
    response: tonic::Response<Streaming<DynamicMessage>>,
    profile: &JsonProfile,
) -> Result<RpcResult, String> {
    let (metadata, mut stream, _) = response.into_parts();
    let result = async {
        let message = stream.message().await?;
        if message.is_some() && stream.message().await?.is_some() {
            return Err(Status::internal(
                "Unary gRPC reply contained multiple messages",
            ));
        }
        Ok((message, stream.trailers().await?))
    }
    .await;
    match result {
        Ok((message, trailers)) => {
            let mut headers = display_metadata(&metadata);
            let mut orca = orca::Reading::from_metadata(&metadata);
            if let Some(trailers) = trailers {
                headers.push_str(&display_metadata(&trailers));
                orca = orca.merge(orca::Reading::from_metadata(&trailers));
            }
            match message {
                Some(message) => Ok(RpcResult::success(
                    headers,
                    display_message(&message, profile)?,
                    orca,
                )),
                None => Ok(RpcResult {
                    headers,
                    orca,
                    completion: RpcCompletion::LocalFailure,
                    ..status_result(Status::internal("Missing gRPC response message"))
                }),
            }
        }
        Err(status) => {
            let mut result = status_result(status);
            result.headers = display_metadata(&metadata) + &result.headers;
            result.orca = orca::Reading::from_metadata(&metadata).merge(result.orca);
            Ok(result)
        }
    }
}
pub fn inspect_sources(query: &str, cancel: &AtomicBool) -> Result<Response, String> {
    inspect_inner(query, cancel, "", None)
}

pub fn inspect_for_owner(
    request: &Request,
    cancel: &AtomicBool,
    settings: &str,
    owner: &Owner,
) -> Result<Response, String> {
    inspect_inner(&request.query, cancel, settings, Some((request, owner)))
}

fn inspect_inner(
    query: &str,
    cancel: &AtomicBool,
    settings: &str,
    remote: Option<(&Request, &Owner)>,
) -> Result<Response, String> {
    let started = Instant::now();
    let (source, policy) = grpc_policy::decode(query)?;
    let owner = remote.map(|(_, owner)| owner);
    let reflected = matches!(source, SchemaSource::Reflection);
    let network = DialOverrides::parse(settings, cancel)?;
    let target = if reflected {
        let (request, owner) = remote.ok_or("Source review cannot use server reflection")?;
        Some((parse_url(&request.url)?, request, owner))
    } else {
        None
    };
    let discovered = if let Some((url, _, _)) = &target {
        discover_endpoints(
            &policy,
            url,
            &network,
            owner,
            cancel,
            started + DNS_CONFIG_LOOKUP_LIMIT,
        )?
    } else {
        Vec::new()
    };
    run_with_timeout(
        owner,
        cancel,
        SCHEMA_TIMEOUT.saturating_sub(started.elapsed()),
        async {
            let pool = if let Some((url, request, session)) = target {
                let service = if url.path() == "/" {
                    None
                } else {
                    Some(
                        service_path(&url)
                            .ok_or("Expected gRPC path /package.Service[/Method]")?
                            .0,
                    )
                };
                let metadata = metadata(request)?;
                let channel = if discovered.is_empty() {
                    let endpoint = GrpcEndpoint::new(&url, &network)?;
                    session
                        .connect(endpoint, cancel, true)
                        .await?
                        .connection
                        .channel
                } else {
                    connect_discovered(&url, &discovered, &network, owner, cancel)
                        .await?
                        .connection
                        .channel
                };
                crate::reflection::discover(channel, &metadata, service, cancel).await?
            } else {
                inline_pool(source, cancel)?
            };
            let body = schema_summary(&pool, policy.json_mode(), cancel)?;
            Ok(Response {
                large: None,
                timeline: String::new(),
                sent: String::new(),
                binary: false,
                network: String::new(),
                status: if reflected {
                    "gRPC reflection schema"
                } else {
                    "gRPC inline schema"
                }
                .into(),
                headers: String::new(),
                body,
                elapsed_ms: started.elapsed().as_millis() as u64,
            })
        },
    )
}

fn parse_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|_| "Invalid gRPC URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "Use an HTTP or HTTPS gRPC URL without credentials, a query or a fragment".into(),
        );
    }
    Ok(url)
}

fn service_path(url: &Url) -> Option<(&str, Option<&str>)> {
    let path = url.path().strip_prefix('/')?;
    let (service, method) = match path.split_once('/') {
        Some((service, method)) if !method.is_empty() && !method.contains('/') => {
            (service, Some(method))
        }
        Some(_) => return None,
        None => (path, None),
    };
    if service.is_empty() {
        return None;
    }
    Some((service, method))
}

fn run_with_timeout(
    owner: Option<&Owner>,
    cancel: &AtomicBool,
    timeout: Duration,
    operation: impl std::future::Future<Output = Result<Response, String>>,
) -> Result<Response, String> {
    check_cancel(cancel)?;
    let call = async {
        let mut operation = std::pin::pin!(tokio::time::timeout(timeout, operation));
        let mut poll_cancel = tokio::time::interval(Duration::from_millis(50));
        let result = poll_fn(|context| {
            if let Err(error) = check_cancel(cancel) {
                return Poll::Ready(Err(error));
            }
            if let Some(owner) = owner
                && let Err(error) = owner.check()
            {
                return Poll::Ready(Err(error));
            }
            if let Poll::Ready(result) = operation.as_mut().poll(context) {
                return Poll::Ready(
                    result
                        .map_err(|_| "gRPC request timed out".to_string())
                        .and_then(|inner| inner),
                );
            }
            if poll_cancel.poll_tick(context).is_ready() {
                context.waker().wake_by_ref();
            }
            Poll::Pending
        })
        .await?;
        check_cancel(cancel)?;
        if let Some(owner) = owner {
            owner.check()?;
        }
        Ok(result)
    };
    match owner {
        Some(owner) => owner.runtime()?.block_on(call),
        None => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("Could not start gRPC runtime: {error}"))?
            .block_on(call),
    }
}

fn inline_pool(source: SchemaSource<'_>, cancel: &AtomicBool) -> Result<DescriptorPool, String> {
    let (sources, order) = match source {
        SchemaSource::Reflection => return Err("Use the reflection schema lookup".into()),
        SchemaSource::Single(source) => (
            BTreeMap::from([(SCHEMA_NAME.to_string(), source.to_owned())]),
            None,
        ),
        SchemaSource::Files { files, order } => (files, order),
    };
    if sources.is_empty() || sources.len() > SOURCE_COUNT_LIMIT {
        return Err("Inline gRPC schema must contain 1 to 256 .proto files".into());
    }
    let mut files = BTreeMap::new();
    let names = order.unwrap_or_else(|| sources.keys().cloned().collect());
    for name in &names {
        let source = &sources[name];
        check_cancel(cancel)?;
        let valid = name.len() <= 1024
            && name.ends_with(".proto")
            && !name.starts_with("google/protobuf/")
            && name.split('/').all(|part| {
                !part.is_empty()
                    && part != "."
                    && part != ".."
                    && part.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')
                    })
            });
        if !valid {
            return Err("Inline .proto names must use relative paths without traversal or standard Google names".into());
        }
        if source.len() > SOURCE_FILE_LIMIT {
            return Err(format!("Inline .proto file {name} exceeds 2 MiB"));
        }
        let file = File::from_source(name, source)
            .map_err(|error| format!("Invalid .proto schema in {name}: {error}"))?;
        files.insert(name.clone(), file);
    }
    let mut compiler = Compiler::with_file_resolver(InlineSchema {
        files,
        standard: GoogleFileResolver::new(),
    });
    for name in names {
        check_cancel(cancel)?;
        compiler
            .open_file(&name)
            .map_err(|error| format!("Could not compile .proto schema: {error}"))?;
    }
    Ok(compiler.descriptor_pool())
}

fn schema_summary(
    pool: &DescriptorPool,
    mode: JsonMode,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let mut services: Vec<_> = pool.services().collect();
    services.sort_by(|left, right| left.full_name().cmp(right.full_name()));
    let mut output = String::from("{\n  \"services\": [");
    let mut method_count = 0;
    let mut sample_budget = 1024 * 1024;
    for (index, service) in services.into_iter().enumerate() {
        check_cancel(cancel)?;
        let mut methods = Vec::new();
        for method in service.methods() {
            method_count += 1;
            if method_count > SCHEMA_ITEMS_LIMIT {
                return Err("gRPC schema exceeds 4096 methods".into());
            }
            let input = method.input();
            check_cancel(cancel)?;
            let sample = if sample_budget > 0 {
                sample_message(&input, mode).filter(|sample| {
                    let size = sample.to_string().len();
                    if size > 16 * 1024 || size > sample_budget {
                        return false;
                    }
                    sample_budget -= size;
                    true
                })
            } else {
                None
            };
            let sample = if method.is_client_streaming() {
                sample.map(|sample| serde_json::json!([sample]))
            } else {
                sample
            };
            methods.push(serde_json::json!({
                "name": method.name(),
                "path": format!("/{}/{}", service.full_name(), method.name()),
                "input": input.full_name(),
                "output": method.output().full_name(),
                "clientStreaming": method.is_client_streaming(),
                "serverStreaming": method.is_server_streaming(),
                "sample": sample,
            }));
        }
        append_schema_item(
            &mut output,
            index,
            serde_json::json!({"name": service.full_name(), "methods": methods}),
        )?;
    }
    output.push_str("\n  ],\n  \"messages\": [");
    let mut messages: Vec<_> = pool
        .all_messages()
        .filter(|message| !message.is_map_entry())
        .collect();
    messages.sort_by(|left, right| left.full_name().cmp(right.full_name()));
    if messages.len() > SCHEMA_ITEMS_LIMIT {
        return Err("gRPC schema exceeds 4096 message types".into());
    }
    for (index, message) in messages.into_iter().enumerate() {
        check_cancel(cancel)?;
        let fields: Vec<_> = message.fields().map(|field| {
            let kind = match field.kind() {
                Kind::Message(message) => message.full_name().to_owned(),
                Kind::Enum(enumeration) => enumeration.full_name().to_owned(),
                kind => format!("{kind:?}").to_ascii_lowercase(),
            };
            serde_json::json!({"name": field.json_name(), "type": kind, "repeated": field.is_list(), "map": field.is_map(), "required": field.is_required()})
        }).collect();
        append_schema_item(
            &mut output,
            index,
            serde_json::json!({"name": message.full_name(), "fields": fields}),
        )?;
    }
    output.push_str("\n  ]\n}");
    Ok(output)
}

fn append_schema_item(
    output: &mut String,
    index: usize,
    item: serde_json::Value,
) -> Result<(), String> {
    let item = item.to_string();
    if output.len() + item.len() + 32 > SCHEMA_LIMIT {
        return Err("gRPC schema preview exceeds 8 MiB".into());
    }
    if index != 0 {
        output.push(',');
    }
    output.push_str("\n    ");
    output.push_str(&item);
    Ok(())
}

fn sample_message(input: &MessageDescriptor, mode: JsonMode) -> Option<serde_json::Value> {
    if input.fields().len() > 128 {
        return None;
    }
    let mut sample = DynamicMessage::new(input.clone());
    for field in input.fields().filter(|field| field.is_required()) {
        if matches!(field.kind(), Kind::Message(_)) {
            return None;
        }
        let mut value = field.default_value();
        if mode != JsonMode::ProtoJson {
            value = legacy_bytes_default(Cow::Owned(value)).into_owned();
        }
        sample.try_set_field(&field, value).ok()?;
    }
    if mode == JsonMode::Legacy {
        let profile = JsonProfile {
            mode,
            original: None,
        };
        return serde_json::from_str(&serialize_message(&sample, &profile, false).ok()?).ok();
    }
    let options = SerializeOptions::new().skip_default_fields(false);
    let mut value = sample
        .serialize_with_options(serde_json::value::Serializer, &options)
        .ok()?;
    if mode == JsonMode::LegacyReflection {
        visit_legacy_json(&mut value, input, LongDirection::ToObject, 0, &mut 0).ok()?;
    }
    Some(value)
}
enum RequestMessages {
    Single(DynamicMessage),
    Stream(Vec<DynamicMessage>),
}

fn parse_message(
    body: &str,
    descriptor: MessageDescriptor,
    mode: JsonMode,
) -> Result<DynamicMessage, String> {
    if mode != JsonMode::ProtoJson {
        let value = serde_json::from_str(body).map_err(|error| error.to_string())?;
        return parse_message_value(value, descriptor, mode);
    }
    let mut json = serde_json::Deserializer::from_str(body);
    let message =
        DynamicMessage::deserialize(descriptor, &mut json).map_err(|error| error.to_string())?;
    json.end().map_err(|error| error.to_string())?;
    Ok(message)
}

fn parse_message_value(
    mut value: serde_json::Value,
    descriptor: MessageDescriptor,
    mode: JsonMode,
) -> Result<DynamicMessage, String> {
    if mode == JsonMode::LegacyReflection {
        let mut budget = MAX_MESSAGE_BYTES;
        let mut message = reflected_input(value, descriptor, 0, &mut budget)?;
        fill_legacy_required(&mut message)?;
        return Ok(message);
    }
    if mode != JsonMode::ProtoJson {
        let mut budget = MAX_MESSAGE_BYTES;
        visit_legacy_json(
            &mut value,
            &descriptor,
            LongDirection::FromObject,
            0,
            &mut budget,
        )?;
        let options = DeserializeOptions::new().deny_unknown_fields(false);
        let mut message = DynamicMessage::deserialize_with_options(descriptor, value, &options)
            .map_err(|error| error.to_string())?;
        fill_legacy_required(&mut message)?;
        return Ok(message);
    }
    DynamicMessage::deserialize(descriptor, value).map_err(|error| error.to_string())
}

fn reflected_input(
    mut value: serde_json::Value,
    descriptor: MessageDescriptor,
    depth: usize,
    budget: &mut usize,
) -> Result<DynamicMessage, String> {
    use serde_json::Value;
    if depth > 64 {
        return Err("Legacy gRPC JSON exceeds 64 message nesting levels".into());
    }
    if special_proto_json(descriptor.full_name()) {
        return reflected_wkt(value, descriptor, depth, budget);
    }
    let mut children = Vec::new();
    if let Some(object) = value.as_object_mut() {
        let fields: Vec<_> = object
            .keys()
            .filter_map(|name| {
                if let Some(field) = descriptor
                    .get_field_by_json_name(name)
                    .or_else(|| descriptor.get_field_by_name(name))
                {
                    let Kind::Message(child) = field.kind() else {
                        return None;
                    };
                    return Some((
                        name.clone(),
                        Some(field.clone()),
                        None,
                        child,
                        field.is_list(),
                    ));
                }
                let extension_name = name
                    .strip_prefix('.')
                    .or_else(|| name.strip_prefix('[')?.strip_suffix(']'))?;
                let field = descriptor
                    .parent_pool()
                    .get_extension_by_name(extension_name)?;
                if field.containing_message() != descriptor {
                    return None;
                }
                let Kind::Message(child) = field.kind() else {
                    return None;
                };
                Some((
                    name.clone(),
                    None,
                    Some(field.clone()),
                    child,
                    field.is_list(),
                ))
            })
            .collect();
        for (name, field, extension, child, repeated) in fields {
            let mut input = object.remove(&name).expect("collected field");
            if input.is_null() {
                continue;
            }
            let value = if repeated {
                if child
                    .descriptor_proto()
                    .options
                    .as_ref()
                    .is_some_and(|options| options.map_entry == Some(false))
                {
                    reflected_map_entries(&mut input, &child)?;
                }
                let Value::Array(values) = input else {
                    return Err(format!("Expected a JSON array for {name}"));
                };
                ProtoValue::List(
                    values
                        .into_iter()
                        .map(|value| {
                            reflected_input(value, child.clone(), depth + 1, budget)
                                .map(ProtoValue::Message)
                        })
                        .collect::<Result<_, _>>()?,
                )
            } else {
                ProtoValue::Message(reflected_input(input, child, depth + 1, budget)?)
            };
            children.push((field, extension, value));
        }
    }
    visit_legacy_json(
        &mut value,
        &descriptor,
        LongDirection::FromObject,
        depth,
        budget,
    )?;
    let options = DeserializeOptions::new().deny_unknown_fields(false);
    let mut message = DynamicMessage::deserialize_with_options(descriptor, value, &options)
        .map_err(|error| error.to_string())?;
    for (field, extension, value) in children {
        if let Some(field) = field {
            message
                .try_set_field(&field, value)
                .map_err(|error| error.to_string())?;
        } else if let Some(extension) = extension {
            message.set_extension(&extension, value);
        }
    }
    Ok(message)
}

fn reflected_wkt(
    mut value: serde_json::Value,
    descriptor: MessageDescriptor,
    depth: usize,
    budget: &mut usize,
) -> Result<DynamicMessage, String> {
    use serde_json::Value;
    let name = descriptor.name();
    let mut message = DynamicMessage::new(descriptor.clone());
    let mut set = |name: &str, value: ProtoValue| {
        message
            .try_set_field_by_name(name, value)
            .map_err(|error| error.to_string())
    };
    match name {
        "Any" if value.is_object() => {
            if let Some(type_url) = value.get("@type") {
                let url = type_url.as_str().ok_or("Invalid gRPC Any type URL")?;
                let name = url
                    .rsplit_once('/')
                    .map(|(_, name)| name)
                    .ok_or("Invalid gRPC Any type URL")?;
                let embedded = descriptor
                    .parent_pool()
                    .get_message_by_name(name)
                    .ok_or_else(|| {
                        format!("gRPC Any message '{name}' is absent from the schema")
                    })?;
                let payload = if special_proto_json(name) {
                    value
                        .get("value")
                        .cloned()
                        .ok_or("Missing gRPC Any value")?
                } else {
                    let mut payload = value.clone();
                    payload.as_object_mut().expect("Any object").remove("@type");
                    payload
                };
                let payload = reflected_input(payload, embedded, depth + 1, budget)?;
                set("type_url", ProtoValue::String(url.to_owned()))?;
                set("value", ProtoValue::Bytes(payload.encode_to_vec().into()))?;
            } else {
                if let Some(url) = value
                    .get("type_url")
                    .or_else(|| value.get("typeUrl"))
                    .filter(|url| !url.is_null())
                {
                    set(
                        "type_url",
                        ProtoValue::String(
                            url.as_str().ok_or("Invalid gRPC Any type URL")?.to_owned(),
                        ),
                    )?;
                }
                if let Some(bytes) = value.get_mut("value").filter(|bytes| !bytes.is_null()) {
                    normalize_legacy_bytes(bytes, budget)?;
                    let bytes = LEGACY_BASE64
                        .decode(bytes.as_str().ok_or("Invalid gRPC Any bytes")?)
                        .map_err(|_| "Invalid gRPC Any bytes")?;
                    set("value", ProtoValue::Bytes(bytes.into()))?;
                }
            }
        }
        "Timestamp" | "Duration" if value.is_object() => {
            if let Some(seconds) = value
                .get_mut("seconds")
                .filter(|seconds| !seconds.is_null())
            {
                convert_long(seconds, false, LongDirection::FromObject)?;
                let seconds = seconds
                    .as_str()
                    .map(str::parse::<i64>)
                    .transpose()
                    .map_err(|_| "Invalid gRPC seconds")?
                    .or_else(|| seconds.as_i64())
                    .ok_or("Invalid gRPC seconds")?;
                set("seconds", ProtoValue::I64(seconds))?;
            }
            if let Some(nanos) = value.get("nanos").filter(|nanos| !nanos.is_null()) {
                let nanos = nanos
                    .as_str()
                    .map(str::parse::<i32>)
                    .transpose()
                    .map_err(|_| "Invalid gRPC nanos")?
                    .or_else(|| nanos.as_i64().and_then(|nanos| i32::try_from(nanos).ok()))
                    .ok_or("Invalid gRPC nanos")?;
                set("nanos", ProtoValue::I32(nanos))?;
            }
        }
        "FieldMask" if value.is_object() => {
            if let Some(paths) = value.get_mut("paths").filter(|paths| !paths.is_null()) {
                let paths = serde_json::from_value::<Vec<String>>(paths.take())
                    .map_err(|error| error.to_string())?;
                set(
                    "paths",
                    ProtoValue::List(paths.into_iter().map(ProtoValue::String).collect()),
                )?;
            }
        }
        "Struct" if value.get("fields").is_some_and(Value::is_object) => {
            let values = value
                .get_mut("fields")
                .and_then(Value::as_object_mut)
                .expect("Struct fields");
            let child = descriptor
                .parent_pool()
                .get_message_by_name("google.protobuf.Value")
                .ok_or("Missing gRPC Value descriptor")?;
            let fields = std::mem::take(values)
                .into_iter()
                .map(|(key, value)| {
                    reflected_input(value, child.clone(), depth + 1, budget)
                        .map(|value| (MapKey::String(key), ProtoValue::Message(value)))
                })
                .collect::<Result<_, _>>()?;
            set("fields", ProtoValue::Map(fields))?;
        }
        "ListValue" if value.as_object().is_some_and(|object| object.is_empty()) => {}
        "ListValue" if value.get("values").is_some_and(Value::is_array) => {
            let values = value
                .get_mut("values")
                .and_then(Value::as_array_mut)
                .expect("ListValue values");
            let child = descriptor
                .parent_pool()
                .get_message_by_name("google.protobuf.Value")
                .ok_or("Missing gRPC Value descriptor")?;
            let list = std::mem::take(values)
                .into_iter()
                .map(|value| {
                    reflected_input(value, child.clone(), depth + 1, budget)
                        .map(ProtoValue::Message)
                })
                .collect::<Result<_, _>>()?;
            set("values", ProtoValue::List(list))?;
        }
        "Value"
            if value.as_object().is_some_and(|object| {
                object.keys().all(|key| {
                    descriptor
                        .get_field_by_json_name(key)
                        .or_else(|| descriptor.get_field_by_name(key))
                        .is_some()
                })
            }) =>
        {
            for (key, value) in value.as_object_mut().expect("Value object") {
                let field = descriptor
                    .get_field_by_json_name(key)
                    .or_else(|| descriptor.get_field_by_name(key))
                    .expect("Value field");
                let field_value = match field.kind() {
                    Kind::Message(child) => ProtoValue::Message(reflected_input(
                        value.take(),
                        child,
                        depth + 1,
                        budget,
                    )?),
                    Kind::Enum(_)
                        if value.is_null()
                            || value.as_i64() == Some(0)
                            || value.as_str() == Some("NULL_VALUE") =>
                    {
                        ProtoValue::EnumNumber(0)
                    }
                    Kind::Bool => {
                        ProtoValue::Bool(value.as_bool().ok_or("Invalid gRPC bool_value")?)
                    }
                    Kind::Double => {
                        ProtoValue::F64(value.as_f64().ok_or("Invalid gRPC number_value")?)
                    }
                    Kind::String => ProtoValue::String(
                        value
                            .as_str()
                            .ok_or("Invalid gRPC string_value")?
                            .to_owned(),
                    ),
                    _ => return Err("Invalid gRPC null_value".into()),
                };
                set(field.name(), field_value)?;
            }
        }
        _ => {
            let wrapper =
                descriptor.fields().len() == 1 && descriptor.get_field_by_name("value").is_some();
            let raw_wrapper = wrapper
                && value.is_object()
                && !(name == "BytesValue"
                    && value.as_object().is_some_and(|object| {
                        !object.is_empty() && object.keys().all(|key| key.parse::<usize>().is_ok())
                    }))
                && !(matches!(name, "Int64Value" | "UInt64Value")
                    && (value.get("low").is_some() || value.get("high").is_some()));
            if raw_wrapper {
                let Some(inner) = value.get_mut("value").filter(|inner| !inner.is_null()) else {
                    return Ok(message);
                };
                value = inner.take();
            }
            visit_legacy_json(
                &mut value,
                &descriptor,
                LongDirection::FromObject,
                depth,
                budget,
            )?;
            let options = DeserializeOptions::new().deny_unknown_fields(false);
            message = DynamicMessage::deserialize_with_options(descriptor, value, &options)
                .map_err(|error| error.to_string())?;
            if raw_wrapper {
                let value = message
                    .get_field_by_name("value")
                    .expect("wrapper field")
                    .into_owned();
                message
                    .try_set_field_by_name("value", value)
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    Ok(message)
}

fn fill_legacy_required(message: &mut DynamicMessage) -> Result<(), String> {
    let descriptor = message.descriptor();
    for field in descriptor.fields() {
        if message.has_field(&field) {
            fill_legacy_children(message.get_field_mut(&field))?;
        } else if field.is_required() {
            if let Kind::Message(child) = field.kind() {
                if child.fields().len() != 0 {
                    return Err(format!(
                        "Legacy gRPC requires message field {}",
                        field.full_name()
                    ));
                }
            }
            let value = legacy_bytes_default(Cow::Owned(field.default_value())).into_owned();
            message
                .try_set_field(&field, value)
                .map_err(|error| error.to_string())?;
        }
    }
    for field in descriptor.extensions() {
        if message.has_extension(&field) {
            fill_legacy_children(message.get_extension_mut(&field))?;
        }
    }
    Ok(())
}

fn legacy_bytes_default(value: Cow<'_, ProtoValue>) -> Cow<'_, ProtoValue> {
    if let ProtoValue::Bytes(bytes) = value.as_ref() {
        if !bytes.is_empty() && bytes.len().is_multiple_of(4) {
            if let Ok(decoded) = LEGACY_BASE64.decode(bytes) {
                return Cow::Owned(ProtoValue::Bytes(decoded.into()));
            }
        }
    }
    value
}

fn fill_legacy_children(value: &mut ProtoValue) -> Result<(), String> {
    match value {
        ProtoValue::Message(message) => fill_legacy_required(message)?,
        ProtoValue::List(values) => {
            for value in values {
                fill_legacy_children(value)?;
            }
        }
        ProtoValue::Map(values) => {
            for value in values.values_mut() {
                fill_legacy_children(value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn serialize_message(
    message: &DynamicMessage,
    profile: &JsonProfile,
    pretty: bool,
) -> Result<String, String> {
    serialize_message_with_limit(message, profile, pretty, MAX_MESSAGE_BYTES)?
        .ok_or_else(|| "Decoded gRPC JSON response exceeds 20 MiB".into())
}

fn serialize_message_with_limit(
    message: &DynamicMessage,
    profile: &JsonProfile,
    pretty: bool,
    limit: usize,
) -> Result<Option<String>, String> {
    let mut output = MessageJson {
        bytes: Vec::new(),
        limit,
        exceeded: false,
    };
    let view = LegacyMessage {
        message,
        profile,
        depth: 0,
        work: &Cell::new(MAX_MESSAGE_BYTES),
    };
    let result = match (profile.mode == JsonMode::ProtoJson, pretty) {
        (true, true) => serde_json::to_writer_pretty(&mut output, message),
        (true, false) => serde_json::to_writer(&mut output, message),
        (false, true) => serde_json::to_writer_pretty(&mut output, &view),
        (false, false) => serde_json::to_writer(&mut output, &view),
    };
    if output.exceeded {
        return Ok(None);
    }
    result.map_err(|error| format!("Could not display gRPC response: {error}"))?;
    String::from_utf8(output.bytes)
        .map(Some)
        .map_err(|error| error.to_string())
}

struct MessageJson {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl std::io::Write for MessageJson {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.bytes.len().saturating_add(bytes.len()) > self.limit {
            self.exceeded = true;
            return Err(std::io::Error::other(
                "Decoded gRPC JSON exceeds its byte budget",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct LegacyMessage<'a> {
    message: &'a DynamicMessage,
    profile: &'a JsonProfile,
    depth: usize,
    work: &'a Cell<usize>,
}

fn charge_legacy_json<E: serde::ser::Error>(work: &Cell<usize>, amount: usize) -> Result<(), E> {
    // Sparse messages can scan descriptor fields without writing any JSON.
    work.set(
        work.get()
            .checked_sub(amount)
            .ok_or_else(|| E::custom("Legacy gRPC JSON serialization work limit exceeded"))?,
    );
    Ok(())
}

impl Serialize for LegacyMessage<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.depth > 64 {
            return Err(serde::ser::Error::custom(
                "Legacy gRPC JSON exceeds 64 message nesting levels",
            ));
        }
        let descriptor = self.message.descriptor();
        let reflected = self.profile.mode == JsonMode::LegacyReflection;
        if !reflected && special_proto_json(descriptor.full_name()) {
            return self.message.serialize(serializer);
        }
        let original = self
            .profile
            .original
            .as_ref()
            .and_then(|pool| pool.get_message_by_name(descriptor.full_name()))
            .unwrap_or_else(|| descriptor.clone());
        let mut output = serializer.serialize_map(None)?;
        let mut choices = BTreeMap::new();
        for field in original.fields() {
            charge_legacy_json::<S::Error>(self.work, 1)?;
            let wire = descriptor
                .get_field(field.number())
                .ok_or_else(|| serde::ser::Error::custom("Missing Legacy wire field"))?;
            let present = self.message.has_field(&wire);
            let group = field.containing_oneof();
            if !present && (reflected || group.is_some()) {
                continue;
            }
            if !reflected && present {
                if let Some(group) = group.filter(|group| !group.is_synthetic()) {
                    choices.insert(group.name().to_string(), field.name().to_string());
                }
            }
            if !present
                && !wire.is_map()
                && !wire.is_list()
                && matches!(wire.kind(), Kind::Message(_))
            {
                output.serialize_entry(field.name(), &Option::<()>::None)?;
            } else {
                let value = self.message.get_field(&wire);
                let value = if present {
                    value
                } else {
                    legacy_bytes_default(value)
                };
                output.serialize_entry(
                    field.name(),
                    &LegacyValue {
                        value: &value,
                        kind: field.kind(),
                        profile: self.profile,
                        depth: self.depth + 1,
                        work: self.work,
                    },
                )?;
            }
        }
        for field in original.extensions() {
            charge_legacy_json::<S::Error>(self.work, 1)?;
            let wire = descriptor
                .get_extension(field.number())
                .ok_or_else(|| serde::ser::Error::custom("Missing Legacy wire extension"))?;
            let present = self.message.has_extension(&wire);
            if reflected && !present {
                continue;
            }
            let name = format!(".{}", field.full_name());
            if !present && !field.is_list() && matches!(field.kind(), Kind::Message(_)) {
                output.serialize_entry(&name, &Option::<()>::None)?;
            } else {
                let value = self.message.get_extension(&wire);
                let value = if present {
                    value
                } else {
                    legacy_bytes_default(value)
                };
                output.serialize_entry(
                    &name,
                    &LegacyValue {
                        value: &value,
                        kind: field.kind(),
                        profile: self.profile,
                        depth: self.depth + 1,
                        work: self.work,
                    },
                )?;
            }
        }
        for (group, member) in choices {
            output.serialize_entry(&group, &member)?;
        }
        output.end()
    }
}

struct LegacyValue<'a> {
    value: &'a ProtoValue,
    kind: Kind,
    profile: &'a JsonProfile,
    depth: usize,
    work: &'a Cell<usize>,
}

impl Serialize for LegacyValue<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let reflected = self.profile.mode == JsonMode::LegacyReflection;
        match self.value {
            ProtoValue::Bool(value) => serializer.serialize_bool(*value),
            ProtoValue::I32(value) => serializer.serialize_i32(*value),
            ProtoValue::U32(value) => serializer.serialize_u32(*value),
            ProtoValue::I64(value) if reflected => {
                long_object(*value as u64, false).serialize(serializer)
            }
            ProtoValue::U64(value) if reflected => long_object(*value, true).serialize(serializer),
            ProtoValue::I64(value) => serializer.collect_str(value),
            ProtoValue::U64(value) => serializer.collect_str(value),
            ProtoValue::F32(value) => serializer.serialize_f32(*value),
            ProtoValue::F64(value) => serializer.serialize_f64(*value),
            ProtoValue::String(value) => serializer.serialize_str(value),
            ProtoValue::Bytes(bytes) => {
                let mut output = serializer.serialize_map(Some(bytes.len()))?;
                for (index, byte) in bytes.iter().enumerate() {
                    output.serialize_entry(&index, byte)?;
                }
                output.end()
            }
            ProtoValue::EnumNumber(value) => {
                if !reflected {
                    if let Kind::Enum(descriptor) = &self.kind {
                        if let Some(item) = descriptor.values().find(|item| item.number() == *value)
                        {
                            return serializer.serialize_str(item.name());
                        }
                    }
                }
                serializer.serialize_i32(*value)
            }
            ProtoValue::Message(message) => LegacyMessage {
                message,
                profile: self.profile,
                depth: self.depth,
                work: self.work,
            }
            .serialize(serializer),
            ProtoValue::List(values) => {
                let mut output = serializer.serialize_seq(Some(values.len()))?;
                for value in values {
                    output.serialize_element(&LegacyValue {
                        value,
                        kind: self.kind.clone(),
                        ..*self
                    })?;
                }
                output.end()
            }
            ProtoValue::Map(values) => {
                let Kind::Message(entry) = &self.kind else {
                    return Err(serde::ser::Error::custom(
                        "Missing Legacy gRPC map descriptor",
                    ));
                };
                let kind = entry.map_entry_value_field().kind();
                charge_legacy_json::<S::Error>(self.work, values.len())?;
                let mut output = serializer.serialize_map(Some(values.len()))?;
                let mut items: Vec<_> = values.iter().collect();
                items.sort_unstable_by_key(|(key, _)| *key);
                for (key, value) in items {
                    let value = LegacyValue {
                        value,
                        kind: kind.clone(),
                        ..*self
                    };
                    match key {
                        MapKey::Bool(key) => output.serialize_entry(&key.to_string(), &value)?,
                        MapKey::I32(key) => output.serialize_entry(key, &value)?,
                        MapKey::I64(key) => output.serialize_entry(key, &value)?,
                        MapKey::U32(key) => output.serialize_entry(key, &value)?,
                        MapKey::U64(key) => output.serialize_entry(key, &value)?,
                        MapKey::String(key) => output.serialize_entry(key, &value)?,
                    }
                }
                output.end()
            }
        }
    }
}

fn long_object(bits: u64, unsigned: bool) -> impl Serialize {
    #[derive(Serialize)]
    struct Long {
        high: i32,
        low: i32,
        unsigned: bool,
    }
    Long {
        high: (bits >> 32) as u32 as i32,
        low: bits as u32 as i32,
        unsigned,
    }
}

#[derive(Clone, Copy)]
enum LongDirection {
    FromObject,
    ToObject,
}

fn visit_legacy_json(
    value: &mut serde_json::Value,
    descriptor: &MessageDescriptor,
    direction: LongDirection,
    depth: usize,
    byte_budget: &mut usize,
) -> Result<(), String> {
    if depth > 64 {
        return Err("Legacy gRPC JSON exceeds 64 message nesting levels".into());
    }
    match descriptor.full_name() {
        "google.protobuf.Int64Value" => return convert_long(value, false, direction),
        "google.protobuf.UInt64Value" => return convert_long(value, true, direction),
        "google.protobuf.BytesValue" if matches!(direction, LongDirection::FromObject) => {
            return normalize_legacy_bytes(value, byte_budget);
        }
        "google.protobuf.Any" => {
            let embedded = value
                .get("@type")
                .and_then(serde_json::Value::as_str)
                .and_then(|url| url.rsplit('/').next())
                .and_then(|name| descriptor.parent_pool().get_message_by_name(name));
            if let Some(embedded) = embedded {
                if special_proto_json(embedded.full_name()) {
                    if let Some(payload) = value.get_mut("value") {
                        return visit_legacy_json(
                            payload,
                            &embedded,
                            direction,
                            depth + 1,
                            byte_budget,
                        );
                    }
                } else {
                    return visit_legacy_json(value, &embedded, direction, depth + 1, byte_budget);
                }
            }
            return Ok(());
        }
        name if special_proto_json(name) => return Ok(()),
        _ => {}
    }
    let Some(object) = value.as_object_mut() else {
        return Ok(());
    };
    if matches!(direction, LongDirection::FromObject) {
        for extension in descriptor.extensions() {
            let name = format!(".{}", extension.full_name());
            if let Some(value) = object.remove(&name) {
                object
                    .entry(format!("[{}]", extension.full_name()))
                    .or_insert(value);
            }
        }
    }
    for (name, value) in object {
        let field = descriptor
            .get_field_by_json_name(name)
            .or_else(|| descriptor.get_field_by_name(name));
        let shape = field
            .map(|field| (field.kind(), field.is_map(), field.is_list()))
            .or_else(|| {
                let name = name.strip_prefix('[')?.strip_suffix(']')?;
                let field = descriptor.parent_pool().get_extension_by_name(name)?;
                (field.containing_message() == *descriptor)
                    .then(|| (field.kind(), false, field.is_list()))
            });
        let Some((kind, map, list)) = shape else {
            continue;
        };
        if matches!(direction, LongDirection::ToObject)
            && map
            && let Kind::Message(entry) = &kind
        {
            reflected_map_entries(value, entry)?;
            if let Some(values) = value.as_array_mut() {
                for value in values {
                    visit_legacy_kind(value, &kind, direction, depth, byte_budget)?;
                }
            }
        } else if map {
            if let (Kind::Message(entry), Some(values)) = (&kind, value.as_object_mut()) {
                let kind = entry.map_entry_value_field().kind();
                for value in values.values_mut() {
                    visit_legacy_kind(value, &kind, direction, depth, byte_budget)?;
                }
            }
        } else if list {
            if matches!(direction, LongDirection::FromObject)
                && let Kind::Message(entry) = &kind
                && entry
                    .descriptor_proto()
                    .options
                    .as_ref()
                    .is_some_and(|options| options.map_entry == Some(false))
            {
                reflected_map_entries(value, entry)?;
            }
            if let Some(values) = value.as_array_mut() {
                for value in values {
                    visit_legacy_kind(value, &kind, direction, depth, byte_budget)?;
                }
            }
        } else {
            visit_legacy_kind(value, &kind, direction, depth, byte_budget)?;
        }
    }
    Ok(())
}

fn reflected_map_entries(
    value: &mut serde_json::Value,
    entry: &MessageDescriptor,
) -> Result<(), String> {
    use serde_json::Value;
    if !value.is_object() {
        return Ok(());
    }
    let key = entry
        .get_field(1)
        .ok_or("Missing reflected gRPC map key descriptor")?;
    let Value::Object(values) = value.take() else {
        unreachable!()
    };
    let entries = values
        .into_iter()
        .map(|(name, value)| {
            let key = match key.kind() {
                Kind::Bool => match name.as_str() {
                    "true" => Value::Bool(true),
                    "false" => Value::Bool(false),
                    _ => return Err("Invalid reflected gRPC boolean map key"),
                },
                Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => Value::from(
                    name.parse::<i32>()
                        .map_err(|_| "Invalid reflected gRPC signed map key")?,
                ),
                Kind::Uint32 | Kind::Fixed32 => Value::from(
                    name.parse::<u32>()
                        .map_err(|_| "Invalid reflected gRPC unsigned map key")?,
                ),
                _ => Value::String(name),
            };
            Ok(serde_json::json!({"key":key,"value":value}))
        })
        .collect::<Result<Vec<_>, _>>()?;
    *value = Value::Array(entries);
    Ok(())
}

fn special_proto_json(name: &str) -> bool {
    matches!(
        name,
        "google.protobuf.Any"
            | "google.protobuf.Timestamp"
            | "google.protobuf.Duration"
            | "google.protobuf.FieldMask"
            | "google.protobuf.Struct"
            | "google.protobuf.Value"
            | "google.protobuf.ListValue"
            | "google.protobuf.DoubleValue"
            | "google.protobuf.FloatValue"
            | "google.protobuf.Int64Value"
            | "google.protobuf.UInt64Value"
            | "google.protobuf.Int32Value"
            | "google.protobuf.UInt32Value"
            | "google.protobuf.BoolValue"
            | "google.protobuf.StringValue"
            | "google.protobuf.BytesValue"
    )
}

fn visit_legacy_kind(
    value: &mut serde_json::Value,
    kind: &Kind,
    direction: LongDirection,
    depth: usize,
    byte_budget: &mut usize,
) -> Result<(), String> {
    match kind {
        Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => convert_long(value, false, direction),
        Kind::Uint64 | Kind::Fixed64 => convert_long(value, true, direction),
        Kind::Bytes if matches!(direction, LongDirection::FromObject) => {
            normalize_legacy_bytes(value, byte_budget)
        }
        Kind::Message(descriptor) => {
            visit_legacy_json(value, descriptor, direction, depth + 1, byte_budget)
        }
        _ => Ok(()),
    }
}

fn normalize_legacy_bytes(value: &mut serde_json::Value, budget: &mut usize) -> Result<(), String> {
    use serde_json::Value;
    let byte = |value: &Value| {
        let number = match value {
            Value::Number(number) => number.as_f64().unwrap_or_default(),
            Value::String(number) => number.trim().parse::<f64>().unwrap_or_default(),
            Value::Bool(enabled) => f64::from(*enabled),
            _ => 0.0,
        };
        number.trunc().rem_euclid(256.0) as u8
    };
    let reserve = |budget: &mut usize, size| {
        *budget = budget
            .checked_sub(size)
            .ok_or("Legacy gRPC decoded bytes exceed 20 MiB")?;
        Ok::<_, &str>(())
    };
    let bytes = match value {
        Value::Null => return Ok(()),
        Value::String(text) => {
            let bytes = LEGACY_BASE64
                .decode(text)
                .map_err(|_| "Invalid Legacy gRPC Base64 bytes")?;
            reserve(budget, bytes.len())?;
            bytes
        }
        Value::Array(values) => {
            reserve(budget, values.len())?;
            values.iter().map(byte).collect()
        }
        Value::Object(values) => {
            let length = if let Some(length) = values.get("length") {
                length
                    .as_u64()
                    .and_then(|length| usize::try_from(length).ok())
                    .ok_or("Legacy gRPC bytes length must be a non-negative integer")?
            } else {
                if !(0..values.len()).all(|index| values.contains_key(&index.to_string())) {
                    return Err(
                        "Legacy gRPC bytes object needs a length or dense numeric keys".into(),
                    );
                }
                values.len()
            };
            reserve(budget, length)?;
            let mut bytes = vec![0; length];
            for (key, value) in values {
                if let Ok(index) = key.parse::<usize>() {
                    if index.to_string() == *key {
                        if let Some(target) = bytes.get_mut(index) {
                            *target = byte(value);
                        }
                    }
                }
            }
            bytes
        }
        _ => {
            return Err(
                "Legacy gRPC bytes require Base64 text, an array, or an indexed object".into(),
            );
        }
    };
    *value = Value::String(STANDARD.encode(bytes));
    Ok(())
}

fn convert_long(
    value: &mut serde_json::Value,
    unsigned: bool,
    direction: LongDirection,
) -> Result<(), String> {
    match direction {
        LongDirection::FromObject => {
            let Some(object) = value.as_object() else {
                return Ok(());
            };
            let word = |key| {
                object
                    .get(key)
                    .and_then(serde_json::Value::as_i64)
                    .and_then(|number| {
                        i32::try_from(number)
                            .map(|signed| signed as u32)
                            .or_else(|_| u32::try_from(number))
                            .ok()
                    })
            };
            let low = word("low").ok_or("Legacy gRPC Long requires a 32-bit integer low word")?;
            let high =
                word("high").ok_or("Legacy gRPC Long requires a 32-bit integer high word")?;
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "low" | "high" | "unsigned"))
                || object
                    .get("unsigned")
                    .is_some_and(|value| !value.is_boolean())
            {
                return Err(
                    "Legacy gRPC Long supports only low, high and optional boolean unsigned".into(),
                );
            }
            let bits = (u64::from(high) << 32) | u64::from(low);
            *value = serde_json::Value::String(if unsigned {
                bits.to_string()
            } else {
                (bits as i64).to_string()
            });
        }
        LongDirection::ToObject => {
            let Some(number) = value.as_str() else {
                return Ok(());
            };
            let bits = if unsigned {
                number.parse::<u64>()
            } else {
                number.parse::<i64>().map(|signed| signed as u64)
            }
            .map_err(|_| "Could not render reflected gRPC Long")?;
            *value = serde_json::json!({"low":bits as u32 as i32,"high":(bits >> 32) as u32 as i32,"unsigned":unsigned});
        }
    }
    Ok(())
}

fn stream_messages(
    body: &str,
    descriptor: MessageDescriptor,
    message_limit: usize,
    cancel: &AtomicBool,
    mode: JsonMode,
) -> Result<Vec<DynamicMessage>, String> {
    if body.is_empty() {
        return Err(
            "Enter a JSON array for the gRPC request stream. Use [] to send no messages.".into(),
        );
    }
    let values = serde_json::from_str::<Vec<serde_json::Value>>(body).map_err(|error| {
        format!(
            "Invalid gRPC request array at line {}, column {}",
            error.line(),
            error.column()
        )
    })?;
    if values.len() > STREAM_MESSAGE_LIMIT {
        return Err("gRPC request stream exceeds 100 messages".into());
    }
    let mut messages = Vec::with_capacity(values.len());
    let mut wire_bytes = 0;
    for (index, value) in values.into_iter().enumerate() {
        check_cancel(cancel)?;
        let message = parse_message_value(value, descriptor.clone(), mode)
            .map_err(|error| format!("Invalid gRPC request message {}: {error}", index + 1))?;
        let size = message.encoded_len();
        if size > message_limit {
            return Err(format!(
                "Encoded gRPC request message {} exceeds the configured limit",
                index + 1
            ));
        }
        wire_bytes += 5 + size;
        if wire_bytes > MAX_MESSAGE_BYTES {
            return Err("Encoded gRPC request stream exceeds 20 MiB".into());
        }
        messages.push(message);
    }
    Ok(messages)
}

async fn capture_unary_result(
    result: Result<tonic::Response<Streaming<DynamicMessage>>, Status>,
    profile: &JsonProfile,
) -> Result<RpcResult, String> {
    match result {
        Ok(response) => committed_unary(response, profile).await,
        Err(status) => Ok(status_result(status)),
    }
}

fn display_message(message: &DynamicMessage, profile: &JsonProfile) -> Result<String, String> {
    serialize_message(message, profile, true)
}

async fn capture_result(
    result: Result<tonic::Response<Streaming<DynamicMessage>>, Status>,
    cancel: &AtomicBool,
    profile: &JsonProfile,
) -> Result<RpcResult, String> {
    match result {
        Ok(response) => capture_stream(response, cancel, None, profile).await,
        Err(status) => Ok(status_result(status)),
    }
}
async fn capture_stream(
    response: tonic::Response<Streaming<DynamicMessage>>,
    cancel: &AtomicBool,
    mut progress: Option<&mut (dyn FnMut(String) + Send)>,
    profile: &JsonProfile,
) -> Result<RpcResult, String> {
    let (metadata, mut stream, _) = response.into_parts();
    let mut headers = display_metadata(&metadata);
    let mut orca = orca::Reading::from_metadata(&metadata);
    let mut body = "[".to_string();
    let mut count = 0;
    let mut next_update = Instant::now();
    let mut pending_update = false;
    let (status, health, completion) = loop {
        check_cancel(cancel)?;
        if count == STREAM_MESSAGE_LIMIT {
            break (
                "Capture limit reached (100 gRPC messages)".into(),
                Health::Neutral,
                RpcCompletion::CaptureLimit,
            );
        }
        let message = if let Some(progress) = progress.as_deref_mut().filter(|_| pending_update) {
            let mut read = std::pin::pin!(stream.message());
            let mut timer = std::pin::pin!(tokio::time::sleep_until(next_update.into()));
            poll_fn(|context| {
                if pending_update && timer.as_mut().poll(context).is_ready() {
                    send_snapshot(progress, &body);
                    next_update = Instant::now() + Duration::from_millis(50);
                    pending_update = false;
                }
                read.as_mut().poll(context)
            })
            .await
        } else {
            stream.message().await
        };
        match message {
            Ok(Some(message)) => {
                let comma = usize::from(count != 0);
                let limit = MAX_MESSAGE_BYTES.saturating_sub(body.len() + comma + 1);
                let Some(data) = serialize_message_with_limit(&message, profile, false, limit)?
                else {
                    break (
                        "Capture limit reached (20 MiB gRPC JSON)".into(),
                        Health::Neutral,
                        RpcCompletion::CaptureLimit,
                    );
                };
                if comma != 0 {
                    body.push(',');
                }
                body.push_str(&data);
                count += 1;
                if let Some(progress) = progress.as_deref_mut() {
                    if Instant::now() >= next_update {
                        send_snapshot(progress, &body);
                        next_update = Instant::now() + Duration::from_millis(50);
                        pending_update = false;
                    } else {
                        pending_update = true;
                    }
                }
            }
            Ok(None) => match stream.trailers().await {
                Ok(trailers) => {
                    if let Some(trailers) = trailers {
                        headers.push_str(&display_metadata(&trailers));
                        orca = std::mem::take(&mut orca)
                            .merge(orca::Reading::from_metadata(&trailers));
                    }
                    break ("OK (0)".into(), Health::Success, RpcCompletion::Status);
                }
                Err(status) => {
                    headers.push_str(&display_metadata(status.metadata()));
                    orca = std::mem::take(&mut orca)
                        .merge(orca::Reading::from_metadata(status.metadata()));
                    break (
                        format!("{}: {}", status_label(&status), status.message()),
                        status_health(&status),
                        RpcCompletion::from_status(&status),
                    );
                }
            },
            Err(status) => {
                headers.push_str(&display_metadata(status.metadata()));
                orca = std::mem::take(&mut orca)
                    .merge(orca::Reading::from_metadata(status.metadata()));
                break (
                    format!("{}: {}", status_label(&status), status.message()),
                    status_health(&status),
                    RpcCompletion::from_status(&status),
                );
            }
        }
    };
    body.push(']');
    Ok(RpcResult {
        status,
        headers,
        body,
        health,
        completion,
        orca,
    })
}

fn send_snapshot(progress: &mut (dyn FnMut(String) + Send), partial: &str) {
    let mut snapshot = String::with_capacity(partial.len() + 1);
    snapshot.push_str(partial);
    snapshot.push(']');
    progress(snapshot);
}

fn status_label(status: &Status) -> String {
    let mut source = status.source();
    while let Some(error) = source {
        if error.is::<tonic::TimeoutExpired>() {
            return "DeadlineExceeded (4)".into();
        }
        source = error.source();
    }
    let code = status.code();
    format!("{code:?} ({})", code as i32)
}

struct RpcResult {
    status: String,
    headers: String,
    body: String,
    health: Health,
    completion: RpcCompletion,
    orca: orca::Reading,
}

impl RpcResult {
    fn success(headers: String, body: String, orca: orca::Reading) -> Self {
        Self {
            status: "OK (0)".into(),
            headers,
            body,
            health: Health::Success,
            completion: RpcCompletion::Status,
            orca,
        }
    }
}

enum RpcCompletion {
    Status,
    CaptureLimit,
    LocalFailure,
}

impl RpcCompletion {
    fn from_status(status: &Status) -> Self {
        if status.source().is_some() {
            Self::LocalFailure
        } else {
            Self::Status
        }
    }
}

fn status_health(status: &Status) -> Health {
    match status.code() {
        tonic::Code::Ok => Health::Success,
        tonic::Code::Unavailable | tonic::Code::Internal | tonic::Code::Unknown
            if status.source().is_some() =>
        {
            Health::TransportFailure
        }
        tonic::Code::Unavailable | tonic::Code::Internal | tonic::Code::Unknown => Health::Failure,
        _ if status.source().is_some() => Health::Neutral,
        _ => Health::RpcError,
    }
}

fn status_result(status: Status) -> RpcResult {
    RpcResult {
        status: status_label(&status),
        headers: display_metadata(status.metadata()),
        body: status.message().to_owned(),
        health: status_health(&status),
        completion: RpcCompletion::from_status(&status),
        orca: orca::Reading::from_metadata(status.metadata()),
    }
}
fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Request cancelled".into());
    }
    Ok(())
}

struct InlineSchema {
    files: BTreeMap<String, File>,
    standard: GoogleFileResolver,
}

impl FileResolver for InlineSchema {
    fn open_file(&self, name: &str) -> Result<File, protox::Error> {
        if let Some(file) = self.files.get(name) {
            return Ok(file.clone());
        }
        self.standard.open_file(name)
    }
}

struct DynamicCodec(MessageDescriptor);

impl Codec for DynamicCodec {
    type Encode = DynamicMessage;
    type Decode = DynamicMessage;
    type Encoder = DynamicEncoder;
    type Decoder = DynamicDecoder;

    fn encoder(&mut self) -> Self::Encoder {
        DynamicEncoder
    }

    fn decoder(&mut self) -> Self::Decoder {
        DynamicDecoder(self.0.clone())
    }
}

struct DynamicEncoder;

impl Encoder for DynamicEncoder {
    type Item = DynamicMessage;
    type Error = Status;

    fn encode(&mut self, message: Self::Item, buf: &mut EncodeBuf<'_>) -> Result<(), Status> {
        message
            .encode(buf)
            .map_err(|error| Status::internal(error.to_string()))
    }
}

struct DynamicDecoder(MessageDescriptor);

impl Decoder for DynamicDecoder {
    type Item = DynamicMessage;
    type Error = Status;

    fn decode(&mut self, buf: &mut DecodeBuf<'_>) -> Result<Option<Self::Item>, Status> {
        DynamicMessage::decode(self.0.clone(), buf)
            .map(Some)
            .map_err(|error| Status::internal(error.to_string()))
    }
}

fn metadata(request: &Request) -> Result<MetadataMap, String> {
    let authorization = request.auth.trim_ascii();
    let mut rows = usize::from(!authorization.is_empty());
    let mut bytes = if authorization.is_empty() {
        0
    } else {
        "authorization".len() + authorization.len()
    };
    let limits = "gRPC metadata exceeds 128 rows or 256 KiB";
    if bytes > METADATA_BYTES {
        return Err(limits.into());
    }
    let mut metadata = MetadataMap::new();
    for (index, line) in request.headers.lines().enumerate() {
        if line.trim_ascii().is_empty() {
            continue;
        }
        let invalid = || format!("Invalid gRPC metadata at line {}", index + 1);
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        let name = name.trim_ascii().to_ascii_lowercase();
        let value = value.trim_ascii();
        rows += 1;
        bytes = bytes.saturating_add(name.len()).saturating_add(value.len());
        if rows > METADATA_ROWS || bytes > METADATA_BYTES {
            return Err(limits.into());
        }
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        {
            return Err(invalid());
        }
        if name.starts_with("grpc-")
            || matches!(
                name.as_str(),
                "content-type" | "te" | "host" | "content-length"
            )
        {
            return Err(format!("The gRPC transport sets the {name} metadata"));
        }
        if name == "proxy-authorization" {
            return Err("gRPC proxy credentials must be configured in Network".into());
        }
        if name.ends_with("-bin") {
            let key: MetadataKey<Binary> = name.parse().map_err(|_| invalid())?;
            let bytes = STANDARD
                .decode(value)
                .or_else(|_| STANDARD_NO_PAD.decode(value))
                .map_err(|_| invalid())?;
            let mut value = MetadataValue::from_bytes(&bytes);
            value.set_sensitive(true);
            metadata.append_bin(key, value);
        } else {
            let key: MetadataKey<Ascii> = name.parse().map_err(|_| invalid())?;
            if !value.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
                return Err(invalid());
            }
            let mut value: MetadataValue<_> = value.parse().map_err(|_| invalid())?;
            value.set_sensitive(true);
            metadata.append(key, value);
        }
    }
    if !authorization.is_empty() {
        if !authorization
            .bytes()
            .all(|byte| (0x20..=0x7e).contains(&byte))
        {
            return Err("Invalid Authorization value".into());
        }
        let mut value: MetadataValue<_> = authorization
            .parse()
            .map_err(|_| "Invalid Authorization value".to_string())?;
        value.set_sensitive(true);
        metadata.insert("authorization", value);
    }
    Ok(metadata)
}

fn display_metadata(metadata: &MetadataMap) -> String {
    let mut result = String::new();
    for entry in metadata.iter() {
        match entry {
            KeyAndValueRef::Ascii(key, value) => {
                if let Ok(value) = value.to_str() {
                    let _ = writeln!(result, "{key}: {value}");
                }
            }
            KeyAndValueRef::Binary(key, value) => {
                let key = if key.as_str() == STATUS_DETAILS_COPY {
                    "grpc-status-details-bin"
                } else {
                    key.as_str()
                };
                let custom = !key.starts_with("grpc-");
                for value in value
                    .as_encoded_bytes()
                    .split(|byte| custom && *byte == b',')
                {
                    let encoded = STANDARD.encode(decode_peer_binary(value));
                    let _ = writeln!(result, "{key}: {encoded}");
                }
            }
        }
    }
    result
}

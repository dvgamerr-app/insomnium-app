use std::{
    convert::Infallible,
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
    sync::{
        atomic::AtomicBool,
        mpsc::{self, Receiver},
    },
    thread,
    time::Duration,
};

use futures_util::StreamExt;
use http_body_util::{BodyExt, StreamBody};
use prost::Message as _;
use serde_json::{Value, json};
use tonic::{
    Status,
    body::Body,
    codegen::{BoxFuture, Bytes, Service, http},
    server::NamedService,
    transport::Server,
};

use crate::{grpc, model::Request, protos};

const SCHEMA: &str = r#"
syntax = "proto3";
package fixture;
message Note { string text = 1; }
service Echo {
  rpc Send(Note) returns (Note);
  rpc Retry(Note) returns (Note);
  rpc Hedge(Note) returns (Note);
  rpc Watch(Note) returns (stream Note);
  rpc Upload(stream Note) returns (Note);
  rpc Live(stream Note) returns (stream Note);
  rpc Hold(stream Note) returns (stream Note);
}
"#;

type WireRequest = (String, http::HeaderMap, Bytes);

#[derive(Clone)]
struct EchoPeer(
    mpsc::Sender<WireRequest>,
    Option<(&'static str, Vec<Bytes>)>,
    mpsc::Sender<()>,
    std::sync::Arc<tokio::sync::Notify>,
);

struct HeldAttempt(Option<mpsc::Sender<()>>);

impl Drop for HeldAttempt {
    fn drop(&mut self) {
        if let Some(cancelled) = self.0.take() {
            let _ = cancelled.send(());
        }
    }
}

impl NamedService for EchoPeer {
    const NAME: &'static str = "fixture.Echo";
}

impl Service<http::Request<Body>> for EchoPeer {
    type Response = http::Response<Body>;
    type Error = Infallible;
    type Future = BoxFuture<Self::Response, Self::Error>;

    fn poll_ready(
        &mut self,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: http::Request<Body>) -> Self::Future {
        let seen = self.0.clone();
        let encoded_frames = self.1.clone();
        let cancelled = self.2.clone();
        let first_hedge = self.3.clone();
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let stream_replies = parts.uri.path() == "/fixture.Echo/Watch";
            let retry = parts.uri.path() == "/fixture.Echo/Retry"
                && !parts.headers.contains_key("grpc-previous-rpc-attempts");
            let hedge = parts.uri.path() == "/fixture.Echo/Hedge";
            let replayed = parts.headers.contains_key("grpc-previous-rpc-attempts");
            let payload = body.collect().await.unwrap().to_bytes();
            seen.send((parts.uri.path().to_owned(), parts.headers, payload))
                .unwrap();
            if hedge {
                if replayed {
                    tokio::time::timeout(Duration::from_secs(2), first_hedge.notified())
                        .await
                        .unwrap();
                } else {
                    let mut held = HeldAttempt(Some(cancelled));
                    first_hedge.notify_one();
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    held.0 = None;
                    return Ok(http::Response::builder()
                        .header("content-type", "application/grpc")
                        .header("grpc-status", "4")
                        .body(Body::empty())
                        .unwrap());
                }
            }
            if retry {
                return Ok(http::Response::builder()
                    .header("content-type", "application/grpc")
                    .header("grpc-status", "14")
                    .header("grpc-retry-pushback-ms", "0")
                    .body(Body::empty())
                    .unwrap());
            }
            if parts.uri.path() == "/fixture.Echo/Hold" {
                let held = HeldAttempt(Some(cancelled));
                let frames = futures_util::stream::iter([Ok::<_, Status>(http_body::Frame::data(
                    Bytes::from_static(b"\0\0\0\0\x07\x0a\x05reply"),
                ))])
                .chain(futures_util::stream::once(async move {
                    let _held = held;
                    std::future::pending().await
                }));
                return Ok(http::Response::builder()
                    .header("content-type", "application/grpc")
                    .body(Body::new(StreamBody::new(frames)))
                    .unwrap());
            }
            let mut trailers = http::HeaderMap::new();
            trailers.insert("grpc-status", "0".parse().unwrap());
            trailers.insert("x-fixture-trailer", "complete".parse().unwrap());
            let data = if stream_replies {
                Bytes::from_static(b"\0\0\0\0\x07\x0a\x05reply\0\0\0\0\x07\x0a\x05later")
            } else {
                Bytes::from_static(b"\0\0\0\0\x07\x0a\x05reply")
            };
            let (encoding, frames) = encoded_frames.unwrap_or_else(|| ("identity", vec![data]));
            let frames = frames
                .into_iter()
                .map(|data| Ok::<_, Status>(http_body::Frame::data(data)))
                .chain(std::iter::once(Ok(http_body::Frame::trailers(trailers))));
            let response = http::Response::builder()
                .header("content-type", "application/grpc")
                .header("x-fixture-header", "initial");
            let response = if encoding != "identity" {
                response.header("grpc-encoding", encoding)
            } else {
                response
            };
            let response = response
                .body(Body::new(StreamBody::new(futures_util::stream::iter(
                    frames,
                ))))
                .unwrap();
            Ok(response)
        })
    }
}

fn echo_peer(
    encoded_frames: Option<(&'static str, Vec<Bytes>)>,
) -> (
    SocketAddr,
    Receiver<WireRequest>,
    Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
    thread::JoinHandle<()>,
) {
    echo_peer_with_reflection(encoded_frames, None)
}

#[derive(Clone)]
struct ReflectionPeer(
    mpsc::Sender<WireRequest>,
    Vec<prost_types::FileDescriptorProto>,
);

impl NamedService for ReflectionPeer {
    const NAME: &'static str = "grpc.reflection.v1alpha.ServerReflection";
}

#[derive(prost::Message)]
struct ReflectionQuery {
    #[prost(string, optional, tag = "3")]
    filename: Option<String>,
    #[prost(string, optional, tag = "4")]
    symbol: Option<String>,
}

#[derive(prost::Message)]
struct ReflectionDescriptor {
    #[prost(bytes, tag = "1")]
    bytes: Vec<u8>,
}

#[derive(prost::Message)]
struct ReflectionReply {
    #[prost(message, optional, tag = "2")]
    query: Option<ReflectionQuery>,
    #[prost(message, optional, tag = "4")]
    descriptor: Option<ReflectionDescriptor>,
}

impl Service<http::Request<Body>> for ReflectionPeer {
    type Response = http::Response<Body>;
    type Error = Infallible;
    type Future = BoxFuture<Self::Response, Self::Error>;

    fn poll_ready(
        &mut self,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: http::Request<Body>) -> Self::Future {
        let peer = self.clone();
        Box::pin(async move {
            let (parts, mut body) = request.into_parts();
            let mut wire = Vec::new();
            let query = loop {
                let data = body.frame().await.unwrap().unwrap().into_data().unwrap();
                wire.extend_from_slice(&data);
                if wire.len() >= 5 {
                    let length = u32::from_be_bytes(wire[1..5].try_into().unwrap()) as usize;
                    if wire.len() >= 5 + length {
                        break ReflectionQuery::decode(&wire[5..5 + length]).unwrap();
                    }
                }
            };
            let name = match (&query.symbol, &query.filename) {
                (Some(service), None) if service == "fixture.Echo" => "echo.proto",
                (None, Some(name)) => name,
                _ => panic!("Unexpected reflection query"),
            };
            let descriptor = peer.1.iter().find(|file| file.name() == name).unwrap();
            let reply = ReflectionReply {
                query: Some(query),
                descriptor: Some(ReflectionDescriptor {
                    bytes: descriptor.encode_to_vec(),
                }),
            };
            peer.0
                .send((parts.uri.path().to_owned(), parts.headers, wire.into()))
                .unwrap();
            let mut data = vec![0];
            data.extend_from_slice(&(reply.encoded_len() as u32).to_be_bytes());
            reply.encode(&mut data).unwrap();
            let mut trailers = http::HeaderMap::new();
            trailers.insert("grpc-status", "0".parse().unwrap());
            let frames = [
                Ok::<_, Status>(http_body::Frame::data(Bytes::from(data))),
                Ok(http_body::Frame::trailers(trailers)),
            ];
            Ok(http::Response::builder()
                .header("content-type", "application/grpc")
                .body(Body::new(StreamBody::new(futures_util::stream::iter(
                    frames,
                ))))
                .unwrap())
        })
    }
}

fn echo_peer_with_reflection(
    encoded_frames: Option<(&'static str, Vec<Bytes>)>,
    descriptors: Option<Vec<prost_types::FileDescriptorProto>>,
) -> (
    SocketAddr,
    Receiver<WireRequest>,
    Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
    thread::JoinHandle<()>,
) {
    let host = TcpListener::bind("127.0.0.1:0").unwrap();
    host.set_nonblocking(true).unwrap();
    let addr = host.local_addr().unwrap();
    let (seen, wire) = mpsc::channel();
    let reflection = descriptors.map(|files| ReflectionPeer(seen.clone(), files));
    let (cancelled, cancellation) = mpsc::channel();
    let (stop, shutdown) = tokio::sync::oneshot::channel();
    let worker = thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(host).unwrap();
            let incoming = futures_util::stream::unfold(listener, |listener| async move {
                Some((listener.accept().await.map(|(socket, _)| socket), listener))
            });
            Server::builder()
                .add_service(EchoPeer(
                    seen,
                    encoded_frames,
                    cancelled,
                    Default::default(),
                ))
                .add_optional_service(reflection)
                .serve_with_incoming_shutdown(incoming, async {
                    let _ = shutdown.await;
                })
                .await
                .unwrap();
        });
    });
    (addr, wire, cancellation, stop, worker)
}

#[test]
fn grpc_reflection_fallback_resolves_transitive_files_and_renders_legacy_long() {
    let directory = tempfile::tempdir().unwrap();
    for (name, source) in [
        (
            "echo.proto",
            r#"syntax = "proto3"; package fixture; import "note.proto";
            service Echo { rpc Send(Note) returns (Note); }"#,
        ),
        (
            "note.proto",
            r#"syntax = "proto3"; package fixture; import "detail.proto";
            message Note { Detail detail = 1; }"#,
        ),
        (
            "detail.proto",
            r#"syntax = "proto3"; package fixture;
            message Detail { fixed64 sequence_id = 1; }"#,
        ),
    ] {
        std::fs::write(directory.path().join(name), source).unwrap();
    }
    let descriptors = protox::compile([directory.path().join("echo.proto")], [directory.path()])
        .unwrap()
        .file;
    let envelope = b"\0\0\0\0\x0b\x0a\x09\x09\xff\xff\xff\xff\xff\xff\xff\xff";
    let (addr, wire, _, stop, worker) = echo_peer_with_reflection(
        Some(("identity", vec![Bytes::from_static(envelope)])),
        Some(descriptors),
    );
    let session = grpc::Session::default();
    let owner = session.lease("reflection-fixture", 1).unwrap();
    let request = Request {
        kind: "gRPC".into(),
        url: format!("http://{addr}/fixture.Echo/Send"),
        query: grpc::set_json_mode("reflection", true).unwrap(),
        body: r#"{"detail":{"sequence_id":{"low":-1,"high":-1,"unsigned":true}}}"#.into(),
        ..Default::default()
    };
    let response = grpc::send(&request, &AtomicBool::new(false), "proxy=off", &owner).unwrap();
    assert_eq!(response.status, "OK (0)");
    assert_eq!(
        serde_json::from_str::<Value>(&response.body).unwrap(),
        json!({"detail":{"sequence_id":{"low":-1,"high":-1,"unsigned":true}}})
    );
    for (symbol, filename) in [
        (Some("fixture.Echo"), None),
        (None, Some("note.proto")),
        (None, Some("detail.proto")),
    ] {
        let (path, _, body) = wire.try_recv().unwrap();
        assert_eq!(
            path,
            "/grpc.reflection.v1alpha.ServerReflection/ServerReflectionInfo"
        );
        let query = ReflectionQuery::decode(&body[5..]).unwrap();
        assert_eq!(query.symbol.as_deref(), symbol);
        assert_eq!(query.filename.as_deref(), filename);
    }
    let (path, _, body) = wire.try_recv().unwrap();
    assert_eq!(path, "/fixture.Echo/Send");
    assert_eq!(body.as_ref(), envelope);
    drop(owner);
    drop(session);
    stop.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn grpc_rpc_shapes_preserve_wire_messages_metadata_and_eof() {
    let (addr, wire, _, stop, worker) = echo_peer(None);
    let session = grpc::Session::default();
    let owner = session.lease("wire-fixture", 1).unwrap();
    let mut request = Request {
        kind: "gRPC".into(),
        url: format!("http://{addr}/fixture.Echo/Send"),
        query: json!({
            "files":{"fixture.proto":SCHEMA},
            "serviceConfig":{"methodConfig":[{"name":[{}],"timeout":"4s"}]}
        })
        .to_string(),
        body: r#"{"text":"first"}"#.into(),
        headers: "x-proof: alpha\nx-proof: beta\nx-proof-bin: AP8=".into(),
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    let unary = grpc::send(&request, &cancel, "proxy=off", &owner).unwrap();
    assert!(unary.body.contains(r#""reply""#), "{}", unary.body);
    assert!(
        unary.headers.contains("x-fixture-header: initial"),
        "{}",
        unary.headers
    );
    assert!(
        unary.headers.contains("x-fixture-trailer: complete"),
        "{}",
        unary.headers
    );
    let (path, headers, body) = wire.try_recv().unwrap();
    assert_eq!(path, "/fixture.Echo/Send");
    assert_eq!(
        headers
            .get_all("x-proof")
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect::<Vec<_>>(),
        ["alpha", "beta"]
    );
    assert_eq!(
        headers["x-proof-bin"]
            .to_str()
            .unwrap()
            .trim_end_matches('='),
        "AP8"
    );
    assert_eq!(body.as_ref(), b"\0\0\0\0\x07\x0a\x05first");

    request.url = format!("http://{addr}/fixture.Echo/Watch");
    let streamed = grpc::send(&request, &cancel, "proxy=off", &owner).unwrap();
    let first = streamed.body.find(r#""reply""#).unwrap();
    assert!(streamed.body[first..].contains(r#""later""#));
    let (path, _, body) = wire.try_recv().unwrap();
    assert_eq!(path, "/fixture.Echo/Watch");
    assert_eq!(body.as_ref(), b"\0\0\0\0\x07\x0a\x05first");

    let both_envelopes = b"\0\0\0\0\x07\x0a\x05first\0\0\0\0\x08\x0a\x06second";
    request.url = format!("http://{addr}/fixture.Echo/Upload");
    request.body = r#"[{"text":"first"},{"text":"second"}]"#.into();
    let uploaded = grpc::send(&request, &cancel, "proxy=off", &owner).unwrap();
    assert!(uploaded.body.contains(r#""reply""#), "{}", uploaded.body);
    let (path, _, body) = wire.try_recv().unwrap();
    assert_eq!(path, "/fixture.Echo/Upload");
    assert_eq!(body.as_ref(), both_envelopes);

    request.url = format!("http://{addr}/fixture.Echo/Live");
    let (commands, receiver) = std::sync::mpsc::channel();
    commands.send(r#"{"text":"first"}"#.to_owned()).unwrap();
    commands.send(r#"{"text":"second"}"#.to_owned()).unwrap();
    commands.send(String::new()).unwrap();
    let live = grpc::interactive(&request, &cancel, receiver, "proxy=off", &owner, |_| {}).unwrap();
    let network: Value = serde_json::from_str(&live.network).unwrap();
    assert_eq!(network["outboundAcknowledged"], 2);
    assert_eq!(network["outboundEof"], true);
    assert_eq!(
        serde_json::from_str::<Value>(&live.sent).unwrap(),
        json!([{"text":"first"},{"text":"second"}])
    );
    assert!(live.body.contains(r#""reply""#), "{}", live.body);
    let (path, _, body) = wire.try_recv().unwrap();
    assert_eq!(path, "/fixture.Echo/Live");
    assert_eq!(body.as_ref(), both_envelopes);
    assert!(matches!(
        wire.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    drop(owner);
    drop(session);
    stop.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn grpc_service_config_retries_trailers_only_unavailable_with_the_same_message() {
    let (addr, wire, _, stop, worker) = echo_peer(None);
    let session = grpc::Session::default();
    let owner = session.lease("retry-fixture", 1).unwrap();
    let request = Request {
        kind: "gRPC".into(),
        url: format!("http://{addr}/fixture.Echo/Retry"),
        query: json!({
            "files":{"fixture.proto":SCHEMA},
            "serviceConfig":{"methodConfig":[{
                "name":[{"service":"fixture.Echo","method":"Retry"}],
                "timeout":"4s",
                "retryPolicy":{
                    "maxAttempts":2,
                    "initialBackoff":"0.010s",
                    "maxBackoff":"0.010s",
                    "backoffMultiplier":1,
                    "retryableStatusCodes":["UNAVAILABLE"]
                }
            }]}
        })
        .to_string(),
        body: r#"{"text":"first"}"#.into(),
        ..Default::default()
    };
    let response = grpc::send(&request, &AtomicBool::new(false), "proxy=off", &owner).unwrap();
    let (first_path, first_headers, first_body) = wire.try_recv().unwrap();
    let (retry_path, retry_headers, retry_body) = wire.try_recv().unwrap();
    assert_eq!(first_path, "/fixture.Echo/Retry");
    assert_eq!(retry_path, first_path);
    assert!(!first_headers.contains_key("grpc-previous-rpc-attempts"));
    assert_eq!(retry_headers["grpc-previous-rpc-attempts"], "1");
    assert_eq!(first_body.as_ref(), b"\0\0\0\0\x07\x0a\x05first");
    assert_eq!(retry_body, first_body);
    assert!(matches!(wire.try_recv(), Err(mpsc::TryRecvError::Empty)));

    assert!(response.body.contains(r#""reply""#), "{}", response.body);
    let network: Value = serde_json::from_str(&response.network).unwrap();
    let attempts = network["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["retryDelayMs"], 0);
    assert_eq!(attempts[1]["attempt"], 2);
    assert_eq!(attempts[1]["committed"], true);
    drop(owner);
    drop(session);
    stop.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn grpc_cancel_after_first_response_releases_held_body_without_replaying_commit() {
    let (addr, wire, cancelled, stop, peer) = echo_peer(None);
    let session = grpc::Session::default();
    let owner = session.lease("held-body-fixture", 1).unwrap();
    let request = Request {
        kind: "gRPC".into(),
        url: format!("http://{addr}/fixture.Echo/Hold"),
        query: json!({
            "files":{"fixture.proto":SCHEMA},
            "serviceConfig":{"methodConfig":[{"name":[{}],"timeout":"6s"}]}
        })
        .to_string(),
        ..Default::default()
    };
    let (commands, receiver) = mpsc::channel();
    commands.send(r#"{"text":"first"}"#.to_owned()).unwrap();
    commands.send(String::new()).unwrap();
    let (progress, updates) = mpsc::channel();
    let (done, result) = mpsc::channel();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let worker_owner = owner.clone();
    let worker = thread::spawn(move || {
        done.send(grpc::interactive(
            &request,
            &worker_cancel,
            receiver,
            "proxy=off",
            &worker_owner,
            |snapshot| {
                let _ = progress.send(snapshot);
            },
        ))
        .unwrap();
    });
    let partial = updates.recv_timeout(Duration::from_secs(4)).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&partial).unwrap(),
        json!([{"text":"reply"}])
    );
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let error = result
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap_err();
    assert_eq!(error, "Request cancelled");
    cancelled.recv_timeout(Duration::from_secs(2)).unwrap();
    let (path, _, request_body) = wire.try_recv().unwrap();
    assert_eq!(path, "/fixture.Echo/Hold");
    assert_eq!(request_body.as_ref(), b"\0\0\0\0\x07\x0a\x05first");
    assert!(matches!(wire.try_recv(), Err(mpsc::TryRecvError::Empty)));
    worker.join().unwrap();
    drop(owner);
    drop(session);
    stop.send(()).unwrap();
    peer.join().unwrap();
}

#[test]
fn grpc_pick_first_skips_a_peer_reset_before_settings_and_reuses_the_live_fallback() {
    let broken = TcpListener::bind("127.0.0.1:0").unwrap();
    let failed_route = format!("http://{}", broken.local_addr().unwrap());
    let failed_peer = thread::spawn(move || {
        let mut socket = super::streams::accept(&broken);
        let mut preface = [0; 24];
        socket.read_exact(&mut preface).unwrap();
        assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
    });
    let (addr, wire, _, stop, worker) = echo_peer(None);
    let healthy_route = format!("http://{addr}");
    let session = grpc::Session::default();
    let owner = session.lease("pick-first-fixture", 1).unwrap();
    let request = Request {
        kind: "gRPC".into(),
        url: format!("{failed_route}/fixture.Echo/Send"),
        query: json!({
            "files":{"fixture.proto":SCHEMA},
            "endpoints":[failed_route, healthy_route],
            "serviceConfig":{
                "loadBalancingConfig":[{"pick_first":{}}],
                "methodConfig":[{"name":[{}],"timeout":"6s"}]
            }
        })
        .to_string(),
        body: r#"{"text":"first"}"#.into(),
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    let first = grpc::send(&request, &cancel, "proxy=off", &owner).unwrap();
    failed_peer.join().unwrap();
    assert_eq!(first.status, "OK (0)");
    let first: Value = serde_json::from_str(&first.network).unwrap();
    assert_eq!(first["connections"][0]["endpoint"], failed_route);
    assert_eq!(first["connections"][0]["outcome"], "unavailable");
    assert_eq!(first["connections"][1]["endpoint"], healthy_route);
    assert_eq!(first["connections"][1]["peerSettingsAcknowledged"], true);
    assert_eq!(first["attempts"].as_array().unwrap().len(), 1);
    let repeated = grpc::send(&request, &cancel, "proxy=off", &owner).unwrap();
    assert_eq!(repeated.status, "OK (0)");
    let repeated: Value = serde_json::from_str(&repeated.network).unwrap();
    assert_eq!(repeated["endpoint"], healthy_route);
    assert_eq!(
        repeated["connections"].as_array().unwrap().last().unwrap()["reused"],
        true
    );
    for _ in 0..2 {
        assert_eq!(
            wire.try_recv().unwrap().2.as_ref(),
            b"\0\0\0\0\x07\x0a\x05first"
        );
    }
    drop(owner);
    drop(session);
    stop.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn grpc_inline_json_profiles_preserve_scalars_timestamp_and_map_on_wire() {
    let envelope = b"\0\0\0\0\x18\x09\xff\xff\xff\xff\xff\xff\xff\xff\x12\x02\0\xff\x22\x02\x08\x01\x2a\x05\x0a\x01x\x10\x07";
    let (addr, wire, _, stop, worker) =
        echo_peer(Some(("identity", vec![Bytes::from_static(envelope)])));
    let session = grpc::Session::default();
    let owner = session.lease("inline-profile-fixture", 1).unwrap();
    let mut request = Request {
        kind: "gRPC".into(),
        url: format!("http://{addr}/fixture.Echo/Send"),
        query: r#"
            syntax = "proto3";
            package fixture;
            import "google/protobuf/timestamp.proto";
            message Note {
                fixed64 sequence_id = 1;
                bytes payload = 2;
                string label = 3;
                google.protobuf.Timestamp created_at = 4;
                map<string, int32> counts = 5;
            }
            service Echo { rpc Send(Note) returns (Note); }
        "#
        .into(),
        body: r#"{"sequenceId":"18446744073709551615","payload":"AP8=","createdAt":"1970-01-01T01:00:01+01:00","counts":{"x":7}}"#.into(),
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    let standard = grpc::send(&request, &cancel, "proxy=off", &owner).unwrap();
    assert_eq!(standard.status, "OK (0)");
    assert_eq!(
        serde_json::from_str::<Value>(&standard.body).unwrap(),
        json!({"sequenceId":"18446744073709551615","payload":"AP8=","createdAt":"1970-01-01T00:00:01Z","counts":{"x":7}})
    );
    assert_eq!(wire.try_recv().unwrap().2.as_ref(), envelope);

    request.query = grpc::set_json_mode(&request.query, true).unwrap();
    request.body = r#"{"sequence_id":{"low":-1,"high":-1,"unsigned":true},"payload":[0,255],"created_at":"1970-01-01T00:00:01Z","counts":{"x":7}}"#.into();
    let legacy = grpc::send(&request, &cancel, "proxy=off", &owner).unwrap();
    assert_eq!(legacy.status, "OK (0)");
    assert_eq!(
        serde_json::from_str::<Value>(&legacy.body).unwrap(),
        json!({"sequence_id":"18446744073709551615","payload":{"0":0,"1":255},"label":"","created_at":"1970-01-01T00:00:01Z","counts":{"x":7}})
    );
    assert_eq!(wire.try_recv().unwrap().2.as_ref(), envelope);
    drop(owner);
    drop(session);
    stop.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn grpc_unary_hedge_commits_second_response_and_cancels_the_held_attempt() {
    let (addr, wire, cancelled, stop, worker) = echo_peer(None);
    let session = grpc::Session::default();
    let owner = session.lease("hedge-fixture", 1).unwrap();
    let request = Request {
        kind: "gRPC".into(),
        url: format!("http://{addr}/fixture.Echo/Hedge"),
        query: json!({
            "files":{"fixture.proto":SCHEMA},
            "serviceConfig":{"methodConfig":[{
                "name":[{"service":"fixture.Echo","method":"Hedge"}],
                "timeout":"6s",
                "hedgingPolicy":{"maxAttempts":2,"hedgingDelay":"0.050s"}
            }]}
        })
        .to_string(),
        body: r#"{"text":"first"}"#.into(),
        ..Default::default()
    };
    let response = grpc::send(&request, &AtomicBool::new(false), "proxy=off", &owner).unwrap();
    assert_eq!(response.status, "OK (0)");
    assert_eq!(
        serde_json::from_str::<Value>(&response.body).unwrap(),
        json!({"text":"reply"})
    );
    let network: Value = serde_json::from_str(&response.network).unwrap();
    let attempts = network["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["outcome"], "cancelled");
    assert_eq!(attempts[1]["attempt"], 2);
    assert_eq!(attempts[1]["committed"], true);
    let mut requests = [wire.try_recv().unwrap(), wire.try_recv().unwrap()];
    requests.sort_by_key(|(_, headers, _)| headers.contains_key("grpc-previous-rpc-attempts"));
    assert!(!requests[0].1.contains_key("grpc-previous-rpc-attempts"));
    assert_eq!(requests[1].1["grpc-previous-rpc-attempts"], "1");
    for (path, _, body) in requests {
        assert_eq!(path, "/fixture.Echo/Hedge");
        assert_eq!(body.as_ref(), b"\0\0\0\0\x07\x0a\x05first");
    }
    assert!(matches!(wire.try_recv(), Err(mpsc::TryRecvError::Empty)));
    cancelled.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(owner);
    drop(session);
    stop.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn grpc_gzip_combines_members_across_data_frames_and_bounds_each_message() {
    let member = |data: &[u8]| {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    };
    let mut corrupt = member(b"later");
    *corrupt.last_mut().unwrap() ^= 1;
    let oversized = [b'x'; 128];
    for (tail, limit, status, expected) in [
        (
            member(b"later"),
            128,
            "OK (0)",
            json!([{"text":"reply"},{"text":"later"}]),
        ),
        (
            corrupt,
            128,
            "Invalid or incomplete gRPC gzip message",
            json!([{"text":"reply"}]),
        ),
        (
            member(&oversized),
            96,
            "Decoded gRPC message exceeds the configured receive limit",
            json!([{"text":"reply"}]),
        ),
        (
            member(b"later"),
            20,
            "gRPC message exceeds the configured receive limit",
            json!([{"text":"reply"}]),
        ),
    ] {
        // Split the protobuf field across members and split the frame header across HTTP/2 DATA.
        let mut compressed = member(b"\x0a\x05");
        compressed.extend_from_slice(&tail);
        let mut envelope = vec![1];
        envelope.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
        envelope.extend_from_slice(&compressed);
        let (addr, wire, _, stop, worker) = echo_peer(Some((
            "gzip",
            vec![
                Bytes::from_static(b"\0\0\0\0\x07\x0a\x05reply"),
                Bytes::copy_from_slice(&envelope[..2]),
                Bytes::copy_from_slice(&envelope[2..11]),
                Bytes::copy_from_slice(&envelope[11..]),
            ],
        )));
        let session = grpc::Session::default();
        let owner = session.lease("gzip-fixture", 1).unwrap();
        let request = Request {
            kind: "gRPC".into(),
            url: format!("http://{addr}/fixture.Echo/Watch"),
            query: json!({
                "files":{"fixture.proto":SCHEMA},
                "acceptCompression":["gzip"],
                "serviceConfig":{"methodConfig":[{"name":[{}],"timeout":"4s","maxResponseMessageBytes":limit}]}
            })
            .to_string(),
            body: r#"{"text":"first"}"#.into(),
            ..Default::default()
        };
        let response = grpc::send(&request, &AtomicBool::new(false), "proxy=off", &owner).unwrap();
        assert_eq!(
            wire.try_recv().unwrap().1["grpc-accept-encoding"],
            "gzip,identity"
        );
        assert!(response.status.contains(status), "{}", response.status);
        assert_eq!(
            serde_json::from_str::<Value>(&response.body).unwrap(),
            expected
        );
        drop(owner);
        drop(session);
        stop.send(()).unwrap();
        worker.join().unwrap();
    }
}

#[test]
fn grpc_deflate_negotiates_and_preserves_request_and_response_bytes() {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(b"\x0a\x05reply").unwrap();
    let compressed = encoder.finish().unwrap();
    let mut envelope = vec![1];
    envelope.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
    envelope.extend_from_slice(&compressed);
    let (addr, wire, _, stop, worker) = echo_peer(Some(("deflate", vec![envelope.into()])));
    let session = grpc::Session::default();
    let owner = session.lease("deflate-fixture", 1).unwrap();
    let request = Request {
        kind: "gRPC".into(),
        url: format!("http://{addr}/fixture.Echo/Send"),
        query: json!({
            "files":{"fixture.proto":SCHEMA},
            "compression":"deflate",
            "acceptCompression":["deflate"],
            "serviceConfig":{"methodConfig":[{"name":[{}],"timeout":"4s"}]}
        })
        .to_string(),
        body: r#"{"text":"first"}"#.into(),
        ..Default::default()
    };
    let response = grpc::send(&request, &AtomicBool::new(false), "proxy=off", &owner).unwrap();
    assert_eq!(response.status, "OK (0)");
    assert_eq!(
        serde_json::from_str::<Value>(&response.body).unwrap(),
        json!({"text":"reply"})
    );
    let (_, headers, body) = wire.try_recv().unwrap();
    assert_eq!(headers["grpc-encoding"], "deflate");
    assert_eq!(headers["grpc-accept-encoding"], "deflate,identity");
    assert_eq!(body[0], 1);
    assert_eq!(
        u32::from_be_bytes(body[1..5].try_into().unwrap()) as usize,
        body.len() - 5
    );
    let mut decoded = Vec::new();
    flate2::read::ZlibDecoder::new(&body[5..])
        .read_to_end(&mut decoded)
        .unwrap();
    assert_eq!(decoded, b"\x0a\x05first");
    drop(owner);
    drop(session);
    stop.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn proto_include_tree_is_revalidated_after_reordering_or_removing_a_dependency() {
    use std::fs;

    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("shared")).unwrap();
    fs::write(
        directory.path().join("shared/note.proto"),
        r#"syntax = "proto3"; package fixture; message Note { string text = 1; }"#,
    )
    .unwrap();
    fs::write(
        directory.path().join("echo.proto"),
        r#"syntax = "proto3"; package fixture; import "shared/note.proto";
            service Echo { rpc Send(Note) returns (Note); }"#,
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let mut request = Request {
        kind: "gRPC".into(),
        query: r#"{"jsonMode":"legacy","serviceConfig":{}}"#.into(),
        ..Default::default()
    };
    let draft = protos::review(directory.path(), request.clone(), true, &cancel).unwrap();
    let rendered = draft.query.clone();
    let (query, response) = draft.inspect(rendered, false, &cancel).unwrap();
    assert_eq!(
        protos::sources(&query).unwrap(),
        ["echo.proto", "shared/note.proto"]
    );
    assert!(response.body.contains("/fixture.Echo/Send"));
    request.query = query;

    let draft = protos::review_edit(
        request.clone(),
        "shared/note.proto",
        protos::SourceEdit::Earlier,
        &cancel,
    )
    .unwrap();
    let rendered = draft.query.clone();
    let (query, response) = draft.inspect(rendered, false, &cancel).unwrap();
    assert_eq!(
        protos::sources(&query).unwrap(),
        ["shared/note.proto", "echo.proto"]
    );
    assert_eq!(
        serde_json::from_str::<Value>(&query).unwrap()["jsonMode"],
        "legacy"
    );
    assert!(response.body.contains("/fixture.Echo/Send"));

    let draft = protos::review_edit(
        request,
        "shared/note.proto",
        protos::SourceEdit::Remove,
        &cancel,
    )
    .unwrap();
    let rendered = draft.query.clone();
    let error = draft.inspect(rendered, false, &cancel).unwrap_err();
    assert!(error.contains("shared/note.proto"), "{error}");
}

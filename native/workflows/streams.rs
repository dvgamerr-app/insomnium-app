use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tungstenite::Message;

use crate::{model::Request, stream};

pub(super) fn accept(listener: &TcpListener) -> TcpStream {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("loopback accept failed: {error}"),
        }
    };
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    socket
}

pub(super) fn head(socket: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        bytes.push(byte[0]);
        assert!(bytes.len() <= 16_384);
    }
    String::from_utf8(bytes).unwrap()
}

fn transcript(body: &str) -> Vec<Value> {
    body.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn websocket_flush_acknowledgments_follow_wire_order_and_retire_on_close() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/chat", listener.local_addr().unwrap());
    let peer = thread::spawn(move || {
        let mut socket = tungstenite::accept_hdr(
            accept(&listener),
            |request: &tungstenite::handshake::server::Request, response| {
                assert_eq!(request.uri().query(), Some("page=1&limit=20"));
                Ok(response)
            },
        )
        .unwrap();
        assert_eq!(socket.read().unwrap(), Message::Text("first".into()));
        assert_eq!(
            socket.read().unwrap(),
            Message::Binary(b"second".to_vec().into())
        );
        socket.send(Message::Text("peer reply".into())).unwrap();
        let Message::Close(Some(close)) = socket.read().unwrap() else {
            panic!("expected client close frame");
        };
        assert_eq!(u16::from(close.code), 1000);
        assert!(matches!(
            socket.flush(),
            Ok(()) | Err(tungstenite::Error::ConnectionClosed)
        ));
    });
    let mut request = Request {
        body: "http-only".into(),
        body_mode: "none".into(),
        url,
        ..Default::default()
    };
    let mut drafts = crate::model::BodyDrafts::new();
    request.switch_protocol("WebSocket", &mut drafts);
    assert!(request.body.is_empty());
    request.body = "socket-only".into();
    let mut drafts = serde_json::from_slice(&serde_json::to_vec(&drafts).unwrap()).unwrap();
    request.switch_protocol("HTTP", &mut drafts);
    assert_eq!(request.body, "http-only");
    assert_eq!(request.body_mode, "none");
    request.switch_protocol("WebSocket", &mut drafts);
    assert_eq!(request.body, "socket-only");
    request.body.clear();
    request.query = request.query_change("page=1\nlimit=20").unwrap();
    request.disabled_query = vec![(1, "hidden=1".into())];
    request.switch_protocol("gRPC", &mut drafts);
    assert!(request.query.is_empty() && request.disabled_query.is_empty());
    request.query = "syntax = \"proto3\";".into();
    request.switch_protocol("HTTP", &mut drafts);
    assert_eq!(request.query, "page=1&limit=20");
    assert_eq!(request.disabled_query, [(1, "hidden=1".into())]);
    request.switch_protocol("gRPC", &mut drafts);
    assert_eq!(request.query, "syntax = \"proto3\";");
    request.switch_protocol("WebSocket", &mut drafts);
    let (sender, receiver, gate) = stream::command_channel();
    for (sequence, kind, key, value) in [
        (1, "text", "data", "first"),
        (2, "binary", "data", "c2Vjb25k"),
        (3, "close", "reason", "finished"),
    ] {
        let mut command =
            json!({"sequence":sequence,"queued_ms":stream::ws_clock_ms(),"type":kind});
        command[key] = json!(value);
        sender.try_send(command.to_string()).unwrap();
    }
    let response = stream::live_with_settings(
        &request,
        &AtomicBool::new(false),
        receiver,
        gate,
        "proxy=off\ntimeout_ms=4000",
        |_| {},
    )
    .unwrap();
    peer.join().unwrap();
    let entries = transcript(&response.body);
    let acknowledgments: Vec<_> = entries
        .iter()
        .filter(|row| row["type"] == "ack")
        .map(|row| {
            (
                row["sequence"].as_u64().unwrap(),
                row["outcome"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(acknowledgments, [(1, "sent"), (2, "sent"), (3, "sent")]);
    assert!(
        entries
            .iter()
            .any(|entry| entry["direction"] == "in" && entry["data"] == "peer reply")
    );
    assert_eq!(sender.snapshot(), response.body);
    assert!(
        sender
            .try_send(json!({"type":"text","data":"after close"}).to_string())
            .is_err()
    );
}

#[test]
fn websocket_full_queue_is_rejected_and_cancel_retires_every_pending_ticket() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let request = Request {
        kind: "WebSocket".into(),
        url: format!("ws://{}/chat", listener.local_addr().unwrap()),
        ..Default::default()
    };
    let (sender, receiver, gate) = stream::command_channel();
    let ticket = |sequence| {
        json!({"type":"text","data":"pending","sequence":sequence,"queued_ms":stream::ws_clock_ms()})
            .to_string()
    };
    for sequence in 1..=16 {
        sender.try_send(ticket(sequence)).unwrap();
    }
    assert!(matches!(
        sender.try_send(ticket(17)),
        Err(std::sync::mpsc::TrySendError::Full(_))
    ));
    let response = stream::live_with_settings(
        &request,
        &AtomicBool::new(true),
        receiver,
        gate,
        "proxy=off",
        |_| {},
    )
    .unwrap();
    assert_eq!(response.status, "Cancelled");
    let entries = transcript(&response.body);
    for (index, ack) in entries[..16].iter().enumerate() {
        assert_eq!(ack["sequence"], index + 1);
        assert_eq!(ack["outcome"], "cancelled");
        assert!(ack.get("send_ms").is_none());
    }
    assert_eq!(entries[16]["type"], "error");
    assert_eq!(entries.len(), 17);
    assert!(matches!(
        sender.try_send(ticket(18)),
        Err(std::sync::mpsc::TrySendError::Disconnected(_))
    ));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn websocket_paused_handshake_expires_queued_text_before_a_fresh_close() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/held", listener.local_addr().unwrap());
    let (arrived, handshake) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel();
    let peer = thread::spawn(move || {
        let mut socket = tungstenite::accept_hdr(
            accept(&listener),
            |_request: &tungstenite::handshake::server::Request,
             response: tungstenite::handshake::server::Response| {
                arrived.send(()).unwrap();
                held.recv_timeout(Duration::from_secs(3)).unwrap();
                Ok(response)
            },
        )
        .unwrap();
        let Message::Close(Some(close)) = socket.read().unwrap() else {
            panic!("queued text should expire before the peer sees any frames");
        };
        assert_eq!(close.reason.as_str(), "finished");
        assert!(matches!(
            socket.flush(),
            Ok(()) | Err(tungstenite::Error::ConnectionClosed)
        ));
    });
    let (sender, receiver, gate) = stream::command_channel();
    let (expired, expiration) = std::sync::mpsc::channel();
    let client = thread::spawn(move || {
        let request = Request {
            kind: "WebSocket".into(),
            url,
            headers: "X-Insomnium-WebSocket-Queue-Timeout-Ms: 200".into(),
            ..Default::default()
        };
        stream::live_with_settings(
            &request,
            &AtomicBool::new(false),
            receiver,
            gate,
            "proxy=off\ntimeout_ms=4000",
            |body| {
                if body.contains("\"outcome\":\"queue_timeout\"") {
                    let _ = expired.send(());
                }
            },
        )
        .unwrap()
    });
    handshake.recv_timeout(Duration::from_secs(3)).unwrap();
    sender
        .try_send(
            json!({
                "type":"text","data":"stale","sequence":1,"queued_ms":stream::ws_clock_ms()
            })
            .to_string(),
        )
        .unwrap();
    thread::sleep(Duration::from_millis(250));
    release.send(()).unwrap();
    expiration.recv_timeout(Duration::from_secs(3)).unwrap();
    sender
        .try_send(
            json!({
                "type":"close","reason":"finished","sequence":2,"queued_ms":stream::ws_clock_ms()
            })
            .to_string(),
        )
        .unwrap();
    let response = client.join().unwrap();
    peer.join().unwrap();
    let entries = transcript(&response.body);
    let expired = entries
        .iter()
        .find(|entry| entry["type"] == "ack" && entry["sequence"] == 1)
        .unwrap();
    assert_eq!(expired["outcome"], "queue_timeout");
    assert!(expired.get("send_ms").is_none());
    assert!(entries.iter().any(|entry| entry["type"] == "ack"
        && entry["sequence"] == 2
        && entry["outcome"] == "sent"));
    assert!(!entries.iter().any(|entry| entry["data"] == "stale"));
}

#[test]
fn sse_redirect_preserves_auth_and_jar_and_filter_leaves_the_full_capture() {
    let (mut request, peer) = super::peer(vec![
        super::reply(
            "302 Found",
            "Location: /events\r\nSet-Cookie: stream=active; Path=/events\r\n",
            b"",
        ),
        super::reply(
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            b": banner\nid: anchor\nevent: change\ndata: needle\n\n",
        ),
    ]);
    request.kind = "SSE".into();
    request.auth = "Bearer fixture-token".into();
    let (_, receiver, gate) = stream::command_channel();
    let response = stream::live_with_settings(
        &request,
        &AtomicBool::new(false),
        receiver,
        gate,
        "proxy=off\nredirects=on\ntimeout_ms=4000",
        |_| {},
    )
    .unwrap();
    let wires = peer.join().unwrap();
    crate::cookies::clear_collection(&request.collection);
    assert_eq!(wires[0].header("cookie"), None);
    assert!(wires[1].head.starts_with("GET /events "));
    assert_eq!(wires[1].header("cookie"), Some("stream=active"));
    for wire in &wires {
        assert_eq!(wire.header("authorization"), Some("Bearer fixture-token"));
    }
    assert_eq!(transcript(&response.body).len(), 3);
    let filtered = stream::filter_transcript(&response.body, " NEEDLE ");
    assert_eq!(
        transcript(&filtered),
        [json!({"type":"event","event":"change","id":"anchor","data":"needle"})]
    );
    assert_eq!(
        transcript(&response.body)[0],
        json!({"type":"comment","data":"banner"})
    );
}

#[test]
fn sse_cross_origin_redirect_never_connects_with_auth_or_cookie() {
    let foreign = TcpListener::bind("127.0.0.1:0").unwrap();
    foreign.set_nonblocking(true).unwrap();
    let (mut request, origin) = super::peer(vec![super::reply(
        "302 Found",
        &format!(
            "Location: http://{}/foreign\r\n",
            foreign.local_addr().unwrap()
        ),
        b"",
    )]);
    request.kind = "SSE".into();
    request.auth = "Bearer fixture-origin".into();
    request.headers = "Cookie: sid=origin".into();
    let (_, receiver, gate) = stream::command_channel();
    let error = stream::live_with_settings(
        &request,
        &AtomicBool::new(false),
        receiver,
        gate,
        "proxy=off\nredirects=on\ntimeout_ms=4000",
        |_| {},
    )
    .unwrap_err();
    assert!(error.contains("302 Found"), "{error}");
    let captured = origin.join().unwrap();
    assert_eq!(
        captured[0].header("authorization"),
        Some("Bearer fixture-origin")
    );
    assert_eq!(captured[0].header("cookie"), Some("sid=origin"));
    assert_eq!(
        foreign.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn sse_reconnect_uses_committed_id_and_stops_on_http_204() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/events", listener.local_addr().unwrap());
    let peer = thread::spawn(move || {
        let mut first = accept(&listener);
        let initial = head(&mut first);
        assert!(initial.starts_with("GET /events HTTP/1.1\r\n"));
        assert!(!initial.to_ascii_lowercase().contains("last-event-id:"));
        first.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").unwrap();
        for chunk in [
            b": online\r\nid: checkpoint\r\nevent: update\r\ndata: caf\xc3".as_slice(),
            b"\xa9\r",
            b"\n\r\nid: uncommitted",
        ] {
            write!(first, "{:x}\r\n", chunk.len()).unwrap();
            first.write_all(chunk).unwrap();
            first.write_all(b"\r\n").unwrap();
        }
        first.write_all(b"0\r\n\r\n").unwrap();
        drop(first);
        let mut second = accept(&listener);
        let resume = head(&mut second).to_ascii_lowercase();
        assert!(resume.contains("\r\nlast-event-id: checkpoint\r\n"));
        second
            .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
            .unwrap();
    });
    let request = Request {
        kind: "SSE".into(),
        method: "GET".into(),
        url,
        body: "reconnect=on\nmax_reconnects=2\nretry_ms=50".into(),
        ..Default::default()
    };
    let (_, receiver, gate) = stream::command_channel();
    let response = stream::live_with_settings(
        &request,
        &AtomicBool::new(false),
        receiver,
        gate,
        "proxy=off\ntimeout_ms=4000",
        |_| {},
    )
    .unwrap();
    peer.join().unwrap();
    assert_eq!(response.status, "204 No Content");
    let entries = transcript(&response.body);
    assert_eq!(entries[0], json!({"type":"comment","data":"online"}));
    assert_eq!(entries[1], json!({"type":"id","data":"checkpoint"}));
    assert_eq!(
        entries[2],
        json!({"type":"event","event":"update","id":"checkpoint","data":"café"})
    );
    assert_eq!(entries[3]["type"], "reconnect");
    assert_eq!(entries.len(), 4);
}

#[test]
fn sse_accepts_exact_event_limit_and_preserves_it_when_the_next_event_overflows() {
    const LIMIT: usize = 2 * 1024 * 1024;
    let full = "x".repeat(LIMIT);
    let half = "y".repeat(LIMIT / 2);
    let event_stream = format!("\u{feff}data: {full}\r\rdata: {half}\ndata: {half}\n\n");
    let (mut request, peer) = super::peer(vec![super::reply(
        "200 OK",
        "Content-Type: text/event-stream\r\n",
        event_stream.as_bytes(),
    )]);
    request.kind = "SSE".into();
    let (_, receiver, gate) = stream::command_channel();
    let response = stream::live_with_settings(
        &request,
        &AtomicBool::new(false),
        receiver,
        gate,
        "proxy=off\ntimeout_ms=4000",
        |_| {},
    )
    .unwrap();
    assert_eq!(peer.join().unwrap().len(), 1);
    assert!(
        response.status.contains("Receive failed"),
        "{}",
        response.status
    );
    let entries = transcript(&response.body);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["type"], "event");
    assert!(entries[0]["data"].as_str() == Some(full.as_str()));
    assert_eq!(
        entries[1],
        json!({"type":"error","data":"SSE event data exceeds 2 MiB"})
    );
}

#[test]
fn sse_cancel_drains_held_connection_and_retains_only_dispatched_events() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/held", listener.local_addr().unwrap());
    let peer = thread::spawn(move || {
        let mut socket = accept(&listener);
        assert!(head(&mut socket).starts_with("GET /held?page=1&limit=20 HTTP/1.1\r\n"));
        socket.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 1024\r\n\r\n\
              data: committed\n\ndata: pending\n",
        ).unwrap();
        assert_eq!(socket.read(&mut [0]).unwrap(), 0);
    });
    let mut request = Request {
        kind: "SSE".into(),
        method: "GET".into(),
        url,
        headers: "X-Insomnium-SSE-Idle-Timeout-Ms: 3000".into(),
        body: "reconnect=on\nmax_reconnects=1\nretry_ms=50".into(),
        ..Default::default()
    };
    request.query = request.query_change("page=1\nlimit=20").unwrap();
    let cancel = AtomicBool::new(false);
    let (_, receiver, gate) = stream::command_channel();
    let response = stream::live_with_settings(
        &request,
        &cancel,
        receiver,
        gate,
        "proxy=off\ntimeout_ms=4000",
        |snapshot| {
            if snapshot.contains("committed") {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    )
    .unwrap();
    peer.join().unwrap();
    assert_eq!(response.status, "200 OK · Disconnected");
    assert_eq!(
        transcript(&response.body),
        [json!({
            "type":"event","event":"message","id":"","data":"committed"
        })]
    );
}

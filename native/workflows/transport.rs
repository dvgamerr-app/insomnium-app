use super::{peer, read_request, reply, send};
use crate::{
    cookies,
    http::{self, SendMode},
    model::Request,
};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[test]
fn session_defaults_reject_invalid_transport_values_before_apply() {
    for setting in [
        "http=3",
        "redirects=999",
        "compression=invalid",
        "tls_min=1.3\ntls_max=1.2",
        "bad line",
        "unknown=1",
        "timeout_ms=0",
        "proxy=ftp://example.com",
        "proxy_auth=ntlm",
        "retry=11",
        "header_order=exact\nredirects=off",
    ] {
        assert!(
            http::validate_session_defaults(setting).is_err(),
            "{setting}"
        );
    }
    for valid in [
        "http=2\nredirects=50\ncompression=on\nretry=1",
        "header_order=exact\nredirects=0\nproxy=off\nhttp=1.1",
        "proxy=system\nno_proxy=",
    ] {
        http::validate_session_defaults(valid).unwrap();
    }
}

#[test]
fn redirects_rewrite_post_preserve_jar_scope_and_stop_before_origin_change() {
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    other.set_nonblocking(true).unwrap();
    let (mut r, worker) = peer(vec![
        reply("307 Temporary Redirect", "Location: /preserve\r\n", b""),
        reply(
            "303 See Other",
            "Location: /view\r\nSet-Cookie: sid=one; Path=/\r\n",
            b"",
        ),
        reply(
            "302 Found",
            &format!(
                "Location: http://{}/foreign\r\n",
                other.local_addr().unwrap()
            ),
            b"",
        ),
        reply("200 OK", "", b"manual"),
        reply("200 OK", "", b"other"),
        reply("200 OK", "", b"fresh"),
    ]);
    r.method = "POST".into();
    r.body = "draft".into();
    let result = send(&r, "redirects=on", "").unwrap();
    assert!(result.timeline.contains("> POST"));
    assert!(result.timeline.contains("skipped · IP address"));
    assert!(!result.timeline.contains("Connection ready"));
    assert!(!result.timeline.contains("TLS negotiated"));
    assert!(!result.timeline.contains("DNS lookup"));
    assert!(result.timeline.contains("TCP connected"));
    assert!(result.timeline.contains("< HTTP 307 · redirect followed"));
    assert!(result.timeline.contains("different origin"));
    assert!(!result.timeline.contains("sid=one") && !result.timeline.contains("/foreign"));
    assert!(
        result.network.contains("followed") && result.network.contains("different origin"),
        "{}",
        result.network
    );
    assert_eq!(
        other.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    r.headers = "Cookie: explicit=value".into();
    send(&r, "", "").unwrap();
    r.headers.clear();
    let owner = r.collection.clone();
    let mut saved = std::collections::BTreeMap::from([(owner.clone(), String::new())]);
    cookies::snapshot(&mut saved).unwrap();
    saved.insert(owner.clone(), "invalid persisted cookie JSON".into());
    assert_eq!(
        cookies::restore(&saved).unwrap_err(),
        "Invalid cookies in workspace"
    );
    assert!(
        cookies::inspect(&owner, &r.url)
            .unwrap()
            .contains("sid=one")
    );
    r.collection.push_str("-other");
    send(&r, "", "").unwrap();
    cookies::clear_collection(&owner);
    r.collection = owner;
    send(&r, "", "").unwrap();
    let wires = worker.join().unwrap();
    assert_eq!(wires[0].body, b"draft");
    assert!(wires[1].head.starts_with("POST /preserve HTTP/1.1\r\n"));
    assert_eq!(wires[1].body, b"draft");
    assert!(wires[2].head.starts_with("GET /view HTTP/1.1\r\n"));
    assert!(wires[2].body.is_empty());
    assert_eq!(wires[2].header("cookie"), Some("sid=one"));
    assert_eq!(wires[3].header("cookie"), Some("explicit=value"));
    assert!(wires[4..].iter().all(|w| w.header("cookie").is_none()));
}

#[test]
fn retry_replays_identical_body_then_decodes_gzip_and_obeys_decoded_limit() {
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all(&[b'x'; 2048]).unwrap();
    let compressed = reply(
        "200 OK",
        "Content-Encoding: gzip\r\n",
        &gzip.finish().unwrap(),
    );
    let (mut r, worker) = peer(vec![
        reply("503 Unavailable", "", b""),
        compressed.clone(),
        compressed,
    ]);
    r.method = "PUT".into();
    r.body = "repeatable".into();
    let result = send(&r, "retry=1\nretry_delay_ms=1", "").unwrap();
    assert_eq!(result.body, "x".repeat(2048));
    assert!(result.network.contains("503"));
    let mut lines = result.timeline.lines();
    for event in [
        "> PUT",
        "< 503",
        "> Retry 1",
        "200 OK",
        "< First body data",
        "< Response body",
        "* Complete · 2048 bytes · ",
    ] {
        assert!(
            lines.any(|line| line.contains(event)),
            "Missing {event} in {}",
            result.timeline
        );
    }
    assert!(!result.timeline.contains("repeatable"));
    let total = |trace: &str| {
        let (_, duration) = trace.lines().last().unwrap().rsplit_once(" · ").unwrap();
        let millis = duration
            .strip_suffix(" ms")
            .unwrap()
            .split_once('.')
            .unwrap()
            .0;
        millis.parse::<u64>().unwrap()
    };
    assert_eq!(total(&result.timeline), result.elapsed_ms);
    assert!(
        result.timeline.contains("Retry delay") && result.timeline.contains("Decoded · 2048 bytes")
    );
    let trace = crate::timeline::Timeline::new(Instant::now());
    let error = trace
        .capture(|| send(&r, "max_response_bytes=128", ""))
        .unwrap_err();
    assert!(error.contains("128"), "{error}");
    let (trace, elapsed_ms) = trace.end("Request failed");
    assert_eq!(total(&trace), elapsed_ms);
    let mut lines = trace.lines();
    for phase in [
        "> PUT",
        "TCP connected",
        "200 OK",
        "< First body data",
        "* Request failed",
    ] {
        assert!(lines.any(|line| line.contains(phase)), "{trace}");
    }
    let saved = "Summary\n\n At ms   +Step  Event\n 0.000  +0.000  * Start\n 0.344  +0.344  > GET\n 0.344  +0.000  * DNS lookup\n 1.000  +0.656  * Complete";
    assert_eq!(
        crate::timeline::display(saved),
        "> GET · 0.344 ms\n* DNS lookup\n* Complete · 1.000 ms"
    );
    let wires = worker.join().unwrap();
    assert!(wires.iter().all(|w| w.body == b"repeatable"));
}

#[test]
fn request_override_bypasses_proxy_and_keeps_original_host_on_connect_to() {
    let (mut r, worker) = peer(vec![reply("200 OK", "", b"routed")]);
    let target = url::Url::parse(&r.url).unwrap().port().unwrap();
    r.url = "http://example.test:8089/check".into();
    let mut network = http::Network::default();
    network.defaults = "proxy=http://127.0.0.1:1\ncompression=on".into();
    network.requests.insert(
        r.id.clone(),
        format!("proxy=off\ncompression=off\nconnect_to=example.test:8089=127.0.0.1:{target}"),
    );
    let settings = network.settings(&r.id).unwrap();
    let result = http::send_with_client(
        &r,
        &AtomicBool::new(false),
        &settings,
        SendMode::Interactive,
        "",
    )
    .unwrap();
    assert_eq!(result.body, "routed");
    let wire = worker.join().unwrap().pop().unwrap();
    assert_eq!(wire.header("host"), Some("example.test:8089"));
    assert_eq!(wire.header("accept-encoding"), None);
}

#[test]
fn basic_proxy_challenge_then_authenticated_resend_keeps_credentials_and_body_separate() {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_addr = proxy.local_addr().unwrap();
    let origin = TcpListener::bind("127.0.0.1:0").unwrap();
    origin.set_nonblocking(true).unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let request = Request {
        method: "POST".into(),
        kind: "HTTP".into(),
        url: format!("http://{origin_addr}/submit?source=fixture"),
        body: "repeatable proxy body".into(),
        body_mode: "raw".into(),
        auth: "Bearer fixture-origin".into(),
        ..Request::new()
    };
    let worker = thread::spawn(move || {
        let mut first = super::streams::accept(&proxy);
        let challenge = read_request(&first);
        first
            .write_all(&reply(
                "407 Proxy Authentication Required",
                "Proxy-Authenticate: Basic realm=\"fixture\"\r\n",
                b"",
            ))
            .unwrap();
        drop(first);
        let mut second = super::streams::accept(&proxy);
        let authenticated = read_request(&second);
        second
            .write_all(&reply("200 OK", "", b"accepted by fixture proxy"))
            .unwrap();
        (challenge, authenticated)
    });
    let cancel = AtomicBool::new(false);
    let send_via_proxy = |userinfo| {
        http::send_with_client(
            &request,
            &cancel,
            &format!("proxy=http://{userinfo}{proxy_addr}\nno_proxy=\nhttp=1.1\ntimeout_ms=4000"),
            SendMode::Interactive,
            "",
        )
        .unwrap()
    };
    let challenge = send_via_proxy("");
    assert_eq!(challenge.status, "407 Proxy Authentication Required");
    assert!(challenge.headers.contains("Basic realm=\"fixture\""));
    let accepted = send_via_proxy("demo:pass@");
    assert_eq!(accepted.status, "200 OK");
    assert_eq!(accepted.body, "accepted by fixture proxy");

    let (first, second) = worker.join().unwrap();
    assert_eq!(first.header("proxy-authorization"), None);
    assert_eq!(
        second.header("proxy-authorization"),
        Some("Basic ZGVtbzpwYXNz")
    );
    let expected_line = format!("POST {} HTTP/1.1\r\n", request.url);
    for wire in [first, second] {
        assert!(wire.head.starts_with(&expected_line), "{}", wire.head);
        assert_eq!(wire.header("authorization"), Some("Bearer fixture-origin"));
        assert_eq!(wire.body, request.body.as_bytes());
    }
    assert_eq!(
        origin.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn socks_proxy_receives_a_remote_hostname_or_a_literal_address() {
    for (scheme, host, target) in [
        (
            "socks5h",
            "fixture.invalid",
            b"\x03\x0ffixture.invalid".as_slice(),
        ),
        ("socks5", "127.0.0.1", b"\x01\x7f\x00\x00\x01".as_slice()),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let peer = thread::spawn(move || {
            let mut stream = super::streams::accept(&listener);
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut greeting = [0; 3];
            stream.read_exact(&mut greeting).unwrap();
            assert_eq!(greeting, [5, 1, 0]);
            stream.write_all(&[5, 0]).unwrap();
            let mut connect = vec![0; 3 + target.len() + 2];
            stream.read_exact(&mut connect).unwrap();
            assert_eq!(&connect[..3], &[5, 1, 0]);
            assert_eq!(&connect[3..3 + target.len()], target);
            assert_eq!(&connect[3 + target.len()..], &8080_u16.to_be_bytes());
            stream.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).unwrap();
            let wire = read_request(&stream);
            assert!(wire.head.starts_with("GET /socks HTTP/1.1\r\n"));
            assert_eq!(wire.header("host"), Some(format!("{host}:8080").as_str()));
            stream
                .write_all(&reply("200 OK", "", b"through socks"))
                .unwrap();
        });
        let mut request = Request::new();
        request.url = format!("http://{host}:8080/socks");
        let response = http::send_with_client(
            &request,
            &AtomicBool::new(false),
            &format!("proxy={scheme}://{address}\nno_proxy=\nhttp=1.1\ntimeout_ms=5000"),
            SendMode::Interactive,
            "",
        )
        .unwrap();
        assert_eq!(response.body, "through socks");
        peer.join().unwrap();
    }
}

#[test]
fn proxy_digest_challenge_replays_the_request_without_direct_contact() {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = proxy.local_addr().unwrap();
    let origin = TcpListener::bind("127.0.0.1:0").unwrap();
    origin.set_nonblocking(true).unwrap();
    let origin_address = origin.local_addr().unwrap();
    let peer = thread::spawn(move || {
        let mut closed = super::streams::accept(&proxy);
        closed
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let refused = read_request(&closed);
        closed
            .write_all(&reply(
                "407 Proxy Authentication Required",
                "Proxy-Authenticate: Digest realm=\"fixture\", nonce=\"closed\", algorithm=SHA-256, qop=\"auth\"\r\n",
                b"",
            ))
            .unwrap();
        drop(closed);
        let mut reconnected = super::streams::accept(&proxy);
        let replay = read_request(&reconnected);
        reconnected
            .write_all(&reply("200 OK", "", b"reconnected"))
            .unwrap();
        drop(reconnected);
        let mut first = super::streams::accept(&proxy);
        first
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let challenge = read_request(&first);
        first.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Digest realm=\"fixture\", nonce=\"local\", algorithm=SHA-256, qop=\"auth\"\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n").unwrap();
        let mut second = super::streams::accept(&proxy);
        second
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let authenticated = read_request(&second);
        second
            .write_all(&reply("200 OK", "", b"accepted by proxy"))
            .unwrap();
        (refused, replay, challenge, authenticated)
    });
    let request = Request {
        method: "POST".into(),
        url: format!("http://{origin_address}/digest"),
        auth: "Bearer fixture-origin".into(),
        body: "request body".into(),
        ..Request::new()
    };
    let network = format!(
        "proxy=http://{address}\nproxy_auth=digest\nproxy_username=fixture-user\nproxy_password=fixture-password\nno_proxy=\nredirects=off\nhttp=1.1\ntimeout_ms=4000"
    );
    let send = || {
        http::send_with_client(
            &request,
            &AtomicBool::new(false),
            &network,
            SendMode::Interactive,
            "",
        )
    };
    assert_eq!(send().unwrap().body, "reconnected");
    let response = send().unwrap();
    let (refused, replay, first, second) = peer.join().unwrap();
    assert_eq!(response.body, "accepted by proxy");
    assert!(refused.header("proxy-authorization").is_none());
    assert!(first.header("proxy-authorization").is_none());
    for (wire, nonce) in [(&replay, "closed"), (&second, "local")] {
        let proof = wire.header("proxy-authorization").unwrap();
        assert!(proof.starts_with("Digest ") && proof.contains("username=\"fixture-user\""));
        assert!(proof.contains(&format!("nonce=\"{nonce}\"")));
        assert!(!proof.contains("fixture-password"));
    }
    for wire in [refused, replay, first, second] {
        assert_eq!(wire.header("authorization"), Some("Bearer fixture-origin"));
        assert_eq!(wire.body, request.body.as_bytes());
    }
    assert_eq!(
        origin.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn windows_proxy_authentication_refuses_mismatched_and_closed_challenges() {
    for (scheme, advertised) in [("ntlm", "NTLM"), ("negotiate", "Negotiate")] {
        for closed in [false, true] {
            let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = proxy.local_addr().unwrap();
            assert!(address.ip().is_loopback());
            let origin = TcpListener::bind("127.0.0.1:0").unwrap();
            origin.set_nonblocking(true).unwrap();
            let origin_address = format!("origin.invalid:{}", origin.local_addr().unwrap().port());
            let proxy_target = origin_address.clone();
            let peer = thread::spawn(move || {
                let mut socket = super::streams::accept(&proxy);
                socket
                    .set_write_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let attempt = read_request(&socket);
                assert!(
                    attempt
                        .head
                        .starts_with(&format!("CONNECT {proxy_target} HTTP/1.1\r\n"))
                );
                assert!(attempt.header("authorization").is_none());
                assert!(attempt.header("proxy-authorization").is_none());
                let connection_header = if scheme == "negotiate" {
                    "Proxy-Connection"
                } else {
                    "Connection"
                };
                let (challenge, connection) = if closed {
                    (advertised, "close")
                } else {
                    ("Basic realm=\"fixture\"", "keep-alive")
                };
                write!(
                    socket,
                    "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: {challenge}\r\nContent-Length: 0\r\n{connection_header}: {connection}\r\n\r\n"
                )
                .unwrap();
                (proxy, socket)
            });
            let request = Request {
                url: format!("https://{origin_address}/"),
                auth: "Bearer dummy-origin-fixture".into(),
                ..Request::new()
            };
            let settings = format!(
                "proxy=http://localhost:{}\nproxy_auth={scheme}\nproxy_username=dummy-proxy-fixture\nproxy_password=dummy-refusal-fixture\nno_proxy=\nredirects=off\nhttp=1.1\ntimeout_ms=4000",
                address.port(),
            );
            let send = |r: &Request| {
                http::send_with_client(
                    r,
                    &AtomicBool::new(false),
                    &settings,
                    SendMode::Interactive,
                    "",
                )
            };
            for host in ["127.0.0.1", "[::1]", "localhost"] {
                let local = Request {
                    url: format!("https://{host}:{}/", origin.local_addr().unwrap().port()),
                    ..request.clone()
                };
                assert!(
                    send(&local)
                        .unwrap_err()
                        .contains("may bypass the selected proxy")
                );
            }
            let result = send(&request);
            let (proxy, mut socket) = peer.join().unwrap();
            let expected = if closed {
                "Windows authentication challenge closed the HTTP connection"
            } else {
                "Peer did not offer the selected Windows authentication scheme for this scope"
            };
            assert_eq!(result.unwrap_err(), expected, "{scheme}");
            assert_eq!(
                proxy.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            assert_eq!(
                origin.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            socket.set_nonblocking(true).unwrap();
            match socket.read(&mut [0]) {
                Ok(0) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::ConnectionAborted
                            | std::io::ErrorKind::ConnectionReset
                    ) => {}
                other => panic!("Unexpected bytes after refusal: {other:?}"),
            }
        }
    }
}

#[test]
fn cancellation_drops_inflight_connection_before_peer_replies() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut r = Request::new();
    r.url = format!("http://{}/hold", l.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    let (tx, rx) = mpsc::channel();
    let trace = crate::timeline::Timeline::new(Instant::now());
    let worker = trace.clone();
    let request = thread::spawn(move || {
        let result = worker.capture(|| {
            http::send_with_client(&r, &signal, "proxy=off", SendMode::Interactive, "")
        });
        tx.send(result).unwrap();
    });
    let mut socket = super::streams::accept(&l);
    read_request(&socket);
    stop.store(true, Ordering::Release);
    let error = rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap_err();
    assert!(error.to_lowercase().contains("cancel"), "{error}");
    request.join().unwrap();
    let (events, _) = trace.end("Request cancelled");
    let (reached, _) = events.split_once("* Request cancelled").unwrap();
    assert!(
        reached.contains("TCP connected") && !reached.contains("< HTTP"),
        "{events}"
    );
    use std::io::Read;
    match socket.read(&mut [0]) {
        Ok(0) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            ) => {}
        other => panic!("connection not released: {other:?}"),
    }
}

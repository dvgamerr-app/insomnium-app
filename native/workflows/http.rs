use super::{peer, reply, send};
use crate::{
    model::{Request, RowKind, Workspace},
    response,
};
use std::{fs, net::TcpListener, sync::atomic::AtomicBool};

#[test]
fn edit_rows_round_trip_send_ordered_bytes_and_recall_response() {
    for raw in ["page=1&limit=20&", "page=1&&", "page=1&flag"] {
        let edited = RowKind::Query.bulk_text(raw).replace("page=1", "page=2");
        assert_eq!(
            RowKind::Query.bulk_change(&edited, raw),
            Some(raw.replace("page=1", "page=2"))
        );
    }
    let (mut draft, worker) = peer(vec![reply(
        "200 OK",
        "Content-Type: application/json\r\nSet-Cookie: session=test; Path=/\r\n",
        br#"{"count":42}"#,
    )]);
    draft.method = "QUERY".into();
    draft.url.push_str("?first=a%2Fb#section");
    draft.capture_rows(RowKind::Query, "q=1&q=2&flag&empty=&q=old".into());
    draft
        .change_row(RowKind::Query, "Toggle row", 1, "")
        .unwrap();
    let bulk = RowKind::Query.bulk_text(&draft.query);
    assert_eq!(bulk, "q=1\nflag\nempty=\nq=old");
    assert!(draft.query_change(&bulk).is_none());
    draft.capture_rows(
        RowKind::Query,
        draft.query_change(&bulk.replace("old", "4")).unwrap(),
    );
    draft.extract_query().unwrap();
    let authority = url::Url::parse(&draft.url).unwrap().authority().to_owned();
    let headers = RowKind::Headers;
    let raw = "X-Token:a=b:c\r\nAccept: application/json";
    assert_eq!(
        headers.bulk_text(raw),
        "X-Token=a=b:c\nAccept=application/json"
    );
    assert!(headers.bulk_change(&headers.bulk_text(raw), raw).is_none());
    draft.headers = headers
        .bulk_change(
            &format!("X-A=first\nHost={authority}\nX-B=middle\nx-a=last\nX-Token=a=b:c"),
            raw,
        )
        .unwrap();
    draft.body_mode = "json".into();
    draft.body = r#"{"label":"ไทย"}"#.into();
    let saved = serde_json::to_vec(&draft).unwrap();
    let restored: Request = serde_json::from_slice(&saved).unwrap();
    assert_eq!(restored.rows(RowKind::Query).unwrap()[2], (false, "q=2"));
    assert!(restored.url.ends_with("/start#section"));
    let mut workspace = Workspace::default();
    workspace.requests[0] = restored.clone();
    let prepared = workspace.render(&restored).unwrap();
    let result = send(&prepared, "http=1.1\nredirects=off", "").unwrap();
    let wire = worker.join().unwrap().pop().unwrap();
    assert_eq!(
        wire.head.lines().next().unwrap(),
        "QUERY /start?first=a%2Fb&q=1&flag&empty=&q=4 HTTP/1.1"
    );
    assert!(
        wire.head.contains(&format!(
            "X-A: first\r\nHost: {authority}\r\nX-B: middle\r\nx-a: last\r\n"
        )),
        "{}",
        wire.head
    );
    assert_eq!(wire.body, draft.body.as_bytes());
    assert_eq!(wire.header("x-token"), Some("a=b:c"));
    assert!(workspace.record(prepared, result, Some(String::new())));
    let recalled = &workspace
        .latest_response(&restored, "", false)
        .unwrap()
        .response;
    assert!(!recalled.headers.to_ascii_lowercase().contains("set-cookie"));
    assert_eq!(response::format_response(recalled, "/count").unwrap(), "42");
}

#[test]
fn send_body_modes_without_reencoding_or_sending_disabled_parts() {
    let cases = [
        ("none", "unused", b"".as_slice()),
        ("text", "a\0🌎", "a\0🌎".as_bytes()),
        ("xml", "<item>ok</item>", b"<item>ok</item>"),
        ("form", "x=a+b&x=%2B&empty=", b"x=a+b&x=%2B&empty="),
        ("binary", "AP8B", &[0, 255, 1]),
    ];
    let (mut request, worker) = peer(vec![reply("204 No Content", "", b""); cases.len() + 1]);
    request.method = "POST".into();
    for (mode, body, _) in cases {
        request.body_mode = mode.into();
        request.body = body.into();
        assert!(send(&request, "", "").unwrap().status.starts_with("204"));
    }
    request.body_mode = "multipart".into();
    request.body = r#"[{"name":"n","value":"one"},{"disabled":true,"value":"SKIP"},{"name":"n","filename":"data.bin","base64":true,"value":"AP8B","headers":"X-Part: yes"},{"name":"encoded","encoder":"base64","value":"ไทย"}]"#.into();
    send(&request, "", "").unwrap();
    let mut wires = worker.join().unwrap();
    let form = wires.pop().unwrap();
    for ((mode, _, expected), wire) in cases.into_iter().zip(wires) {
        assert_eq!(wire.body, expected, "{mode}");
    }
    let boundary = form
        .header("content-type")
        .unwrap()
        .split_once("boundary=")
        .unwrap()
        .1;
    assert!(
        form.body
            .ends_with(format!("--{boundary}--\r\n").as_bytes())
    );
    let text = String::from_utf8_lossy(&form.body);
    assert!(!text.contains("SKIP"));
    assert_eq!(text.matches("name=\"n\"").count(), 2);
    assert!(text.find("one").unwrap() < text.find("filename=\"data.bin\"").unwrap());
    assert!(text.contains("X-Part: yes"));
    assert!(form.body.windows(3).any(|b| b == [0, 255, 1]));
    assert!(text.contains("Content-Transfer-Encoding: base64\r\n\r\n4LmE4LiX4Lii\r\n"));
}

#[test]
fn malformed_bodies_are_rejected_before_connecting() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut r = Request::new();
    r.method = "POST".into();
    r.url = format!("http://{}/", listener.local_addr().unwrap());
    for (mode, body) in [
        ("json", "{"),
        ("xml", "<x>"),
        ("binary", "@@@"),
        ("multipart", "[]"),
    ] {
        r.body_mode = mode.into();
        r.body = body.into();
        assert!(send(&r, "timeout_ms=1000", "").is_err(), "{mode}");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn attachment_snapshot_sends_after_source_disappears() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("fixture.bin");
    let payload = b"selected\0file\xff";
    fs::write(&path, payload).unwrap();
    let selected = crate::files::read_import(&path, true, &AtomicBool::new(false)).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(crate::files::read_import(&path, true, &AtomicBool::new(false)).is_err());

    let (mut request, worker) = peer(vec![reply("200 OK", "", b"received")]);
    request.method = "POST".into();
    request.body_mode = "multipart".into();
    request.body = crate::files::append_part("tag=selected", &path, selected).unwrap();
    assert_eq!(send(&request, "", "").unwrap().body, "received");
    let wires = worker.join().unwrap();
    let body = &wires[0].body;
    assert!(body.windows(payload.len()).any(|window| window == payload));
    assert!(String::from_utf8_lossy(body).contains("filename=\"fixture.bin\""));
}

#[test]
fn media_and_xpath_views_leave_the_download_unchanged() {
    let html = br#"<html><head><style>secret-style</style></head><body>
        <script>secret-code</script><span hidden>secret-hidden</span>
        <iframe src="about:blank">secret-frame</iframe><p>Tea &amp; coffee</p></body></html>"#;
    let xml = br#"<items xmlns="urn:menu" xmlns:m="urn:meta"><item m:id="7">tea</item><item m:id="8">coffee</item></items>"#;
    let (request, worker) = peer(vec![
        reply("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html),
        reply("200 OK", "Content-Type: application/xml\r\n", xml),
    ]);
    let page = send(&request, "", "").unwrap();
    let view = response::preview(&page).unwrap();
    assert!(view.contains("Tea & coffee"));
    assert!(!view.contains("secret-"));
    assert_eq!(response::response_bytes(&page).unwrap().as_ref(), html);
    let menu = send(&request, "", "").unwrap();
    let filter = "/default:items/default:item[@m:id='8']/text()";
    assert_eq!(response::format_response(&menu, filter).unwrap(), "coffee");
    assert!(response::format_response(&menu, "/[").is_err());
    assert_eq!(response::response_bytes(&menu).unwrap().as_ref(), xml);
    assert_eq!(worker.join().unwrap().len(), 2);
}

#[test]
fn preview_decodes_charset_but_save_retains_original_bytes_and_never_overwrites() {
    let (r, worker) = peer(vec![reply(
        "200 OK",
        "Content-Type: text/plain; charset=windows-1252\r\nContent-Disposition: attachment; filename*=UTF-8''caf%C3%A9.txt\r\n",
        b"caf\xe9",
    )]);
    let result = send(&r, "", "").unwrap();
    worker.join().unwrap();
    assert_eq!(response::display_text(&result).unwrap().unwrap(), "café");
    assert_eq!(response::suggested_name(&result), "café.txt");
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("café.txt");
    let path = file.to_str().unwrap();
    assert!(response::save(&result, path, &AtomicBool::new(true)).is_err());
    assert!(!file.exists());
    response::save(&result, path, &AtomicBool::new(false)).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"caf\xe9");
    fs::write(&file, b"original").unwrap();
    assert!(response::save(&result, path, &AtomicBool::new(false)).is_err());
    assert_eq!(fs::read(&file).unwrap(), b"original");
}

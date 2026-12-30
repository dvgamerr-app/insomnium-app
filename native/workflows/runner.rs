use std::{
    collections::HashMap,
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    http::Network,
    model::{Inputs, Request, Workspace},
    runner,
};

use super::streams::{accept, head};
use super::{read_request, reply};

fn network() -> Network {
    Network {
        defaults: "proxy=off\nhttp=1.1\ntimeout_ms=5000".into(),
        ..Default::default()
    }
}

fn saved(name: &str, url: String) -> Request {
    Request {
        name: name.into(),
        url,
        method: "GET".into(),
        kind: "HTTP".into(),
        ..Request::new()
    }
}

#[test]
#[ignore = "requires bundled Grafana k6"]
fn runner_functional_follows_local_redirects_and_checks_final_status_with_k6() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let peer = thread::spawn(move || {
        for (path, status) in [
            ("/start", "302 Found\r\nLocation: /end"),
            ("/end", "201 Created"),
        ] {
            let mut socket = accept(&listener);
            let wire = head(&mut socket);
            assert!(wire.starts_with(&format!("GET {path} HTTP/1.1")));
            assert!(wire.contains("User-Agent: Grafana k6/2.4.0"), "{wire}");
            write!(
                socket,
                "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        }
    });
    let workspace = Workspace {
        requests: vec![saved("Redirect", format!("http://{addr}/start"))],
        ..Default::default()
    };
    let report = runner::run_suite(
        workspace,
        &AtomicBool::new(false),
        "status=201",
        &Network::default(),
        &HashMap::new(),
        &Inputs::default(),
        false,
        None,
    )
    .unwrap();
    peer.join().unwrap();
    assert_eq!(report.status, "1 passed, 0 failed, 0 skipped");
    assert!(report.body.contains("PASS Redirect"));
}

#[test]
#[ignore = "requires bundled Grafana k6"]
fn runner_functional_stop_closes_inflight_request_and_keeps_finished_steps() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/item", listener.local_addr().unwrap());
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let peer = thread::spawn(move || {
        let mut first = accept(&listener);
        assert!(head(&mut first).starts_with("GET /item "));
        write!(
            first,
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        drop(first);
        let mut second = accept(&listener);
        assert!(head(&mut second).starts_with("GET /item "));
        second
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stop.store(true, Ordering::Relaxed);
        match second.read(&mut [0]) {
            Ok(0) => (),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => (),
            other => panic!("k6 left its request open: {other:?}"),
        }
    });
    let workspace = Workspace {
        requests: vec![saved("Item", url)],
        ..Default::default()
    };
    let report = runner::run_suite(
        workspace,
        &cancel,
        "iterations=3",
        &Network::default(),
        &HashMap::new(),
        &Inputs::default(),
        false,
        None,
    )
    .unwrap();
    peer.join().unwrap();
    assert_eq!(report.status, "Cancelled");
    assert!(
        report
            .body
            .contains("1 passed, 0 failed, 0 skipped, 2 unfinished")
    );
}

#[test]
fn runner_setup_rejects_a_selection_with_only_unsupported_protocols() {
    let mut workspace = Workspace::default();
    for kind in ["WebSocket", "gRPC"] {
        workspace.requests[0].kind = kind.into();
        assert!(
            matches!(crate::runner_state::run_plan(&workspace, "", None, false, 1),
            Err(message) if message.contains("HTTP or GraphQL"))
        );
    }
}

#[test]
fn runner_suite_sends_selected_requests_in_explicit_order_and_reports_each_status() {
    const SIGNED: &str = "suite-fixture-signed";
    const MANUAL: &str = "suite-fixture-manual";
    const OVERRIDDEN: &str = "suite-fixture-ignored";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let first = saved("First", format!("http://{addr}/first/{{{{row}}}}"));
    let mut second = saved("Second", format!("http://{addr}/second/{{{{row}}}}"));
    second.headers = format!("Authorization: Bearer {MANUAL}");
    let signing = HashMap::from([
        (first.id.clone(), format!("scheme=bearer\ntoken={SIGNED}")),
        (
            second.id.clone(),
            format!("scheme=bearer\ntoken={OVERRIDDEN}"),
        ),
    ]);
    let mut workspace = Workspace {
        requests: vec![
            first,
            second,
            saved("Never", format!("http://{addr}/unselected")),
        ],
        ..Default::default()
    };
    workspace.preferences.scopes.insert(
        format!("{}/", workspace.requests[0].collection),
        "row=default".into(),
    );
    let csv = runner::Csv::parse("data.csv".into(), "row\none\ntwo").unwrap();
    let tracking = runner::Tracking::default();
    let live = tracking.progress.clone();
    let peer = thread::spawn(move || {
        for (index, (path, status, token)) in [
            ("/second/one", "503 Service Unavailable", MANUAL),
            ("/first/one", "200 OK", SIGNED),
            ("/second/two", "200 OK", MANUAL),
            ("/first/two", "503 Service Unavailable", SIGNED),
            ("/second/one", "200 OK", MANUAL),
            ("/first/two", "200 OK", SIGNED),
        ]
        .into_iter()
        .enumerate()
        {
            let mut socket = accept(&listener);
            let request = head(&mut socket);
            assert_eq!(live.lock().unwrap().len(), index.min(4));
            assert!(
                request.starts_with(&format!("GET {path} HTTP/1.1\r\n")),
                "{request}"
            );
            let authorization: Vec<_> = request
                .lines()
                .filter_map(|line| line.split_once(':'))
                .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                .map(|(_, value)| value.trim())
                .collect();
            let expected = format!("Bearer {token}");
            assert_eq!(authorization, [expected.as_str()]);
            write!(
                socket,
                "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        }
    });
    let settings = "order=[\"Second\",\"First\"]\nstatus=200";
    let report = runner::run_tracked(
        workspace.clone(),
        &AtomicBool::new(false),
        settings,
        &network(),
        &signing,
        &Inputs::default(),
        false,
        Some(&csv),
        &tracking,
    )
    .unwrap();
    assert_eq!(report.status, "2 passed, 2 failed, 0 skipped");
    for token in [SIGNED, MANUAL, OVERRIDDEN] {
        assert!(!report.body.contains(token));
    }
    let steps: Vec<_> = report.body.lines().collect();
    assert_eq!(steps.len(), 4);
    for (row, expected) in steps.iter().zip([
        "Row 1 · FAIL Second",
        "Row 1 · PASS First",
        "Row 2 · PASS Second",
        "Row 2 · FAIL First",
    ]) {
        assert!(row.starts_with(expected), "{row}");
    }
    assert!(steps[3].ends_with("step 4 · iteration 1"));
    let retry = {
        let live = tracking.progress.lock().unwrap();
        let rendered = format!("{live:?}");
        for value in [SIGNED, MANUAL, OVERRIDDEN, "/second/one", "/first/two"] {
            assert!(!rendered.contains(value));
        }
        let source = runner::retry_source(
            &workspace,
            settings,
            Some(&csv),
            &network(),
            &signing,
            &Inputs::default(),
        )
        .unwrap();
        runner::Retry::failed(&live, source).unwrap()
    };
    assert_eq!(retry.steps, [0, 3]);
    let replay = runner::Tracking {
        only: Some(retry),
        ..Default::default()
    };
    let report = runner::run_tracked(
        workspace,
        &AtomicBool::new(false),
        settings,
        &network(),
        &signing,
        &Inputs::default(),
        false,
        Some(&csv),
        &replay,
    )
    .unwrap();
    peer.join().unwrap();
    assert_eq!(report.status, "2 passed, 0 failed, 0 skipped");
    assert!(report.body.contains("step 1 · iteration 1"));
    assert!(report.body.contains("step 4 · iteration 1"));
    let replayed = replay.progress.lock().unwrap();
    assert_eq!(
        replayed.iter().map(|step| step.index).collect::<Vec<_>>(),
        [0, 3]
    );
}

#[test]
fn runner_rejects_invalid_csv_before_sending() {
    for source in [
        "id\n",
        "id,id\n1,2",
        "id,name\n1",
        "id\n\"unterminated",
        "id\n\"one\ntwo\"",
    ] {
        assert!(
            runner::Csv::parse("bad.csv".into(), source).is_err(),
            "{source}"
        );
    }
    let mut workspace = Workspace::default();
    let mut request = saved("Users", "http://127.0.0.1/{{id}}".into());
    request.collection = "Shop".into();
    workspace.requests = vec![request];
    let csv = runner::Csv::parse("data.csv".into(), "id\n1\n2").unwrap();
    assert!(runner::plan(&workspace, "", Some(&csv)).is_err());
    workspace
        .preferences
        .scopes
        .insert("Shop/".into(), "id=3".into());
    assert_eq!(
        runner::plan(&workspace, "iterations=2", Some(&csv))
            .unwrap()
            .iterations,
        4
    );
    workspace.private_environment = "id=private".into();
    assert!(runner::plan(&workspace, "", Some(&csv)).is_err());
    let mut other = workspace.requests[0].clone();
    other.collection = "Other".into();
    workspace.requests.push(other);
    workspace.preferences.scopes.insert(
        "Shop/".into(),
        "id=valid\nname=one\nitem,label=two\ntoken=private\n+formula=bad\nonly=shop".into(),
    );
    workspace.preferences.scopes.insert(
        "Other/".into(),
        "id=other\nitem,label=two\nname=one\ntoken=private\n+formula=bad".into(),
    );
    assert_eq!(
        runner::csv_template(&workspace, &[0, 1]).unwrap(),
        "name,\"item,label\"\r\n"
    );
}

#[test]
#[ignore = "requires Windows AppContainer and bundled Grafana k6"]
fn runner_csv_runs_each_requests_tests_for_every_row() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let mut workspace = Workspace::default();
    workspace.requests.clear();
    for name in ["Users", "Orders"] {
        let mut request = saved(name, format!("http://{addr}/{name}/{{{{userId}}}}"));
        request.collection = "Shop".into();
        request.test_script = format!(
            r#"
          pm.test("{name} status", () => pm.response.to.have.status(200));
          pm.test("{name} ID", () => pm.expect(pm.response.text()).to.equal(pm.iterationData.get("userId")));
          pm.test("Row data", () => assert.equal(env.get("label"), "a,b"));
        "#
        );
        workspace.requests.push(request);
    }
    workspace
        .preferences
        .scopes
        .insert("Shop/".into(), "userId=old\nlabel=original".into());
    let csv = runner::Csv::parse(
        "data.csv".into(),
        "\u{feff}userId,label\r\n101,\"a,b\"\r\n202,\"a,b\"\r\n",
    )
    .unwrap();
    let peer = thread::spawn(move || {
        for id in ["101", "202"] {
            for name in ["Users", "Orders"] {
                let mut stream = accept(&listener);
                assert!(head(&mut stream).starts_with(&format!("GET /{name}/{id} HTTP/1.1")));
                let body = if name == "Orders" && id == "202" {
                    "999"
                } else {
                    id
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n{body}"
                )
                .unwrap();
            }
        }
    });
    let result = runner::run_suite(
        workspace,
        &AtomicBool::new(false),
        "",
        &network(),
        &HashMap::new(),
        &Inputs::default(),
        true,
        Some(&csv),
    )
    .unwrap();
    peer.join().unwrap();
    assert_eq!(
        result.status, "3 passed, 1 failed, 0 skipped",
        "{}",
        result.body
    );
    assert!(result.body.contains("Row 2 · FAIL Orders"));
    assert_eq!(result.body.matches("PASS  Users status").count(), 2);
    assert_eq!(result.body.matches("PASS  Row data").count(), 4);
    assert!(result.body.contains("FAIL  Orders ID"));
    assert!(!result.body.contains("999"));
}

#[test]
#[ignore = "requires Windows AppContainer and bundled Grafana k6"]
fn runner_appcontainer_runs_imported_assertions_and_rejects_mutation_and_network() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = AtomicBool::new(false);
    let postman = serde_json::json!({
        "info": {"name": "Runner import fixture"},
        "item": [{
            "name": "Suite",
            "request": {"method": "GET", "url": format!("http://{addr}/suite")},
            "event": [{"listen": "test", "script": {"exec": [
                r#"pm.test("imported fixture assertion", () => pm.expect(pm.environment.get("value")).to.equal("original"));"#
            ]}}]
        }]
    });
    let mut requests = crate::transfer::import(&cancel, &postman.to_string()).unwrap();
    assert_eq!(requests.len(), 1);
    let imported = requests.pop().unwrap();
    assert_eq!(imported.imported_scripts.len(), 1);
    let script = imported.imported_scripts[0].clone();
    let workspace = Workspace {
        requests: vec![imported],
        environment: "value=original".into(),
        ..Default::default()
    };
    let run = runner::run_script(&workspace, false, &script.1, &cancel).unwrap();
    assert_eq!(run.status, "Script complete · 1 assertion");
    assert!(run.body.contains("imported fixture assertion"));

    for (source, capability) in [
        (
            r#"await pm.sendRequest("Suite");"#,
            "script network requests",
        ),
        (
            r#"pm.environment.set("value", "changed");"#,
            "environment mutation",
        ),
    ] {
        let error = runner::run_script(&workspace, false, source, &cancel).unwrap_err();
        assert!(error.contains(capability), "{error}");
    }
    assert_eq!(workspace.environment, "value=original");
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener
            .accept()
            .expect_err("unexpected script send")
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    let profile = tempfile::NamedTempFile::new().unwrap();
    serde_json::to_writer_pretty(profile.as_file(), &workspace).unwrap();
    let saved_profile = std::fs::read(profile.path()).unwrap();
    assert!(!String::from_utf8_lossy(&saved_profile).contains("imported fixture assertion"));
    let reopened: Workspace = serde_json::from_slice(&saved_profile).unwrap();
    assert_eq!(reopened.requests[0].id, workspace.requests[0].id);
    assert!(reopened.requests[0].imported_scripts.is_empty());

    check_appcontainer_admission();
    let peak = crate::sandbox::PEAK_JOB_MEMORY.load(Ordering::Relaxed);
    assert!(
        (1..=128 * 1024 * 1024).contains(&peak),
        "Peak job memory: {peak}"
    );

    let error = runner::run_script(
        &workspace,
        false,
        r#"const live = [];
           for (let i = 0; i < 24; i++) {
               live.push(new Uint8Array(8 * 1024 * 1024).fill(i + 1));
           }
           assert.equal(live[23][0], 24);"#,
        &cancel,
    )
    .unwrap_err();
    assert!(!crate::sandbox::busy(), "{error}");
    let restarted = runner::run_script(&workspace, false, "assert(true);", &cancel).unwrap();
    assert_eq!(restarted.status, "Script complete · 1 assertion");
}

fn check_appcontainer_admission() {
    const CANCELLED: &str = "Fixture cancelled";
    let cancel = AtomicBool::new(false);
    let check = || {
        if cancel.load(Ordering::Relaxed) {
            Err(CANCELLED.into())
        } else {
            Ok(())
        }
    };
    thread::scope(|scope| {
        let (ready, entered) = mpsc::channel();
        let mut workers = Vec::new();
        for owner in ["fixture-a", "fixture-b", "fixture-c", "fixture-d"] {
            let ready = ready.clone();
            let check = &check;
            workers.push(scope.spawn(move || {
                let polls = std::cell::Cell::new(0);
                crate::sandbox::execute(
                    serde_json::json!({
                        "activeRequestId": owner,
                        "script": "await sleep(5000); assert(true);",
                        "environment": {},
                    }),
                    &|| {
                        polls.set(polls.get() + 1);
                        if polls.get() == 2 {
                            ready.send(owner).unwrap();
                        }
                        check()
                    },
                )
            }));
        }
        let mut owners = (0..4)
            .map(|_| entered.recv_timeout(Duration::from_secs(10)).unwrap())
            .collect::<Vec<_>>();
        owners.sort_unstable();
        assert_eq!(owners, ["fixture-a", "fixture-b", "fixture-c", "fixture-d"]);
        let fifth = serde_json::json!({
            "activeRequestId": "fixture-e",
            "script": "assert(true);",
            "environment": {},
        });
        assert_eq!(
            crate::sandbox::execute(fifth.clone(), &check).unwrap_err(),
            "Four sandboxed runners are active or still cleaning up"
        );
        let cancelled_at = Instant::now();
        cancel.store(true, Ordering::Relaxed);
        for worker in workers {
            assert_eq!(worker.join().unwrap().unwrap_err(), CANCELLED);
        }
        assert!(!crate::sandbox::busy());
        assert!(cancelled_at.elapsed() < Duration::from_secs(5));
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(
            crate::sandbox::execute(fifth, &check).unwrap()["assertions"],
            1
        );
    });
}

#[test]
#[ignore = "requires bundled Grafana k6"]
fn performance_sends_signed_multipart_and_binary_uploads() {
    const KEY: &str = "performance-upload-key";
    let file = tempfile::tempdir().unwrap();
    let path = file.path().join("fixture.bin");
    let bytes = b"file\0\xff\r\nbytes";
    std::fs::write(&path, bytes).unwrap();
    let cancel = AtomicBool::new(false);
    let selected = crate::files::read_import(&path, true, &cancel).unwrap();
    let (mut multipart, peer) =
        super::peer(vec![reply("204 No Content", "X-Uploaded: yes\r\n", b""); 2]);
    multipart.name = "Multipart upload".into();
    multipart.test_script =
        "pm.test('Uploaded',()=>pm.response.to.have.header('X-Uploaded','yes'));".into();
    multipart.method = "POST".into();
    multipart.body_mode = "multipart".into();
    multipart.body = crate::files::append_part("tag=picked", &path, selected.clone()).unwrap();
    let mut binary = saved("Binary upload", format!("{}/binary", multipart.url));
    binary.collection = multipart.collection.clone();
    binary.method = "PUT".into();
    binary.body_mode = "binary".into();
    binary.body = selected;
    let signing = [&multipart, &binary]
        .into_iter()
        .map(|request| {
            (
                request.id.clone(),
                format!("scheme=api_key\nin=header\nname=X-Fixture-Key\nvalue={KEY}"),
            )
        })
        .collect();
    let workspace = Workspace {
        requests: vec![multipart, binary],
        ..Default::default()
    };
    let completed = Arc::new(AtomicUsize::new(0));
    let result = crate::k6::execute(
        &workspace,
        r#"order=["Multipart upload","Binary upload"]"#,
        None,
        1,
        &network(),
        &signing,
        &Inputs::default(),
        &cancel,
        &completed,
    )
    .unwrap();
    let wires = peer.join().unwrap();
    let [multipart, binary] = wires.as_slice() else {
        panic!("expected two uploads");
    };
    assert!(multipart.head.starts_with("POST /start HTTP/1.1\r\n"));
    let boundary = multipart
        .header("content-type")
        .unwrap()
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let end = format!("\r\n--{boundary}--\r\n");
    let payload = multipart.body.strip_suffix(end.as_bytes()).unwrap();
    assert!(payload.ends_with(bytes));
    let part_headers = std::str::from_utf8(&payload[..payload.len() - bytes.len()]).unwrap();
    assert!(part_headers.contains("\r\n\r\npicked\r\n"));
    assert!(part_headers.contains("filename=\"fixture.bin\""));
    assert!(part_headers.ends_with("\r\n\r\n"));
    assert!(binary.head.starts_with("PUT /start/binary HTTP/1.1\r\n"));
    assert_eq!(binary.body, bytes);
    for wire in wires {
        assert_eq!(wire.header("x-fixture-key"), Some(KEY));
    }
    assert_eq!(
        result.status, "2 passed, 0 failed, 0 skipped",
        "{}",
        result.body
    );
    assert_eq!(completed.load(Ordering::Relaxed), 2);
    assert!(!result.body.contains(KEY));
    assert!(result.body.contains("Uploaded — 1 passed, 0 failed"));
}

#[test]
#[ignore = "requires bundled Grafana k6"]
fn performance_checks_each_csv_response_in_its_own_assertion_context() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let mut primary = saved("Primary", format!("http://{addr}/main/{{{{row}}}}"));
    primary.test_script = r#"
        pm.test("Response matches CSV", () => {
            pm.response.to.have.status(200);
            pm.expect(pm.response.text()).to.equal(pm.iterationData.get("row"));
            pm.expect(pm.variables.get("row")).to.equal(pm.iterationData.get("row"));
        });
    "#
    .into();
    let mut workspace = Workspace {
        requests: vec![primary],
        ..Default::default()
    };
    workspace
        .preferences
        .scopes
        .insert("Default/".into(), "row=default".into());
    let csv = runner::Csv::parse("data.csv".into(), "row\none\ntwo").unwrap();
    let peer_listener = listener.try_clone().unwrap();
    let peer = thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..2 {
            let mut socket = accept(&peer_listener);
            let wire = read_request(&socket);
            let line = wire.head.lines().next().unwrap();
            let body = match line {
                "GET /main/one HTTP/1.1" => "one",
                "GET /main/two HTTP/1.1" => "two",
                _ => panic!("unexpected Performance request: {line}"),
            };
            seen.push(line.to_owned());
            socket
                .write_all(&reply("200 OK", "", body.as_bytes()))
                .unwrap();
        }
        seen.sort_unstable();
        seen
    });
    let completed = Arc::new(AtomicUsize::new(0));
    let report = crate::k6::execute(
        &workspace,
        "request=Primary",
        Some(&csv),
        1,
        &network(),
        &HashMap::new(),
        &Inputs::default(),
        &AtomicBool::new(false),
        &completed,
    )
    .unwrap();
    assert_eq!(
        peer.join().unwrap(),
        ["GET /main/one HTTP/1.1", "GET /main/two HTTP/1.1",]
    );
    listener.set_nonblocking(true).unwrap();
    let error = listener
        .accept()
        .expect_err("unexpected additional request");
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(completed.load(Ordering::Relaxed), 2);
    assert_eq!(
        report.status, "2 passed, 0 failed, 0 skipped",
        "{}",
        report.body
    );
    assert!(
        report
            .body
            .contains("Response matches CSV — 2 passed, 0 failed")
    );
}

fn output_chain_workspace(addr: std::net::SocketAddr) -> Workspace {
    let mut login = saved("Login", format!("http://{addr}/login/{{{{row}}}}"));
    login.outputs = "token = $.items[0].id\nkey = header:X-Key\ncode = status".into();
    let mut consume = saved(
        "Consume",
        format!("http://{addr}/consume/{{{{row}}}}/{{{{token}}}}"),
    );
    consume.headers =
        "Authorization: Bearer {{token}}\nX-Chained-Key: {{key}}\nX-Login-Status: {{code}}".into();
    let mut workspace = Workspace {
        requests: vec![login, consume],
        ..Default::default()
    };
    workspace.preferences.scopes.insert(
        format!("{}/", workspace.requests[0].collection),
        "row=default".into(),
    );
    workspace
}

#[test]
#[ignore = "requires Windows AppContainer and bundled Grafana k6"]
fn runner_retries_only_failed_rows_and_their_shared_fresh_prerequisites() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let mut login = saved("Login", format!("http://{addr}/login/{{{{row}}}}"));
    login.outputs = "token = header:X-Token".into();
    let mut exchange = saved("Exchange", format!("http://{addr}/exchange/{{{{token}}}}"));
    exchange.outputs = "ticket = header:X-Token".into();
    let mut unrelated = saved("Unrelated", format!("http://{addr}/side-effect"));
    unrelated.method = "POST".into();
    let scope = format!("{}/", login.collection);
    let mut workspace = Workspace {
        history: vec![crate::model::History {
            deferred: Some((usize::MAX, usize::MAX)),
            request: exchange.clone(),
            ..Default::default()
        }],
        requests: vec![
            login,
            unrelated,
            exchange,
            saved("First", format!("http://{addr}/first/{{{{alias}}}}")),
            saved("Second", format!("http://{addr}/second/{{{{ticket}}}}")),
        ],
        ..Default::default()
    };
    workspace
        .preferences
        .scopes
        .insert(scope, "row=default\nalias={{ticket}}".into());
    let csv = runner::Csv::parse("chain.csv".into(), "row\none\ntwo").unwrap();
    let settings = "iterations=2";
    let network = network();
    let signing = HashMap::new();
    let inputs = Inputs::default();
    let cancel = AtomicBool::new(false);
    let original = runner::Tracking::default();
    let peer_listener = listener.try_clone().unwrap();
    let peer = thread::spawn(move || {
        for cycle in 0..=5 {
            let retry = cycle >= 4;
            let row = if cycle % 2 == 0 && !retry {
                "one"
            } else {
                "two"
            };
            let token = format!("token-{cycle}");
            let ticket = format!("ticket-{cycle}");
            let check = |line: &str, status, headers: &str| {
                let mut socket = accept(&peer_listener);
                assert_eq!(read_request(&socket).head.lines().next(), Some(line));
                socket.write_all(&reply(status, headers, b"")).unwrap();
            };
            check(
                &format!("GET /login/{row} HTTP/1.1"),
                "200 OK",
                &format!("X-Token: {token}\r\n"),
            );
            if !retry {
                check("POST /side-effect HTTP/1.1", "200 OK", "");
            }
            check(
                &format!("GET /exchange/{token} HTTP/1.1"),
                "200 OK",
                &format!("X-Token: {ticket}\r\n"),
            );
            let status = if cycle == 3 { "500 Failed" } else { "200 OK" };
            if cycle < 5 {
                for request in ["first", "second"] {
                    check(&format!("GET /{request}/{ticket} HTTP/1.1"), status, "");
                }
            } else {
                check(&format!("GET /fixed/{ticket} HTTP/1.1"), status, "");
            }
        }
    });
    let run = |data, tracking| {
        runner::run_tracked(
            data,
            &cancel,
            settings,
            &network,
            &signing,
            &inputs,
            false,
            Some(&csv),
            tracking,
        )
    };
    let report = run(workspace.clone(), &original).unwrap();
    assert_eq!(report.status, "18 passed, 2 failed, 0 skipped");
    let source = runner::retry_source(
        &workspace,
        settings,
        Some(&csv),
        &network,
        &signing,
        &inputs,
    )
    .unwrap();
    let selection = runner::Retry::failed(&original.progress.lock().unwrap(), source).unwrap();
    assert_eq!(selection.failed, [18, 19]);
    assert_eq!(selection.steps, [15, 17, 18, 19]);
    let retry = runner::Tracking {
        only: Some(selection),
        ..Default::default()
    };
    let mut changed = workspace.clone();
    changed.requests[2].outputs = "ticket = status".into();
    assert!(run(changed, &retry).unwrap_err().contains("changed"));
    assert_eq!(
        run(workspace.clone(), &retry).unwrap().status,
        "4 passed, 0 failed, 0 skipped"
    );
    let mut fixed = workspace;
    fixed.requests[4].url = format!("http://{addr}/fixed/{{{{ticket}}}}");
    let fixed_source =
        runner::retry_source(&fixed, settings, Some(&csv), &network, &signing, &inputs).unwrap();
    let selection = {
        let progress = original.progress.lock().unwrap();
        assert!(runner::Retry::failed_step(&progress, fixed_source, 17).is_err());
        runner::Retry::failed_step(&progress, fixed_source, 19).unwrap()
    };
    assert_eq!(selection.failed, [19]);
    assert_eq!(selection.steps, [15, 17, 19]);
    assert_eq!(
        run(
            fixed,
            &runner::Tracking {
                only: Some(selection),
                ..Default::default()
            },
        )
        .unwrap()
        .status,
        "3 passed, 0 failed, 0 skipped"
    );
    peer.join().unwrap();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
#[ignore = "requires Windows AppContainer and bundled Grafana k6"]
fn runner_output_chain_isolated_by_csv_row_iteration_and_virtual_user() {
    let csv = runner::Csv::parse("chain.csv".into(), "row\none\ntwo").unwrap();
    let settings = "order=[\"Login\",\"Consume\"]\niterations=2";
    for vus in [1, 2] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let workspace = output_chain_workspace(listener.local_addr().unwrap());
        let peer_listener = listener.try_clone().unwrap();
        let cycles = 4 * vus;
        let peer = thread::spawn(move || {
            let mut pending = HashMap::new();
            let mut login_rows = Vec::new();
            let codes = [200, 201, 202, 203, 206, 207, 208, 226];
            for _ in 0..2 * cycles {
                let mut socket = accept(&peer_listener);
                let wire = read_request(&socket);
                let line = wire.head.lines().next().unwrap();
                let path = line
                    .strip_prefix("GET ")
                    .unwrap()
                    .strip_suffix(" HTTP/1.1")
                    .unwrap();
                let response = if let Some(row) = path.strip_prefix("/login/") {
                    assert!(matches!(row, "one" | "two"), "{line}");
                    let sequence = login_rows.len();
                    let code = codes[sequence];
                    login_rows.push(row.to_owned());
                    let token = format!("chain-secret-token-{sequence}");
                    let key = format!("chain-secret-key-{sequence}");
                    let body = format!("{{\"items\":[{{\"id\":\"{token}\"}}]}}");
                    assert!(
                        pending
                            .insert(token, (row.to_owned(), key.clone(), code))
                            .is_none()
                    );
                    reply(
                        &format!("{code} Login"),
                        &format!("Content-Type: application/json\r\nX-Key: {key}\r\n"),
                        body.as_bytes(),
                    )
                } else {
                    let (row, token) = path
                        .strip_prefix("/consume/")
                        .unwrap()
                        .split_once('/')
                        .unwrap();
                    let (expected_row, key, code) = pending
                        .remove(token)
                        .expect("each captured token must be consumed exactly once");
                    assert_eq!(row, expected_row);
                    assert_eq!(
                        wire.header("authorization"),
                        Some(format!("Bearer {token}").as_str())
                    );
                    assert_eq!(wire.header("x-chained-key"), Some(key.as_str()));
                    assert_eq!(
                        wire.header("x-login-status"),
                        Some(code.to_string().as_str())
                    );
                    reply("200 OK", "", b"")
                };
                socket.write_all(&response).unwrap();
            }
            assert!(pending.is_empty());
            login_rows.sort_unstable();
            assert_eq!(
                login_rows,
                [vec!["one"; 2 * vus], vec!["two"; 2 * vus]].concat()
            );
        });
        let cancel = AtomicBool::new(false);
        let completed = Arc::new(AtomicUsize::new(0));
        let report = if vus == 1 {
            runner::run_suite(
                workspace,
                &cancel,
                settings,
                &network(),
                &HashMap::new(),
                &Inputs::default(),
                false,
                Some(&csv),
            )
        } else {
            crate::k6::execute(
                &workspace,
                settings,
                Some(&csv),
                vus,
                &network(),
                &HashMap::new(),
                &Inputs::default(),
                &cancel,
                &completed,
            )
        }
        .unwrap();
        peer.join().unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(
            report.status,
            format!("{} passed, 0 failed, 0 skipped", 2 * cycles),
            "{}",
            report.body
        );
        assert!(!report.body.contains("chain-secret-token-"));
        assert!(!report.body.contains("chain-secret-key-"));
    }
}

#[test]
#[ignore = "requires Windows AppContainer and bundled Grafana k6"]
fn runner_functional_missing_output_fails_before_sending_dependent_request() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let workspace = output_chain_workspace(listener.local_addr().unwrap());
    let csv = runner::Csv::parse("chain.csv".into(), "row\none").unwrap();
    let peer_listener = listener.try_clone().unwrap();
    let peer = thread::spawn(move || {
        let mut socket = accept(&peer_listener);
        assert_eq!(
            read_request(&socket).head.lines().next(),
            Some("GET /login/one HTTP/1.1")
        );
        socket
            .write_all(&reply(
                "200 OK",
                "Content-Type: application/json\r\nX-Key: chain-secret-key-missing\r\n",
                br#"{"items":[]}"#,
            ))
            .unwrap();
        peer_listener.set_nonblocking(true).unwrap();
        if let Ok((stream, _)) = peer_listener.accept() {
            panic!(
                "unexpected dependent request: {}",
                read_request(&stream).head
            );
        }
    });
    let report = runner::run_suite(
        workspace,
        &AtomicBool::new(false),
        r#"order=["Login","Consume"]"#,
        &network(),
        &HashMap::new(),
        &Inputs::default(),
        true,
        Some(&csv),
    )
    .unwrap();
    peer.join().unwrap();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(report.status, "Stopped");
    assert!(
        report.body.contains("1 failed") && report.body.contains("output unavailable"),
        "{}",
        report.body
    );
    assert!(!report.body.contains("PASS Consume"));
    assert!(!report.body.contains("chain-secret-key-missing"));
}

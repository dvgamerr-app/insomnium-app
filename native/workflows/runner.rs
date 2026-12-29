use std::{
    collections::HashMap,
    io::{Read, Write},
    net::TcpListener,
    sync::{
        atomic::{AtomicBool, Ordering},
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
fn runner_suite_sends_selected_requests_in_explicit_order_and_reports_each_status() {
    const SIGNED: &str = "suite-fixture-signed";
    const MANUAL: &str = "suite-fixture-manual";
    const OVERRIDDEN: &str = "suite-fixture-ignored";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let first = saved("First", format!("http://{addr}/first"));
    let mut second = saved("Second", format!("http://{addr}/second"));
    second.headers = format!("Authorization: Bearer {MANUAL}");
    let signing = HashMap::from([
        (first.id.clone(), format!("scheme=bearer\ntoken={SIGNED}")),
        (
            second.id.clone(),
            format!("scheme=bearer\ntoken={OVERRIDDEN}"),
        ),
    ]);
    let workspace = Workspace {
        requests: vec![
            first,
            second,
            saved("Never", format!("http://{addr}/unselected")),
        ],
        ..Default::default()
    };
    let peer = thread::spawn(move || {
        for (path, status, token) in [
            ("/second", "503 Service Unavailable", MANUAL),
            ("/first", "200 OK", SIGNED),
            ("/second", "503 Service Unavailable", MANUAL),
            ("/first", "200 OK", SIGNED),
        ] {
            let mut socket = accept(&listener);
            let request = head(&mut socket);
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
    let report = runner::run_suite(
        workspace,
        &AtomicBool::new(false),
        "order=[\"Second\",\"First\"]\niterations=2\nstatus=200",
        &network(),
        &signing,
        &Inputs::default(),
        None,
    )
    .unwrap();
    peer.join().unwrap();
    assert_eq!(report.status, "2 passed, 2 failed, 0 skipped");
    for token in [SIGNED, MANUAL, OVERRIDDEN] {
        assert!(!report.body.contains(token));
    }
    let steps: Vec<_> = report.body.lines().collect();
    assert_eq!(steps.len(), 4);
    for (row, expected) in
        steps
            .iter()
            .zip(["FAIL Second", "PASS First", "FAIL Second", "PASS First"])
    {
        assert!(row.starts_with(expected), "{row}");
    }
    assert!(steps[3].ends_with("step 4 · iteration 2"));
}

#[test]
#[ignore = "requires Windows AppContainer and Bun 1.4.4 on PATH"]
fn runner_appcontainer_brokers_callbacks_without_overlay_replay_and_drains_cancel() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let mut callback = saved("Callback", format!("http://{addr}/callback"));
    callback.headers = "X-Overlay: {{ value }}".into();
    let cancel = AtomicBool::new(false);
    let postman = serde_json::json!({
        "info": {"name": "Runner import fixture"},
        "item": [{
            "name": "Suite",
            "request": {"method": "GET", "url": format!("http://{addr}/suite")},
            "event": [{"listen": "test", "script": {"exec": [
                r#"env.set("value", "isolated");"#,
                r#"const result = await sendRequest("Callback");"#,
                r#"pm.test("imported fixture assertion", () => assert.equal(result.body, "ok"));"#
            ]}}]
        }]
    });
    let mut imported = crate::transfer::import(&cancel, &postman.to_string()).unwrap();
    assert_eq!(imported.len(), 1);
    let imported_request = imported.pop().unwrap();
    assert_eq!(imported_request.imported_scripts.len(), 1);
    let imported_script = imported_request.imported_scripts[0].clone();
    let workspace = Workspace {
        requests: vec![
            callback,
            saved("Held", format!("http://{addr}/held")),
            saved("CPU checkpoint", format!("http://{addr}/cpu")),
            imported_request,
        ],
        environment: "value=original".into(),
        ..Default::default()
    };
    let (reached, hold) = mpsc::channel();
    let (spinning, checkpoint) = mpsc::channel();
    let (start_cpu, await_cpu) = mpsc::channel();
    let signing = HashMap::new();
    let net = network();
    thread::scope(|scope| {
        let peer = scope.spawn(move || {
            let mut socket = accept(&listener);
            assert!(head(&mut socket).starts_with("GET /suite HTTP/1.1\r\n"));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            drop(socket);
            for _ in 0..11 {
                let mut socket = accept(&listener);
                let sent = head(&mut socket).to_ascii_lowercase();
                assert!(sent.starts_with("get /callback http/1.1\r\n"));
                assert!(sent.contains("\r\nx-overlay: isolated\r\n"), "{sent}");
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .unwrap();
            }
            let mut socket = accept(&listener);
            assert!(head(&mut socket).starts_with("GET /suite HTTP/1.1\r\n"));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            drop(socket);
            let mut socket = accept(&listener);
            assert!(head(&mut socket).starts_with("GET /held HTTP/1.1\r\n"));
            reached.send(()).unwrap();
            assert_eq!(socket.read(&mut [0]).unwrap(), 0);
            await_cpu.recv_timeout(Duration::from_secs(10)).unwrap();
            let mut socket = accept(&listener);
            assert!(head(&mut socket).starts_with("GET /cpu HTTP/1.1\r\n"));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            spinning.send(()).unwrap();
        });
        let order = serde_json::to_string(&["Suite"; 10]).unwrap();
        let report = runner::run_suite(
            workspace.clone(),
            &cancel,
            &format!("order={order}\niterations=100"),
            &net,
            &signing,
            &Inputs::default(),
            Some((r#"await sendRequest("Held");"#, true)),
        )
        .unwrap();
        assert_eq!(report.status, "Stopped");
        assert!(report.body.contains("Suite callback send budget exhausted"));
        assert!(
            report
                .body
                .contains("0 passed, 1 failed, 0 skipped, 999 unfinished")
        );

        let imported_run = runner::run_script(
            &Workspace {
                selected: 3,
                ..workspace.clone()
            },
            false,
            &imported_script.1,
            &cancel,
            &net,
            &signing,
        )
        .unwrap();
        assert_eq!(
            imported_run.status,
            "Script complete · 1 assertions · 1 sends"
        );
        assert!(imported_run.body.contains("imported fixture assertion"));

        let error = runner::run_script(
            &workspace,
            false,
            r#"env.set("value", "isolated");
               for (let n = 0; n < 10; n++) {
                   const result = await sendRequest("Callback");
                   assert.equal(result.body, "ok");
               }
               await sendRequest("Callback");"#,
            &cancel,
            &net,
            &signing,
        )
        .unwrap_err();
        assert_eq!(error, "Invalid runner request or send limit exceeded");
        let profile = tempfile::NamedTempFile::new().unwrap();
        serde_json::to_writer_pretty(profile.as_file(), &workspace).unwrap();
        let saved_profile = std::fs::read(profile.path()).unwrap();
        assert!(!String::from_utf8_lossy(&saved_profile).contains("imported fixture assertion"));
        let reopened: Workspace = serde_json::from_slice(&saved_profile).unwrap();
        assert_eq!(reopened.requests[3].id, workspace.requests[3].id);
        assert!(reopened.requests[3].imported_scripts.is_empty());
        let report = runner::run_suite(
            reopened.clone(),
            &cancel,
            "request=Suite",
            &net,
            &signing,
            &Inputs::default(),
            None,
        )
        .unwrap();
        assert_eq!(report.status, "1 passed, 0 failed, 0 skipped");
        let timer_probe = runner::run_script(
            &reopened,
            false,
            r#"setTimeout(() => assert.equal(env.get("value"), "original"), 1);"#,
            &cancel,
            &net,
            &signing,
        )
        .unwrap();
        assert_eq!(
            timer_probe.status,
            "Script complete · 1 assertions · 0 sends"
        );
        let workspace_ref = &workspace;
        let cancel_ref = &cancel;
        let pending = scope.spawn(|| {
            runner::run_script(
                workspace_ref,
                false,
                r#"setTimeout(() => { throw new Error("Pending timer was not cancelled"); }, 5000);
                   await sendRequest("Held");"#,
                cancel_ref,
                &net,
                &signing,
            )
        });
        hold.recv_timeout(Duration::from_secs(10)).unwrap();
        let error = runner::run_script(&workspace, false, "assert(true);", &cancel, &net, &signing)
            .unwrap_err();
        assert!(
            error.contains("already active or still cleaning up"),
            "{error}"
        );
        let cancel_started = Instant::now();
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(
            pending.join().unwrap().unwrap_err(),
            "Collection run canceled"
        );
        assert!(workspace.history.is_empty());
        assert!(!crate::sandbox::busy());
        assert!(cancel_started.elapsed() < Duration::from_secs(5));

        cancel.store(false, Ordering::Relaxed);
        let (finished, result) = mpsc::channel();
        start_cpu.send(()).unwrap();
        let (workspace_ref, cancel_ref, net_ref, signing_ref) =
            (&workspace, &cancel, &net, &signing);
        scope.spawn(move || {
            let outcome = runner::run_script(
                workspace_ref,
                false,
                // The first iteration gives the host an observable checkpoint inside the loop.
                r#"let first = true; for (;;) { if (first) { first = false; void sendRequest("CPU checkpoint"); } }"#,
                cancel_ref,
                net_ref,
                signing_ref,
            );
            finished.send(outcome).unwrap();
        });
        let reached = checkpoint.recv_timeout(Duration::from_secs(10));
        let cancel_started = Instant::now();
        cancel.store(true, Ordering::Relaxed);
        reached.expect("Runner never reached the CPU-loop checkpoint");
        assert_eq!(
            result
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .unwrap_err(),
            "Collection run canceled"
        );
        peer.join().unwrap();
        assert!(!crate::sandbox::busy());
        assert!(cancel_started.elapsed() < Duration::from_secs(5));

        let restarted = runner::run_script(
            &workspace,
            false,
            r#"assert.equal(env.get("value"), "original");"#,
            &AtomicBool::new(false),
            &net,
            &signing,
        )
        .unwrap();
        assert_eq!(restarted.status, "Script complete · 1 assertions · 0 sends");
        assert!(!crate::sandbox::busy());
    });
    check_appcontainer_admission();
    let peak = crate::sandbox::PEAK_JOB_MEMORY.load(Ordering::Relaxed);
    assert!(
        (1..=128 * 1024 * 1024).contains(&peak),
        "Peak job memory: {peak}"
    );
    eprintln!("Peak memory of the largest Runner job: {peak} bytes");

    crate::sandbox::PEAK_JOB_MEMORY.store(0, Ordering::Relaxed);
    let memory_error = runner::run_script(
        &workspace,
        false,
        r#"const live = [];
           for (let i = 0; i < 24; i++) {
               live.push(new Uint8Array(8 * 1024 * 1024).fill(i + 1));
           }
           assert.equal(live[23][0], 24);"#,
        &AtomicBool::new(false),
        &net,
        &signing,
    )
    .unwrap_err();
    let peak = crate::sandbox::PEAK_JOB_MEMORY.load(Ordering::Relaxed);
    assert!(
        (112 * 1024 * 1024..=128 * 1024 * 1024).contains(&peak),
        "Expected job memory to approach its limit, measured {peak}: {memory_error}"
    );
    eprintln!("Runner allocation probe stopped at {peak} bytes: {memory_error}");
    assert!(!crate::sandbox::busy());
    let restarted = runner::run_script(
        &workspace,
        false,
        "assert(true);",
        &AtomicBool::new(false),
        &net,
        &signing,
    )
    .unwrap();
    assert_eq!(restarted.status, "Script complete · 1 assertions · 0 sends");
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
            let (release, gate) = mpsc::channel();
            let check = &check;
            let worker = scope.spawn(move || {
                crate::sandbox::execute(
                    serde_json::json!({
                        "activeRequestId": owner,
                        "script": "await sendRequest('checkpoint');",
                        "environment": {},
                    }),
                    check,
                    &mut |frame| {
                        assert_eq!(frame["request"], "checkpoint");
                        ready.send(owner).unwrap();
                        gate.recv_timeout(Duration::from_secs(10)).unwrap();
                        Err(CANCELLED.into())
                    },
                )
            });
            workers.push((release, worker));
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
        let mut broker = |_| panic!("This script has no brokered requests");
        assert_eq!(
            crate::sandbox::execute(fifth.clone(), &check, &mut broker).unwrap_err(),
            "Four sandboxed runners are active or still cleaning up"
        );
        let cancelled_at = Instant::now();
        cancel.store(true, Ordering::Relaxed);
        for (release, _) in &workers {
            release.send(()).unwrap();
        }
        for (_, worker) in workers {
            assert_eq!(worker.join().unwrap().unwrap_err(), CANCELLED);
        }
        assert!(!crate::sandbox::busy());
        assert!(cancelled_at.elapsed() < Duration::from_secs(5));
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(
            crate::sandbox::execute(fifth, &check, &mut broker).unwrap()["assertions"],
            1
        );
    });
}

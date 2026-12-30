#[path = "k6_functional.rs"]
mod functional;
pub(crate) use functional::Functional;
#[path = "k6_transport.rs"]
mod transport;

use crate::{
    http,
    model::{Inputs, Request, Response, Workspace},
    runner::{self, Csv},
};
use reqwest::{
    Method,
    header::{HeaderName, HeaderValue},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const MAX_SCRIPT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_VUS: usize = 100;
const MAX_SENDS: usize = 1_000_000;
const RUN_LIMIT: Duration = Duration::from_secs(610);
const SUMMARY: &str = "summary.json";
const SCRIPT_START: &str = r#"import http from 'k6/http';
import exec from 'k6/execution';
import { check } from 'k6';

const plan = JSON.parse("#;
const SCRIPT_END: &str = r#");
const expected = plan.expected === null ? { min: 200, max: 299 } : plan.expected;
http.setResponseCallback(http.expectedStatuses(expected));

export const options = {
  scenarios: {
    performance: {
      executor: 'per-vu-iterations',
      vus: plan.vus,
      iterations: plan.iterations / plan.vus,
      maxDuration: '10m',
      gracefulStop: '0s',
    },
  },
  discardResponseBodies: true,
  maxRedirects: 0,
  summaryTrendStats: ['avg', 'med', 'p(95)'],
  systemTags: ['check', 'expected_response'],
};

export default function () {
  const row = exec.vu.iterationInScenario % plan.rows.length;
  const batch = plan.rows[row];
  for (let i = 0; i < batch.length; i++) {
    const request = batch[i];
    const response = http.request(request.method, request.url, request.body, {
      headers: plan.chained ? {'X-Runner-User': String(__VU)} : request.headers,
      responseType: request.test ? 'text' : 'none',
      jar: new http.CookieJar(),
      redirects: 0,
      timeout: request.native ? '65s' : '10s',
    });
    const passed = check(response, {
      [request.check]: (r) => plan.expected === null
        ? r.status >= 200 && r.status < 300
        : r.status === plan.expected,
    });
    if (__ENV.INSOMNIUM_K6_SUMMARY === '1') {
      if (!request.test) {
        console.log('INSOMNIUM_SEND');
      } else if (request.native) {
        console.log('INSOMNIUM_TEST ' + JSON.stringify({row, i, passed, recorded:{}, id: response.headers['X-Insomnium-Id']}));
      } else {
        const headers = Object.entries(response.headers || {}).map(([k,v]) => k + ': ' + v).join('\n');
        const body = response.body || '';
        const recorded = response.status && body.length + headers.length <= 524288
          ? {status:String(response.status) + ' ' + (response.status_text || '').replace(/^\d+\s*/, ''), headers, body,
             elapsed_ms: Math.round(response.timings.duration)} : {};
        console.log('INSOMNIUM_TEST ' + JSON.stringify({row, i, passed, recorded}));
      }
    }
  }
}

export function handleSummary(data) {
  if (__ENV.INSOMNIUM_K6_SUMMARY === '1') {
    return { 'summary.json': JSON.stringify({
      checks: data.results.checks.results,
      metrics: Object.fromEntries(data.results.metrics.map((metric) => [metric.name, metric.values])),
      duration: data.config.duration,
    }) };
  }
  return { stdout: JSON.stringify(data, null, 2) + '\n' };
}
"#;

#[derive(Deserialize, Serialize)]
struct TestPlan {
    chained: bool,
    vus: usize,
    iterations: usize,
    expected: Option<u16>,
    names: Vec<String>,
    rows: Vec<Vec<Step>>,
}

#[derive(Deserialize, Serialize)]
struct Step {
    method: String,
    url: String,
    headers: BTreeMap<String, String>,
    body: Option<String>,
    check: String,
    test: bool,
    native: bool,
}

pub fn plan<'a>(
    data: &Workspace,
    settings: &'a str,
    csv: Option<&Csv>,
    vus: usize,
) -> Result<runner::Plan<'a>, String> {
    if !(1..=MAX_VUS).contains(&vus) {
        return Err(format!("Choose 1 to {MAX_VUS} virtual users."));
    }
    let mut plan = runner::data_plan(data, settings, csv)?;
    plan.iterations *= vus;
    if plan.requests.len() > MAX_SENDS / plan.iterations {
        return Err("Over 1,000,000 sends. Reduce users, repeats or CSV rows.".into());
    }
    Ok(plan)
}

pub fn execute(
    data: &Workspace,
    settings: &str,
    csv: Option<&Csv>,
    vus: usize,
    network: &http::Network,
    signing: &HashMap<String, String>,
    inputs: &Inputs,
    cancel: &AtomicBool,
    completed: &Arc<AtomicUsize>,
) -> Result<Response, String> {
    let indices = plan(data, settings, csv, vus)?.requests;
    let mut routes = transport::Routes::default();
    let js = generate_inner(
        data,
        settings,
        csv,
        vus,
        network,
        signing,
        Some(inputs),
        &mut routes,
    )?;
    let tests = Tests {
        workspace: data,
        routes: &routes,
        indices,
        csv,
    };
    routes.with_server(
        vus,
        cancel,
        transport::Context {
            data,
            inputs,
            csv,
            expected: plan(data, settings, csv, vus)?.expected.parse().ok(),
        },
        || run(Some(tests), &js, cancel, completed),
    )
}

pub fn generate(
    data: &Workspace,
    settings: &str,
    csv: Option<&Csv>,
    vus: usize,
    network: &http::Network,
    signing: &HashMap<String, String>,
    runtime: Option<&Inputs>,
) -> Result<String, String> {
    generate_inner(
        data,
        settings,
        csv,
        vus,
        network,
        signing,
        runtime,
        &mut transport::Routes::default(),
    )
}

fn generate_inner(
    data: &Workspace,
    settings: &str,
    csv: Option<&Csv>,
    vus: usize,
    network: &http::Network,
    signing: &HashMap<String, String>,
    runtime: Option<&Inputs>,
    routes: &mut transport::Routes,
) -> Result<String, String> {
    let plan = plan(data, settings, csv, vus)?;
    if plan.skipped != 0 {
        return Err("Performance needs a scope made up of HTTP and GraphQL requests".into());
    }
    let chained = plan
        .requests
        .iter()
        .any(|&i| !data.requests[i].outputs.trim().is_empty());
    if chained && runtime.is_none() {
        return Err(
            "Run request chains inside Insomnium. HTTP-only export cannot include dynamic outputs."
                .into(),
        );
    }
    let mut names = Vec::new();
    for &index in &plan.requests {
        let request = &data.requests[index];
        if request.lazy {
            return Err("Load each request before preparing a performance run".into());
        }
        if runtime.is_none() && !request.auth.trim().is_empty() {
            return Err("Auth stays in the app. Run here instead of exporting credentials.".into());
        }
        if runtime.is_none() && transport::needed(request, network, signing)? {
            return Err(
                "Signing, file attachments and custom Network settings stay in the app.".into(),
            );
        }
        if !data.active_environment(request).is_empty()
            && !data
                .preferences
                .environments
                .contains_key(&data.environment_key(request))
        {
            return Err(
                "Choose an available environment before preparing a performance run".into(),
            );
        }
        if crate::git::private_literal(&request.name) {
            return Err("Remove private material from the request name".into());
        }
        let name: String = request
            .name
            .chars()
            .take(120)
            .map(|ch| {
                if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
                    ' '
                } else {
                    ch
                }
            })
            .collect();
        names.push(name);
    }
    let mut bytes = 0;
    let mut rows = Vec::new();
    let default_inputs = Inputs::default();
    let inputs = runtime.unwrap_or(&default_inputs);
    for row in 0..csv.map_or(1, |csv| csv.rows.len()) {
        let mut overlay = csv.map(|csv| csv.values(row)).unwrap_or_default();
        let mut placeholders = HashMap::new();
        let mut steps = Vec::new();
        for (position, &index) in plan.requests.iter().enumerate() {
            let (request, private) = data
                .render_overlay(&data.requests[index], inputs, &overlay)
                .map_err(|_| format!("Could not render performance request {}", position + 1))?;
            if private && runtime.is_none() {
                return Err("Private values cannot be exported to a k6 script.".into());
            }
            let mut request = request;
            if chained || runtime.is_some() && transport::needed(&request, network, signing)? {
                if csv.is_some() {
                    let (base, _) = data
                        .render_overlay(&data.requests[index], inputs, &placeholders)
                        .map_err(|_| "Cannot verify original request destination")?;
                    if http::request_url(&base)?.origin() != http::request_url(&request)?.origin() {
                        return Err(
                            "CSV cannot change the signed or upload destination origin.".into()
                        );
                    }
                }
                let test = data.requests[index].has_tests();
                let url = routes.add(
                    request,
                    network,
                    signing,
                    plan.iterations / csv.map_or(1, |c| c.rows.len()),
                    test,
                    chained.then_some((index, row, position)),
                )?;
                for (name, _) in runner::chain::mappings(&data.requests[index].outputs)? {
                    placeholders.insert(name, "output-placeholder");
                    overlay.insert(name, "output-placeholder");
                }
                steps.push(Step {
                    native: true,
                    test,
                    method: "POST".into(),
                    url,
                    headers: BTreeMap::new(),
                    body: None,
                    check: format!("{} {}", position + 1, names[position].replace("::", "∶")),
                });
                continue;
            }
            if runtime.is_some() {
                let mut headers = Vec::new();
                let mut manual = None;
                for line in request.headers.lines() {
                    if let Some((key, value)) = line.split_once(':')
                        && key.trim().eq_ignore_ascii_case("authorization")
                    {
                        if manual.replace(value.trim().to_owned()).is_some() {
                            return Err("Use a single Authorization header.".into());
                        }
                    } else {
                        headers.push(line);
                    }
                }
                request.headers = headers.join("\n");
                if let Some(auth) = manual {
                    if auth.is_empty() {
                        return Err("Authorization header is empty.".into());
                    }
                    request.auth = auth;
                }
                if !request.auth.trim().is_empty() && !overlay.is_empty() {
                    let (base, _) = data
                        .prepare_with_inputs(&data.requests[index], inputs)
                        .map_err(|_| "Cannot verify the original Auth destination for this CSV.")?;
                    if http::request_url(&base)?.origin() != http::request_url(&request)?.origin() {
                        return Err(
                            "CSV cannot change the destination of an authenticated request.".into(),
                        );
                    }
                }
            }
            let mut step = prepare(request, position, &names[position])?;
            step.test = runtime.is_some() && data.requests[index].has_tests();
            bytes += step.url.len()
                + step.body.as_ref().map_or(0, String::len)
                + step
                    .headers
                    .iter()
                    .map(|(name, value)| name.len() + value.len())
                    .sum::<usize>();
            if bytes > MAX_SCRIPT_BYTES {
                return Err("Performance script exceeds 2 MiB".into());
            }
            steps.push(step);
        }
        rows.push(steps);
    }
    let plan = TestPlan {
        chained,
        vus,
        iterations: plan.iterations,
        expected: plan.expected.parse().ok(),
        names,
        rows,
    };
    let json = serde_json::to_string(&plan).map_err(|_| "Could not encode performance requests")?;
    let data = serde_json::to_string(&json).map_err(|_| "Could not encode performance script")?;
    if SCRIPT_START.len() + data.len() + SCRIPT_END.len() > MAX_SCRIPT_BYTES {
        return Err("Performance script exceeds 2 MiB".into());
    }
    Ok(format!("{SCRIPT_START}{data}{SCRIPT_END}"))
}

fn prepare(request: Request, position: usize, name: &str) -> Result<Step, String> {
    crate::git::validate_public_request(&request).map_err(
        |_| "Performance requires valid request rows without credentials or local paths",
    )?;
    let method = Method::from_bytes(request.method.trim().as_bytes())
        .map_err(|_| "Invalid performance request method")?;
    if method == Method::CONNECT {
        return Err("Performance does not support CONNECT requests".into());
    }
    let mut url = http::request_url(&request)?;
    let mut headers = BTreeMap::new();
    if !request.auth.trim().is_empty() {
        HeaderValue::from_str(request.auth.trim()).map_err(|_| "Invalid request authentication")?;
        headers.insert("authorization".to_owned(), request.auth.trim().to_owned());
    }
    for line in request
        .headers
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let (name, value) = line
            .split_once(':')
            .ok_or("Invalid performance request header")?;
        let name = HeaderName::from_bytes(name.trim().as_bytes())
            .map_err(|_| "Invalid performance request header name")?;
        let value = value.trim();
        HeaderValue::from_str(value).map_err(|_| "Invalid performance request header value")?;
        if matches!(
            name.as_str(),
            "host"
                | "connection"
                | "upgrade"
                | "content-length"
                | "transfer-encoding"
                | "trailer"
                | "te"
                | "expect"
                | "__proto__"
                | "constructor"
                | "prototype"
        ) || value.is_empty()
            || headers.insert(name.to_string(), value.to_owned()).is_some()
        {
            return Err("Performance requires unique, nonempty headers without routing or framing overrides".into());
        }
    }
    if request.body.len() > MAX_SCRIPT_BYTES {
        return Err("Performance request body exceeds 2 MiB".into());
    }
    let mode = http::editor_mode(&request);
    let (body, content_type) = match mode {
        "none" => (None, None),
        "json" => {
            serde_json::from_str::<Value>(&request.body)
                .map_err(|_| "Invalid JSON performance request body")?;
            (Some(request.body), Some("application/json"))
        }
        "xml" => {
            roxmltree::Document::parse_with_options(
                &request.body,
                roxmltree::ParsingOptions {
                    allow_dtd: false,
                    nodes_limit: 250_000,
                },
            )
            .map_err(|_| "Invalid XML performance request body")?;
            (Some(request.body), Some("application/xml"))
        }
        "form" => (
            Some(request.body),
            Some("application/x-www-form-urlencoded"),
        ),
        "graphql" => {
            let operation = http::graphql_envelope(&request.body, true)?;
            if method == Method::GET {
                url.query_pairs_mut()
                    .extend_pairs(http::graphql_parameters(&operation));
                (None, None)
            } else {
                (Some(operation.to_string()), Some("application/json"))
            }
        }
        "text" if request.body.is_empty() => (None, None),
        "text" => (Some(request.body), Some("text/plain; charset=utf-8")),
        _ => return Err("Performance requires a text, JSON, XML, form or GraphQL body".into()),
    };
    if let Some(content_type) = content_type {
        headers
            .entry("content-type".into())
            .or_insert_with(|| content_type.into());
    }
    Ok(Step {
        method: method.to_string(),
        url: url.into(),
        headers,
        body,
        test: false,
        native: false,
        check: format!("{} {}", position + 1, name.replace("::", "∶")),
    })
}

pub struct Tests<'a> {
    pub workspace: &'a Workspace,
    routes: &'a transport::Routes,
    pub indices: Vec<usize>,
    pub csv: Option<&'a Csv>,
}

#[derive(Default)]
struct Outcomes {
    checked: usize,
    failed_on_success: usize,
    failed: usize,
    cases: BTreeMap<String, (usize, usize)>,
}

#[derive(Deserialize)]
struct Sample {
    id: Option<String>,
    row: usize,
    i: usize,
    passed: bool,
    recorded: Response,
}

fn start(functional: bool) -> Result<(std::process::Child, tempfile::TempDir), String> {
    let executable = std::env::current_exe()
        .map_err(|_| "Cannot locate the bundled Grafana k6 runtime")?
        .with_file_name("k6.exe");
    if !fs::symlink_metadata(&executable).is_ok_and(|metadata| crate::git::regular_file(&metadata))
    {
        return Err("Missing bundled Grafana k6. Extract k6.exe beside insomnium.exe.".into());
    }
    let directory = tempfile::tempdir().map_err(|_| "Could not start a temporary k6 run")?;
    fs::write(directory.path().join("config.json"), "{}")
        .map_err(|_| "Could not prepare the k6 configuration")?;
    let child = crate::background::command(executable)
        .current_dir(directory.path())
        .env_clear()
        .envs(std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root)))
        .env("K6_AUTO_EXTENSION_RESOLUTION", "false")
        .args([
            "run",
            "--address=",
            "--config=config.json",
            "--no-usage-report",
            "--log-output=stdout",
            if functional {
                "--log-format=raw"
            } else {
                "--log-format=json"
            },
            "--quiet",
            "--include-system-env-vars=false",
            "--new-machine-readable-summary",
            "--env",
            "INSOMNIUM_K6_SUMMARY=1",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Could not start Grafana k6")?;

    Ok((child, directory))
}

pub fn run(
    tests: Option<Tests<'_>>,
    script: &str,
    cancel: &AtomicBool,
    completed: &Arc<AtomicUsize>,
) -> Result<Response, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Performance run cancelled".into());
    }
    let clock = Instant::now();
    let plan = script_plan(script)?;
    if let Some(t) = &tests {
        runner::validate_tests(t.workspace, t.indices.iter().copied(), cancel)?;
    }
    let mut outcomes: Vec<_> = (0..plan.names.len()).map(|_| Outcomes::default()).collect();
    let (mut child, directory) = start(false)?;
    let input = child.stdin.take().expect("piped k6 stdin");
    let script = script.to_owned();
    let writer = thread::Builder::new().spawn(move || {
        let mut input = input;
        input.write_all(script.as_bytes())
    });
    let stdout = child.stdout.take().expect("piped k6 events");
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    let reader = thread::Builder::new().spawn(move || -> Result<(), String> {
        let mut stream = BufReader::new(stdout);
        let mut line = Vec::new();
        loop {
            line.clear();
            if stream
                .by_ref()
                .take(8 * 1024 * 1024)
                .read_until(b'\n', &mut line)
                .map_err(|_| "Could not read k6 events")?
                == 0
            {
                return Ok(());
            }
            let event: Value = serde_json::from_slice(&line).map_err(|_| "Invalid k6 event")?;
            if event["source"] != "console" {
                continue;
            }
            let msg = event["msg"].as_str().ok_or("Missing k6 event")?;
            let sample = if msg == "INSOMNIUM_SEND" {
                None
            } else {
                Some(
                    serde_json::from_str::<Sample>(
                        msg.strip_prefix("INSOMNIUM_TEST ")
                            .ok_or("Unknown k6 event")?,
                    )
                    .map_err(|_| "Invalid k6 response")?,
                )
            };
            if tx.send(sample).is_err() {
                return Ok(());
            }
        }
    });
    let mut batch = Vec::new();
    let mut bytes = 0;
    let result: Result<(), String> = (|| loop {
        if writer.is_err()
            || reader.is_err()
            || cancel.load(Ordering::Relaxed)
            || clock.elapsed() >= RUN_LIMIT
        {
            break Err(if writer.is_err() || reader.is_err() {
                "Could not open the k6 process pipes"
            } else if cancel.load(Ordering::Relaxed) {
                "Performance run cancelled"
            } else {
                "Performance run exceeded the 10-minute limit"
            }
            .into());
        }
        let finished = match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(Some(mut sample)) => {
                if !plan
                    .rows
                    .get(sample.row)
                    .and_then(|r| r.get(sample.i))
                    .is_some_and(|s| s.test)
                {
                    return Err("Unexpected k6 response index".into());
                }
                if plan.rows[sample.row][sample.i].native {
                    sample.recorded = tests.as_ref().ok_or("Missing transport")?.routes.take(
                        sample
                            .id
                            .as_deref()
                            .ok_or("Native request failed. Check Signing and attachments.")?,
                    )?;
                }
                completed.fetch_add(1, Ordering::Relaxed);
                bytes += sample.recorded.body.len() + sample.recorded.headers.len();
                batch.push(sample);
                if batch.len() < 64 && bytes < 1024 * 1024 {
                    continue;
                }
                false
            }
            Ok(None) => {
                completed.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => true,
        };
        if !batch.is_empty() {
            evaluate(
                tests.as_ref().ok_or("Unexpected k6 assertion")?,
                &mut batch,
                &mut outcomes,
                cancel,
            )
            .map_err(|e| {
                if cancel.load(Ordering::Relaxed) {
                    "Performance run cancelled".to_owned()
                } else {
                    e
                }
            })?;
            batch.clear();
            bytes = 0;
        }
        if !finished {
            continue;
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break Ok(()),
            Ok(Some(_)) => {
                break Err("Grafana k6 exited before producing a performance report".into());
            }
            Ok(None) => thread::sleep(Duration::from_millis(25)),
            Err(_) => break Err("Could not monitor Grafana k6".into()),
        }
    })();
    drop(rx);
    if result.is_err() {
        let _ = child.kill();
        child.wait().map_err(|_| "Could not stop Grafana k6")?;
    }
    let wrote = writer.map(|writer| writer.join().is_ok_and(|result| result.is_ok()));
    let read = reader.map(|handle| handle.join());
    result?;
    read.map_err(|_| "Cannot start k6 event reader")?
        .map_err(|_| "Cannot read k6 events")??;
    if !matches!(wrote, Ok(true)) {
        return Err("Could not send the script to Grafana k6".into());
    }
    let mut summary = Vec::new();
    File::open(directory.path().join(SUMMARY))
        .and_then(|file| {
            file.take(MAX_SCRIPT_BYTES as u64 + 1)
                .read_to_end(&mut summary)
        })
        .map_err(|_| "Could not read the k6 summary")?;
    if summary.len() > MAX_SCRIPT_BYTES {
        return Err("k6 summary exceeds 2 MiB".into());
    }
    let summary: Value = serde_json::from_slice(&summary).map_err(|_| "Invalid k6 summary")?;
    report(&plan, &summary, clock.elapsed(), &outcomes)
}

fn evaluate(
    tests: &Tests<'_>,
    batch: &mut [Sample],
    outcomes: &mut [Outcomes],
    cancel: &AtomicBool,
) -> Result<(), String> {
    batch.sort_by_key(|s| s.i);
    for group in batch.chunk_by(|a, b| a.i == b.i) {
        let position = group[0].i;
        let index = *tests.indices.get(position).ok_or("Missing test request")?;
        let result = &mut outcomes[position];
        let samples: Vec<_> = group
            .iter()
            .filter_map(|s| {
                if s.recorded.status.is_empty()
                    || s.recorded.body.len() + s.recorded.headers.len() > 512 * 1024
                {
                    result.record(s, false, String::new());
                    None
                } else {
                    Some((s.row, &s.recorded, s))
                }
            })
            .collect();
        if samples.is_empty() {
            continue;
        }
        let responses: Vec<_> = samples
            .iter()
            .map(|&(row, response, _)| (row, response))
            .collect();
        let results =
            runner::performance_assertions(tests.workspace, index, tests.csv, &responses, cancel)?;
        for ((_, _, sample), (passed, cases)) in samples.iter().zip(results) {
            result.record(sample, passed, cases);
        }
    }
    Ok(())
}

impl Outcomes {
    fn record(&mut self, sample: &Sample, passed: bool, cases: String) {
        let result = self;
        result.checked += 1;
        if !passed {
            result.failed += 1;
            result.failed_on_success += usize::from(sample.passed);
        }
        for line in cases.lines() {
            if let Some((verdict, name)) = line.trim().split_once("  ") {
                let counts = result.cases.entry(name.to_owned()).or_default();
                if verdict == "PASS" {
                    counts.0 += 1;
                } else {
                    counts.1 += 1;
                }
            }
        }
    }
}

fn script_plan(script: &str) -> Result<TestPlan, String> {
    let invalid = "Use a generated Insomnium performance script";
    if script.len() > MAX_SCRIPT_BYTES {
        return Err(invalid.into());
    }
    let encoded = script
        .strip_prefix(SCRIPT_START)
        .and_then(|body| body.strip_suffix(SCRIPT_END))
        .ok_or(invalid)?;
    let json: String = serde_json::from_str(encoded).map_err(|_| invalid)?;
    let plan: TestPlan = serde_json::from_str(&json).map_err(|_| invalid)?;
    if serde_json::to_string(&json).map_err(|_| invalid)? != encoded
        || plan.names.is_empty()
        || plan.rows.is_empty()
        || !(1..=MAX_VUS).contains(&plan.vus)
        || plan.iterations == 0
        || !plan.iterations.is_multiple_of(plan.rows.len() * plan.vus)
        || plan.names.len().saturating_mul(plan.iterations) > MAX_SENDS
        || plan.rows.iter().any(|row| row.len() != plan.names.len())
    {
        return Err(invalid.into());
    }
    Ok(plan)
}

fn report(
    plan: &TestPlan,
    summary: &Value,
    elapsed: Duration,
    outcomes: &[Outcomes],
) -> Result<Response, String> {
    let metrics = &summary["metrics"];
    let metric = |name: &str, stat: &str| metrics[name][stat].as_f64();
    let duration = summary["duration"]
        .as_f64()
        .filter(|duration| *duration > 0.0);
    let format_metric = |value: Option<f64>, unit: &str| {
        value.map_or_else(|| "unavailable".into(), |value| format!("{value:.2}{unit}"))
    };
    let mut body = format!(
        "Grafana k6 · {} configured virtual users\nLatency p95 {} · median {} · average {}\nHTTP throughput {} · HTTP errors {}\nEnd-to-end throughput {} · includes setup and tests\n",
        plan.vus,
        format_metric(metric("http_req_duration", "p95"), " ms"),
        format_metric(metric("http_req_duration", "med"), " ms"),
        format_metric(metric("http_req_duration", "avg"), " ms"),
        format_metric(
            metric("http_reqs", "count")
                .zip(duration)
                .map(|(count, duration)| count / duration),
            " req/s"
        ),
        format_metric(
            metric("http_req_failed", "rate").map(|rate| rate * 100.0),
            "%"
        ),
        format_metric(
            metric("http_reqs", "count").map(|n| n / elapsed.as_secs_f64().max(0.001)),
            " req/s"
        ),
    );
    let checks = summary["checks"]
        .as_array()
        .ok_or("Invalid k6 check summary")?;
    let mut passed = 0;
    let mut failed = 0;
    let mut skipped = 0;
    for (position, name) in plan.names.iter().enumerate() {
        let check = &plan.rows[0][position].check;
        let values = checks
            .iter()
            .find(|values| values["name"].as_str() == Some(check));
        let read = |key: &str| -> Result<usize, String> {
            values.map_or(Ok(0), |values| {
                values[key]
                    .as_u64()
                    .and_then(|count| usize::try_from(count).ok())
                    .ok_or_else(|| "Invalid k6 check count".into())
            })
        };
        let tests = &outcomes[position];
        let http_ok = read("passes")?;
        let http_failed = read("fails")?;
        if plan.rows[0][position].test && tests.checked != http_ok + http_failed {
            return Err("Missing performance test results".into());
        }
        let ok = http_ok
            .checked_sub(tests.failed_on_success)
            .ok_or("Invalid assertion count")?;
        let errors = http_failed + tests.failed_on_success;
        let missed = plan
            .iterations
            .checked_sub(ok.saturating_add(errors))
            .ok_or("k6 reported more checks than planned")?;
        passed += ok;
        failed += errors;
        skipped += missed;
        let marker = if errors + missed == 0 { "PASS" } else { "FAIL" };
        body.push_str(&format!(
            "{marker} {name} — {ok} passed, {errors} failed, {missed} incomplete\n"
        ));
        if tests.checked > 0 {
            body.push_str(&format!(
                "    JavaScript · {} responses tested, {} failed\n",
                tests.checked, tests.failed
            ));
            for (name, (good, bad)) in &tests.cases {
                let marker = if *bad == 0 { "PASS" } else { "FAIL" };
                body.push_str(&format!(
                    "    {marker} {name} — {good} passed, {bad} failed\n"
                ));
            }
        }
    }
    Ok(Response {
        status: format!("{passed} passed, {failed} failed, {skipped} skipped"),
        body,
        elapsed_ms: elapsed.as_millis() as u64,
        ..Response::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::{TcpListener, TcpStream},
    };

    fn script(
        workspace: &Workspace,
        settings: &str,
        csv: Option<&Csv>,
        vus: usize,
    ) -> Result<String, String> {
        generate(
            workspace,
            settings,
            csv,
            vus,
            &http::Network::default(),
            &HashMap::new(),
            None,
        )
    }

    fn workspace(url: &str) -> Workspace {
        let request = Request {
            url: url.into(),
            ..Request::new()
        };
        Workspace {
            requests: vec![request],
            ..Workspace::default()
        }
    }

    #[test]
    fn performance_generation_resolves_public_rows_without_imported_code() {
        let mut data = workspace("http://127.0.0.1:1/{{ item }}");
        data.preferences
            .scopes
            .insert("Default/".into(), "item=default".into());
        data.requests[0].test_script = "throw new Error('inert-test-marker')".into();
        data.requests[0].body = "\" ); /* still request data */".into();
        let csv = Csv::parse("items.csv".into(), "item\na\nb").unwrap();
        let generated = script(&data, "iterations=2\nstatus=201", Some(&csv), 2).unwrap();
        assert!(!generated.contains("inert-test-marker"));
        let plan = script_plan(&generated).unwrap();
        assert_eq!(plan.iterations, 8);
        let large = script(&data, "iterations=100", Some(&csv), 25).unwrap();
        assert_eq!(script_plan(&large).unwrap().iterations, 5000);
        assert!(script(&data, "", None, MAX_VUS + 1).is_err());
        assert_eq!(plan.expected, Some(201));
        assert!(plan.rows[1][0].url.ends_with("/b"));
        assert_eq!(
            plan.rows[0][0].body.as_deref(),
            Some(data.requests[0].body.as_str())
        );
        assert!(script_plan(&format!("{generated}\nconsole.log('injected')")).is_err());
        data.private_environment = "item=private".into();
        assert!(script(&data, "", None, 1).is_err());
        assert!(script(&data, "", Some(&csv), 1).is_err());
        data.private_environment.clear();
        data.requests[0].headers = "Authorization: Bearer private".into();
        assert!(script(&data, "", None, 1).is_err());
    }

    #[test]
    #[ignore = "requires bundled Grafana k6"]
    fn performance_reuses_request_auth_and_assertions_per_csv_row() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut data = workspace(&format!(
            "http://{}/{{{{ item }}}}",
            listener.local_addr().unwrap()
        ));
        data.preferences
            .scopes
            .insert("Default/".into(), "item=default".into());
        data.private_environment = "token=local-only-credential".into();
        data.requests[0].auth = "Bearer {{ token }}".into();
        data.requests[0].test_script = r#"
        pm.test("Matches CSV", () => {
            pm.expect(globalThis.seen).to.equal(undefined);
            globalThis.seen = true;
            pm.response.to.have.status(200);
            pm.response.to.have.header("X-Fixture", "ok");
            pm.expect(pm.response.json().item).to.equal(pm.iterationData.get("item"));
        });"#
            .into();
        let csv = Csv::parse("test.csv".into(), "item\na\nb").unwrap();
        assert!(script(&data, "", Some(&csv), 2).is_err());
        let js = generate(
            &data,
            "",
            Some(&csv),
            2,
            &http::Network::default(),
            &HashMap::new(),
            Some(&Inputs::default()),
        )
        .unwrap();
        let fixture = thread::spawn(move || {
            for _ in 0..4 {
                let mut stream = accept(&listener);
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let headers = BufReader::new(&mut stream)
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|s| !s.is_empty())
                    .collect::<Vec<_>>();
                assert!(headers.iter().any(|s| {
                    s.eq_ignore_ascii_case("Authorization: Bearer local-only-credential")
                }));
                let body = r#"{"item":"a","private":"response-only"}"#;
                write!(stream,"HTTP/1.1 200 OK\r\nX-Fixture: ok\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let tests = Tests {
            workspace: &data,
            routes: &transport::Routes::default(),
            indices: vec![0],
            csv: Some(&csv),
        };
        let report = run(
            Some(tests),
            &js,
            &AtomicBool::new(false),
            &Arc::new(AtomicUsize::new(0)),
        )
        .unwrap();
        fixture.join().unwrap();
        assert_eq!(
            report.status, "2 passed, 2 failed, 0 skipped",
            "{}",
            report.body
        );
        assert!(report.body.contains("Matches CSV — 2 passed, 2 failed"));
        assert!(
            !report.body.contains("local-only-credential")
                && !report.body.contains("response-only")
        );
    }

    fn accept(listener: &TcpListener) -> TcpStream {
        let start = Instant::now();
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    return stream;
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && start.elapsed() < Duration::from_secs(5) =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("k6 did not connect: {error}"),
            }
        }
    }

    #[test]
    #[ignore = "requires bundled Grafana k6"]
    fn performance_measures_real_loopback_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let mut data = workspace(&format!("{url}ok"));
        data.requests[0].name = "Good".into();
        data.requests.push(Request {
            name: "Bad".into(),
            url: format!("{url}fail"),
            ..Request::new()
        });
        let fixture = thread::spawn(move || {
            for _ in 0..8 {
                let mut stream = accept(&listener);
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let status = if request_line.starts_with("GET /ok ") {
                    "201 Created"
                } else {
                    "503 Unavailable"
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                )
                .unwrap();
            }
        });
        let generated = script(&data, "iterations=2\nstatus=201", None, 2).unwrap();
        let completed = Arc::new(AtomicUsize::new(0));
        let result = run(None, &generated, &AtomicBool::new(false), &completed).unwrap();
        fixture.join().unwrap();
        assert_eq!(result.status, "4 passed, 4 failed, 0 skipped");
        assert_eq!(completed.load(Ordering::Relaxed), 8);
        assert!(result.body.contains("PASS Good"));
        assert!(result.body.contains("FAIL Bad"));
        assert!(result.body.contains("HTTP errors 50.00%"));
        assert!(!result.body.contains("unavailable"));
    }

    #[test]
    #[ignore = "requires bundled Grafana k6"]
    fn performance_cancels_an_inflight_request() {
        for signed in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let data = workspace(&format!("http://{}/", listener.local_addr().unwrap()));
            let mut signing = HashMap::new();
            if signed {
                signing.insert(
                    data.requests[0].id.clone(),
                    "scheme=api_key\nin=header\nname=X-Key\nvalue=fixture".into(),
                );
            }
            let cancel = AtomicBool::new(false);
            let completed = Arc::new(AtomicUsize::new(0));
            thread::scope(|scope| {
                let run = scope.spawn(|| {
                    execute(
                        &data,
                        "",
                        None,
                        1,
                        &http::Network::default(),
                        &signing,
                        &Inputs::default(),
                        &cancel,
                        &completed,
                    )
                });
                let mut connection = accept(&listener);
                connection
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut bytes = [0; 1024];
                assert!(connection.read(&mut bytes).unwrap() > 0);
                cancel.store(true, Ordering::Relaxed);
                assert_eq!(
                    run.join().unwrap().unwrap_err(),
                    "Performance run cancelled"
                );
                loop {
                    match connection.read(&mut bytes) {
                        Ok(0) => break,
                        Ok(_) => continue,
                        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => break,
                        Err(error) => {
                            panic!("k6 connection stayed open after cancellation: {error}")
                        }
                    }
                }
            });
        }
    }
}

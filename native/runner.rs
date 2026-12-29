use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

use serde_json::Value;

use crate::{
    model::{FOLDER_DEPTH_LIMIT, Inputs, Response, Workspace},
    transfer::{
        lint_openapi_operation, openapi_path_operations, openapi_path_variables,
        validate_openapi_version,
    },
};

const REPORT_ROWS: usize = 100;
const RUN_CANCELLED: &str = "Collection run canceled";
const SUITE_EXTRA_SEND: &str = "Suite tests cannot send additional requests";
const SUITE_SEND_LIMIT: &str =
    "Suite callback send budget exhausted (1000 sends including planned steps)";
const SUITE_TIMEOUT: &str = "Suite test exceeded the 20 second wall limit";
const MAX_RUNS: usize = 1000;
const MAX_LINT_OPERATIONS: usize = 4096;
const SCRIPT_LIMIT: usize = 64 * 1024;

pub fn import_tests(source: &str) -> Result<Vec<(String, String)>, String> {
    const MAX_IMPORT_BYTES: usize = 8 * 1024 * 1024;
    const MAX_CODE_BYTES: usize = 512 * 1024;
    const MAX_TESTS: usize = 256;

    if source.len() > MAX_IMPORT_BYTES {
        return Err("Test import exceeds 8 MiB".into());
    }
    let source = source.trim().trim_start_matches('\u{feff}');
    let root: Value = serde_json::from_str(source).map_err(|error| {
        format!(
            "Invalid test JSON at line {}, column {}",
            error.line(),
            error.column()
        )
    })?;
    let collection =
        |v: &Value| v.is_object() && v.get("item").is_some() && v.get("resources").is_none();
    let collections = if collection(&root) {
        Some(std::slice::from_ref(&root))
    } else {
        root.as_array()
            .filter(|items| !items.is_empty() && items.iter().all(collection))
            .map(Vec::as_slice)
    };
    let collections = collections.ok_or("Expected a Postman collection")?;
    let mut scripts = Vec::new();
    let mut bytes = 0;
    for collection in collections {
        for script in postman_tests(collection, None)? {
            bytes += script.1.len();
            if scripts.len() >= MAX_TESTS || bytes > MAX_CODE_BYTES {
                return Err("Postman import exceeds 256 scripts or 512 KiB".into());
            }
            scripts.push(script);
        }
    }
    if scripts.is_empty() {
        return Err("No nonempty Postman prerequest or test scripts found".into());
    }
    Ok(scripts
        .into_iter()
        .map(std::sync::Arc::unwrap_or_clone)
        .collect())
}

struct PostmanTests<'a> {
    nodes: usize,
    code_bytes: usize,
    all: Vec<crate::model::ImportedScript>,
    active: Vec<crate::model::ImportedScript>,
    requests: Option<std::slice::IterMut<'a, crate::model::Request>>,
}

pub(crate) fn postman_tests(
    root: &Value,
    requests: Option<&mut [crate::model::Request]>,
) -> Result<Vec<crate::model::ImportedScript>, String> {
    if root.get("info").is_some_and(|value| !value.is_object()) {
        return Err("Postman collection info must be an object".into());
    }
    let collection = postman_test_name(&root["info"], "Collection")?;
    let path = format!("Postman · Collection: {collection}");
    let mut tests = PostmanTests {
        nodes: 1,
        code_bytes: 0,
        all: Vec::new(),
        active: Vec::new(),
        requests: requests.map(|items| items.iter_mut()),
    };
    postman_test_events(root, &path, &mut tests)?;
    postman_test_items(&root["item"], path, &mut tests)?;
    if tests
        .requests
        .is_some_and(|mut requests| requests.next().is_some())
    {
        return Err("Mismatched Postman request and script counts".into());
    }
    Ok(tests.all)
}

fn postman_test_name<'a>(node: &'a Value, fallback: &'a str) -> Result<&'a str, String> {
    match node.get("name") {
        None | Some(Value::Null) => Ok(fallback),
        Some(Value::String(name)) if name.trim().is_empty() => Ok(fallback),
        Some(Value::String(name)) if name.len() <= 240 && !name.chars().any(char::is_control) => {
            Ok(name)
        }
        _ => Err("Invalid Postman script source name".into()),
    }
}

fn postman_test_items(
    items: &Value,
    mut path: String,
    tests: &mut PostmanTests<'_>,
) -> Result<(), String> {
    struct Frame<'a> {
        items: std::iter::Enumerate<std::slice::Iter<'a, Value>>,
        parent_path_len: usize,
        inherited: usize,
    }
    let mut stack = vec![Frame {
        items: items
            .as_array()
            .ok_or("Postman collection items must be an array")?
            .iter()
            .enumerate(),
        parent_path_len: path.len(),
        inherited: tests.active.len(),
    }];
    while let Some(frame) = stack.last_mut() {
        let Some((index, item)) = frame.items.next() else {
            path.truncate(frame.parent_path_len);
            tests.active.truncate(frame.inherited);
            stack.pop();
            continue;
        };
        tests.nodes += 1;
        if tests.nodes > 20_000 {
            return Err("Postman script import exceeds 20,000 resources".into());
        }
        if !item.is_object() {
            return Err("Postman script source items must be objects".into());
        }
        let folder = item.get("item").is_some();
        if folder && item.get("request").is_some()
            || !folder
                && !item
                    .get("request")
                    .is_some_and(|value| value.is_string() || value.is_object())
        {
            return Err("Postman script source must be a folder or request".into());
        }
        let fallback = format!("Item {}", index + 1);
        let name = postman_test_name(item, &fallback)?;
        let parent_path_len = path.len();
        path.push_str(if folder {
            " / Folder: "
        } else {
            " / Request: "
        });
        path.push_str(name);
        let inherited = tests.active.len();
        postman_test_events(item, &path, tests)?;
        if folder {
            if stack.len() > FOLDER_DEPTH_LIMIT {
                return Err(format!(
                    "Postman script hierarchy exceeds {FOLDER_DEPTH_LIMIT} folders"
                ));
            }
            stack.push(Frame {
                items: item["item"]
                    .as_array()
                    .ok_or("Postman collection items must be an array")?
                    .iter()
                    .enumerate(),
                parent_path_len,
                inherited,
            });
        } else {
            if let Some(requests) = &mut tests.requests {
                let request = requests.next().ok_or("Missing imported Postman request")?;
                request.imported_scripts = tests.active.clone();
            }
            path.truncate(parent_path_len);
            tests.active.truncate(inherited);
        }
    }
    Ok(())
}

fn postman_test_events(
    source: &Value,
    path: &str,
    tests: &mut PostmanTests<'_>,
) -> Result<(), String> {
    let Some(events) = source.get("event") else {
        return Ok(());
    };
    for (index, event) in events
        .as_array()
        .ok_or("Postman events must be an array")?
        .iter()
        .enumerate()
    {
        tests.nodes += 1;
        if tests.nodes > 20_000 {
            return Err("Postman script import exceeds 20,000 resources".into());
        }
        let kind = event
            .get("listen")
            .and_then(Value::as_str)
            .filter(|kind| matches!(*kind, "prerequest" | "test"))
            .ok_or("Postman events require prerequest or test kind")?;
        let disabled = match event.get("disabled") {
            None | Some(Value::Bool(false)) => false,
            Some(Value::Bool(true)) => true,
            _ => return Err("Invalid Postman event disabled flag".into()),
        };
        let script = event
            .get("script")
            .filter(|script| script.is_object())
            .ok_or("Postman event script must be an object")?;
        if script
            .get("type")
            .is_some_and(|kind| kind.as_str() != Some("text/javascript"))
        {
            return Err("Only Postman JavaScript source can be listed".into());
        }
        if script.get("src").is_some() {
            return Err(
                "Postman external script sources must be pasted as inline exec text".into(),
            );
        }
        let code = match script.get("exec") {
            Some(Value::String(code)) if code.len() <= SCRIPT_LIMIT => code.clone(),
            Some(Value::Array(lines)) => {
                let mut code = String::new();
                for (line_index, line) in lines.iter().enumerate() {
                    let line = line
                        .as_str()
                        .ok_or("Postman script exec arrays must contain strings")?;
                    if code.len() + line.len() + usize::from(line_index > 0) > SCRIPT_LIMIT {
                        return Err("A Postman script exceeds 64 KiB".into());
                    }
                    if line_index > 0 {
                        code.push('\n');
                    }
                    code.push_str(line);
                }
                code
            }
            _ => {
                return Err(
                    "Postman script exec must be a string or string array up to 64 KiB".into(),
                );
            }
        };
        if code.trim().is_empty() {
            continue;
        }
        if tests.all.len() >= 256 {
            return Err("Postman script import exceeds 256 scripts".into());
        }
        tests.code_bytes += code.len();
        if tests.code_bytes > 512 * 1024 {
            return Err("Postman script source exceeds 512 KiB in total".into());
        }
        let script = std::sync::Arc::new((
            format!(
                "{path} · {kind} #{}{}",
                index + 1,
                if disabled { " (disabled)" } else { "" }
            ),
            code,
        ));
        tests.active.push(script.clone());
        tests.all.push(script);
    }
    Ok(())
}

pub fn run_suite(
    mut workspace: Workspace,
    cancel: &AtomicBool,
    settings: &str,
    network: &crate::http::Network,
    signing: &HashMap<String, String>,
    inputs: &Inputs,
    tests: Option<(&str, bool)>,
) -> Result<Response, String> {
    check_cancel(cancel)?;
    workspace.history.clear();
    let callbacks = tests
        .filter(|(_, allow)| *allow)
        .map(|_| (network, signing));
    let tests = tests.map(|(script, _)| script);
    if tests.is_some_and(|code| code.trim().is_empty() || code.len() > SCRIPT_LIMIT) {
        return Err("Enter a test script of up to 64 KiB in Script".into());
    }
    let Suite {
        folder,
        collection,
        selector,
        order,
        iterations,
        expected,
    } = suite_settings(settings)?;
    let folder = folder.map(crate::model::canonical_folder);
    let (mut requests, skipped): (Vec<_>, Vec<_>) = workspace
        .requests
        .iter()
        .enumerate()
        .filter(|(_, request)| {
            folder
                .as_ref()
                .is_none_or(|folder| crate::model::canonical_folder(&request.folder) == *folder)
                && collection.is_none_or(|name| request.collection == name)
                && selector.is_none_or(|value| request.id == value || request.name == value)
        })
        .map(|(index, _)| index)
        .partition(|index| {
            let request = &workspace.requests[*index];
            request.kind.eq_ignore_ascii_case("http")
                || request.kind.eq_ignore_ascii_case("graphql")
        });
    let skipped = if let Some(order) = order {
        let mut choices = HashMap::new();
        for &index in &requests {
            let request = &workspace.requests[index];
            for label in [&request.id, &request.name] {
                choices
                    .entry(label.as_str())
                    .and_modify(|entry: &mut Option<usize>| {
                        if *entry != Some(index) {
                            *entry = None
                        }
                    })
                    .or_insert(Some(index));
            }
        }
        requests = order
            .iter()
            .enumerate()
            .map(|(position, label)| {
                choices
                    .get(label.as_str())
                    .copied()
                    .flatten()
                    .ok_or_else(|| {
                        format!(
                            "Order step {} must match exactly one HTTP or GraphQL request",
                            position + 1
                        )
                    })
            })
            .collect::<Result<_, _>>()?;
        0
    } else {
        skipped.len()
    };
    if selector.is_some() && requests.len() != 1 {
        return Err("Request selector must match exactly one HTTP or GraphQL request".into());
    }
    if requests.is_empty() && skipped == 0 {
        return Err("No matching HTTP or GraphQL requests".into());
    }
    if requests.len() > MAX_RUNS / iterations {
        return Err("Collection suite exceeds 1000 sends".into());
    }
    // Reserve the planned steps before admitting any optional callback send.
    let mut callback_budget = MAX_RUNS - requests.len() * iterations;
    if let (Some(script), Some(&first)) = (tests, requests.first()) {
        // Check syntax and the pinned runtime before any outbound suite action.
        let validation = crate::sandbox::execute(
            serde_json::json!({"validateOnly":true,"script":script,"environment":{},"activeRequestId":workspace.requests[first].id}),
            &|| check_cancel(cancel),
            &mut |_| Err("A test validation cannot send requests".into()),
        )?;
        if validation["validated"] != true {
            return Err(
                "Could not validate suite tests. Check the script syntax and Bun 1.4.4 on PATH."
                    .into(),
            );
        }
    }
    let skipped = skipped * iterations;
    let exact = expected.parse::<u16>().ok();
    let start = Instant::now();
    let mut passed = 0;
    let mut failed = 0;
    let mut body = String::new();
    let mut stopped = None;
    if requests.is_empty() {
        body.push_str("All matching requests were skipped. Suites support HTTP and GraphQL.");
    }
    for (step, index) in (0..iterations)
        .flat_map(|_| requests.iter().copied())
        .enumerate()
    {
        let request = &workspace.requests[index];
        let mut shareable = false;
        let mut allow_tests = false;
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let result =
            workspace
                .prepare_with_inputs(request, inputs)
                .and_then(|(rendered, private)| {
                    let settings = network.settings(&request.id)?;
                    shareable = !private
                        && !crate::http::uses_proxy_auth(&settings)
                        && request.file_cookies.is_empty()
                        && signing.get(&request.id).is_none_or(|v| v.trim().is_empty());
                    if tests.is_some() {
                        allow_tests = shareable
                            && rendered.auth.trim().is_empty()
                            && !settings
                                .lines()
                                .any(|line| line.trim_start().starts_with("identity_"))
                            && crate::git::validate_public_request(&rendered).is_ok();
                    }
                    crate::http::send_with_client(
                        &rendered,
                        cancel,
                        &settings,
                        crate::http::SendMode::Suite,
                        signing
                            .get(&request.id)
                            .map(String::as_str)
                            .unwrap_or_default(),
                    )
                });
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let (mut ok, mut detail) = match &result {
            Ok(response) => {
                let code = response.status.split_whitespace().next();
                let success = code
                    .and_then(|code| code.parse::<u16>().ok())
                    .is_some_and(|code| {
                        exact
                            .map_or_else(|| (200..300).contains(&code), |expected| code == expected)
                    });
                (
                    success,
                    format!(
                        "Expected HTTP {expected}, received {}",
                        if tests.is_some() {
                            code.unwrap_or("unknown")
                        } else {
                            &response.status
                        }
                    ),
                )
            }
            Err(_) => (
                false,
                "Request failed before receiving an HTTP status".into(),
            ),
        };
        // Keep only this run's latest outcome per owner, including failures that mask stale successes.
        let environment = workspace.active_environment(request).to_owned();
        workspace.history.retain(|h| {
            h.request.id != request.id
                || h.environment.as_deref().unwrap_or_default() != environment
        });
        let response = match result {
            Ok(response) if shareable => response,
            _ => Response {
                status: "Error".into(),
                ..Default::default()
            },
        };
        let stored = workspace.record(request.clone(), response, Some(environment));
        if let Some(script) = tests {
            workspace.selected = index;
            if allow_tests && stored && recorded_response(&workspace).is_ok() {
                let environment = workspace.script_environment(&workspace.requests[index])?;
                if validate_script_environment(&environment).is_err() {
                    ok = false;
                    detail.push_str(" · test skipped (public environment exceeds 64 KiB)");
                } else {
                    match suite_assertions(
                        &workspace,
                        &environment,
                        script,
                        cancel,
                        callbacks,
                        &mut callback_budget,
                    ) {
                        Err(error) if error == RUN_CANCELLED && cancel.load(Ordering::Relaxed) => {
                            break;
                        }
                        Err(error) => {
                            // Persist only host-defined messages, never script output or response text.
                            stopped = Some(match error.as_str() {
                                SUITE_EXTRA_SEND => SUITE_EXTRA_SEND,
                                SUITE_SEND_LIMIT => SUITE_SEND_LIMIT,
                                SUITE_TIMEOUT => SUITE_TIMEOUT,
                                message if message.contains("cleanup") => {
                                    "Runner cleanup could not be confirmed. Check the sandbox before retrying."
                                }
                                _ => "Suite test worker failed",
                            });
                            ok = false;
                            detail.push_str(" · test stopped");
                        }
                        Ok(_) if cancel.load(Ordering::Relaxed) => break,
                        Ok(Some(count)) => {
                            let _ = write!(detail, " · {count} assertions passed");
                        }
                        Ok(None) => {
                            ok = false;
                            detail.push_str(" · test failed or no assertions");
                        }
                    }
                }
            } else {
                ok = false;
                detail.push_str(" · test skipped (protected, missing or oversized response)");
            }
        }
        let name: String = workspace.requests[index]
            .name
            .chars()
            .filter(|ch| !ch.is_control())
            .take(80)
            .collect();
        let detail: String = detail
            .chars()
            .filter(|ch| !ch.is_control())
            .take(200)
            .collect();
        let verdict = if ok { "PASS" } else { "FAIL" };
        let iteration = step / requests.len() + 1;
        let _ = writeln!(
            body,
            "{verdict} {name} — {detail} · step {} · iteration {iteration}",
            step + 1
        );

        if ok {
            passed += 1;
        } else {
            failed += 1;
        }
        if stopped.is_some() {
            break;
        }
    }
    let completed = passed + failed;
    let unfinished = requests.len() * iterations - completed;
    if completed == 0 {
        check_cancel(cancel)?;
    }
    if let Some(reason) = stopped {
        let _ = writeln!(body, "Stopped · {reason}");
    }
    Ok(Response {
        status: if unfinished > 0 || stopped.is_some() {
            let _ = writeln!(
                body,
                "{passed} passed, {failed} failed, {skipped} skipped, {unfinished} unfinished"
            );
            if stopped.is_some() {
                "Stopped"
            } else {
                "Cancelled"
            }
            .into()
        } else {
            format!("{passed} passed, {failed} failed, {skipped} skipped")
        },
        body,
        elapsed_ms: start.elapsed().as_millis() as u64,
        ..Response::default()
    })
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err(RUN_CANCELLED.into());
    }
    Ok(())
}

struct Suite<'a> {
    folder: Option<&'a str>,
    collection: Option<&'a str>,
    selector: Option<&'a str>,
    order: Option<Vec<String>>,
    iterations: usize,
    expected: &'a str,
}
fn suite_settings(settings: &str) -> Result<Suite<'_>, String> {
    let mut collection = None;
    let mut selector = None;
    let mut order = None;
    if settings.len() > 4096 {
        return Err("Collection suite settings exceed 4 KiB".into());
    }
    let mut folder = None;
    let mut iterations = 1;
    let mut expected = "2xx";
    let mut keys = HashSet::new();

    for (index, line) in settings.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .map(|(key, value)| (key.trim(), value.trim()))
            .ok_or_else(|| {
                format!(
                    "Collection suite setting at line {} must use key=value",
                    index + 1
                )
            })?;
        if !keys.insert(key) {
            return Err(format!("Duplicate collection suite setting: {key}"));
        }
        match key {
            "folder" => folder = Some(value),
            "collection" => collection = Some(value),
            "request" => selector = Some(value),
            "order" => {
                let steps: Vec<String> = serde_json::from_str(value)
                    .map_err(|_| "Order must be a JSON array of request IDs or names")?;
                if steps.is_empty() || steps.iter().any(|s| s.trim().is_empty()) {
                    return Err("Order needs at least one request and no empty steps".into());
                }
                order = Some(steps);
            }
            "iterations" => {
                iterations = value
                    .parse::<usize>()
                    .ok()
                    .filter(|count| (1..=100).contains(count))
                    .ok_or("iterations must be an integer from 1 to 100")?;
            }
            "status" if value.eq_ignore_ascii_case("2xx") => expected = "2xx",
            "status" => {
                if value.len() != 3
                    || !value
                        .parse::<u16>()
                        .is_ok_and(|code| (100..=599).contains(&code))
                {
                    return Err("status must be 2xx or an HTTP status from 100 to 599".into());
                }
                expected = value;
            }
            _ => return Err(format!("Unknown collection suite setting: {key}")),
        }
    }
    if order.is_some() && selector.is_some() {
        return Err("Choose either order or request".into());
    }
    Ok(Suite {
        folder,
        collection,
        selector,
        order,
        iterations,
        expected,
    })
}

pub fn lint(text: &str, recommended: bool, cancel: &AtomicBool) -> Result<Response, String> {
    let start = Instant::now();
    check_cancel(cancel)?;
    let document = crate::references::parse_import_spec(text)?;
    check_cancel(cancel)?;
    let root = document
        .as_object()
        .ok_or("Expected an OpenAPI document object")?;

    let mut diagnostics = 0;
    let mut body = String::new();
    let mut report = |message: &str| {
        if diagnostics < REPORT_ROWS {
            let _ = writeln!(body, "{message}");
        }
        diagnostics += 1;
    };

    let swagger = root.get("swagger").and_then(Value::as_str) == Some("2.0");
    let openapi = root.get("openapi").and_then(Value::as_str);
    if validate_openapi_version(&document).is_err() {
        report("Expected Swagger 2.0 or OpenAPI 3.0, 3.1, or 3.2.");
    }

    for field in ["title", "version"] {
        let value = root.get("info").and_then(|info| info.get(field));
        if !value
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
        {
            report(&format!("/info/{field} must be a nonempty string."));
        }
    }

    let paths_required = swagger || openapi.is_some_and(|version| version.starts_with("3.0."));
    if !root.contains_key("paths") {
        if paths_required {
            report("/paths is required for this version.");
        } else if !root.get("webhooks").is_some_and(Value::is_object)
            && !root.get("components").is_some_and(Value::is_object)
        {
            report("Expected /paths, /webhooks, or /components.");
        }
    }
    let mut ids = HashSet::new();
    let mut operation_count = 0;
    for section in ["paths", "webhooks"] {
        let Some(items) = root.get(section) else {
            continue;
        };
        if section == "webhooks" && paths_required {
            report("/webhooks requires OpenAPI 3.1 or later.");
            continue;
        }
        if let Value::Object(paths) = items {
            for (index, (path, item)) in paths.iter().enumerate() {
                check_cancel(cancel)?;
                if section == "paths" && path.starts_with("x-") {
                    continue;
                }
                let entry = format!("/{section} entry {}", index + 1);
                if !item.is_object() {
                    report(&format!("{entry} must be an object."));
                    continue;
                }
                let variables = if section == "paths" {
                    match openapi_path_variables(path) {
                        Ok(variables) => Some(variables),
                        Err(error) => {
                            report(&format!("{entry}: {error}"));
                            continue;
                        }
                    }
                } else {
                    None
                };
                match openapi_path_operations(&document, item) {
                    Ok((scopes, operations)) => {
                        for (verb, operation) in operations {
                            check_cancel(cancel)?;
                            operation_count += 1;
                            if operation_count > MAX_LINT_OPERATIONS {
                                return Err(format!(
                                    "OpenAPI lint exceeds {MAX_LINT_OPERATIONS} operations. Split the document to check it fully."
                                ));
                            }
                            let verb = &verb[..verb.floor_char_boundary(64)];
                            if recommended {
                                for key in ["operationId", "summary"] {
                                    if !operation[key]
                                        .as_str()
                                        .is_some_and(|text| !text.trim().is_empty())
                                    {
                                        report(&format!("{entry} {verb}: add a nonempty {key}."));
                                    }
                                }
                                if !operation["responses"].as_object().is_some_and(|map| {
                                    map.keys().any(|code| {
                                        code == "default"
                                            || code == "2XX"
                                            || code.len() == 3
                                                && code.starts_with('2')
                                                && code.bytes().all(|b| b.is_ascii_digit())
                                    })
                                }) {
                                    report(&format!(
                                        "{entry} {verb}: document a successful or default response."
                                    ));
                                }
                            }
                            if operation["operationId"]
                                .as_str()
                                .is_some_and(|id| !ids.insert(id))
                            {
                                report(&format!("{entry} has a duplicate operationId."));
                            }
                            let result = lint_openapi_operation(
                                &document,
                                &scopes,
                                operation,
                                variables.as_ref(),
                                cancel,
                            );
                            check_cancel(cancel)?;
                            if let Err(error) = result {
                                report(&format!("{entry} {verb}: {error}"));
                            }
                        }
                    }
                    Err(error) => report(&format!("{entry}: {error}")),
                }
            }
        } else {
            report(&format!("/{section} must be an object."));
        }
    }
    check_cancel(cancel)?;
    if diagnostics > REPORT_ROWS {
        let _ = writeln!(
            body,
            "{} additional diagnostic(s) omitted.",
            diagnostics - REPORT_ROWS
        );
    }
    if diagnostics == 0 {
        body.push_str(if recommended {
            "No structural or recommended-rule issues found."
        } else {
            "No structural issues found."
        });
    }
    Ok(Response {
        status: format!("{diagnostics} diagnostic(s)"),
        body,
        elapsed_ms: start.elapsed().as_millis() as u64,
        ..Response::default()
    })
}

pub fn recorded_response(workspace: &Workspace) -> Result<std::sync::Arc<Response>, String> {
    let owner = workspace
        .requests
        .get(workspace.selected)
        .ok_or("No selected request")?;
    if !matches!(owner.kind.as_str(), "HTTP" | "GraphQL") {
        return Err("Select an HTTP or GraphQL request with a recorded response".into());
    }
    let entry = workspace
        .latest_response(owner, workspace.active_environment(owner), false)
        .ok_or("No recorded response in the selected environment")?;
    let entry = workspace.history_entry(entry)?;
    let response = &entry.response;
    if !response.has_referenceable_status(&entry.request.kind)
        || !response
            .status
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<u16>().ok())
            .is_some_and(|n| (100..=599).contains(&n))
    {
        return Err("The latest recorded send has no HTTP response".into());
    }
    if response.body.len().saturating_add(response.headers.len()) > 512 * 1024 {
        return Err("Script response exceeds 512 KiB".into());
    }
    Ok(response.clone())
}

fn validate_script_environment(environment: &HashMap<&str, &str>) -> Result<(), String> {
    if environment
        .iter()
        .map(|(key, value)| key.len() + value.len() + 2)
        .sum::<usize>()
        > SCRIPT_LIMIT
    {
        return Err("Effective public environment exceeds the 64 KiB script limit".into());
    }
    Ok(())
}

fn script_response(response: &Response) -> Value {
    serde_json::json!({"status":response.status,"headers":response.headers,"body":response.body,"binary":response.binary,"elapsed_ms":response.elapsed_ms})
}

type ScriptCallbacks<'a> = (&'a crate::http::Network, &'a HashMap<String, String>);

fn execute_script(
    workspace: &Workspace,
    input: Value,
    start: Instant,
    cancel: &AtomicBool,
    callbacks: Option<ScriptCallbacks<'_>>,
    callback_budget: &mut usize,
    timeout: &str,
) -> Result<(Value, u64), String> {
    use serde_json::json;
    use std::time::Duration;
    let mut calls = 0;
    let check = || {
        check_cancel(cancel)?;
        if start.elapsed() >= Duration::from_secs(20) {
            return Err(timeout.into());
        }
        Ok(())
    };
    let final_frame = crate::sandbox::execute(input, &check, &mut |frame| {
        check()?;
        let (network, signing) = callbacks.ok_or(SUITE_EXTRA_SEND)?;
        calls += 1;
        if frame["type"] != "send" || calls > 10 || frame["id"].as_u64() != Some(calls) {
            return Err("Invalid runner request or send limit exceeded".into());
        }
        *callback_budget = callback_budget.checked_sub(1).ok_or(SUITE_SEND_LIMIT)?;
        Ok(
            match script_request(workspace, &frame, start, cancel, network, signing) {
                Ok(response) => json!({"id": calls, "response": response}),
                Err(error) => json!({"id": calls, "error": error}),
            },
        )
    })?;
    check()?;
    Ok((final_frame, calls))
}

fn suite_assertions(
    workspace: &Workspace,
    environment: &HashMap<&str, &str>,
    script: &str,
    cancel: &AtomicBool,
    callbacks: Option<ScriptCallbacks<'_>>,
    callback_budget: &mut usize,
) -> Result<Option<u64>, String> {
    let owner = &workspace.requests[workspace.selected];
    let start = Instant::now();
    let (frame, _) = execute_script(
        workspace,
        serde_json::json!({
            "recorded":script_response(recorded_response(workspace)?.as_ref()),
            "script":script, "environment":environment, "activeRequestId":owner.id,
        }),
        start,
        cancel,
        callbacks,
        callback_budget,
        SUITE_TIMEOUT,
    )?;
    // Script logs and failure text can contain response bytes. Persist only the verdict.
    match frame["type"].as_str() {
        Some("done") => Ok(frame["assertions"].as_u64().filter(|count| *count > 0)),
        Some("failure") => Ok(None),
        _ => Err("Invalid suite test result".into()),
    }
}

pub fn run_script(
    workspace: &Workspace,
    include_response: bool,
    script: &str,
    cancel: &AtomicBool,
    network: &crate::http::Network,
    signing: &HashMap<String, String>,
) -> Result<Response, String> {
    use serde_json::json;

    if script.trim().is_empty() || script.len() > SCRIPT_LIMIT {
        return Err("Enter a script of up to 64 KiB".into());
    }
    let active_request = workspace
        .requests
        .get(workspace.selected)
        .ok_or("No selected request")?;
    let environment = workspace.script_environment(active_request)?;
    validate_script_environment(&environment)?;
    let start = Instant::now();
    let recorded = if include_response {
        let response = recorded_response(workspace)?;
        Some(script_response(&response))
    } else {
        None
    };
    let mut callback_budget = 10;
    let (final_frame, calls) = execute_script(
        workspace,
        json!({
            "recorded":recorded,
            "script": script,
            "environment": environment,
            "activeRequestId": active_request.id.as_str(),
        }),
        start,
        cancel,
        Some((network, signing)),
        &mut callback_budget,
        "Script exceeded the 20 second wall limit",
    )?;
    if final_frame["type"] == "failure" {
        return Err(final_frame["error"]
            .as_str()
            .unwrap_or("Script failed")
            .chars()
            .take(1000)
            .collect());
    }
    let passed = final_frame["assertions"]
        .as_u64()
        .ok_or("Invalid script assertion count")?;
    let lines = final_frame["lines"]
        .as_array()
        .filter(|lines| lines.len() <= 100)
        .ok_or("Invalid script report")?;
    let mut body = String::new();
    for line in lines {
        let line = line.as_str().ok_or("Invalid script report line")?;
        let _ = writeln!(body, "{}", line.chars().take(2000).collect::<String>());
    }
    Ok(Response {
        status: format!("Script complete · {passed} assertions · {calls} sends"),
        body,
        elapsed_ms: start.elapsed().as_millis() as u64,
        ..Response::default()
    })
}

fn script_request(
    workspace: &Workspace,
    frame: &Value,
    start: Instant,
    cancel: &AtomicBool,
    network: &crate::http::Network,
    signing: &HashMap<String, String>,
) -> Result<Response, String> {
    use std::time::Duration;

    let selector = frame["request"]
        .as_str()
        .filter(|value| !value.trim().is_empty() && value.len() <= 256)
        .ok_or("sendRequest expects a saved request ID or exact name")?;
    let collection = match frame.get("scope") {
        None => None,
        Some(scope) if scope == "collection" => Some(
            workspace
                .requests
                .get(workspace.selected)
                .ok_or("No selected request collection")?
                .collection
                .as_str(),
        ),
        Some(_) => return Err("Invalid script request scope".into()),
    };
    let request = if let Some(request) = workspace
        .requests
        .iter()
        .find(|request| request.id == selector)
    {
        if collection.is_some_and(|collection| request.collection != collection) {
            return Err("Legacy script request is outside the selected collection".into());
        }
        request
    } else {
        let mut matches = workspace.requests.iter().filter(|request| {
            request.name == selector
                && collection.is_none_or(|collection| request.collection == collection)
        });
        let request = matches
            .next()
            .ok_or("No saved request matches that selector")?;
        if matches.next().is_some() {
            return Err("Several saved requests match this name; use a request ID".into());
        }
        request
    };
    if !matches!(request.kind.as_str(), "HTTP" | "GraphQL") {
        return Err("sendRequest supports saved HTTP and GraphQL requests".into());
    }
    let values = frame["overlay"]
        .as_object()
        .filter(|values| values.len() <= 64)
        .ok_or("Invalid script environment overlay")?;
    let mut overlay = HashMap::new();
    for (key, value) in values {
        if key.is_empty()
            || key.len() > 128
            || !key.bytes().enumerate().all(|(index, byte)| {
                byte.is_ascii_alphabetic()
                    || byte == b'_'
                    || (index > 0 && (byte.is_ascii_digit() || matches!(byte, b'.' | b'-')))
            })
        {
            return Err("Invalid script environment key".into());
        }
        let value = value
            .as_str()
            .filter(|value| value.len() <= 4096 && !value.contains(['\r', '\n', '\0']))
            .ok_or("Invalid script environment value")?;
        overlay.insert(key.as_str(), value);
    }
    let signing = signing
        .get(&request.id)
        .map(String::as_str)
        .unwrap_or_default();
    let rendered = if values.is_empty() {
        workspace.render(request)?
    } else {
        let mut protected = request.clone();
        protected.body.clear();
        let baseline = workspace.render(&protected)?;
        let credential = if baseline.auth.trim().is_empty()
            && !baseline.headers.lines().any(|line| {
                line.split_once(':')
                    .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("authorization"))
            }) {
            crate::signing::credential_header(signing)?
        } else {
            None
        };
        let rendered = workspace
            .render_overlay(request, &Inputs::default(), &overlay)?
            .0;
        if baseline.url != rendered.url
            || baseline.query != rendered.query
            || baseline.method != rendered.method
            || baseline.auth != rendered.auth
            || !protected_headers(&baseline.headers, credential)
                .eq(protected_headers(&rendered.headers, credential))
        {
            return Err(
                "Script overlays cannot change endpoint, query, method, or credential headers"
                    .into(),
            );
        }
        rendered
    };
    let remaining = Duration::from_secs(20).saturating_sub(start.elapsed());
    let mut timeout = remaining.as_millis().min(5000);
    let mut settings = String::new();
    {
        let options = network.settings(&request.id)?;
        if options.len() > 32768 {
            return Err("HTTP settings exceed 32 KiB".into());
        }
        for line in options
            .lines()
            .map(str::trim_start)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let (key, value) = line.split_once('=').ok_or("Invalid network setting")?;

            match key.trim() {
                "timeout_ms" if !value.trim().is_empty() => {
                    timeout = timeout.min(
                        value
                            .trim()
                            .parse::<u128>()
                            .ok()
                            .filter(|v| (1..=300000).contains(v))
                            .ok_or("Invalid timeout")?,
                    )
                }
                "timeout_ms" | "redirects" => {}
                _ => {
                    settings.push_str(line);
                    settings.push('\n');
                }
            }
        }
    }
    if timeout < 100 {
        return Err("Insufficient time for a script request".into());
    }
    let response = crate::http::send_with_client(
        &rendered,
        cancel,
        &format!("{settings}timeout_ms={timeout}\nredirects=0"),
        crate::http::SendMode::Script,
        signing,
    )?;
    if response.body.len().saturating_add(response.headers.len()) > 512 * 1024 {
        return Err("Script request response exceeds 512 KiB".into());
    }
    Ok(response)
}

fn protected_headers<'a>(
    headers: &'a str,
    credential: Option<&'a str>,
) -> impl Iterator<Item = &'a str> {
    headers.lines().filter(move |line| {
        line.split_once(':').is_some_and(|(name, _)| {
            name.trim().eq_ignore_ascii_case("host")
                || crate::git::sensitive_name(name)
                || credential.is_some_and(|key| key.eq_ignore_ascii_case(name.trim()))
        })
    })
}

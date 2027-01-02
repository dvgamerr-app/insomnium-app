use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write as _,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use serde_json::Value;

use crate::{
    model::{FOLDER_DEPTH_LIMIT, Inputs, Request, Response, Workspace},
    transfer::{
        lint_openapi_operation, openapi_path_operations, openapi_path_variables,
        validate_openapi_version,
    },
};

const REPORT_ROWS: usize = 100;
const RUN_CANCELLED: &str = "Collection run canceled";
#[path = "runner_chain.rs"]
pub(crate) mod chain;
const SUITE_TIMEOUT: &str = "Suite test exceeded the 20 second wall limit";
const MAX_RUNS: usize = 1000;
const MAX_LINT_OPERATIONS: usize = 4096;
pub(super) const SCRIPT_LIMIT: usize = 64 * 1024;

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

#[derive(Hash)]
pub struct Csv {
    pub name: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Csv {
    pub fn parse(name: String, input: &str) -> Result<Self, String> {
        let (mut rows, truncated) =
            crate::response::csv_rows(input, ',', (1001, 128, 4096), false)?;
        if truncated {
            return Err("CSV limit is 1,000 data rows and 128 columns".into());
        }
        if rows.len() < 2 {
            return Err("CSV needs column names and at least one data row".into());
        }
        let headers: Vec<_> = rows
            .remove(0)
            .into_iter()
            .map(|s| s.trim().to_owned())
            .collect();
        let mut seen = HashSet::new();
        if headers
            .iter()
            .any(|h| h.is_empty() || h.chars().any(char::is_control) || !seen.insert(h))
        {
            return Err("Give every CSV column a unique variable name".into());
        }
        for (i, row) in rows.iter().enumerate() {
            if row.len() != headers.len() || row.iter().any(|v| v.contains(['\r', '\n', '\0'])) {
                return Err(format!(
                    "Check column count and line breaks in CSV data row {}",
                    i + 1
                ));
            }
        }
        Ok(Self {
            name,
            headers,
            rows,
        })
    }
    pub(crate) fn values(&self, row: usize) -> HashMap<&str, &str> {
        self.headers
            .iter()
            .zip(&self.rows[row])
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect()
    }
}

pub fn columns<'a>(workspace: &'a Workspace, collection: &str) -> impl Iterator<Item = &'a str> {
    workspace
        .preferences
        .scopes
        .get(&format!("{collection}/"))
        .into_iter()
        .flat_map(|s| s.lines())
        .map(str::trim_start)
        .filter(|s| !s.starts_with('#'))
        .filter_map(|s| s.split_once('=').map(|(k, _)| k.trim()))
        .filter(|k| !k.is_empty())
}

fn is_private_column(workspace: &Workspace, key: &str) -> bool {
    workspace
        .private_environment
        .lines()
        .filter_map(|s| s.split_once('='))
        .any(|(k, _)| k.trim() == key)
}

pub fn csv_template(workspace: &Workspace, requests: &[usize]) -> Result<String, String> {
    let mut collections = HashSet::new();
    let mut headers: Option<Vec<&str>> = None;
    for &index in requests {
        let request = workspace
            .requests
            .get(index)
            .ok_or("Invalid Runner request")?;
        if !collections.insert(&request.collection) {
            continue;
        }
        let available = columns(workspace, &request.collection);
        if let Some(headers) = &mut headers {
            let available: HashSet<_> = available.collect();
            headers.retain(|key| available.contains(key));
        } else {
            let mut seen = HashSet::new();
            headers = Some(
                available
                    .filter(|key| {
                        !key.starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠', '\u{feff}'])
                            && key.len() <= 4096
                            && !key.chars().any(char::is_control)
                            && !crate::git::sensitive_name(key)
                            && !is_private_column(workspace, key)
                            && seen.insert(*key)
                    })
                    .collect(),
            );
        }
    }
    let headers = headers
        .filter(|headers| !headers.is_empty())
        .ok_or("No common public CSV columns in the selected requests")?;
    if headers.len() > 128 {
        return Err("CSV templates support up to 128 columns".into());
    }
    let row: Vec<_> = headers
        .into_iter()
        .map(|key| {
            if key.contains([',', '"']) {
                format!("\"{}\"", key.replace('"', "\"\""))
            } else {
                key.to_owned()
            }
        })
        .collect();
    Ok(format!("{}\r\n", row.join(",")))
}

pub struct Plan<'a> {
    pub requests: Vec<usize>,
    pub skipped: usize,
    pub iterations: usize,
    pub expected: &'a str,
}

pub fn preset(
    settings: &str,
    action: &str,
    index: usize,
    request: &crate::model::Request,
) -> Result<String, String> {
    let (keys, replacement): (&[&str], String) = match action {
        "Scope" => (
            &["request", "collection", "folder", "order"],
            match index {
                0 => String::new(),
                1 => format!("collection={}", request.collection),
                2 => format!("request={}", request.id),
                _ => return Err("Unknown Runner scope".into()),
            },
        ),
        "Rounds" if (1..=100).contains(&index) => (&["iterations"], format!("iterations={index}")),
        "Expected" if matches!(index, 0 | 200 | 201 | 204) => (
            &["status"],
            if index == 0 {
                "status=2xx".into()
            } else {
                format!("status={index}")
            },
        ),
        _ => return Err("Unknown Runner option".into()),
    };
    if replacement.contains(['\n', '\r']) || replacement.trim_end() != replacement {
        return Err("Choose a scope without line breaks or trailing spaces".into());
    }
    let updated = settings
        .lines()
        .filter(|line| {
            !line
                .split_once('=')
                .is_some_and(|(key, _)| keys.contains(&key.trim()))
        })
        .chain((!replacement.is_empty()).then_some(replacement.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    suite_settings(&updated)?;
    Ok(updated)
}

pub fn selection<'a>(workspace: &Workspace, settings: &'a str) -> Result<Plan<'a>, String> {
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
    Ok(Plan {
        requests,
        skipped,
        iterations,
        expected,
    })
}

pub fn plan<'a>(
    workspace: &Workspace,
    settings: &'a str,
    csv: Option<&Csv>,
) -> Result<Plan<'a>, String> {
    let plan = data_plan(workspace, settings, csv)?;
    if plan.requests.len() > MAX_RUNS / plan.iterations {
        return Err("Collection suite exceeds 1000 sends".into());
    }
    Ok(plan)
}

pub fn data_plan<'a>(
    workspace: &Workspace,
    settings: &'a str,
    csv: Option<&Csv>,
) -> Result<Plan<'a>, String> {
    let Plan {
        requests,
        skipped,
        iterations,
        expected,
    } = selection(workspace, settings)?;
    for &i in &requests {
        for (key, _) in chain::mappings(&workspace.requests[i].outputs)? {
            if is_private_column(workspace, key)
                || csv.is_some_and(|c| c.headers.iter().any(|k| k == key))
            {
                return Err(format!(
                    "Output {key} conflicts with a private or CSV variable"
                ));
            }
        }
    }
    if let Some(csv) = csv {
        let mut checked = HashSet::new();
        for &i in &requests {
            let collection = workspace.requests[i].collection.as_str();
            if !checked.insert(collection) {
                continue;
            }
            let available: HashSet<_> = columns(workspace, collection).collect();
            for key in &csv.headers {
                if !available.contains(key.as_str()) {
                    return Err(format!(
                        "Define {key} in collection {collection} or narrow the scope"
                    ));
                }
                if is_private_column(workspace, key) {
                    return Err(format!("CSV cannot replace private variable {key}"));
                }
            }
        }
    }
    let iterations = iterations * csv.map_or(1, |c| c.rows.len());
    Ok(Plan {
        requests,
        skipped,
        iterations,
        expected,
    })
}

#[derive(Default, Clone)]
pub struct Tracking {
    pub progress: Arc<Mutex<Vec<Step>>>,
    pub only: Option<Retry>,
}

#[derive(Clone, Hash)]
pub struct Retry {
    source: u64,
    pub read_only: bool,
    pub failed: Vec<usize>,
    pub steps: Vec<usize>,
    dependencies: BTreeMap<usize, Vec<usize>>,
}

pub(super) fn read_only_request(request: &Request) -> bool {
    request.kind == "HTTP"
        && matches!(request.method.trim(), "GET" | "HEAD")
        && request.body.trim().is_empty()
        && request.auth.trim().is_empty()
        && request.file_cookies.is_empty()
        && request.imported_network.trim().is_empty()
        && !request.headers.lines().any(|line| {
            line.split_once(':').is_some_and(|(name, _)| {
                [
                    "X-HTTP-Method-Override",
                    "X-HTTP-Method",
                    "X-Method-Override",
                ]
                .iter()
                .any(|header| name.trim().eq_ignore_ascii_case(header))
            })
        })
}

pub fn retry_source(
    workspace: &Workspace,
    settings: &str,
    csv: Option<&Csv>,
    network: &crate::http::Network,
    signing: &HashMap<String, String>,
    inputs: &Inputs,
) -> Result<u64, String> {
    let plan = plan(workspace, settings, csv)?;
    let mut hash = DefaultHasher::new();
    settings.hash(&mut hash);
    csv.hash(&mut hash);
    inputs.hash(&mut hash);
    network.defaults.hash(&mut hash);
    for index in plan.requests {
        let request = &workspace.requests[index];
        request.hash(&mut hash);
        workspace.layers(request).hash(&mut hash);
        workspace.environment_key(request).hash(&mut hash);
        workspace.session_for(request).hash(&mut hash);
        workspace
            .collection_auth
            .get(&request.collection)
            .hash(&mut hash);
        network.requests.get(&request.id).hash(&mut hash);
        signing.get(&request.id).hash(&mut hash);
    }
    Ok(hash.finish())
}

impl Retry {
    pub fn failed(progress: &[Step], source: u64) -> Result<Self, String> {
        Self::select_failed(progress, source, None)
    }

    pub fn failed_step(progress: &[Step], source: u64, index: usize) -> Result<Self, String> {
        Self::select_failed(progress, source, Some(index))
    }

    fn select_failed(progress: &[Step], source: u64, index: Option<usize>) -> Result<Self, String> {
        let failed = progress
            .iter()
            .filter(|step| !step.passed && index.is_none_or(|index| step.index == index))
            .map(|step| step.index)
            .collect::<Vec<_>>();
        if failed.is_empty() {
            return Err("No failed steps to rerun".into());
        }
        let by_index = progress
            .iter()
            .map(|step| (step.index, step))
            .collect::<HashMap<_, _>>();
        let mut pending = failed.clone();
        let mut dependencies = BTreeMap::new();
        while let Some(index) = pending.pop() {
            if dependencies.contains_key(&index) {
                continue;
            }
            let step = by_index
                .get(&index)
                .ok_or("Original Runner prerequisite is unavailable")?;
            pending.extend(step.dependencies.iter().copied());
            dependencies.insert(index, step.dependencies.clone());
        }
        Ok(Self {
            source,
            read_only: false,
            failed,
            steps: dependencies.keys().copied().collect(),
            dependencies,
        })
    }

    pub fn check_source(&self, source: u64) -> Result<(), String> {
        if self.source != source {
            return Err("Original Runner requests or settings changed. Start a new run.".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Step {
    pub index: usize,
    pub request_id: String,
    pub passed: bool,
    pub name: String,
    pub detail: String,
    pub cases: String,
    pub elapsed_ms: u64,
    pub request: String,
    pub response: String,
    pub script: String,
    pub(super) dependencies: Vec<usize>,
}

#[cfg(test)]
pub fn run_suite(
    workspace: Workspace,
    cancel: &AtomicBool,
    settings: &str,
    network: &crate::http::Network,
    signing: &HashMap<String, String>,
    inputs: &Inputs,
    tests: bool,
    csv: Option<&Csv>,
) -> Result<Response, String> {
    run_tracked(
        workspace,
        cancel,
        settings,
        network,
        signing,
        inputs,
        tests,
        csv,
        &Tracking::default(),
    )
}

pub fn run_tracked(
    mut workspace: Workspace,
    cancel: &AtomicBool,
    settings: &str,
    network: &crate::http::Network,
    signing: &HashMap<String, String>,
    inputs: &Inputs,
    tests: bool,
    csv: Option<&Csv>,
    tracking: &Tracking,
) -> Result<Response, String> {
    check_cancel(cancel)?;
    workspace.history.clear();
    let Plan {
        requests,
        skipped,
        iterations,
        expected,
        ..
    } = plan(&workspace, settings, csv)?;
    let chained = requests
        .iter()
        .any(|&i| !workspace.requests[i].outputs.trim().is_empty());
    let mut chain = chain::Chain::default();
    let planned = requests.len() * iterations;
    let steps = if let Some(retry) = &tracking.only {
        retry.check_source(retry_source(
            &workspace, settings, csv, network, signing, inputs,
        )?)?;
        retry.steps.clone()
    } else {
        (0..planned).collect()
    };
    let mappings = requests
        .iter()
        .map(|&index| {
            chain::mappings(&workspace.requests[index].outputs).map(|entries| {
                entries
                    .into_iter()
                    .map(|(key, _)| key.to_owned())
                    .collect::<Vec<_>>()
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if tests {
        validate_tests(
            &workspace,
            steps.iter().map(|step| requests[*step % requests.len()]),
            cancel,
        )?;
    }
    let skipped = if tracking.only.is_none() {
        skipped * iterations
    } else {
        0
    };
    let mut driver = crate::k6::Functional::new(expected.parse::<u16>().ok())?;
    let start = Instant::now();
    let mut passed = 0;
    let mut failed = 0;
    let mut body = String::new();
    let mut stopped = None;
    if requests.is_empty() {
        body.push_str("All matching requests were skipped. Suites support HTTP and GraphQL.");
    }
    let mut outputs = HashMap::new();
    let mut responses = HashMap::new();
    for step in 0..steps.last().map_or(0, |step| step + 1) {
        let index = requests[step % requests.len()];
        let cycle = step / requests.len();
        let row = csv.map_or(0, |c| cycle % c.rows.len());
        if step % requests.len() == 0 {
            chain.0.clear();
            workspace.history.clear();
            outputs.clear();
            responses.clear();
        } else {
            let prev = &workspace.requests[requests[(step - 1) % requests.len()]];
            responses.insert(
                (
                    prev.id.clone(),
                    workspace.active_environment(prev).to_owned(),
                ),
                step - 1,
            );
            for name in &mappings[(step - 1) % requests.len()] {
                outputs.insert(name.as_str(), step - 1);
            }
        }
        let request = &workspace.requests[index];
        let environment = workspace.active_environment(request).to_owned();
        if steps.binary_search(&step).is_err() {
            for name in &mappings[step % requests.len()] {
                chain.0.remove(name);
            }
            workspace.history.retain(|h| {
                h.request.id != request.id
                    || h.environment.as_deref().unwrap_or_default() != environment
            });
            continue;
        }
        let data = csv.map(|c| c.values(row)).unwrap_or_default();
        let mut shareable = false;
        let mut allow_tests = false;
        let mut success = false;
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let step_start = Instant::now();
        let mut method = "HTTP request";
        let mut destination = String::new();
        let mut observed = HashSet::new();
        let retry_chain = tracking.only.as_ref().map(|_| {
            let mut fresh = chain.clone();
            // Keep omitted provider names visible so they cannot fall back to environment values.
            for key in outputs.keys().filter(|&&key| !chain.0.contains_key(key)) {
                fresh
                    .0
                    .insert((*key).to_owned(), "output-placeholder".into());
            }
            fresh
        });
        let rendered = retry_chain.as_ref().unwrap_or(&chain).render_observed(
            &workspace,
            request,
            inputs,
            &data,
            Some(&mut observed),
        );
        let mut dependencies = Vec::new();
        let mut missing = false;
        for dependency in observed {
            use crate::model::RunDependency;
            let provider = match &dependency {
                RunDependency::Output(name) => {
                    missing |= !chain.0.contains_key(name);
                    outputs.get(name.as_str())
                }
                RunDependency::Response(owner, environment) => {
                    responses.get(&(owner.clone(), environment.clone()))
                }
            };
            if let Some(&provider) = provider {
                dependencies.push(provider);
            }
        }
        dependencies.sort_unstable();
        dependencies.dedup();
        let changed_dependencies = tracking.only.as_ref().is_some_and(|retry| {
            missing
                || dependencies
                    .iter()
                    .any(|provider| !retry.dependencies[&step].contains(provider))
        });
        let mut failure = if rendered.is_err() {
            "Could not prepare request. Check its fields, variables and authentication."
        } else {
            "Request failed before receiving an HTTP status"
        };
        let result = rendered.and_then(|(rendered, private)| {
            if changed_dependencies {
                return Err("Runner prerequisites changed".into());
            }
            if tracking.only.as_ref().is_some_and(|retry| retry.read_only)
                && !read_only_request(&rendered)
            {
                failure = "Rendered request needs review before retrying.";
                return Err(failure.into());
            }
            method = match rendered.method.trim() {
                "GET" => "GET",
                "POST" => "POST",
                "PUT" => "PUT",
                "PATCH" => "PATCH",
                "DELETE" => "DELETE",
                "HEAD" => "HEAD",
                "OPTIONS" => "OPTIONS",
                _ => "HTTP request",
            };
            let settings = network.settings(&request.id)?;
            shareable = !private
                && !crate::http::uses_proxy_auth(&settings)
                && request.file_cookies.is_empty()
                && signing.get(&request.id).is_none_or(|v| v.trim().is_empty());
            if tests {
                allow_tests = chained
                    || shareable
                        && rendered.auth.trim().is_empty()
                        && !settings
                            .lines()
                            .any(|line| line.trim_start().starts_with("identity_"))
                        && crate::git::validate_public_request(&rendered).is_ok();
            }
            if allow_tests && !chained {
                destination = preview(&rendered.url);
            }
            let (r, passed) = driver.send(
                &rendered,
                private,
                &settings,
                signing
                    .get(&request.id)
                    .map(String::as_str)
                    .unwrap_or_default(),
                cancel,
            )?;
            success = passed;
            Ok(r)
        });
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let mut response_summary = match &result {
            Ok(response) => format!(
                "{} · {} ms · {} body bytes",
                response.status,
                response.elapsed_ms,
                response.body.len()
            ),
            Err(_) => "No HTTP response".into(),
        };
        if allow_tests
            && !chained
            && let Ok(r) = &result
            && !r.binary
            && !r.body.is_empty()
            && r.body.len() <= 64 * 1024
            && !crate::git::private_literal(&r.body)
            && !crate::git::private_json_fields(&r.body)
        {
            response_summary.push('\n');
            response_summary.push_str(&preview(&r.body));
        }
        let (mut ok, mut detail) = match &result {
            Ok(response) => {
                let code = response.status.split_whitespace().next();
                (
                    success,
                    if tests && success {
                        format!("HTTP {}", code.unwrap_or("unknown"))
                    } else {
                        format!(
                            "Expected HTTP {expected}, received {}",
                            if tests {
                                code.unwrap_or("unknown")
                            } else {
                                &response.status
                            }
                        )
                    },
                )
            }
            Err(_) if changed_dependencies => (
                false,
                "Required output unavailable or dependency changed. Review the full run.".into(),
            ),
            Err(_) => (false, failure.into()),
        };
        if !request.outputs.trim().is_empty() {
            if let Ok(response) = &result
                && success
                && chain.capture(&request.outputs, response).is_ok()
            {
                detail.push_str(" · outputs saved");
            } else {
                ok = false;
                detail.push_str(" · output unavailable");
                stopped = Some(
                    "Check the response status and output mappings before running the next request",
                );
            }
        }
        let mut cases = String::new();
        let script = workspace.requests[index].test_script.as_str();
        let mut script_summary = "Tests disabled";
        if tests && script.trim().is_empty() {
            script_summary = "No test script";
            detail.push_str(" · no tests");
        } else if tests {
            script_summary = "Test script skipped";
            workspace.selected = index;
            if allow_tests
                && let Ok(response) = &result
                && response.body.len() + response.headers.len() <= 512 * 1024
            {
                let mut environment = workspace.script_environment(&workspace.requests[index])?;
                environment.extend(&data);
                if validate_script_environment(&environment).is_err() {
                    ok = false;
                    detail.push_str(" · test skipped (public environment exceeds 64 KiB)");
                } else {
                    script_summary = "Test script executed";
                    match suite_assertions(
                        &workspace,
                        &environment,
                        &data,
                        &mut cases,
                        script,
                        cancel,
                        response,
                    ) {
                        Err(error) if error == RUN_CANCELLED && cancel.load(Ordering::Relaxed) => {
                            break;
                        }
                        Err(error) => {
                            // Persist only host-defined messages, never script output or response text.
                            stopped = Some(match error.as_str() {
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
                            detail.push_str(if cases.is_empty() {
                                " · test failed or no assertions"
                            } else {
                                " · tests failed"
                            });
                        }
                    }
                }
            } else {
                ok = false;
                detail.push_str(" · test skipped (protected, missing or oversized response)");
            }
        }
        workspace.history.retain(|h| {
            h.request.id != request.id
                || h.environment.as_deref().unwrap_or_default() != environment
        });
        let response = match result {
            Ok(response) if shareable && !chained => response,
            _ => Response {
                status: "Error".into(),
                ..Default::default()
            },
        };
        workspace.record(request.clone(), response, Some(environment));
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
        let iteration = cycle / csv.map_or(1, |c| c.rows.len()) + 1;
        if csv.is_some() {
            let _ = write!(body, "Row {} · ", row + 1);
        }
        let _ = writeln!(
            body,
            "{verdict} {name} — {detail} · step {} · iteration {iteration}",
            step + 1
        );
        body.push_str(&cases);

        let mut request = if csv.is_some() {
            format!("{method} · iteration {iteration} · CSV row {}", row + 1)
        } else {
            format!("{method} · iteration {iteration}")
        };
        if !destination.is_empty() {
            request.push('\n');
            request.push_str(&destination);
        }
        let source = &workspace.requests[index].test_script;
        let script = if allow_tests
            && !source.trim().is_empty()
            && !crate::git::private_literal(source)
            && !crate::git::private_json_fields(source)
        {
            format!("{script_summary}\n{}", preview(source))
        } else {
            script_summary.into()
        };
        tracking
            .progress
            .lock()
            .map_err(|_| "Runner progress is unavailable")?
            .push(Step {
                index: step,
                request_id: workspace.requests[index].id.clone(),
                passed: ok,
                name,
                detail,
                cases,
                elapsed_ms: step_start.elapsed().as_millis() as u64,
                request,
                response: response_summary,
                script,
                dependencies,
            });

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
    let unfinished = steps.len() - completed;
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

fn preview(value: &str) -> String {
    let end = value.floor_char_boundary(1024);
    if end < value.len() {
        format!("{}…", &value[..end])
    } else {
        value.to_owned()
    }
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
    const SETTINGS_LIMIT: usize = 4 * 1024;
    const ORDER_LIMIT: usize = 40 * 1024;
    let mut collection = None;
    let mut selector = None;
    let mut order = None;
    if settings.len() > SETTINGS_LIMIT + ORDER_LIMIT {
        return Err("Collection suite settings and order exceed 44 KiB".into());
    }
    let mut folder = None;
    let mut iterations = 1;
    let mut expected = "2xx";
    let mut keys = HashSet::new();
    let mut order_bytes = 0;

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
                order_bytes = value.len();
                if order_bytes > ORDER_LIMIT {
                    return Err("Collection suite order exceeds 40 KiB".into());
                }
                let steps: Vec<String> = serde_json::from_str(value)
                    .map_err(|_| "Order must be a JSON array of request IDs or names")?;
                if steps.len() > MAX_RUNS {
                    return Err("Collection suite order exceeds 1000 requests".into());
                }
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
    if settings.len() - order_bytes > SETTINGS_LIMIT {
        return Err("Collection suite settings exceed 4 KiB outside the order".into());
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
    validate_script_response(&entry.response, &entry.request.kind)?;
    Ok(entry.response.clone())
}

fn validate_script_response(response: &Response, kind: &str) -> Result<(), String> {
    if !response.has_referenceable_status(kind)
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
    Ok(())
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

fn execute_script(
    input: Value,
    start: Instant,
    cancel: &AtomicBool,
    timeout: &str,
) -> Result<Value, String> {
    let check = || {
        check_cancel(cancel)?;
        if start.elapsed() >= std::time::Duration::from_secs(20) {
            return Err(timeout.into());
        }
        Ok(())
    };
    let result = crate::sandbox::execute(input, &check)?;
    check()?;
    Ok(result)
}

pub(crate) fn validate_tests(
    workspace: &Workspace,
    indices: impl IntoIterator<Item = usize>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut validated = HashSet::new();
    for first in indices {
        let owner = &workspace.requests[first];
        let script = owner.test_script.as_str();
        if script.trim().is_empty() || !validated.insert(script) {
            continue;
        }
        if script.len() > SCRIPT_LIMIT {
            return Err(format!("Test script exceeds 64 KiB in {}", owner.name));
        }
        // Check syntax and the pinned runtime before any outbound suite action.
        let validation = crate::sandbox::execute(
            serde_json::json!({"validateOnly":true,"script":script,"environment":{},"activeRequestId":workspace.requests[first].id}),
            &|| check_cancel(cancel),
        )?;
        if validation["validated"] != true {
            return Err(format!(
                "Check JavaScript syntax in {} before running",
                owner.name
            ));
        }
    }
    Ok(())
}

pub(crate) fn performance_assertions(
    workspace: &Workspace,
    index: usize,
    csv: Option<&Csv>,
    samples: &[(usize, &Response)],
    cancel: &AtomicBool,
) -> Result<Vec<(bool, String)>, String> {
    let owner = &workspace.requests[index];
    let mut batch = Vec::new();
    for &(row, response) in samples {
        let data = csv.map(|c| c.values(row)).unwrap_or_default();
        let mut environment = workspace.script_environment(owner)?;
        environment.extend(&data);
        validate_script_environment(&environment)?;
        batch.push(serde_json::json!({"data":data,"recorded":script_response(response),"environment":environment}));
    }
    let result = execute_script(
        serde_json::json!({"batch":batch,"script":owner.test_script,"activeRequestId":owner.id}),
        Instant::now(),
        cancel,
        SUITE_TIMEOUT,
    )?;
    let results = result["results"]
        .as_array()
        .filter(|r| r.len() == samples.len())
        .ok_or("Missing performance assertion results")?;
    results
        .iter()
        .map(|frame| {
            let mut cases = String::new();
            let ok = assertion_results(frame, &owner.test_script, &mut cases)?.is_some();
            Ok((ok, cases))
        })
        .collect()
}

fn suite_assertions(
    workspace: &Workspace,
    environment: &HashMap<&str, &str>,
    data: &HashMap<&str, &str>,
    cases: &mut String,
    script: &str,
    cancel: &AtomicBool,
    response: &Response,
) -> Result<Option<u64>, String> {
    if response.body.len().saturating_add(response.headers.len()) > 512 * 1024 {
        return Err("Script response exceeds 512 KiB".into());
    }
    let owner = &workspace.requests[workspace.selected];
    let start = Instant::now();
    let frame = execute_script(
        serde_json::json!({
            "suite":true,"data":data,"recorded":script_response(response),
            "script":script, "environment":environment, "activeRequestId":owner.id,
        }),
        start,
        cancel,
        SUITE_TIMEOUT,
    )?;
    assertion_results(&frame, script, cases)
}

fn assertion_results(
    frame: &Value,
    script: &str,
    cases: &mut String,
) -> Result<Option<u64>, String> {
    // Never persist dynamic test labels, script logs, or exception text containing response data.
    if let Some(message) = unsupported_assertion(frame) {
        let _ = writeln!(cases, "    FAIL  {message}");
    }
    let mut failed = false;
    for (i, case) in frame["cases"]
        .as_array()
        .into_iter()
        .flatten()
        .take(50)
        .enumerate()
    {
        let passed = case["passed"] == true;
        failed |= !passed;
        let name = case["name"]
            .as_str()
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 100
                    && !s.chars().any(char::is_control)
                    && ['"', '\'']
                        .iter()
                        .any(|q| script.contains(&format!("pm.test({q}{s}{q}")))
            })
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Test {}", i + 1));
        let _ = writeln!(
            cases,
            "    {}  {name}",
            if passed { "PASS" } else { "FAIL" }
        );
    }
    if failed {
        return Ok(None);
    }
    match frame["type"].as_str() {
        Some("done") => Ok(frame["assertions"].as_u64().filter(|count| *count > 0)),
        Some("failure") => Ok(None),
        _ => Err("Invalid suite test result".into()),
    }
}

fn unsupported_assertion(frame: &Value) -> Option<&'static str> {
    match frame["unsupported"].as_str()? {
        "script network requests" => {
            Some("Runner assertions do not support script network requests")
        }
        "environment mutation" => Some("Runner assertions do not support environment mutation"),
        "module loading" => Some("Runner assertions do not support module loading"),
        "active request changes" => Some("Runner assertions do not support active request changes"),
        _ => None,
    }
}

pub fn prepare_script(workspace: &Workspace, script: &str) -> Result<Value, String> {
    if script.trim().is_empty() || script.len() > SCRIPT_LIMIT {
        return Err("Enter a script of up to 64 KiB".into());
    }
    let active_request = workspace
        .requests
        .get(workspace.selected)
        .ok_or("No selected request")?;
    let environment = workspace.script_environment(active_request)?;
    validate_script_environment(&environment)?;
    Ok(serde_json::json!({
        "script":script,
        "environment":environment,
        "activeRequestId":active_request.id.as_str(),
    }))
}

pub fn run_script(
    mut input: Value,
    response: Option<&Response>,
    cancel: &AtomicBool,
) -> Result<Response, String> {
    let start = Instant::now();
    if let Some(response) = response {
        validate_script_response(response, "HTTP")?;
        input["recorded"] = script_response(response);
    } else {
        input["recorded"] = Value::Null;
    }
    let final_frame = execute_script(
        input,
        start,
        cancel,
        "Script exceeded the 20 second wall limit",
    )?;
    if final_frame["type"] == "failure" {
        if let Some(message) = unsupported_assertion(&final_frame) {
            return Err(message.into());
        }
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
        status: format!(
            "Script complete · {passed} assertion{}",
            if passed == 1 { "" } else { "s" }
        ),
        body,
        elapsed_ms: start.elapsed().as_millis() as u64,
        ..Response::default()
    })
}

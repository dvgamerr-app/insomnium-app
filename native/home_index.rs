use crate::{
    collection,
    model::{self, RecentWorkspace, Workspace},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

const RECENT_LIMIT: usize = 100;
const MAX_INDEX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct IndexedRequest {
    id: String,
    name: String,
    method: String,
    kind: String,
    pinned: bool,
    used: u64,
}

pub(super) struct HomeRow {
    pub workspace: usize,
    pub id: String,
    pub name: String,
    pub method: String,
    pub kind: String,
    pub pinned: bool,
    pub used: u64,
}

fn index_name(root: Option<&Path>) -> String {
    match root {
        Some(root) => format!(
            "home-{:x}.json",
            Sha256::digest(root.to_string_lossy().to_lowercase().as_bytes())
        ),
        None => "home-local.json".into(),
    }
}

fn display_name(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) || name.chars().nth(128).is_some() {
        return "Saved request".into();
    }
    let lower = name.to_ascii_lowercase();
    if name.contains("://")
        || name.starts_with(['/', '\\'])
        || name
            .split_whitespace()
            .any(|part| part.starts_with("www.") || part.contains('@'))
        || lower.starts_with("bearer ")
        || lower.starts_with("basic ")
        || name.contains('=')
        || name.contains('?')
        || name.contains("{{")
    {
        return "Saved request".into();
    }
    name.into()
}

fn method(value: &str) -> String {
    reqwest::Method::from_bytes(value.as_bytes()).map_or_else(|_| String::new(), |m| m.to_string())
}

fn kind(value: &str) -> String {
    match value {
        "HTTP" | "GraphQL" | "SSE" | "WebSocket" | "gRPC" => value.into(),
        _ => "Request".into(),
    }
}

fn valid_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|id| !id.is_nil())
}

fn index(
    data: &Workspace,
    last_used: &BTreeMap<String, u64>,
    stored: &[IndexedRequest],
) -> Vec<IndexedRequest> {
    let mut uses: HashMap<&str, u64> = stored
        .iter()
        .map(|row| (row.id.as_str(), row.used))
        .collect();
    for entry in data.history.iter().filter(|entry| !entry.detached) {
        if let Some(ms) = entry
            .recorded_at_ms
            .and_then(|time| u64::try_from(time).ok())
        {
            let used = uses.entry(entry.request.id.as_str()).or_insert(0);
            *used = (*used).max(ms / 1_000);
        }
    }
    let mut rows: Vec<_> = data
        .requests
        .iter()
        .filter_map(|request| {
            let used = last_used
                .get(&request.id)
                .copied()
                .unwrap_or_default()
                .max(uses.get(request.id.as_str()).copied().unwrap_or_default());
            (valid_id(&request.id) && (request.pinned || used > 0)).then(|| IndexedRequest {
                id: request.id.clone(),
                name: if request.name.trim() == request.url.trim() {
                    "Saved request".into()
                } else {
                    display_name(&request.name)
                },
                method: if request.uses_http_method() {
                    method(&request.method)
                } else {
                    String::new()
                },
                kind: kind(&request.kind),
                pinned: request.pinned,
                used,
            })
        })
        .collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.used));
    let mut recent = 0;
    rows.retain(|row| {
        if row.pinned {
            return true;
        }
        recent += 1;
        recent <= RECENT_LIMIT
    });
    rows
}

fn decode(bytes: Option<&[u8]>) -> Result<Vec<IndexedRequest>, String> {
    let Some(bytes) = bytes else {
        return Ok(Vec::new());
    };
    serde_json::from_slice(bytes).map_err(|_| "Invalid Home request index".into())
}

pub(super) fn save(data: &Workspace, last_used: &BTreeMap<String, u64>) -> Result<(), String> {
    let profile = model::workspace_path()?;
    let directory = profile.parent().ok_or("Missing local profile directory")?;
    if !directory.try_exists().map_err(|error| error.to_string())? {
        return Ok(());
    }
    let name = index_name(
        data.library
            .binding
            .as_ref()
            .map(|binding| binding.root.as_path()),
    );
    let previous = collection::document(directory, &name)?;
    let stored = match decode(previous.as_deref()) {
        Ok(rows) => rows,
        Err(error) => {
            let original = previous.as_deref().ok_or(error)?;
            let backup = directory.join(format!("{name}.invalid-{}", uuid::Uuid::new_v4()));
            collection::atomic_write(&backup, original, false)?;
            if collection::document(directory, &name)? != previous {
                return Err("Home index changed while recovering".into());
            }
            Vec::new()
        }
    };
    let bytes =
        serde_json::to_vec(&index(data, last_used, &stored)).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_INDEX_BYTES {
        return Err("Home request index exceeds its size limit".into());
    }
    if previous.as_deref() != Some(bytes.as_slice()) {
        collection::atomic_write(&directory.join(name), &bytes, previous.is_some())?;
    }
    Ok(())
}

pub(super) fn current_rows(data: &Workspace, last_used: &BTreeMap<String, u64>) -> Vec<HomeRow> {
    index(data, last_used, &[])
        .into_iter()
        .map(|row| home_row(0, row))
        .collect()
}

pub(super) fn forget(root: Option<&Path>, id: &str) -> Result<(), String> {
    let profile = model::workspace_path()?;
    let directory = profile.parent().ok_or("Missing local profile directory")?;
    let name = index_name(root);
    let Some(previous) = collection::document(directory, &name)? else {
        return Ok(());
    };
    let mut stored = decode(Some(&previous))?;
    let count = stored.len();
    stored.retain(|row| row.id != id);
    if count != stored.len() {
        let bytes = serde_json::to_vec(&stored).map_err(|e| e.to_string())?;
        if collection::document(directory, &name)?.as_deref() != Some(previous.as_slice()) {
            return Err("Home index changed while removing a stale request".into());
        }
        collection::atomic_write(&directory.join(name), &bytes, true)?;
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Loaded {
    pub rows: Vec<HomeRow>,
    pub used: BTreeMap<String, u64>,
    pub warnings: Vec<String>,
}

pub(super) fn load(recent: &[RecentWorkspace]) -> Result<Loaded, String> {
    let profile = model::workspace_path()?;
    let directory = profile.parent().ok_or("Missing local profile directory")?;
    let mut result = Loaded::default();
    if !directory.try_exists().map_err(|error| error.to_string())? {
        return Ok(result);
    }
    for (workspace, entry) in recent.iter().enumerate() {
        let name = index_name(entry.root.as_deref());
        let rows = match collection::document(directory, &name)
            .and_then(|bytes| decode(bytes.as_deref()))
        {
            Ok(rows) => rows,
            Err(error) => {
                result.warnings.push(format!("{}: {error}", entry.name));
                continue;
            }
        };
        for row in rows
            .into_iter()
            .filter(|r| valid_id(&r.id) && (r.pinned || r.used > 0))
        {
            if workspace == 0 {
                result.used.insert(row.id, row.used);
            } else {
                result.rows.push(home_row(workspace, row));
            }
        }
    }
    Ok(result)
}

fn home_row(workspace: usize, row: IndexedRequest) -> HomeRow {
    HomeRow {
        workspace,
        id: row.id,
        name: display_name(&row.name),
        method: method(&row.method),
        kind: kind(&row.kind),
        pinned: row.pinned,
        used: row.used,
    }
}

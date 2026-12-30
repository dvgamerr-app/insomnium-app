use crate::{
    grpc,
    model::{Request, Response},
};
use gpui::{App, PathPromptOptions, Task};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    io::Read,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy)]
pub enum SourceEdit {
    Remove,
    Earlier,
    Later,
}

pub struct Draft {
    pub query: String,
    names: String,
    status: &'static str,
}

impl Draft {
    pub fn inspect(
        self,
        rendered: String,
        private: bool,
        cancel: &AtomicBool,
    ) -> Result<(String, Response), String> {
        let mut response = grpc::inspect_sources(&rendered, cancel).map_err(|error| {
            if cancel.load(Ordering::Relaxed) {
                "Cancelled".into()
            } else if private {
                "Proto source validation failed with private inputs.".into()
            } else {
                error
            }
        })?;
        if private {
            response = Response {
                body: "Sources compiled. Method details are hidden for private inputs.".into(),
                elapsed_ms: response.elapsed_ms,
                ..Response::default()
            };
        }
        response.status = self.status.into();
        response.body = format!("{}\n\n{}", self.names, response.body);
        Ok((self.query, response))
    }
}

pub fn sources(query: &str) -> Result<Vec<String>, String> {
    source_order(&source_policy(query)?)
}

pub fn review_edit(
    request: Request,
    name: &str,
    edit: SourceEdit,
    cancel: &AtomicBool,
) -> Result<Draft, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }
    let mut policy = source_policy(&request.query)?;
    let mut order = source_order(&policy)?;
    let index = order
        .iter()
        .position(|source| source == name)
        .ok_or("Select an existing proto source")?;
    let status = match edit {
        SourceEdit::Remove => {
            if order.len() == 1 {
                return Err("Replace the source or select reflection to switch away from the last proto file".into());
            }
            policy["files"]
                .as_object_mut()
                .ok_or("Expected a proto file map")?
                .remove(name);
            order.remove(index);
            "Review removed proto source"
        }
        SourceEdit::Earlier if index > 0 => {
            order.swap(index, index - 1);
            "Review proto source order"
        }
        SourceEdit::Later if index + 1 < order.len() => {
            order.swap(index, index + 1);
            "Review proto source order"
        }
        _ => return Err("Proto source is already at the end of the requested direction".into()),
    };
    review_policy(policy, order, status, cancel)
}

pub fn pick(
    cx: &App,
    request: Request,
    include: bool,
    cancel: Arc<AtomicBool>,
) -> Task<Result<Option<Draft>, String>> {
    let selection = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("Choose a proto source folder".into()),
    });
    cx.background_executor().spawn(async move {
        let paths = selection
            .await
            .map_err(|_| "Proto picker closed unexpectedly")?
            .map_err(|e| e.to_string())?;
        paths
            .and_then(|paths| paths.into_iter().next())
            .map(|root| review(&root, request, include, &cancel))
            .transpose()
    })
}

pub fn review(
    root: &Path,
    request: Request,
    include: bool,
    cancel: &AtomicBool,
) -> Result<Draft, String> {
    use std::os::windows::fs::MetadataExt;
    let mut stack = vec![root.to_path_buf()];
    let mut sources = BTreeMap::new();
    let mut remaining = 8 * 1024 * 1024u64;
    let mut entries = 0;
    while let Some(dir) = stack.pop() {
        if !dir.is_dir()
            || dir
                .symlink_metadata()
                .map_err(|e| e.to_string())?
                .file_attributes()
                & 0x400
                != 0
        {
            return Err("Choose a regular directory without junctions".into());
        }
        for item in std::fs::read_dir(&dir).map_err(|e| e.to_string())? {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".into());
            }
            entries += 1;
            if entries > 16384 {
                return Err("Choose a smaller proto tree (16384 entries maximum)".into());
            }
            let item = item.map_err(|e| e.to_string())?;
            let path = item.path();
            let metadata = item.metadata().map_err(|e| e.to_string())?;
            if metadata.file_attributes() & 0x400 != 0 {
                return Err("Proto folders must not contain links or junctions".into());
            }
            if metadata.is_dir() {
                stack.push(path);
                continue;
            }
            if !metadata.is_file() || path.extension().is_none_or(|e| e != "proto") {
                continue;
            }
            let name = path
                .strip_prefix(root)
                .map_err(|_| "Invalid proto source path")?
                .to_str()
                .ok_or("Expected Unicode source names")?
                .replace('\\', "/");
            if sources.len() >= 256 {
                return Err("Select up to 256 proto sources".into());
            }
            let mut source = String::new();
            let limit = remaining.min(2 * 1024 * 1024);
            std::fs::File::open(path)
                .and_then(|file| file.take(limit + 1).read_to_string(&mut source))
                .map_err(|e| format!("Cannot read {name}: {e}"))?;
            if source.len() as u64 > limit {
                return Err("Proto input exceeds 2 MiB per file or 8 MiB total".into());
            }
            remaining -= source.len() as u64;
            sources.insert(name, source);
        }
    }
    if sources.is_empty() {
        return Err("No .proto files found".into());
    }
    let mut policy = source_policy(&request.query)?;
    let mut order = if include {
        source_order(&policy)?
    } else {
        Vec::new()
    };
    policy
        .as_object_mut()
        .ok_or("Expected gRPC policy")?
        .remove("reflection");
    if !include || policy.get("files").is_none() {
        policy["files"] = serde_json::json!({})
    }
    let files = policy["files"]
        .as_object_mut()
        .ok_or("Expected a proto file map")?;
    for (name, source) in sources {
        if files.keys().any(|file| file.eq_ignore_ascii_case(&name)) {
            return Err(format!(
                "Duplicate proto source {name}. Use a non-overlapping include folder."
            ));
        }
        order.push(name.clone());
        files.insert(name, source.into());
    }
    let status = if include {
        "Review merged proto sources"
    } else {
        "Review replacement proto sources"
    };
    review_policy(policy, order, status, cancel)
}

fn source_policy(query: &str) -> Result<Value, String> {
    let legacy =
        serde_json::from_str::<Value>(query).is_ok_and(|policy| policy["jsonMode"] == "legacy");
    serde_json::from_str(&grpc::set_json_mode(query, legacy)?).map_err(|error| error.to_string())
}

fn source_order(policy: &Value) -> Result<Vec<String>, String> {
    let Some(files) = policy.get("files") else {
        return Ok(Vec::new());
    };
    let files = files.as_object().ok_or("Expected a proto file map")?;
    let Some(order) = policy.get("sourceOrder") else {
        let mut names: Vec<_> = files.keys().cloned().collect();
        names.sort_unstable();
        return Ok(names);
    };
    let order: Vec<String> =
        serde_json::from_value(order.clone()).map_err(|_| "Expected a proto source order array")?;
    let mut seen = HashSet::with_capacity(order.len());
    if order.len() != files.len()
        || order
            .iter()
            .any(|name| !files.contains_key(name) || !seen.insert(name))
    {
        return Err("Proto source order must list each source exactly once".into());
    }
    Ok(order)
}

fn review_policy(
    mut policy: Value,
    order: Vec<String>,
    status: &'static str,
    cancel: &AtomicBool,
) -> Result<Draft, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }
    let names = order.join("\n");
    policy["sourceOrder"] = order.into();
    let query = serde_json::to_string_pretty(&policy).map_err(|e| e.to_string())?;
    Ok(Draft {
        query,
        names,
        status,
    })
}

#[path = "journal.rs"]
mod journal;
#[path = "library.rs"]
pub mod library;
use crate::file_identity::{FileIdentity, file_identity};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard},
};

const MAX_PROFILE_BYTES: u64 = 64 * 1024 * 1024;
const RECENT_WORKSPACES: &str = "recent-workspaces.yaml";
const MAX_RECENT_WORKSPACES: usize = 24;

#[cfg(test)]
thread_local! {
    pub(crate) static NEXT_STAGE_QUOTA: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}
pub(crate) const FOLDER_DEPTH_LIMIT: usize = 512;

pub(crate) fn validate_folder_depth(folder: &str) -> Result<(), String> {
    if folder
        .split('/')
        .filter(|part| !part.is_empty())
        .nth(FOLDER_DEPTH_LIMIT)
        .is_some()
    {
        return Err(format!(
            "Folder paths support up to {FOLDER_DEPTH_LIMIT} levels. Shorten the folder path."
        ));
    }
    Ok(())
}
const MAX_HISTORY_BYTES: usize = 32 * 1024 * 1024;
const MAX_HISTORY_ENTRIES: usize = 250;
pub type ImportedScript = std::sync::Arc<(String, String)>;
static PROFILE_OWNER: Mutex<Option<File>> = Mutex::new(None);

#[derive(Clone, Debug, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    #[serde(skip)]
    pub lazy: bool,
    #[serde(skip)]
    pub indexed_tests: bool,
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub folder: String,
    pub collection: String,
    pub pinned: bool,
    pub method: String,
    pub url: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disabled_headers: Vec<(usize, String)>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disabled_query: Vec<(usize, String)>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disabled_form: Vec<(usize, String)>,
    pub headers: String,
    pub body: String,
    pub body_mode: String,
    pub auth: String,
    #[serde(skip)]
    pub imported_network: String,
    #[serde(skip)]
    pub imported_scripts: Vec<ImportedScript>,
    #[serde(skip)]
    pub test_script: String,
    #[serde(skip)]
    pub outputs: String,
    #[serde(skip)]
    pub file_cookies: Vec<(String, String, i64)>,
    pub query: String,
    pub kind: String,
}

pub(crate) type BodyDrafts = std::collections::BTreeMap<String, ProtocolDrafts>;

#[derive(Clone, Debug, Default, Hash, Serialize, Deserialize)]
pub(crate) struct ProtocolDrafts {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    alternate_query: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    alternate_disabled: Vec<(usize, String)>,
    // Keep existing encrypted profiles readable with their protocol names at the top level.
    #[serde(flatten)]
    bodies: std::collections::BTreeMap<String, BodyDraft>,
}

impl ProtocolDrafts {
    pub(crate) fn remap<'a>(
        &mut self,
        resolve: impl Fn(&str) -> Option<&'a str> + Copy,
    ) -> Result<(), String> {
        let update = |text: &mut String| -> Result<(), String> {
            *text = crate::templates::copy_response_owners(text, resolve)?;
            Ok(())
        };
        update(&mut self.alternate_query)?;
        for (_, row) in &mut self.alternate_disabled {
            update(row)?;
        }
        for draft in self.bodies.values_mut() {
            update(&mut draft.body)?;
            for (_, row) in &mut draft.disabled {
                update(row)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Hash, Serialize, Deserialize)]
pub(crate) struct BodyDraft {
    body: String,
    mode: String,
    disabled: Vec<(usize, String)>,
}

impl Default for BodyDraft {
    fn default() -> Self {
        Self {
            body: String::new(),
            mode: "text".into(),
            disabled: Vec::new(),
        }
    }
}

#[path = "rows.rs"]
mod rows;
pub(crate) use rows::{RowKind, editor_query, query_delimiter};

pub fn canonical_folder(path: &str) -> String {
    path.split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

impl Default for Request {
    fn default() -> Self {
        Self::new()
    }
}

impl Request {
    pub(crate) fn switch_protocol(&mut self, kind: &str, drafts: &mut BodyDrafts) {
        if self.kind == kind {
            return;
        }
        let saved = drafts.entry(self.id.clone()).or_default();
        if (self.kind == "gRPC") != (kind == "gRPC") {
            std::mem::swap(&mut self.query, &mut saved.alternate_query);
            std::mem::swap(&mut self.disabled_query, &mut saved.alternate_disabled);
        }
        let bodies = &mut saved.bodies;
        let next = bodies.remove(kind).unwrap_or_default();
        let previous = BodyDraft {
            body: std::mem::replace(&mut self.body, next.body),
            mode: std::mem::replace(&mut self.body_mode, next.mode),
            disabled: std::mem::replace(&mut self.disabled_form, next.disabled),
        };
        bodies.insert(std::mem::replace(&mut self.kind, kind.into()), previous);
    }

    pub fn uses_http_method(&self) -> bool {
        matches!(self.kind.as_str(), "HTTP" | "GraphQL" | "SSE")
    }

    pub fn request_badge(&self) -> &str {
        match self.kind.as_str() {
            "HTTP" => &self.method,
            "WebSocket" => "WS",
            other => other,
        }
    }

    pub fn has_tests(&self) -> bool {
        if self.lazy {
            self.indexed_tests
        } else {
            !self.test_script.trim().is_empty()
        }
    }

    pub fn new() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: "New Request".into(),
            ..Self::empty_editor()
        }
    }

    pub fn empty_editor() -> Self {
        Self {
            lazy: false,
            indexed_tests: false,
            id: String::new(),
            name: String::new(),
            folder: String::new(),
            collection: "Default".into(),
            pinned: false,
            method: "GET".into(),
            url: String::new(),
            disabled_headers: vec![],
            disabled_query: vec![],
            disabled_form: vec![],
            headers: String::new(),
            body: String::new(),
            body_mode: "text".into(),
            auth: String::new(),
            imported_network: String::new(),
            imported_scripts: Vec::new(),
            test_script: String::new(),
            outputs: String::new(),
            file_cookies: Vec::new(),
            query: String::new(),
            kind: "HTTP".into(),
        }
    }
}

#[derive(Clone, Debug, Hash, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Response {
    #[serde(skip)]
    pub large: Option<crate::large_body::LargeBody>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub timeline: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sent: String,
    pub binary: bool,
    pub network: String,
    pub status: String,
    pub headers: String,
    pub body: String,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, Hash, Default, Serialize, Deserialize)]
pub struct History {
    #[serde(skip)]
    pub deferred: Option<(usize, usize)>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub detached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_at_ms: Option<i64>,
    pub request: Request,
    pub response: std::sync::Arc<Response>,
}

impl History {
    pub fn context_label(&self) -> String {
        if self.request.kind == "Runner" {
            return "Runner".into();
        }
        let environment = self
            .environment
            .as_deref()
            .filter(|v| !v.is_empty())
            .unwrap_or("Base");
        format!("{} · {environment}", self.request.collection)
    }

    pub fn recorded_label(&self) -> String {
        let Some(date) = self.recorded_at_ms.and_then(|milliseconds| {
            time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(milliseconds) * 1_000_000)
                .ok()
        }) else {
            return String::new();
        };
        format!(
            "{:02}-{:02} {:02}:{:02}:{:02} UTC",
            u8::from(date.month()),
            date.day(),
            date.hour(),
            date.minute(),
            date.second()
        )
    }

    fn matches_source(&self, owner: &Request, environment: &str, allow_legacy: bool) -> bool {
        !self.detached
            && self.request.id == owner.id
            && self.request.collection == owner.collection
            && self.request.kind == owner.kind
            && self
                .environment
                .as_deref()
                .map_or(allow_legacy && environment.is_empty(), |recorded| {
                    recorded == environment
                })
    }
}

pub fn valid_draft_name(name: &str) -> bool {
    !name.trim().is_empty() && name.chars().count() <= 128 && !name.chars().any(char::is_control)
}

#[derive(Clone, Debug, Default, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    #[serde(skip)]
    pub(crate) body_drafts: BodyDrafts,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub pending_no_auth: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub git_no_check: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub git_no_message: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub git_disconnected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_last_sync: Option<u64>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub socket_message_names:
        std::collections::BTreeMap<String, std::collections::BTreeMap<usize, String>>,
    pub socket_messages: std::collections::BTreeMap<String, Vec<String>>,
    pub saved_cookies: std::collections::BTreeMap<String, String>,
    pub tabs: Vec<String>,
    pub collapsed: Vec<String>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub group_order: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sidebar_order: Vec<String>,
    pub light: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub nocturne: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent_color: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub software_rendering: bool,
    pub geometry: Option<[i32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor: Option<String>,
    pub maximized: bool,
    pub zoom: i8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor_font_size: Option<u8>,
    pub split: u8,
    pub environments: std::collections::BTreeMap<String, String>,
    pub selected_env: std::collections::BTreeMap<String, String>,
    pub scopes: std::collections::BTreeMap<String, String>,
}

impl Preferences {
    pub fn editor_size(&self) -> u8 {
        self.editor_font_size.unwrap_or(14).clamp(10, 32)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecentWorkspace {
    pub root: Option<PathBuf>,
    pub name: String,
    pub branch: Option<String>,
}

#[derive(Clone, Hash)]
pub struct RefreshToken {
    pub url: String,
    pub client: String,
    pub value: String,
}

impl std::fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[private]")
    }
}

#[derive(Clone, Hash)]
pub struct SessionToken {
    pub environment_key: String,
    pub oauth_prefix: Option<String>,
    pub refresh: Option<RefreshToken>,
    pub origin: String,
    pub value: String,
    pub expires: Option<std::time::Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupReview {
    pub digest: [u8; 32],
    pub pending: Option<(FileIdentity, [u8; 32])>,
    backup: FileIdentity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileBase {
    identity: FileIdentity,
    bytes: std::sync::Arc<Vec<u8>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Workspace {
    #[serde(skip)]
    pub library: library::Library,
    #[serde(skip)]
    pub base: Option<ProfileBase>,
    #[serde(skip)]
    pub reviewed_backup: Option<BackupReview>,
    pub requests: Vec<Request>,
    #[serde(default)]
    pub preferences: Preferences,
    #[serde(default)]
    pub history: Vec<History>,
    #[serde(default)]
    pub environment: String,
    #[serde(skip)]
    pub private_environment: String,
    #[serde(skip)]
    pub tokens: HashMap<String, SessionToken>,
    #[serde(skip)]
    pub(crate) collection_auth:
        std::collections::BTreeMap<String, crate::collection_auth::DefaultAuth>,
    #[serde(skip)]
    pub(crate) auth_choices: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, crate::collection_auth::DefaultAuth>,
    >,
    #[serde(default)]
    pub selected: usize,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            requests: vec![Request::new()],
            ..Self::empty()
        }
    }
}

pub const TOKEN_EXPIRED: &str = "OAuth token expired. Refresh the token before sending.";

impl Workspace {
    pub fn empty() -> Self {
        Self {
            library: Default::default(),
            base: None,
            reviewed_backup: None,
            requests: Vec::new(),
            preferences: Preferences::default(),
            history: Vec::new(),
            environment: String::new(),
            private_environment: String::new(),
            tokens: HashMap::new(),
            collection_auth: Default::default(),
            auth_choices: Default::default(),
            selected: 0,
        }
    }
    pub fn editor_request(&self) -> &Request {
        static EMPTY: LazyLock<Request> = LazyLock::new(Request::empty_editor);
        self.requests.get(self.selected).unwrap_or(&EMPTY)
    }

    pub fn session_for(&self, request: &Request) -> Option<&SessionToken> {
        self.tokens
            .get(&request.id)
            .filter(|token| token.environment_key == self.environment_key(request))
    }
    pub fn cached_refresh(
        &self,
        id: &str,
        origin: &str,
        url: &str,
        client: &str,
    ) -> Result<&str, String> {
        self.requests
            .iter()
            .find(|request| request.id == id)
            .and_then(|request| self.session_for(request))
            .filter(|session| session.origin == origin)
            .and_then(|session| session.refresh.as_ref())
            .filter(|token| token.url == url && token.client == client)
            .map(|token| token.value.as_str())
            .ok_or_else(|| {
                "Enter a refresh token or use the original token URL, client ID and request origin."
                    .into()
            })
    }
    pub fn scope(r: &Request) -> String {
        format!("{}/{}", r.collection, canonical_folder(&r.folder))
    }
    pub fn active_environment(&self, r: &Request) -> &str {
        self.preferences
            .selected_env
            .get(&r.collection)
            .map(String::as_str)
            .unwrap_or_default()
    }
    pub fn latest_response(
        &self,
        owner: &Request,
        environment: &str,
        allow_legacy: bool,
    ) -> Option<&History> {
        self.history
            .iter()
            .find(|entry| entry.matches_source(owner, environment, allow_legacy))
    }

    pub fn detach_responses(&mut self, owner: &Request, environment: &str) {
        for entry in &mut self.history {
            if entry.matches_source(owner, environment, true) {
                entry.detached = true;
            }
        }
    }

    pub fn environment_key(&self, r: &Request) -> String {
        format!("{}/{}", r.collection, self.active_environment(r))
    }
    pub fn layers<'a>(&'a self, r: &Request) -> Vec<&'a str> {
        self.named_layers(r)
            .into_iter()
            .map(|(_, layer)| layer)
            .collect()
    }
    pub fn named_layers<'a>(&'a self, r: &Request) -> Vec<(String, &'a str)> {
        let mut layers = vec![(String::from("Global"), self.environment.as_str())];
        let mut path = format!("{}/", r.collection);
        if let Some(value) = self.preferences.scopes.get(&path) {
            layers.push(("Collection".into(), value))
        }
        for part in r.folder.split('/').filter(|part| !part.is_empty()) {
            path.push_str(part);
            if let Some(value) = self.preferences.scopes.get(&path) {
                layers.push((path.clone(), value))
            }
            path.push('/');
        }
        if let Some(value) = self.preferences.environments.get(&self.environment_key(r)) {
            layers.push((format!("Environment {}", self.active_environment(r)), value))
        }
        layers.push(("Private".into(), &self.private_environment));
        layers
    }

    #[cfg(test)]
    pub fn load() -> Result<Self, String> {
        Self::load_with_renderer(|_| {})
    }

    pub fn load_with_renderer(ready: impl FnOnce(bool)) -> Result<Self, String> {
        Self::load_profile(active_profile()?, ready)
    }

    fn load_profile(path: PathBuf, ready: impl FnOnce(bool)) -> Result<Self, String> {
        let _owner = lock_workspace(&path)?;
        journal::recover(&path, None)?;
        let Some(profile) = read_workspace(&path)? else {
            if backup_path(&path).try_exists().map_err(|e| e.to_string())? {
                return Err("Workspace missing. Restore the backup before saving.".into());
            }
            let mut data = Self::empty();
            data.library.profile = (path != workspace_path()?).then_some(path);
            return Ok(data);
        };
        let mut data = profile.workspace;
        data.library.profile = (path != workspace_path()?).then_some(path);
        ready(data.preferences.software_rendering);
        data.open_collections()?;
        let mut data = data.ready();
        data.base = Some(profile.base);
        Ok(data)
    }

    fn profile_path(&self) -> Result<PathBuf, String> {
        self.library.profile.clone().map_or_else(workspace_path, Ok)
    }

    fn profile_slot(default: &Path, key: &str) -> PathBuf {
        use sha2::{Digest, Sha256};
        let hash = format!("{:x}", Sha256::digest(key.as_bytes()));
        profile_directory(default).join(hash).join("profile.yaml")
    }

    fn project_profile(root: &Path) -> Result<PathBuf, String> {
        let default = workspace_path()?;
        Ok(Self::profile_slot(
            &default,
            &root.to_string_lossy().to_lowercase(),
        ))
    }

    // Both locations were used for Git before connected projects had dedicated profiles.
    fn legacy_profiles(default: &Path) -> [PathBuf; 2] {
        [
            default.to_owned(),
            Self::profile_slot(default, "insomnium:local-workspace"),
        ]
    }

    pub fn copy_to_workspace(
        &self,
        binding: crate::workspace_git::Binding,
    ) -> Result<Self, String> {
        let mut draft = self.clone();
        draft.hydrate_all()?;
        for row in &mut draft.history {
            if row.deferred.is_some() {
                *row = self.history_entry(row)?.into_owned();
            }
        }
        let empty = std::mem::take(&mut draft.library.empty_collections);
        draft.library = Default::default();
        draft.library.empty_collections = empty;
        draft.library.profile = Some(Self::project_profile(&binding.root)?);
        draft.library.binding = Some(binding);
        draft.base = None;
        draft.reviewed_backup = None;
        draft.save()?;
        Ok(draft)
    }

    pub fn standalone_after_failure(root: &Path) -> Result<Self, String> {
        let key = format!("standalone:{}", root.to_string_lossy().to_lowercase());
        Self::load_profile(Self::profile_slot(&workspace_path()?, &key), |_| {})
    }
    pub fn open_workspace(root: &Path) -> Result<Self, String> {
        Self::open_project(root, false)
    }
    pub fn open_after_failure(root: &Path) -> Result<Self, String> {
        Self::open_project(root, true)
    }
    fn open_project(root: &Path, recover: bool) -> Result<Self, String> {
        let binding = crate::workspace_git::Binding::open(root)?;
        let mut path = Self::project_profile(&binding.root)?;
        for candidate in Self::legacy_profiles(&workspace_path()?) {
            let Some(bound) = (match read_workspace(&candidate) {
                Err(_) if recover && active_profile().as_ref() == Ok(&candidate) => continue,
                result => result?,
            })
            .and_then(|saved| saved.workspace.library.workspace) else {
                break;
            };
            if bound.canonicalize().ok().as_ref() == Some(&binding.root) {
                path = candidate;
                break;
            }
        }
        let mut next = Self::load_profile(path, |_| {})?;
        if next.base.is_none() {
            next.reload_workspace(binding, &[])?;
            // Only seed the first visit. An empty saved tab strip is intentional.
            if let Some(request) = next.requests.get(next.selected) {
                next.preferences.tabs.push(request.id.clone());
            }
            next.save()?;
        } else if next.library.binding.as_ref().map(|b| &b.root) != Some(&binding.root) {
            return Err("The local profile belongs to another workspace".into());
        }
        Ok(next)
    }

    pub fn local_workspace() -> Result<Self, String> {
        let default = workspace_path()?;
        let mut path = Self::profile_slot(&default, "insomnium:local-only");
        for candidate in Self::legacy_profiles(&default) {
            if !read_workspace(&candidate)?
                .is_some_and(|saved| saved.workspace.library.workspace.is_some())
            {
                path = candidate;
                break;
            }
        }
        let local = Self::load_profile(path, |_| {})?;
        if local.library.binding.is_some() {
            return Err("Local profile belongs to a workspace".into());
        }
        Ok(local)
    }

    pub fn workspace_name(&self) -> String {
        self.library
            .binding
            .as_ref()
            .and_then(|binding| {
                binding.name.clone().or_else(|| {
                    binding
                        .root
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
            })
            .unwrap_or_else(|| "Local workspace".into())
    }

    pub fn recent_workspace(&self, branch: Option<&str>) -> RecentWorkspace {
        RecentWorkspace {
            root: self
                .library
                .binding
                .as_ref()
                .map(|binding| binding.root.clone()),
            name: self.workspace_name(),
            branch: branch.map(str::to_owned),
        }
    }

    pub fn recent_workspaces() -> Result<Vec<RecentWorkspace>, String> {
        let default = workspace_path()?;
        let directory = profile_directory(&default);
        if !directory.try_exists().map_err(|e| e.to_string())? {
            return Ok(Vec::new());
        }
        let Some(bytes) = crate::collection::document(directory, RECENT_WORKSPACES)? else {
            return Ok(Vec::new());
        };
        let mut recent: Vec<RecentWorkspace> = serde_yaml_ng::from_slice(&bytes)
            .map_err(|e| format!("Invalid recent workspaces: {e}"))?;
        let mut roots = HashSet::new();
        recent.retain(|entry| {
            !entry.name.is_empty()
                && !entry.name.chars().any(char::is_control)
                && entry.root.as_ref().is_none_or(|path| {
                    path.is_absolute()
                        && path.components().all(|part| match part {
                            Component::Normal(name) => {
                                name.to_str().is_some_and(crate::collection::safe_component)
                            }
                            Component::ParentDir => false,
                            _ => true,
                        })
                })
                && entry.branch.as_ref().is_none_or(|branch| {
                    entry.root.is_some()
                        && !branch.is_empty()
                        && !branch.chars().any(char::is_control)
                })
                && roots.insert(entry.root.clone())
        });
        recent.truncate(MAX_RECENT_WORKSPACES);
        Ok(recent)
    }

    pub fn remember_recent(&self, branch: Option<&str>) -> Result<(), String> {
        let default = workspace_path()?;
        let _owner = lock_workspace(&default)?;
        let mut recent = Self::recent_workspaces()?;
        let mut entry = self.recent_workspace(branch);
        if let Some(index) = recent.iter().position(|item| item.root == entry.root) {
            let old = recent.remove(index);
            entry.branch = entry.branch.or(old.branch);
        }
        recent.insert(0, entry);
        recent.truncate(MAX_RECENT_WORKSPACES);
        Self::write_recent(&default, &recent)
    }

    pub fn update_recent(root: &Path, name: Option<&str>) -> Result<(), String> {
        let default = workspace_path()?;
        let _owner = lock_workspace(&default)?;
        let mut recent = Self::recent_workspaces()?;
        if let Some(index) = recent
            .iter()
            .position(|entry| entry.root.as_deref() == Some(root))
        {
            if let Some(name) = name {
                recent[index].name = name.to_owned();
            } else {
                recent.remove(index);
            }
            Self::write_recent(&default, &recent)?;
        }
        Ok(())
    }

    fn write_recent(default: &Path, recent: &[RecentWorkspace]) -> Result<(), String> {
        let file = profile_directory(default).join(RECENT_WORKSPACES);
        let yaml = serde_yaml_ng::to_string(&recent).map_err(|e| e.to_string())?;
        crate::collection::atomic_write(
            &file,
            yaml.as_bytes(),
            file.try_exists().map_err(|e| e.to_string())?,
        )
    }

    pub fn remember_workspace(&self) -> Result<(), String> {
        let default = workspace_path()?;
        let _owner = lock_workspace(&default)?;
        let path = self.profile_path()?;
        let slot = if path == default {
            "local"
        } else {
            profile_directory(&path)
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("Invalid workspace profile")?
        };
        let marker = profile_directory(&default).join("active-workspace");
        crate::collection::atomic_write(
            &marker,
            slot.as_bytes(),
            marker.try_exists().map_err(|e| e.to_string())?,
        )
    }

    pub fn restore_backup() -> Result<Self, String> {
        let path = active_profile()?;
        let _owner = lock_workspace(&path)?;
        let pending = journal::pending_id(&path)?;
        let backup = backup_path(&path);
        let profile = read_workspace(&backup)?
            .ok_or_else(|| format!("No workspace backup at {}", backup.display()))?;
        let mut data = profile.workspace;
        data.library.profile = (path != workspace_path()?).then(|| path.clone());
        data.open_collections()?;
        let mut data = data.ready();
        let primary = inspect_workspace(&path)?;
        data.reviewed_backup = Some(BackupReview {
            digest: journal::digest(&profile.base.bytes),
            pending,
            backup: profile.base.identity,
        });
        data.base = primary.into_base();
        Ok(data)
    }

    pub fn repair_primary(&mut self) -> Result<(), String> {
        let path = self.profile_path()?;
        let _owner = lock_workspace(&path)?;
        let review = self
            .reviewed_backup
            .ok_or("Review a backup before repair")?;
        self.check_review(&path)?;
        let directory = profile_directory(&path);
        let primary = match inspect_workspace(&path)? {
            WorkspaceFile::Malformed { base, .. } => Some(base),
            WorkspaceFile::Missing if review.pending.is_some() => None,
            WorkspaceFile::Valid(p) if review.pending.is_some() => Some(p.base),
            WorkspaceFile::Missing => return Err("The primary workspace is missing".into()),
            WorkspaceFile::Valid(_) => {
                return Err("The primary workspace is valid; repair refused".into());
            }
        };
        if self.base != primary {
            return Err("Primary changed. Review backup again".into());
        }
        self.sync_collections(directory)?;
        let staged = self.stage(directory)?;
        let quarantine = if let Some(original) = &primary {
            let mut quarantine = tempfile::Builder::new()
                .prefix("profile.quarantine-")
                .suffix(".yaml")
                .tempfile_in(directory)
                .map_err(|error| format!("Could not stage primary quarantine: {error}"))?;
            quarantine
                .write_all(&original.bytes)
                .and_then(|()| quarantine.as_file().sync_all())
                .map_err(|error| format!("Could not preserve the primary: {error}"))?;
            Some(quarantine)
        } else {
            None
        };
        self.check_review(&path)?;
        // A denied primary replacement must leave the interrupted save active for retry.
        self.commit_stage(staged, &path, None)?;
        if let Some(mut quarantine) = quarantine {
            quarantine.disable_cleanup(true);
            quarantine
                .keep()
                .map_err(|error| format!("Primary restored. Check preserved original: {error}"))?;
        }
        if let Some(expected) = review.pending {
            journal::quarantine(&path, expected)
                .map_err(|e| format!("Primary restored. Journal still needs review: {e}"))?;
        }
        Ok(())
    }

    fn check_review(&self, path: &Path) -> Result<(), String> {
        let profile =
            read_workspace(&backup_path(path))?.ok_or("A valid workspace backup is required")?;
        let review = self.reviewed_backup.ok_or("Review a backup first")?;
        if journal::pending_id(path)? != review.pending {
            return Err("Journal changed. Review backup again.".into());
        }
        if profile.base.identity != review.backup
            || journal::digest(&profile.base.bytes) != review.digest
        {
            return Err("Backup changed. Review it again.".into());
        }
        Ok(())
    }
    fn ready(mut self) -> Self {
        let collections: HashSet<_> = self
            .requests
            .iter()
            .map(|r| r.collection.as_str())
            .chain(self.library.items.keys().map(String::as_str))
            .collect();
        self.preferences
            .saved_cookies
            .retain(|name, _| collections.contains(name.as_str()));
        let live: HashSet<_> = self.requests.iter().map(|r| r.id.clone()).collect();
        self.detach_history(|id| !live.contains(id));
        self.preferences
            .body_drafts
            .retain(|id, _| live.contains(id));
        self.preferences
            .socket_messages
            .retain(|id, _| live.contains(id));
        self.preferences
            .socket_message_names
            .retain(|id, _| live.contains(id));
        self.preferences
            .sidebar_order
            .retain(|id| live.contains(id));
        let mut unique = HashSet::new();
        self.preferences
            .tabs
            .retain(|id| live.contains(id) && unique.insert(id.clone()));
        let environments = &self.preferences.environments;
        self.preferences.selected_env.retain(|collection, name| {
            name.is_empty() || environments.contains_key(&format!("{collection}/{name}"))
        });
        self.preferences.zoom = self.preferences.zoom.clamp(-4, 6);
        self.preferences.editor_font_size = self
            .preferences
            .editor_font_size
            .map(|size| size.clamp(10, 32));
        if self.preferences.split != 0 {
            self.preferences.split = self.preferences.split.clamp(30, 70);
        }
        self.selected = self.selected.min(self.requests.len().saturating_sub(1));
        self
    }

    pub fn save(&mut self) -> Result<(), String> {
        self.save_snapshot()?;
        self.compact_saved_history();
        Ok(())
    }

    pub fn save_snapshot(&mut self) -> Result<(), String> {
        for request in &self.requests {
            validate_folder_depth(&request.folder)?;
        }
        let path = self.profile_path()?;
        let _owner = lock_workspace(&path)?;
        if let Some(review) = self.reviewed_backup {
            if review.pending.is_some() {
                return Err(
                    "Choose Repair to preserve the interrupted save before restoring.".into(),
                );
            }
            self.check_review(&path)?;
        } else {
            journal::recover(&path, None)?;
        }
        let directory = profile_directory(&path);
        let validated = if self.reviewed_backup.is_none() {
            self.base.as_ref()
        } else {
            None
        };
        let actual = read_workspace_checked(&path, validated)?;
        if self.base != actual {
            return Err("Workspace changed outside the app. Reopen before saving.".into());
        }
        if self.reviewed_backup.is_none()
            && actual.is_none()
            && backup_path(&path).try_exists().map_err(|e| e.to_string())?
        {
            return Err("Restore the backup before saving".into());
        }
        self.sync_collections(directory)?;
        let staged = self.stage(directory)?;
        if self.reviewed_backup.is_some() {
            self.check_review(&path)?
        }
        let old = read_workspace(&backup_path(&path))?.map(|w| w.workspace.library);
        let backup = actual
            .as_ref()
            .map(|base| library::decode(&base.bytes).map(|w| w.library))
            .transpose()?;
        self.commit_stage(staged, &path, actual.as_ref())?;
        journal::recover(&path, actual.as_ref().zip(self.base.as_ref()))
            .map_err(|e| format!("Primary workspace saved. Backup pending. {e}"))?;
        self.prune_private(directory, old, backup)
            .map_err(|e| format!("Workspace saved. Private storage cleanup failed: {e}"))
    }

    fn commit_stage(
        &mut self,
        staged: tempfile::NamedTempFile,
        path: &Path,
        rotate: Option<&ProfileBase>,
    ) -> Result<(), String> {
        let next = read_workspace(staged.path())?
            .ok_or("The staged workspace is missing")?
            .base;
        if next.identity != file_identity(staged.as_file())? {
            return Err("The staged workspace was replaced".into());
        }
        if let Some(previous) = rotate {
            journal::begin(path, previous, &next)?;
        }
        if self.base != read_profile_base(path)? {
            return Err("Workspace changed while saving".into());
        }
        replace(staged, path)?;
        self.base = Some(next);
        self.reviewed_backup = None;
        Ok(())
    }
    fn stage(&mut self, directory: &Path) -> Result<tempfile::NamedTempFile, String> {
        self.validate()?;
        let mut staged = tempfile::NamedTempFile::new_in(directory)
            .map_err(|error| format!("Could not stage workspace: {error}"))?;
        let writer = staged.as_file_mut();
        #[cfg(test)]
        let writer = StageWriter(writer, NEXT_STAGE_QUOTA.take());
        let mut writer = io::BufWriter::with_capacity(64 * 1024, writer);
        serde_yaml_ng::to_writer(&mut writer, &self.local_profile(directory)?)
            .map_err(|error| format!("Could not write workspace: {error}"))?;
        writer
            .into_inner()
            .map_err(|error| format!("Could not write workspace: {}", error.error()))?;
        let length = staged
            .as_file()
            .metadata()
            .map_err(|error| format!("Could not check workspace size: {error}"))?
            .len();
        if length > MAX_PROFILE_BYTES {
            return Err("Workspace exceeds the 64 MiB profile limit".into());
        }
        staged
            .as_file()
            .sync_all()
            .map_err(|error| format!("Could not sync staged workspace: {error}"))?;
        Ok(staged)
    }

    pub fn record(
        &mut self,
        request: Request,
        response: Response,
        environment: Option<String>,
    ) -> bool {
        self.record_at(request, response, environment, None, false)
    }

    pub fn record_now(
        &mut self,
        request: Request,
        response: Response,
        environment: Option<String>,
        detached: bool,
    ) -> bool {
        let milliseconds = time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
        self.record_at(
            request,
            response,
            environment,
            i64::try_from(milliseconds).ok(),
            detached,
        )
    }

    pub(crate) fn record_at(
        &mut self,
        request: Request,
        mut response: Response,
        environment: Option<String>,
        recorded_at_ms: Option<i64>,
        detached: bool,
    ) -> bool {
        if response.large.is_some() {
            return false;
        }
        let mut drop_header = false;
        response.headers = response
            .headers
            .split_inclusive('\n')
            .filter(|line| {
                if !line.starts_with([' ', '\t']) {
                    drop_header = line.split_once(':').is_some_and(|(name, _)| {
                        let name = name.trim_end();
                        name.eq_ignore_ascii_case("set-cookie")
                            || name.eq_ignore_ascii_case("set-cookie2")
                    });
                }
                !drop_header
            })
            .collect();
        let mut request = request;
        request.file_cookies.clear();
        request.imported_network.clear();
        request.imported_scripts.clear();
        request.test_script.clear();
        request.outputs.clear();
        request.disabled_headers.clear();
        request.disabled_query.clear();
        request.disabled_form.clear();
        let entry = History {
            deferred: None,
            detached,
            request,
            response: response.into(),
            environment,
            recorded_at_ms,
        };
        let bytes = history_bytes(&entry);
        if bytes > MAX_HISTORY_BYTES {
            if !detached && let Some(environment) = &entry.environment {
                self.detach_responses(&entry.request, environment);
            }
            return false;
        }
        self.history.insert(0, entry);
        let mut total = 0;
        let retained = self
            .history
            .iter()
            .take(MAX_HISTORY_ENTRIES)
            .take_while(|entry| {
                total += history_bytes(entry);
                total <= MAX_HISTORY_BYTES
            })
            .count();
        self.history.truncate(retained);
        true
    }

    pub fn append_import(&mut self, mut incoming: Self) -> Result<HashMap<String, String>, String> {
        for request in &incoming.requests {
            validate_folder_depth(&request.folder)?;
        }
        if incoming.requests.is_empty() || incoming.selected >= incoming.requests.len() {
            return Err("No requests selected".into());
        }
        let mut used: HashSet<String> = self
            .requests
            .iter()
            .map(|r| r.collection.clone())
            .chain(self.preferences.saved_cookies.keys().cloned())
            .chain(self.preferences.selected_env.keys().cloned())
            .chain(
                self.preferences
                    .environments
                    .keys()
                    .chain(self.preferences.scopes.keys())
                    .filter_map(|k| k.split_once('/').map(|(name, _)| name.to_owned())),
            )
            .collect();
        let mut mapping = HashMap::new();
        let mut rename = |name: &mut String| {
            let new = mapping.entry(name.clone()).or_insert_with(|| {
                let mut result = name.clone();
                let mut i = 1;
                while !used.insert(result.clone()) {
                    result = format!("{name} (import {i})");
                    i += 1
                }
                result
            });
            name.clone_from(new);
        };
        for r in &mut incoming.requests {
            rename(&mut r.collection)
        }
        for h in &mut incoming.history {
            rename(&mut h.request.collection)
        }
        let mut order = incoming.preferences.group_order;
        if let Some(imported) = order.remove("") {
            let mut collections = Vec::new();
            let mut seen = HashSet::new();
            for (_, r) in self.sidebar() {
                if seen.insert(&r.collection) {
                    collections.push(r.collection.clone());
                }
            }
            for mut name in imported {
                rename(&mut name);
                collections.push(name);
            }
            self.preferences
                .group_order
                .insert(String::new(), collections);
        }
        let mut parent_key = |path: &str| {
            let (collection, tail) = path.split_once('/').unwrap_or((path, ""));
            let mut collection = collection.to_owned();
            rename(&mut collection);
            if path.contains('/') {
                format!("{collection}/{tail}")
            } else {
                collection
            }
        };
        let p = &mut self.preferences;
        for (parent, children) in order {
            p.group_order.insert(parent_key(&parent), children);
        }
        p.collapsed.extend(
            incoming
                .preferences
                .collapsed
                .iter()
                .map(|path| parent_key(path)),
        );
        for (source, target) in [
            (incoming.preferences.scopes, &mut p.scopes),
            (incoming.preferences.environments, &mut p.environments),
        ] {
            for (key, value) in source {
                let (name, path) = key
                    .split_once('/')
                    .ok_or("Invalid imported variable scope")?;
                let mut name = name.to_owned();
                rename(&mut name);
                target.insert(format!("{name}/{path}"), value);
            }
        }
        for (mut name, value) in incoming.preferences.selected_env {
            rename(&mut name);
            p.selected_env.insert(name, value);
        }
        for (owner, drafts) in incoming.preferences.socket_messages {
            if p.socket_messages.contains_key(&owner)
                || !incoming
                    .requests
                    .iter()
                    .any(|r| r.id == owner && r.kind == "WebSocket")
            {
                return Err("Invalid WebSocket draft owner in migration".into());
            }
            p.socket_messages.insert(owner, drafts);
        }
        for (owner, names) in incoming.preferences.socket_message_names {
            if !incoming
                .requests
                .iter()
                .any(|r| r.id == owner && r.kind == "WebSocket")
                || p.socket_message_names.contains_key(&owner)
            {
                return Err("Invalid WebSocket draft name owner in migration".into());
            }
            p.socket_message_names.insert(owner, names);
        }
        p.tabs.extend(incoming.preferences.tabs);
        self.selected = self.requests.len() + incoming.selected;
        self.requests.extend(incoming.requests);
        self.history.extend(incoming.history);
        self.validate()?;
        let mut size = std::io::Cursor::new(Vec::new());
        serde_json::to_writer(&mut size, &self).map_err(|e| e.to_string())?;
        if size.position() > MAX_PROFILE_BYTES {
            return Err("Combined profile exceeds 64 MiB".into());
        }
        Ok(mapping)
    }

    fn validate(&self) -> Result<(), String> {
        for (owner, names) in &self.preferences.socket_message_names {
            let drafts = self
                .preferences
                .socket_messages
                .get(owner)
                .ok_or("Missing WebSocket drafts for saved names")?;
            if names
                .iter()
                .any(|(index, name)| *index >= drafts.len() || !valid_draft_name(name))
            {
                return Err("Invalid saved WebSocket draft name or index".into());
            }
        }
        if self.preferences.socket_messages.values().any(|list| {
            list.len() > 32
                || list.iter().any(|item| item.len() > 2 * 1024 * 1024)
                || list.iter().map(String::len).sum::<usize>() > 4 * 1024 * 1024
        }) {
            return Err("Workspace exceeds saved WebSocket message limits".into());
        }
        let mut ids = HashSet::with_capacity(self.requests.len());
        for request in &self.requests {
            if request.collection.is_empty()
                || request.collection.contains('/')
                || request.collection.chars().any(char::is_control)
            {
                return Err("Invalid collection name".into());
            }
            request.validate_rows()?;
            let id = validate_id(request)?;
            if !ids.insert(id) {
                return Err("Workspace contains duplicate request IDs".into());
            }
        }
        if self.history.len() > MAX_HISTORY_ENTRIES
            || self.history.iter().map(history_bytes).sum::<usize>() > MAX_HISTORY_BYTES
        {
            return Err("Workspace exceeds the history retention limit".into());
        }
        for entry in &self.history {
            entry.request.validate_rows()?;
            validate_id(&entry.request)?;
        }
        Ok(())
    }
}

#[cfg(test)]
struct StageWriter<'a>(&'a mut File, Option<usize>);

#[cfg(test)]
impl std::io::Write for StageWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let Some(left) = &mut self.1 else {
            return self.0.write(buf);
        };
        if *left == 0 && !buf.is_empty() {
            return Err(std::io::Error::from_raw_os_error(
                windows::Win32::Foundation::ERROR_DISK_FULL.0 as i32,
            ));
        }
        let count = self.0.write(&buf[..buf.len().min(*left)])?;
        *left -= count;
        Ok(count)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

pub(super) fn active_profile() -> Result<PathBuf, String> {
    let default = workspace_path()?;
    let directory = profile_directory(&default);
    if !directory.try_exists().map_err(|e| e.to_string())? {
        return Ok(default);
    }
    let Some(bytes) = crate::collection::document(directory, "active-workspace")? else {
        return Ok(default);
    };
    if bytes == b"local" {
        return Ok(default);
    }
    if bytes.len() != 64 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return Err("Invalid active workspace profile".into());
    }
    Ok(directory
        .join(std::str::from_utf8(&bytes).map_err(|_| "Invalid workspace profile")?)
        .join("profile.yaml"))
}

pub(super) fn workspace_path() -> Result<PathBuf, String> {
    #[cfg(test)]
    let portable = std::env::var_os("INSOMNIUM_STORAGE_WORKFLOW")
        .is_some_and(|phase| phase == "save" || phase == "recover")
        && std::env::current_exe().is_ok_and(|path| {
            path.file_name() == Some(std::ffi::OsStr::new("insomnium-storage-workflow.exe"))
        });
    #[cfg(not(test))]
    let portable =
        std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--portable"));
    if portable {
        return std::env::current_exe()
            .ok()
            .and_then(|p| {
                p.parent()
                    .map(|folder| folder.join("profile").join("profile.yaml"))
            })
            .ok_or_else(|| "Cannot locate the portable profile directory".into());
    }
    #[cfg(test)]
    return Err("Workflow tests require an isolated portable profile".into());
    #[cfg(not(test))]
    dirs::data_local_dir()
        .map(|base| base.join("Insomnium GPUI").join("profile.yaml"))
        .ok_or_else(|| "Could not locate the local application data directory".into())
}

fn profile_directory(path: &Path) -> &Path {
    path.parent().expect("workspace has a containing directory")
}

fn open_profile_file(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    let file = options
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Expected a regular, unlinked profile file",
        ));
    }
    Ok(file)
}

fn lock_workspace(path: &Path) -> Result<MutexGuard<'static, Option<File>>, String> {
    let mut owner = PROFILE_OWNER
        .lock()
        .map_err(|_| "Workspace lock is unavailable")?;
    fs::create_dir_all(profile_directory(path)).map_err(|e| e.to_string())?;
    crate::collection::check_root(profile_directory(path))?;
    if owner.is_none() {
        let primary = workspace_path()?;
        let directory = profile_directory(&primary);
        fs::create_dir_all(directory)
            .map_err(|error| format!("Could not create workspace directory: {error}"))?;
        let lock = open_profile_file(
            &directory.join("workspace.lock"),
            OpenOptions::new().write(true).create(true).truncate(false),
        )
        .map_err(|error| format!("Could not open workspace lock: {error}"))?;
        lock.try_lock()
            .map_err(|error| format!("Could not acquire workspace lock: {error}"))?;
        *owner = Some(lock);
    }
    Ok(owner)
}

struct StoredWorkspace {
    workspace: Workspace,
    base: ProfileBase,
}

fn backup_path(path: &Path) -> PathBuf {
    path.with_file_name("profile.backup.yaml")
}

fn replace(staged: tempfile::NamedTempFile, target: &Path) -> Result<(), String> {
    staged
        .persist(target)
        .map_err(|error| format!("Could not replace {}: {}", target.display(), error.error))?;
    Ok(())
}

enum WorkspaceFile {
    Missing,
    Valid(StoredWorkspace),
    Malformed { base: ProfileBase, reason: String },
}

impl WorkspaceFile {
    fn into_base(self) -> Option<ProfileBase> {
        match self {
            Self::Missing => None,
            Self::Valid(profile) => Some(profile.base),
            Self::Malformed { base, .. } => Some(base),
        }
    }
}

fn read_workspace(path: &Path) -> Result<Option<StoredWorkspace>, String> {
    match inspect_workspace(path)? {
        WorkspaceFile::Missing => Ok(None),
        WorkspaceFile::Valid(profile) => Ok(Some(profile)),
        WorkspaceFile::Malformed { reason, .. } => {
            Err(format!("Invalid workspace at {}: {reason}", path.display()))
        }
    }
}

fn read_workspace_checked(
    path: &Path,
    validated: Option<&ProfileBase>,
) -> Result<Option<ProfileBase>, String> {
    let Some(base) = read_profile_base(path)? else {
        return Ok(None);
    };
    if let Some(validated) = validated
        && *validated == base
    {
        return Ok(Some(validated.clone()));
    }
    parse_workspace(&base.bytes)
        .map_err(|reason| format!("Invalid workspace at {}: {reason}", path.display()))?;
    Ok(Some(base))
}

fn inspect_workspace(path: &Path) -> Result<WorkspaceFile, String> {
    let Some(base) = read_profile_base(path)? else {
        return Ok(WorkspaceFile::Missing);
    };
    Ok(match parse_workspace(&base.bytes) {
        Ok(workspace) => WorkspaceFile::Valid(StoredWorkspace { workspace, base }),
        Err(reason) => WorkspaceFile::Malformed { base, reason },
    })
}

fn parse_workspace(bytes: &[u8]) -> Result<Workspace, String> {
    let workspace = library::decode(bytes)?;
    workspace.validate()?;
    Ok(workspace)
}

fn read_profile_base(path: &Path) -> Result<Option<ProfileBase>, String> {
    let read_error = |error| format!("Could not read workspace at {}: {error}", path.display());
    let file = match open_profile_file(path, &mut OpenOptions::new()) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(read_error(error)),
    };
    let identity = file_identity(&file)?;
    let mut bytes = Vec::new();
    file.take(MAX_PROFILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() as u64 > MAX_PROFILE_BYTES {
        return Err(format!(
            "Invalid workspace at {}: profile exceeds the 64 MiB limit",
            path.display()
        ));
    }
    Ok(Some(ProfileBase {
        identity,
        bytes: bytes.into(),
    }))
}

fn validate_id(request: &Request) -> Result<uuid::Uuid, String> {
    uuid::Uuid::parse_str(&request.id)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or_else(|| "Workspace contains an invalid request ID".into())
}

fn history_bytes(entry: &History) -> usize {
    if let Some((_, bytes)) = entry.deferred {
        return bytes;
    }
    let request = &entry.request;
    let response = &entry.response;
    let timestamp_bytes = entry.recorded_at_ms.map_or(0, |_| size_of::<i64>());
    [
        &request.id,
        &request.name,
        &request.collection,
        &request.folder,
        &request.method,
        &request.url,
        &request.headers,
        &request.body,
        &request.body_mode,
        &request.auth,
        &request.query,
        &request.kind,
        &response.sent,
        &response.status,
        &response.headers,
        &response.body,
        &response.network,
        &response.timeline,
    ]
    .into_iter()
    .chain(entry.environment.iter())
    .chain(
        request
            .disabled_headers
            .iter()
            .chain(&request.disabled_query)
            .chain(&request.disabled_form)
            .map(|(_, s)| s),
    )
    .map(String::len)
    .sum::<usize>()
        + timestamp_bytes
}

#[path = "render.rs"]
mod render;
pub use render::Inputs;
pub(crate) use render::RunDependency;

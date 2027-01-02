use super::*;
use crate::{
    collection::{Collection, Data},
    history_db, vault,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;

#[derive(Clone, Default, Debug)]
pub struct Library {
    pub items: BTreeMap<String, Arc<Collection>>,
    pub(crate) empty_collections: HashSet<String>,
    pub binding: Option<crate::workspace_git::Binding>,
    pub(super) profile: Option<PathBuf>,
    pub(super) workspace: Option<PathBuf>,
    roots: Vec<PathBuf>,
    selected: Option<String>,
    credentials: BTreeMap<String, Credential>,
    restoring_auth: BTreeMap<(String, String), crate::collection_auth::DefaultAuth>,
    batch: Option<Uuid>,
    loaded_history: u64,
    positions: BTreeMap<usize, usize>,
    older: Vec<HistorySummary>,
    cache: std::collections::VecDeque<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Credential {
    #[serde(skip)]
    auth_hash: Option<u64>,
    key: Uuid,
    url: String,
    collection: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Profile {
    collections: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) workspace: Option<PathBuf>,
    selected: usize,
    selected_id: Option<String>,
    preferences: Preferences,
    environment: String,
    private: String,
    history: Option<Uuid>,
}
#[derive(Default, Serialize, Deserialize)]
struct Secrets {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    body_drafts: crate::model::BodyDrafts,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    collection_auth: Vec<crate::collection_auth::SavedAuth>,
    variables: String,
    cookies: BTreeMap<String, String>,
    credentials: BTreeMap<String, Credential>,
    messages: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    older: Vec<HistorySummary>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct HistorySummary {
    bytes: usize,
    entry: History,
}

impl HistorySummary {
    fn new(row: &History) -> Self {
        let r = &row.request;
        Self {
            bytes: history_bytes(row),
            entry: History {
                request: Request {
                    id: r.id.clone(),
                    name: r.name.clone(),
                    collection: r.collection.clone(),
                    folder: r.folder.clone(),
                    method: r.method.clone(),
                    kind: r.kind.clone(),
                    ..Request::new()
                },
                response: Arc::new(Response {
                    status: row.response.status.clone(),
                    elapsed_ms: row.response.elapsed_ms,
                    ..Default::default()
                }),
                environment: row.environment.clone(),
                recorded_at_ms: row.recorded_at_ms,
                detached: row.detached,
                deferred: None,
            },
        }
    }
}

fn content_key(value: &impl std::hash::Hash) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

impl Library {
    pub(crate) fn request_changed(&self, request: &Request) -> bool {
        self.items
            .get(&request.collection)
            .is_none_or(|collection| collection.request_changed(request))
            || self
                .credentials
                .get(&request.id)
                .and_then(|credential| credential.auth_hash)
                != (!request.auth.is_empty()).then(|| content_key(&request.auth))
    }

    pub fn history_view(&self) -> Self {
        Self {
            profile: self.profile.clone(),
            batch: self.batch,
            positions: self.positions.clone(),
            ..Self::default()
        }
    }
    pub fn rename(&mut self, old: &str, new: &str) {
        if let Some(c) = self.items.remove(old) {
            self.items.insert(new.into(), c);
        }
        if self.empty_collections.remove(old) {
            self.empty_collections.insert(new.into());
        }
    }
    pub fn roots(&self) -> Vec<PathBuf> {
        self.items.values().map(|c| c.root.clone()).collect()
    }
}

pub(super) fn decode(bytes: &[u8]) -> Result<Workspace, String> {
    let profile: Profile =
        serde_yaml_ng::from_slice(bytes).map_err(|e| format!("Invalid local profile: {e}"))?;
    if profile.collections.iter().any(|p| !p.is_absolute()) || profile.collections.len() > 512 {
        return Err("Invalid local collection paths".into());
    }
    let mut workspace = Workspace {
        selected: profile.selected,
        preferences: profile.preferences,
        environment: profile.environment,
        ..Workspace::empty()
    };
    if !profile.private.is_empty() {
        let raw = STANDARD
            .decode(profile.private)
            .map_err(|_| "Invalid private settings")?;
        let secrets: Secrets = serde_json::from_slice(&vault::unprotect(&raw)?)
            .map_err(|_| "Invalid protected profile data")?;
        for saved in secrets.collection_auth {
            let (key, auth) = saved.restore()?;
            if workspace.library.restoring_auth.insert(key, auth).is_some() {
                return Err("Duplicate protected authentication scope".into());
            }
        }
        workspace.private_environment = secrets.variables;
        workspace.preferences.saved_cookies = secrets.cookies;
        workspace.preferences.socket_messages = secrets.messages;
        workspace.preferences.body_drafts = secrets.body_drafts;
        workspace.library.credentials = secrets.credentials;
        workspace.library.older = secrets.older;
    }
    workspace.library.workspace = profile.workspace;
    workspace.library.roots = profile.collections;
    workspace.library.batch = profile.history;
    workspace.library.selected = profile.selected_id;
    Ok(workspace)
}

impl Workspace {
    pub(super) fn open_collections(&mut self) -> Result<(), String> {
        if let Some(root) = self.library.workspace.take() {
            let binding = crate::workspace_git::Binding::open(&root)?;
            self.library.roots = binding.roots();
            self.library.binding = Some(binding);
        }
        for root in std::mem::take(&mut self.library.roots) {
            let (c, data) = Collection::open_index(&root)?;
            self.attach(c, data)?;
        }
        let names: BTreeMap<_, _> = self
            .library
            .items
            .iter()
            .map(|(name, c)| (&c.id, name))
            .collect();
        let pending = &mut self.preferences.pending_no_auth;
        for (key, ids) in std::mem::take(pending) {
            let name = key.split_once('/').map_or(key.as_str(), |(name, _)| name);
            pending.entry(name.to_owned()).or_default().extend(ids);
        }
        // Keep conflicting legacy credentials encrypted and inactive until the user chooses one.
        for ((id, env), auth) in std::mem::take(&mut self.library.restoring_auth) {
            let Some(&name) = names.get(&id) else {
                continue;
            };
            self.auth_choices
                .entry(name.clone())
                .or_default()
                .insert(env, auth);
        }
        self.auth_choices.retain(|name, choices| {
            if choices.len() == 1 {
                let (_, mut auth) = choices.pop_first().unwrap();
                if let Some(ids) = pending.remove(name) {
                    auth.excluded.extend(ids);
                }
                self.collection_auth.insert(name.clone(), auth);
                false
            } else {
                for auth in choices.values() {
                    pending
                        .entry(name.clone())
                        .or_default()
                        .extend(auth.excluded.iter().cloned());
                }
                true
            }
        });
        if let Some(id) = self.library.selected.take()
            && let Some(i) = self.requests.iter().position(|r| r.id == id)
        {
            self.selected = i
        }
        if let Some(batch) = self.library.batch {
            self.history = history_db::load_page(
                profile_directory(&self.profile_path()?),
                batch,
                0,
                history_db::PAGE,
                Some(self.library.older.len()),
            )?;
            let older = std::mem::take(&mut self.library.older);
            if !older.is_empty() && self.history.len() != history_db::PAGE {
                return Err("Incomplete first history page".into());
            }
            for HistorySummary { mut entry, bytes } in older {
                if bytes > MAX_HISTORY_BYTES {
                    return Err("Invalid saved history size".into());
                }
                let pos = self.history.len();
                entry.deferred = Some((pos, bytes));
                self.library.positions.insert(pos, pos);
                self.history.push(entry);
            }
        }
        self.library.loaded_history = content_key(&self.history);
        self.validate()?;
        if self.selected < self.requests.len() {
            self.hydrate(self.selected)?
        }
        Ok(())
    }

    pub fn compact_saved_history(&mut self) -> bool {
        if !self
            .history
            .iter()
            .skip(history_db::PAGE)
            .any(|row| row.deferred.is_none())
            || self.library.loaded_history != content_key(&self.history)
        {
            return false;
        }
        self.library.positions.clear();
        for (pos, row) in self.history.iter_mut().enumerate() {
            if pos < history_db::PAGE && row.deferred.is_none() {
                continue;
            }
            let HistorySummary { mut entry, bytes } = HistorySummary::new(row);
            entry.deferred = Some((pos, bytes));
            self.library.positions.insert(pos, pos);
            *row = entry;
        }
        self.library.loaded_history = content_key(&self.history);
        true
    }

    pub fn history_entry<'a>(
        &self,
        entry: &'a History,
    ) -> Result<std::borrow::Cow<'a, History>, String> {
        let Some((key, _)) = entry.deferred else {
            return Ok(std::borrow::Cow::Borrowed(entry));
        };
        let batch = self.library.batch.ok_or("Missing history batch")?;
        let pos = *self
            .library
            .positions
            .get(&key)
            .ok_or("Missing history position")?;
        let mut row = history_db::load_page::<History>(
            profile_directory(&self.profile_path()?),
            batch,
            pos,
            1,
            None,
        )?
        .pop()
        .ok_or("Missing saved response")?;
        if row.request.id != entry.request.id
            || row.recorded_at_ms != entry.recorded_at_ms
            || row.environment != entry.environment
            || row.request.kind != entry.request.kind
            || row.response.status != entry.response.status
        {
            return Err("Saved response no longer matches history".into());
        }
        row.request.collection.clone_from(&entry.request.collection);
        row.request.folder.clone_from(&entry.request.folder);
        row.detached = entry.detached;
        Ok(std::borrow::Cow::Owned(row))
    }

    pub fn attach(&mut self, c: Collection, mut data: Data) -> Result<usize, String> {
        let name = c.name.clone();
        if self.library.items.contains_key(&name)
            || self
                .library
                .items
                .values()
                .any(|old| old.id == c.id || old.root == c.root)
            || self.requests.iter().any(|r| r.collection == name)
        {
            return Err(format!(
                "Collection {name} is already open or has a duplicate identity"
            ));
        }
        let ids: HashSet<_> = self.requests.iter().map(|r| &r.id).collect();
        if data.requests.iter().any(|r| ids.contains(&r.id)) {
            return Err("Request ID already in use by another collection".into());
        }
        let start = self.requests.len();
        if data.requests.is_empty() {
            self.library.empty_collections.insert(name.clone());
        } else {
            self.library.empty_collections.remove(&name);
        }
        for r in &mut data.requests {
            if let Some(secret) = self.library.credentials.get_mut(&r.id)
                && secret.url == r.url
                && secret.collection == c.id
            {
                r.auth = vault::read(secret.key)?;
                secret.auth_hash = Some(content_key(&r.auth));
            }
        }
        self.requests.extend(data.requests);
        for (key, value) in data.scopes {
            self.preferences
                .scopes
                .insert(format!("{name}/{key}"), value);
        }
        for (key, value) in data.environments {
            self.preferences
                .environments
                .insert(format!("{name}/{key}"), value);
        }
        self.library.items.insert(name, Arc::new(c));
        Ok(start)
    }

    pub fn reload_workspace(
        &mut self,
        binding: crate::workspace_git::Binding,
        paths: &[PathBuf],
    ) -> Result<(), String> {
        let mut next = self.clone();
        let selected = self.requests.get(self.selected).map(|r| r.id.clone());
        let structure = self
            .library
            .binding
            .as_ref()
            .is_none_or(|old| old.folders != binding.folders)
            || paths.is_empty()
            || paths.iter().any(|path| path.ends_with("collection.yaml"));
        if structure {
            next.library.items.clear();
            next.library.empty_collections.clear();
            next.library.cache.clear();
            next.requests.clear();
            next.preferences.scopes.clear();
            next.preferences.environments.clear();
            for root in binding.roots() {
                let (collection, data) = Collection::open_index(&root)?;
                next.attach(collection, data)?;
            }
        } else {
            for (name, collection) in &self.library.items {
                let affected: Vec<_> = paths
                    .iter()
                    .filter(|p| p.starts_with(&collection.root))
                    .cloned()
                    .collect();
                if affected.is_empty() {
                    continue;
                }
                let mut updated = (**collection).clone();
                if let Some(data) = updated.reload_paths(&affected)? {
                    next.apply_reload(name, updated, data)?;
                }
            }
        }
        next.retain_auth_for_reload(self);
        next.library.binding = Some(binding);
        next.selected = next
            .requests
            .iter()
            .position(|r| Some(&r.id) == selected.as_ref())
            .unwrap_or(0);
        if !next.requests.is_empty() {
            next.hydrate(next.selected)?;
        }
        next.validate()?;
        *self = next.ready();
        Ok(())
    }

    pub fn hydrate(&mut self, i: usize) -> Result<(), String> {
        let r = self.requests.get_mut(i).ok_or("Request no longer exists")?;
        if r.lazy {
            let c = self
                .library
                .items
                .get(&r.collection)
                .ok_or("Request has no collection folder")?;
            c.hydrate(r)?;
        }
        self.library.cache.retain(|id| id != &r.id);
        self.library.cache.push_back(r.id.clone());
        while self.library.cache.len() > 12 {
            if let Some(id) = self.library.cache.pop_front()
                && let Some(old) = self.requests.iter_mut().find(|r| r.id == id)
                && let Some(c) = self.library.items.get(&old.collection)
            {
                c.evict(old)
            }
        }
        Ok(())
    }
    pub fn hydrate_all(&mut self) -> Result<(), String> {
        for request in &mut self.requests {
            if request.lazy {
                self.library
                    .items
                    .get(&request.collection)
                    .ok_or("Request collection is missing")?
                    .hydrate(request)?
            }
        }
        Ok(())
    }
    fn retain_auth_for_reload(&mut self, previous: &Self) {
        let unchanged = |name: &String| {
            self.library
                .items
                .get(name)
                .zip(previous.library.items.get(name))
                .is_some_and(|(a, b)| a.id == b.id)
        };
        self.collection_auth.retain(|name, _| unchanged(name));
        self.auth_choices.retain(|name, _| unchanged(name));
    }

    pub fn apply_reload(
        &mut self,
        name: &str,
        collection: Collection,
        data: Data,
    ) -> Result<(), String> {
        let mut next = self.clone();
        next.library.items.remove(name).ok_or("Collection closed")?;
        let selected = self.requests.get(self.selected);
        let active = selected.is_some_and(|r| r.collection == name);
        let mut old = HashMap::new();
        next.requests.retain(|r| {
            if r.collection != name {
                return true;
            }
            old.insert(r.id.clone(), (r.url.clone(), r.auth.clone()));
            false
        });
        let prefix = format!("{name}/");
        next.preferences
            .scopes
            .retain(|k, _| !k.starts_with(&prefix));
        next.preferences
            .environments
            .retain(|k, _| !k.starts_with(&prefix));
        let first = next.attach(collection, data)?;
        next.retain_auth_for_reload(self);
        for r in &mut next.requests[first..] {
            if let Some((url, auth)) = old.get(&r.id)
                && r.url == *url
            {
                r.auth = auth.clone()
            }
        }
        next.selected = next
            .requests
            .iter()
            .position(|r| selected.is_some_and(|old| r.id == old.id))
            .unwrap_or(if active && first < next.requests.len() {
                first
            } else {
                0
            });
        if !next.requests.is_empty() {
            next.hydrate(next.selected)?;
        }
        *self = next.ready();
        Ok(())
    }

    pub(super) fn sync_collections(&mut self, dir: &Path) -> Result<(), String> {
        self.validate()?;
        if let Some(binding) = &self.library.binding {
            binding.check()?;
        }
        let mut by_name: BTreeMap<String, Data> = BTreeMap::new();
        for r in &self.requests {
            by_name
                .entry(r.collection.clone())
                .or_default()
                .requests
                .push(r.clone())
        }
        for name in &self.library.empty_collections {
            by_name.entry(name.clone()).or_default();
        }
        if self.requests.is_empty()
            && self.library.binding.is_none()
            && !self.library.items.contains_key("Default")
            && self
                .preferences
                .scopes
                .keys()
                .chain(self.preferences.environments.keys())
                .any(|key| key.starts_with("Default/"))
        {
            by_name.entry("Default".into()).or_default();
        }
        if by_name.is_empty()
            && self.library.binding.is_some()
            && let Some(name) = self.library.items.keys().next()
        {
            // The workspace manifest requires at least one collection.
            by_name.entry(name.clone()).or_default();
        }
        for (name, data) in &mut by_name {
            let prefix = format!("{name}/");
            let subset = |values: &BTreeMap<String, String>| {
                values
                    .iter()
                    .filter_map(|(k, v)| Some((k.strip_prefix(&prefix)?.to_owned(), v.clone())))
                    .collect()
            };
            data.scopes = subset(&self.preferences.scopes);
            data.environments = subset(&self.preferences.environments);
            if !self.library.items.contains_key(name) {
                let path = if let Some(binding) = &self.library.binding {
                    let child = binding.child(name)?;
                    fs::create_dir(&child)
                        .map_err(|e| format!("Cannot create workspace collection {name}: {e}"))?;
                    child
                } else {
                    let child = dir.join("collections").join(Uuid::new_v4().to_string());
                    fs::create_dir_all(&child).map_err(|e| e.to_string())?;
                    child
                };
                self.library
                    .items
                    .insert(name.clone(), Arc::new(Collection::create(&path, name)?));
            }
        }
        let mut pending: Vec<_> = by_name.keys().collect();
        if pending.len() > 1 {
            for (name, data) in &by_name {
                self.library.items[name].preflight(name, data)?;
            }
        }
        // Save moved requests at the destination before removing their source files.
        let mut order = Vec::new();
        while !pending.is_empty() {
            let i = pending
                .iter()
                .position(|name| {
                    let source = &self.library.items[*name];
                    pending.iter().all(|other| {
                        name == other
                            || !by_name[*other]
                                .requests
                                .iter()
                                .any(|r| source.contains_request(&r.id))
                    })
                })
                .ok_or("Save moves in one direction before moving requests back")?;
            order.push(pending.remove(i));
        }
        for name in order {
            Arc::make_mut(self.library.items.get_mut(name).unwrap()).save(name, &by_name[name])?;
        }
        self.library
            .items
            .retain(|key, _| by_name.contains_key(key));
        self.library.empty_collections = by_name
            .iter()
            .filter(|(_, data)| data.requests.is_empty())
            .map(|(name, _)| name.clone())
            .collect();
        if self.library.binding.is_some() {
            let roots = self.library.roots();
            self.library.binding.as_mut().unwrap().publish(roots)?;
        }
        Ok(())
    }

    pub(super) fn prune_private(
        &self,
        dir: &Path,
        old: Option<Library>,
        backup: Option<Library>,
    ) -> Result<(), String> {
        let retained = backup.as_ref().and_then(|b| b.batch);
        if old.as_ref().and_then(|b| b.batch) != retained || self.library.batch != retained {
            history_db::prune(dir, self.library.batch, retained)?;
        }
        if let Some(old) = old {
            for secret in old.credentials.values() {
                if !self
                    .library
                    .credentials
                    .values()
                    .chain(backup.iter().flat_map(|b| b.credentials.values()))
                    .any(|c| c.key == secret.key)
                {
                    vault::remove(secret.key)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn local_profile(&mut self, dir: &Path) -> Result<Profile, String> {
        let mut prefs = self.preferences.clone();
        prefs.scopes.clear();
        prefs.environments.clear();
        let mut credentials = BTreeMap::new();
        for request in &self.requests {
            if request.auth.is_empty() {
                continue;
            }
            let owner = &self.library.items[&request.collection];
            let previous = self.library.credentials.get(&request.id);
            let key = match previous {
                Some(c) if vault::read(c.key)? == request.auth => c.key,
                _ => {
                    let key = Uuid::new_v4();
                    vault::store(key, &request.auth)?;
                    key
                }
            };
            credentials.insert(
                request.id.clone(),
                Credential {
                    auth_hash: Some(content_key(&request.auth)),
                    key,
                    url: request.url.clone(),
                    collection: owner.id.clone(),
                },
            );
        }
        let secrets = Secrets {
            body_drafts: std::mem::take(&mut prefs.body_drafts),
            collection_auth: crate::collection_auth::SavedAuth::collect(self)?,
            variables: self.private_environment.clone(),
            cookies: std::mem::take(&mut prefs.saved_cookies),
            messages: std::mem::take(&mut prefs.socket_messages),
            credentials: credentials.clone(),
            older: self
                .history
                .iter()
                .skip(history_db::PAGE)
                .map(HistorySummary::new)
                .collect(),
        };
        let private = STANDARD.encode(vault::protect(
            &serde_json::to_vec(&secrets).map_err(|e| e.to_string())?,
        )?);
        self.library.credentials = credentials;
        let key = content_key(&self.history);
        if self.library.loaded_history != key {
            let batch = history_db::save(dir, self.history.len(), |pos| {
                let mut row = self.history_entry(&self.history[pos])?.into_owned();
                row.request.auth.clear();
                Ok(row)
            })?;
            self.library.batch = batch;
            self.library.positions = self
                .history
                .iter()
                .enumerate()
                .filter_map(|(pos, entry)| entry.deferred.map(|(key, _)| (key, pos)))
                .collect();
            self.library.loaded_history = key;
        }
        Ok(Profile {
            workspace: self
                .library
                .binding
                .as_ref()
                .map(|binding| binding.root.clone()),
            collections: if self.library.binding.is_some() {
                Vec::new()
            } else {
                let mut seen = HashSet::new();
                let mut roots = self
                    .requests
                    .iter()
                    .filter(|r| seen.insert(&r.collection))
                    .map(|r| self.library.items[&r.collection].root.clone())
                    .collect::<Vec<_>>();
                roots.extend(
                    self.library
                        .items
                        .iter()
                        .filter(|(name, _)| !seen.contains(name))
                        .map(|(_, collection)| collection.root.clone()),
                );
                roots
            },
            selected: self.selected,
            selected_id: self.requests.get(self.selected).map(|r| r.id.clone()),
            preferences: prefs,
            environment: self.environment.clone(),
            private,
            history: self.library.batch,
        })
    }
}

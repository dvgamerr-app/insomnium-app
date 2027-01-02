use crate::{
    file_identity::{FileIdentity, file_identity},
    git::{
        private_json_fields, private_literal, regular_file, sensitive_name, validate_public_request,
    },
    model::{Request, canonical_folder, validate_folder_depth},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

const COLLECTION: &str = "collection.yaml";
const FOLDER: &str = "folder.yaml";
const ENVIRONMENTS: &str = "environments";
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const MAX_COLLECTION_BYTES: usize = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 20_000;

#[derive(Clone, Debug, Default)]
pub struct Data {
    pub requests: Vec<Request>,
    pub environments: BTreeMap<String, String>,
    pub scopes: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct Collection {
    pub id: String,
    pub name: String,
    pub root: PathBuf,
    locations: Locations,
    stamps: BTreeMap<PathBuf, Stamp>,
    normalized: BTreeMap<PathBuf, DigestBytes>,
    index: BTreeMap<String, RequestIndex>,
    order: Vec<String>,
    environments: BTreeMap<String, String>,
    scopes: BTreeMap<String, String>,
    #[cfg(test)]
    indexed: bool,
}

type DigestBytes = [u8; 32];

#[derive(Clone, Debug)]
struct RequestIndex {
    details: DigestBytes,
    request: Arc<Request>,
}

#[derive(Clone, Debug, Default)]
struct Locations {
    requests: BTreeMap<String, PathBuf>,
    environments: BTreeMap<String, PathBuf>,
    folders: BTreeMap<String, PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    identity: FileIdentity,
    digest: DigestBytes,
    len: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    id: String,
    name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    order: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Variables {
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    variables: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    content: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Script {
    name: String,
    source: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestFile {
    id: String,
    name: String,
    method: String,
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body: Option<Body>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    headers: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    query: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    disabled_headers: Vec<(usize, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    disabled_query: Vec<(usize, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    disabled_form: Vec<(usize, String)>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    kind: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pinned: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    tests: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    outputs: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    scripts: Vec<Script>,
}

#[derive(Serialize)]
struct ExportRequest<'a> {
    collection: &'a str,
    folder: String,
    #[serde(flatten)]
    request: RequestFile,
}

fn yaml<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err("Collection YAML exceeds 8 MiB".into());
    }
    serde_yaml_ng::from_slice(bytes).map_err(|error| match error.location() {
        Some(location) => format!(
            "Invalid collection YAML at line {}, column {}",
            location.line(),
            location.column()
        ),
        None => "Invalid collection YAML".into(),
    })
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    serde_yaml_ng::to_writer(&mut bytes, value).map_err(|_| "Could not encode collection YAML")?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err("Collection YAML exceeds 8 MiB".into());
    }
    Ok(bytes)
}

fn hash(bytes: &[u8]) -> DigestBytes {
    Sha256::digest(bytes).into()
}

fn same_metadata(a: &Request, b: &Request) -> bool {
    a.name == b.name
        && a.method == b.method
        && a.url == b.url
        && a.body_mode == b.body_mode
        && a.kind == b.kind
        && a.pinned == b.pinned
        && a.imported_scripts == b.imported_scripts
}

fn request_details(request: &Request) -> DigestBytes {
    let mut digest = Sha256::new();
    for value in [
        &request.headers,
        &request.query,
        &request.body,
        &request.test_script,
        &request.outputs,
    ] {
        digest.update(value.len().to_le_bytes());
        digest.update(value.as_bytes());
    }
    for rows in [
        &request.disabled_headers,
        &request.disabled_query,
        &request.disabled_form,
    ] {
        digest.update(rows.len().to_le_bytes());
        for (index, value) in rows {
            digest.update(index.to_le_bytes());
            digest.update(value.len().to_le_bytes());
            digest.update(value.as_bytes());
        }
    }
    digest.finalize().into()
}

fn release(request: &mut Request) {
    request.indexed_tests = request.has_tests();
    request.headers = String::new();
    request.query = String::new();
    request.body = String::new();
    request.test_script = String::new();
    request.disabled_headers = Vec::new();
    request.disabled_query = Vec::new();
    request.disabled_form = Vec::new();
    request.lazy = true;
}

fn indexed_request(request: &Request) -> Request {
    Request {
        id: request.id.clone(),
        name: request.name.clone(),
        method: request.method.clone(),
        url: request.url.clone(),
        body_mode: request.body_mode.clone(),
        kind: request.kind.clone(),
        pinned: request.pinned,
        imported_scripts: request.imported_scripts.clone(),
        folder: request.folder.clone(),
        collection: request.collection.clone(),
        lazy: true,
        indexed_tests: request.has_tests(),
        outputs: request.outputs.clone(),
        ..Request::new()
    }
}

fn valid_id(id: &str) -> Result<(), String> {
    if Uuid::parse_str(id).is_ok_and(|uuid| !uuid.is_nil() && uuid.to_string() == id) {
        return Ok(());
    }
    Err("Expected a canonical request or collection UUID".into())
}

pub(super) fn valid_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty()
        || name.len() > 1024
        || name.chars().any(char::is_control)
        || private_literal(name)
    {
        return Err("Expected a public, nonempty collection item name".into());
    }
    Ok(())
}

fn valid_segment(name: &str) -> Result<(), String> {
    valid_name(name)?;
    if name.contains('/') || matches!(name, "." | "..") {
        return Err("Expected a single collection path segment".into());
    }
    Ok(())
}

fn valid_variables(source: &str) -> Result<(), String> {
    if private_literal(source) || private_json_fields(source) {
        return Err("Move credentials and local paths to private variables before saving".into());
    }
    Ok(())
}

fn valid_script(name: &str, source: &str) -> Result<(), String> {
    valid_name(name)?;
    let sensitive_assignment = source
        .split(['=', ':'])
        .zip(source.split(['=', ':']).skip(1))
        .any(|(left, right)| {
            let name = left.trim_end().trim_end_matches(['\'', '"']);
            let name = name
                .rsplit(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
                .next()
                .unwrap_or_default();
            sensitive_name(name) && right.trim_start().starts_with(['\'', '"', '`'])
        });
    if private_literal(source) || private_json_fields(source) || sensitive_assignment {
        return Err("Remove literal credentials and local paths from scripts before saving".into());
    }
    Ok(())
}

fn manifest(bytes: &[u8]) -> Result<Manifest, String> {
    let value: Manifest = yaml(bytes)?;
    valid_id(&value.id)?;
    valid_segment(&value.name)?;
    if value.order.len() > MAX_ENTRIES {
        return Err("Collection order has too many entries".into());
    }
    let mut ids = BTreeSet::new();
    for id in &value.order {
        valid_id(id)?;
        if !ids.insert(id) {
            return Err("Collection order contains a duplicate request UUID".into());
        }
    }
    Ok(value)
}

fn variables(bytes: &[u8], root_scope: bool) -> Result<Variables, String> {
    let value: Variables = yaml(bytes)?;
    if root_scope && value.name.is_empty() {
        valid_variables(&value.variables)?;
        return Ok(value);
    }
    if root_scope {
        return Err("The root folder must have an empty name".into());
    }
    valid_segment(&value.name)?;
    valid_variables(&value.variables)?;
    Ok(value)
}

fn environment(bytes: &[u8]) -> Result<Variables, String> {
    let value: Variables = yaml(bytes)?;
    if !value.name.is_empty() {
        valid_segment(&value.name)?;
    }
    valid_variables(&value.variables)?;
    Ok(value)
}

fn request_file(request: &Request) -> Result<RequestFile, String> {
    valid_id(&request.id)?;
    valid_name(&request.name)?;
    validate_public_request(request)?;
    crate::runner::chain::mappings(&request.outputs)?;
    valid_script("Test script", &request.test_script)?;
    let scripts = request
        .imported_scripts
        .iter()
        .map(|script| {
            let (name, source) = script.as_ref();
            valid_script(name, source)?;
            Ok(Script {
                name: name.clone(),
                source: source.clone(),
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(RequestFile {
        id: request.id.clone(),
        name: request.name.clone(),
        method: request.method.clone(),
        url: request.url.clone(),
        body: (!request.body.is_empty() || request.body_mode != "text").then(|| Body {
            kind: request.body_mode.clone(),
            content: request.body.clone(),
        }),
        headers: request.headers.clone(),
        query: request.query.clone(),
        disabled_headers: request.disabled_headers.clone(),
        disabled_query: request.disabled_query.clone(),
        disabled_form: request.disabled_form.clone(),
        kind: if request.kind == "HTTP" {
            String::new()
        } else {
            request.kind.clone()
        },
        pinned: request.pinned,
        tests: request.test_script.clone(),
        outputs: request.outputs.clone(),
        scripts,
    })
}

pub fn parse_request(bytes: &[u8], collection: &str, folder: &str) -> Result<Request, String> {
    let file: RequestFile = yaml(bytes)?;
    valid_id(&file.id)?;
    valid_name(&file.name)?;
    valid_script("Test script", &file.tests)?;
    let body = file.body.unwrap_or_else(|| Body {
        kind: "text".into(),
        content: String::new(),
    });
    let request = Request {
        id: file.id,
        name: file.name,
        collection: collection.into(),
        folder: folder.into(),
        pinned: file.pinned,
        method: file.method,
        url: file.url,
        disabled_headers: file.disabled_headers,
        disabled_query: file.disabled_query,
        disabled_form: file.disabled_form,
        headers: file.headers,
        body: body.content,
        test_script: file.tests,
        outputs: file.outputs,
        body_mode: body.kind,
        auth: String::new(),
        imported_network: String::new(),
        imported_scripts: file
            .scripts
            .into_iter()
            .map(|script| {
                valid_script(&script.name, &script.source)?;
                Ok(Arc::new((script.name, script.source)))
            })
            .collect::<Result<_, String>>()?,
        file_cookies: Vec::new(),
        query: file.query,
        kind: if file.kind.is_empty() {
            "HTTP".into()
        } else {
            file.kind
        },
        lazy: false,
        indexed_tests: false,
    };
    validate_public_request(&request)?;
    crate::runner::chain::mappings(&request.outputs)?;
    Ok(request)
}

pub fn export_requests(requests: &[Request]) -> Result<String, String> {
    if requests.len() > MAX_ENTRIES {
        return Err("Request export exceeds the request count limit".into());
    }
    let mut files = Vec::with_capacity(requests.len());
    let mut total = 0;
    for request in requests {
        if request.lazy {
            return Err("Load request details before exporting".into());
        }
        valid_segment(&request.collection)?;
        let folder = canonical_folder(&request.folder);
        validate_folder_depth(&folder)?;
        for label in folder.split('/').filter(|label| !label.is_empty()) {
            valid_segment(label)?;
        }
        let file = ExportRequest {
            collection: &request.collection,
            folder,
            request: request_file(request)?,
        };
        total += encode(&file)?.len();
        if total > MAX_COLLECTION_BYTES {
            return Err("Request export exceeds 64 MiB".into());
        }
        files.push(file);
    }
    let exported =
        serde_yaml_ng::to_string(&files).map_err(|_| "Could not encode request export")?;
    if exported.len() > MAX_COLLECTION_BYTES {
        return Err("Request export exceeds 64 MiB".into());
    }
    Ok(exported)
}

pub fn validate_yaml(path: &str, bytes: &[u8]) -> Result<(), String> {
    let parts: Vec<_> = path.split('/').collect();
    if parts.iter().any(|part| !safe_component(part)) || !is_yaml(Path::new(path)) {
        return Err("Expected a relative collection YAML path".into());
    }
    match parts.as_slice() {
        [COLLECTION] => manifest(bytes).map(drop),
        [FOLDER] => variables(bytes, true).map(drop),
        [ENVIRONMENTS, _] => environment(bytes).map(drop),
        [ENVIRONMENTS, ..] => Err("Expected a YAML environment file inside environments".into()),
        [.., FOLDER] => variables(bytes, false).map(drop),
        [.., COLLECTION] => Err("Expected collection.yaml at the collection root".into()),
        _ => parse_request(bytes, "", "").map(drop),
    }
}

pub(crate) fn safe_component(part: &str) -> bool {
    !part.is_empty()
        && !part.ends_with(['.', ' '])
        && !part.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !part.chars().any(char::is_control)
        && !part.eq_ignore_ascii_case(".git")
        && !part.eq_ignore_ascii_case(".env")
}

fn slug(name: &str) -> String {
    let mut slug = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 42 {
            break;
        }
    }
    if slug.is_empty() {
        "item".into()
    } else {
        slug.trim_end_matches('-').to_owned()
    }
}

fn named_path(name: &str) -> String {
    let digest = Sha256::digest(name.as_bytes());
    format!(
        "{}-{:x}",
        slug(name),
        u64::from_be_bytes(digest[..8].try_into().expect("eight bytes"))
    )
}

fn directory(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    metadata.file_type().is_dir()
}

fn fs_error(path: &Path, error: io::Error) -> String {
    format!("Collection path {}: {error}", path.display())
}

fn check_directory(path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| fs_error(path, error))?;
    if !directory(&metadata) {
        return Err(format!(
            "Expected a regular directory at {}",
            path.display()
        ));
    }
    Ok(())
}

pub(crate) fn check_root(root: &Path) -> Result<PathBuf, String> {
    if !root.is_absolute()
        || root.components().any(|part| match part {
            Component::Normal(value) => !value.to_str().is_some_and(safe_component),
            Component::ParentDir => true,
            _ => false,
        })
    {
        return Err("Select an absolute local collection directory".into());
    }
    for ancestor in root
        .ancestors()
        .filter(|path| path.has_root())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        check_directory(ancestor)?;
    }
    root.canonicalize().map_err(|error| fs_error(root, error))
}

fn check_parents(root: &Path, relative: &Path) -> Result<(), String> {
    let mut path = root.to_owned();
    check_directory(&path)?;
    for part in relative.parent().unwrap_or(Path::new("")).components() {
        path.push(part);
        check_directory(&path)?;
    }
    Ok(())
}

fn read_file(root: &Path, relative: &Path) -> Result<Option<(Stamp, Vec<u8>)>, String> {
    check_parents(root, relative)?;
    read_yaml_file(root.join(relative))
}

pub(crate) fn document(root: &Path, name: &str) -> Result<Option<Vec<u8>>, String> {
    Ok(read_file(root, Path::new(name))?.map(|(_, bytes)| bytes))
}

fn read_yaml_file(path: PathBuf) -> Result<Option<(Stamp, Vec<u8>)>, String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

    let file = match File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(fs_error(&path, error)),
    };
    let metadata = file.metadata().map_err(|error| fs_error(&path, error))?;
    if !regular_file(&metadata) {
        return Err(format!(
            "Expected a regular YAML file at {}",
            path.display()
        ));
    }
    if metadata.len() > MAX_FILE_BYTES as u64 {
        return Err(format!(
            "Collection YAML exceeds 8 MiB at {}",
            path.display()
        ));
    }
    let identity = file_identity(&file)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize + 1);
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| fs_error(&path, error))?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(format!(
            "Collection YAML exceeds 8 MiB at {}",
            path.display()
        ));
    }
    let stamp = Stamp {
        identity,
        digest: hash(&bytes),
        len: bytes.len(),
    };
    Ok(Some((stamp, bytes)))
}

#[derive(Clone, Copy)]
enum ScanMode<'a> {
    Verify(&'a BTreeMap<PathBuf, Stamp>),
    Load {
        indexed: bool,
        reuse: Option<&'a Collection>,
    },
}

#[derive(Default)]
struct Scan {
    parent: Option<(PathBuf, Vec<File>)>,
    locations: Locations,
    data: Data,
    stamps: BTreeMap<PathBuf, Stamp>,
    normalized: BTreeMap<PathBuf, DigestBytes>,
    index: BTreeMap<String, RequestIndex>,
    bytes: usize,
    entries: usize,
}

impl Scan {
    fn pin_parent(&mut self, root: &Path, parent: &Path) -> Result<bool, String> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        if self.parent.as_ref().is_some_and(|(path, _)| path == parent) {
            return Ok(true);
        }
        // Keep directories open without delete sharing while reading sibling files.
        let mut handles = Vec::new();
        let mut path = root.to_owned();
        for part in std::iter::once(Path::new("")).chain(parent.iter().map(Path::new)) {
            if !part.as_os_str().is_empty() {
                path.push(part);
            }
            let file = match File::options()
                .read(true)
                .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
                .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(error) => return Err(fs_error(&path, error)),
            };
            if !directory(&file.metadata().map_err(|e| fs_error(&path, e))?) {
                return Err(format!(
                    "Expected a regular directory at {}",
                    path.display()
                ));
            }
            handles.push(file);
        }
        self.parent = Some((parent.to_owned(), handles));
        Ok(true)
    }

    fn read(&mut self, root: &Path, relative: &Path) -> Result<Option<Vec<u8>>, String> {
        if !self.pin_parent(root, relative.parent().unwrap_or(Path::new("")))? {
            return Ok(None);
        }
        let Some((stamp, bytes)) = read_yaml_file(root.join(relative))? else {
            return Ok(None);
        };
        self.bytes += bytes.len();
        if self.bytes > MAX_COLLECTION_BYTES {
            return Err("Collection YAML exceeds the 64 MiB total limit".into());
        }
        self.stamps.insert(relative.into(), stamp);
        Ok(Some(bytes))
    }

    fn entries(
        &mut self,
        root: &Path,
        relative: &Path,
    ) -> Result<Vec<(PathBuf, fs::FileType)>, String> {
        let path = root.join(relative);
        check_directory(&path)?;
        let mut entries = Vec::new();
        for entry in fs::read_dir(&path).map_err(|error| fs_error(&path, error))? {
            self.entries += 1;
            if self.entries > MAX_ENTRIES {
                return Err("Collection contains more than 20,000 filesystem entries".into());
            }
            let entry = entry.map_err(|error| fs_error(&path, error))?;
            let name = entry.file_name();
            if !name
                .to_str()
                .is_some_and(|name| safe_component(name) && !name.starts_with('.'))
            {
                continue;
            }
            let kind = entry
                .file_type()
                .map_err(|error| fs_error(&entry.path(), error))?;
            entries.push((relative.join(name), kind));
        }
        entries.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        Ok(entries)
    }

    fn scan(mut self, root: &Path, name: &str, mode: ScanMode<'_>) -> Result<Self, String> {
        let reuse = match mode {
            ScanMode::Load {
                indexed: true,
                reuse: Some(previous),
            } => previous
                .locations
                .requests
                .iter()
                .map(|(id, path)| {
                    (
                        path.as_path(),
                        (
                            previous.stamps.get(path),
                            &previous.index[id],
                            previous.normalized[path],
                        ),
                    )
                })
                .collect(),
            _ => BTreeMap::new(),
        };
        let mut folders = vec![(String::new(), PathBuf::new())];
        while let Some((scope, relative)) = folders.pop() {
            let entries = self.entries(root, &relative)?;
            for (child, kind) in entries {
                let basename = child
                    .file_name()
                    .and_then(|part| part.to_str())
                    .unwrap_or_default();
                if relative.as_os_str().is_empty() && basename.eq_ignore_ascii_case(ENVIRONMENTS) {
                    let entries = self.entries(root, Path::new(ENVIRONMENTS))?;
                    for (path, _) in entries.into_iter().filter(|(path, _)| is_yaml(path)) {
                        let bytes = self.read(root, &path)?.ok_or_else(stale)?;
                        if let ScanMode::Verify(expected) = mode {
                            if self.stamps.get(&path) != expected.get(&path) {
                                return Ok(self);
                            }
                            continue;
                        }
                        let value = environment(&bytes)?;
                        self.normalized.insert(path.clone(), hash(&encode(&value)?));
                        if self
                            .data
                            .environments
                            .insert(value.name.clone(), value.variables)
                            .is_some()
                        {
                            return Err("Collection contains duplicate environment names".into());
                        }
                        self.locations.environments.insert(value.name, path);
                    }
                } else if basename.eq_ignore_ascii_case(COLLECTION)
                    || basename.eq_ignore_ascii_case(FOLDER)
                {
                    continue;
                } else if is_yaml(&child) {
                    let bytes = self.read(root, &child)?.ok_or_else(stale)?;
                    if let ScanMode::Verify(expected) = mode {
                        if self.stamps.get(&child) != expected.get(&child) {
                            return Ok(self);
                        }
                        continue;
                    }
                    let (mut request, mut index, digest) = if let Some((_, index, digest)) = reuse
                        .get(child.as_path())
                        .filter(|(stamp, _, _)| *stamp == self.stamps.get(&child))
                    {
                        (index.request.as_ref().clone(), (**index).clone(), *digest)
                    } else {
                        let request = parse_request(&bytes, name, &scope)
                            .map_err(|error| format!("{}: {error}", child.display()))?;
                        let digest = self.stamps[&child].digest;
                        let index = RequestIndex {
                            details: request_details(&request),
                            request: Arc::new(indexed_request(&request)),
                        };
                        (request, index, digest)
                    };
                    if matches!(mode, ScanMode::Load { indexed: true, .. }) {
                        request.collection = name.to_owned();
                        request.folder = scope.clone();
                        release(&mut request);
                        if index.request.collection != name || index.request.folder != scope {
                            index.request = Arc::new(request.clone());
                        }
                    }
                    self.normalized.insert(child.clone(), digest);
                    self.index.insert(request.id.clone(), index);
                    if self
                        .locations
                        .requests
                        .insert(request.id.clone(), child)
                        .is_some()
                    {
                        return Err("Collection contains duplicate request UUIDs".into());
                    }
                    self.data.requests.push(request);
                } else if kind.is_dir() {
                    let path = root.join(&child);
                    let metadata =
                        fs::symlink_metadata(&path).map_err(|error| fs_error(&path, error))?;
                    if !directory(&metadata) {
                        continue;
                    }
                    let manifest = child.join(FOLDER);
                    let Some(bytes) = self.read(root, &manifest)? else {
                        continue;
                    };
                    if let ScanMode::Verify(expected) = mode {
                        if self.stamps.get(&manifest) != expected.get(&manifest) {
                            return Ok(self);
                        }
                        folders.push((String::new(), child));
                        continue;
                    }
                    let value = variables(&bytes, false)?;
                    self.normalized.insert(manifest, hash(&encode(&value)?));
                    let scope = if scope.is_empty() {
                        value.name
                    } else {
                        format!("{scope}/{}", value.name)
                    };
                    validate_folder_depth(&scope)?;
                    if self
                        .data
                        .scopes
                        .insert(scope.clone(), value.variables)
                        .is_some()
                    {
                        return Err("Collection contains duplicate sibling folder names".into());
                    }
                    self.locations.folders.insert(scope.clone(), child.clone());
                    folders.push((scope, child));
                }
            }
        }
        Ok(self)
    }
}

fn is_yaml(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml"))
}

fn stale() -> String {
    "Collection files changed on disk. Reload the collection before saving.".into()
}

struct RenderedFile {
    digest: DigestBytes,
    bytes: Option<Vec<u8>>,
}

#[derive(Default)]
struct Rendered {
    files: BTreeMap<PathBuf, RenderedFile>,
    locations: Locations,
    index: BTreeMap<String, RequestIndex>,
    total: usize,
}

impl Rendered {
    fn add(
        &mut self,
        collection: &Collection,
        path: PathBuf,
        original: &Path,
        bytes: Option<Vec<u8>>,
    ) -> Result<(), String> {
        let previous = collection.normalized.get(original).copied();
        let digest = match &bytes {
            Some(bytes) => hash(bytes),
            None => previous.ok_or_else(stale)?,
        };
        let bytes = bytes.filter(|_| previous != Some(digest));
        self.total += match &bytes {
            Some(bytes) => bytes.len(),
            None => collection.stamps.get(original).ok_or_else(stale)?.len,
        };
        if self.total > MAX_COLLECTION_BYTES || self.files.len() >= MAX_ENTRIES {
            return Err("Collection exceeds the limit for YAML files or bytes".into());
        }
        if self
            .files
            .insert(path, RenderedFile { digest, bytes })
            .is_some()
        {
            return Err("Collection contains duplicate YAML filenames".into());
        }
        Ok(())
    }
}

fn render(collection: &Collection, name: &str, data: &Data) -> Result<Rendered, String> {
    valid_segment(name)?;
    let previous = &collection.locations;
    let mut result = Rendered::default();
    let mut folders = BTreeSet::new();
    for scope in data
        .scopes
        .keys()
        .chain(data.requests.iter().map(|request| &request.folder))
    {
        validate_folder_depth(scope)?;
        if *scope != canonical_folder(scope) && data.scopes.contains_key(scope) {
            return Err("Folder variable scopes must use canonical paths".into());
        }
        let mut folder = String::new();
        for part in scope.split('/').filter(|part| !part.is_empty()) {
            valid_segment(part)?;
            if !folder.is_empty() {
                folder.push('/');
            }
            folder.push_str(part);
            folders.insert(folder.clone());
            if folders.len() > MAX_ENTRIES {
                return Err("Collection contains too many folders".into());
            }
        }
    }
    for scope in folders {
        let (parent, label) = scope.rsplit_once('/').unwrap_or(("", &scope));
        let parent = result
            .locations
            .folders
            .get(parent)
            .map(PathBuf::as_path)
            .unwrap_or(Path::new(""));
        let path = previous
            .folders
            .get(&scope)
            .cloned()
            .unwrap_or_else(|| parent.join(named_path(label)));
        let values = data.scopes.get(&scope).cloned().unwrap_or_default();
        valid_variables(&values)?;
        let manifest = path.join(FOLDER);
        result.add(
            collection,
            manifest.clone(),
            &manifest,
            Some(encode(&Variables {
                name: label.into(),
                variables: values,
            })?),
        )?;
        result.locations.folders.insert(scope, path);
    }
    if let Some(values) = data.scopes.get("") {
        valid_variables(values)?;
        result.add(
            collection,
            FOLDER.into(),
            Path::new(FOLDER),
            Some(encode(&Variables {
                name: String::new(),
                variables: values.clone(),
            })?),
        )?;
    }
    for (name, values) in &data.environments {
        if !name.is_empty() {
            valid_segment(name)?;
        }
        valid_variables(values)?;
        let path = previous.environments.get(name).cloned().unwrap_or_else(|| {
            Path::new(ENVIRONMENTS).join(if name.is_empty() {
                "base.yaml".into()
            } else {
                format!("{}.yaml", named_path(name))
            })
        });
        result.add(
            collection,
            path.clone(),
            &path,
            Some(encode(&Variables {
                name: name.clone(),
                variables: values.clone(),
            })?),
        )?;
        result.locations.environments.insert(name.clone(), path);
    }
    let mut order = Vec::new();
    for request in &data.requests {
        valid_id(&request.id)?;
        let scope = canonical_folder(&request.folder);
        let folder = result
            .locations
            .folders
            .get(&scope)
            .map(PathBuf::as_path)
            .unwrap_or(Path::new(""));
        let original = previous.requests.get(&request.id);
        let path = original
            .filter(|path| path.parent() == Some(folder))
            .cloned()
            .unwrap_or_else(|| folder.join(format!("{}-{}.yaml", slug(&request.name), request.id)));
        let saved = collection.index.get(&request.id);
        let details = if request.lazy {
            saved
                .ok_or("Cannot save an unloaded request without its backing file")?
                .details
        } else {
            request_details(request)
        };
        let unchanged = saved.filter(|s| same_metadata(&s.request, request));
        let bytes = if unchanged.is_some_and(|s| s.details == details) {
            None
        } else if request.lazy {
            let mut loaded = request.clone();
            collection.hydrate(&mut loaded)?;
            Some(encode(&request_file(&loaded)?)?)
        } else {
            Some(encode(&request_file(request)?)?)
        };
        result.add(
            collection,
            path.clone(),
            original.map(PathBuf::as_path).unwrap_or(&path),
            bytes,
        )?;
        result.index.insert(
            request.id.clone(),
            RequestIndex {
                details,
                request: unchanged
                    .filter(|s| s.request.folder == scope && s.request.collection == name)
                    .map(|s| Arc::clone(&s.request))
                    .unwrap_or_else(|| {
                        let mut request = indexed_request(request);
                        request.folder = scope;
                        request.collection = name.to_owned();
                        Arc::new(request)
                    }),
            },
        );
        if result
            .locations
            .requests
            .insert(request.id.clone(), path)
            .is_some()
        {
            return Err("Collection contains duplicate request UUIDs".into());
        }
        order.push(request.id.clone());
    }
    result.add(
        collection,
        COLLECTION.into(),
        Path::new(COLLECTION),
        Some(encode(&Manifest {
            id: collection.id.clone(),
            name: name.into(),
            order,
        })?),
    )?;
    Ok(result)
}
pub(crate) fn atomic_write(path: &Path, bytes: &[u8], exists: bool) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or("Expected a collection file parent directory")?;
    let mut temp =
        tempfile::NamedTempFile::new_in(parent).map_err(|error| fs_error(path, error))?;
    temp.write_all(bytes)
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|error| fs_error(path, error))?;
    if exists {
        temp.persist(path)
    } else {
        temp.persist_noclobber(path)
    }
    .map_err(|error| fs_error(path, error.error))?;
    Ok(())
}

fn move_request(from: &Path, to: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW},
        core::PCWSTR,
    };

    let from: Vec<_> = from.as_os_str().encode_wide().chain([0]).collect();
    let target: Vec<_> = to.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(target.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(|error| {
        format!(
            "Could not move collection request to {}: {error}",
            to.display()
        )
    })
}

impl Collection {
    pub fn create(root: &Path, name: &str) -> Result<Self, String> {
        let root = check_root(root)?;
        valid_segment(name)?;
        let scan = Scan::default().scan(&root, name, ScanMode::Verify(&BTreeMap::new()))?;
        if !scan.stamps.is_empty() || read_file(&root, Path::new(FOLDER))?.is_some() {
            return Err("Folder already contains collection YAML files".into());
        }
        let id = Uuid::new_v4().to_string();
        let value = Manifest {
            id,
            name: name.to_owned(),
            order: Vec::new(),
        };
        atomic_write(&root.join(COLLECTION), &encode(&value)?, false)?;
        Self::open_index(&root).map(|(collection, _)| collection)
    }

    #[cfg(test)]
    pub fn open(root: &Path) -> Result<(Self, Data), String> {
        Self::load(root, false, None)
    }

    pub fn open_index(root: &Path) -> Result<(Self, Data), String> {
        Self::load(root, true, None)
    }

    fn load(root: &Path, indexed: bool, reuse: Option<&Self>) -> Result<(Self, Data), String> {
        let root = check_root(root)?;
        let mut scan = Scan::default();
        let bytes = scan
            .read(&root, Path::new(COLLECTION))?
            .ok_or("Collection folder has no collection.yaml")?;
        let mut manifest = manifest(&bytes)?;
        if let Some(bytes) = scan.read(&root, Path::new(FOLDER))? {
            let value = variables(&bytes, true)?;
            scan.normalized
                .insert(FOLDER.into(), hash(&encode(&value)?));
            scan.data.scopes.insert(String::new(), value.variables);
        }
        let mut scan = scan.scan(&root, &manifest.name, ScanMode::Load { indexed, reuse })?;
        let order: BTreeMap<_, _> = manifest
            .order
            .drain(..)
            .enumerate()
            .map(|(i, id)| (id, i))
            .collect();
        scan.data
            .requests
            .sort_by_key(|request| order.get(&request.id).copied().unwrap_or(usize::MAX));
        manifest.order = scan
            .data
            .requests
            .iter()
            .map(|request| request.id.clone())
            .collect();
        scan.normalized
            .insert(COLLECTION.into(), hash(&encode(&manifest)?));
        Ok((
            Self {
                id: manifest.id,
                name: manifest.name,
                root,
                locations: scan.locations,
                stamps: scan.stamps,
                normalized: scan.normalized,
                index: scan.index,
                order: manifest.order,
                environments: scan.data.environments.clone(),
                scopes: scan.data.scopes.clone(),
                #[cfg(test)]
                indexed,
            },
            scan.data,
        ))
    }

    #[cfg(test)]
    pub fn reload(&mut self) -> Result<Data, String> {
        self.reload_with(false)
    }

    pub fn reload_index(&mut self) -> Result<Data, String> {
        self.reload_with(true)
    }

    pub fn reload_paths(&mut self, paths: &[PathBuf]) -> Result<Option<Data>, String> {
        let relative: BTreeSet<_> = paths
            .iter()
            .map(|path| path.strip_prefix(&self.root))
            .collect::<Result<_, _>>()
            .map_err(|_| "Collection change path is outside the collection")?;
        if relative.is_empty() || relative.iter().any(|path| !self.stamps.contains_key(*path)) {
            return self.reload_structure();
        }

        check_root(&self.root)?;
        let mut scan = Scan::default();
        let mut requests = None;
        let mut updated = Vec::new();
        let mut total: usize = self.stamps.values().map(|stamp| stamp.len).sum();
        for path in relative {
            let old = self.stamps[path];
            let Some(bytes) = scan.read(&self.root, path)? else {
                return self.reload_structure();
            };
            let stamp = scan.stamps[path];
            total = total - old.len + stamp.len;
            if stamp.digest == old.digest {
                continue;
            }
            let requests = requests.get_or_insert_with(|| {
                self.locations
                    .requests
                    .iter()
                    .map(|(id, path)| (path.as_path(), id.as_str()))
                    .collect::<BTreeMap<_, _>>()
            });
            let Some(id) = requests.get(path).copied() else {
                return self.reload_structure();
            };
            let request = parse_request(&bytes, &self.name, &self.index[id].request.folder)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            if request.id != id {
                return self.reload_structure();
            }
            updated.push((
                request.id.clone(),
                path.to_owned(),
                stamp.digest,
                RequestIndex {
                    details: request_details(&request),
                    request: Arc::new(indexed_request(&request)),
                },
            ));
        }
        if total > MAX_COLLECTION_BYTES {
            return Err("Collection YAML exceeds the 64 MiB total limit".into());
        }
        if scan
            .stamps
            .iter()
            .all(|(path, stamp)| self.stamps[path] == *stamp)
        {
            return Ok(None);
        }
        self.stamps.extend(scan.stamps);
        for (id, path, digest, index) in updated {
            self.normalized.insert(path, digest);
            self.index.insert(id, index);
        }
        Ok(Some(Data {
            requests: self
                .order
                .iter()
                .map(|id| self.index[id].request.as_ref().clone())
                .collect(),
            environments: self.environments.clone(),
            scopes: self.scopes.clone(),
        }))
    }

    fn reload_structure(&mut self) -> Result<Option<Data>, String> {
        let (next, data) = self.load_next(true)?;
        if next.stamps == self.stamps {
            return Ok(None);
        }
        next.verify(&next.stamps)?;
        *self = next;
        Ok(Some(data))
    }

    fn reload_with(&mut self, indexed: bool) -> Result<Data, String> {
        let (next, data) = self.load_next(indexed)?;
        *self = next;
        Ok(data)
    }

    fn load_next(&self, indexed: bool) -> Result<(Self, Data), String> {
        let (next, data) = Self::load(&self.root, indexed, Some(self))?;
        if next.id != self.id {
            return Err(
                "Collection UUID changed. Open the folder again to load the new collection.".into(),
            );
        }
        Ok((next, data))
    }

    pub fn request_path(&self, id: &str) -> Option<&Path> {
        self.locations.requests.get(id).map(PathBuf::as_path)
    }

    pub fn contains_request(&self, id: &str) -> bool {
        self.locations.requests.contains_key(id)
    }

    #[cfg(test)]
    pub fn is_lazy(&self, id: &str) -> bool {
        self.indexed && self.index.contains_key(id)
    }

    pub fn hydrate(&self, request: &mut Request) -> Result<(), String> {
        if !request.lazy {
            return Ok(());
        }
        let path = self
            .request_path(&request.id)
            .ok_or("Unloaded request has no backing file")?;
        let (stamp, bytes) = read_file(&self.root, path)?.ok_or_else(stale)?;
        if self.stamps.get(path) != Some(&stamp) {
            return Err(stale());
        }
        let loaded = parse_request(&bytes, "", "")?;
        request.headers = loaded.headers;
        request.query = loaded.query;
        request.body = loaded.body;
        request.test_script = loaded.test_script;
        request.outputs = loaded.outputs;
        request.disabled_headers = loaded.disabled_headers;
        request.disabled_query = loaded.disabled_query;
        request.disabled_form = loaded.disabled_form;
        request.lazy = false;
        request.indexed_tests = false;
        Ok(())
    }

    pub(crate) fn request_changed(&self, request: &Request) -> bool {
        self.index.get(&request.id).is_none_or(|saved| {
            !same_metadata(&saved.request, request)
                || saved.request.folder != canonical_folder(&request.folder)
                || (!request.lazy && saved.details != request_details(request))
        })
    }

    pub fn evict(&self, request: &mut Request) {
        if !request.lazy
            && self
                .index
                .get(&request.id)
                .is_some_and(|index| request_details(request) == index.details)
        {
            release(request);
        }
    }

    #[cfg(test)]
    pub fn changed(&self) -> Result<bool, String> {
        self.disk_matches(&self.stamps).map(|matches| !matches)
    }

    fn disk_matches(&self, expected: &BTreeMap<PathBuf, Stamp>) -> Result<bool, String> {
        check_root(&self.root)?;
        let mut scan = Scan::default();
        for path in [Path::new(COLLECTION), Path::new(FOLDER)] {
            scan.read(&self.root, path)?;
            if scan.stamps.get(path) != expected.get(path) {
                return Ok(false);
            }
        }
        let scan = scan.scan(&self.root, &self.name, ScanMode::Verify(expected))?;
        Ok(&scan.stamps == expected)
    }

    fn verify(&self, expected: &BTreeMap<PathBuf, Stamp>) -> Result<(), String> {
        if !self.disk_matches(expected)? {
            return Err(stale());
        }
        Ok(())
    }

    pub fn preflight(&self, name: &str, data: &Data) -> Result<(), String> {
        self.plan_save(name, data).map(drop)
    }

    fn plan_save(&self, name: &str, data: &Data) -> Result<Rendered, String> {
        self.verify(&self.stamps)?;
        let next = render(self, name, data)?;
        for (id, path) in &next.locations.requests {
            if self.request_path(id).is_some_and(|old| old != path)
                && self.stamps.contains_key(path)
            {
                return Err(stale());
            }
        }
        for path in next
            .files
            .keys()
            .filter(|path| !self.stamps.contains_key(*path))
        {
            let mut absolute = self.root.clone();
            let mut parts = path.components().peekable();
            while let Some(part) = parts.next() {
                absolute.push(part);
                match fs::symlink_metadata(&absolute) {
                    Ok(metadata) if parts.peek().is_some() && directory(&metadata) => {}
                    Ok(_) => {
                        return Err(format!(
                            "Collection destination already exists: {}",
                            absolute.display()
                        ));
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                    Err(error) => return Err(fs_error(&absolute, error)),
                }
            }
        }
        Ok(next)
    }

    pub fn save(&mut self, name: &str, data: &Data) -> Result<(), String> {
        let next = self.plan_save(name, data)?;
        let mut stamps = self.stamps.clone();
        let moves: BTreeMap<_, _> = next
            .locations
            .requests
            .iter()
            .filter_map(|(id, to)| {
                let from = self.locations.requests.get(id)?;
                (from != to).then_some((to, from))
            })
            .collect();
        let mut writes: Vec<_> = next.files.iter().collect();
        writes.sort_by_key(|(path, _)| {
            if path.file_name().is_some_and(|name| name == FOLDER) {
                0
            } else if path.as_path() == Path::new(COLLECTION) {
                2
            } else {
                1
            }
        });
        for (path, file) in writes {
            let from = moves.get(path);
            if from.is_none() && file.bytes.is_none() {
                continue;
            }
            if let Some(parent) = path.parent() {
                let mut absolute = self.root.clone();
                check_directory(&absolute)?;
                for part in parent.components() {
                    absolute.push(part);
                    match fs::create_dir(&absolute) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                            check_directory(&absolute)?
                        }
                        Err(error) => return Err(fs_error(&absolute, error)),
                    }
                }
            }
            let mut expected = stamps.get(path).copied();
            if read_file(&self.root, path)?.map(|(stamp, _)| stamp) != expected {
                return Err(stale());
            }
            if let Some(from) = from {
                if expected.is_some()
                    || read_file(&self.root, from)?.map(|(stamp, _)| stamp)
                        != stamps.get(*from).copied()
                {
                    return Err(stale());
                }
                move_request(&self.root.join(from), &self.root.join(path))?;
                expected = stamps.remove(*from);
            }
            let Some(bytes) = &file.bytes else {
                stamps.insert(path.clone(), expected.ok_or_else(stale)?);
                continue;
            };
            atomic_write(&self.root.join(path), bytes, expected.is_some())?;
            let (stamp, actual) = read_file(&self.root, path)?.ok_or_else(stale)?;
            if actual != *bytes {
                return Err(stale());
            }
            stamps.insert(path.clone(), stamp);
        }
        // A folder remains discoverable until all of its managed children have been removed.
        let mut removals: Vec<_> = stamps
            .keys()
            .filter(|path| !next.files.contains_key(*path))
            .cloned()
            .collect();
        removals.sort_by_key(|path| {
            (
                std::cmp::Reverse(path.components().count()),
                path.file_name().is_some_and(|name| name == FOLDER),
            )
        });
        for path in removals {
            if read_file(&self.root, &path)?.map(|(stamp, _)| stamp) != stamps.get(&path).copied() {
                return Err(stale());
            }
            let target = self.root.join(&path);
            fs::remove_file(&target).map_err(|error| fs_error(&target, error))?;
            stamps.remove(&path);
        }
        if stamps != self.stamps {
            self.verify(&stamps)?;
        }
        self.name = name.to_owned();
        self.locations = next.locations;
        self.stamps = stamps;
        self.normalized = next
            .files
            .into_iter()
            .map(|(path, file)| (path, file.digest))
            .collect();
        self.index = next.index;
        self.order = data
            .requests
            .iter()
            .map(|request| request.id.clone())
            .collect();
        self.environments = data.environments.clone();
        self.scopes = self
            .locations
            .folders
            .keys()
            .map(|scope| {
                (
                    scope.clone(),
                    data.scopes.get(scope).cloned().unwrap_or_default(),
                )
            })
            .collect();
        if let Some(values) = data.scopes.get("") {
            self.scopes.insert(String::new(), values.clone());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_collection_round_trip_is_incremental_and_rejects_stale_changes() {
        let dir = tempfile::tempdir().unwrap();
        let (mut collection, mut data) = (
            Collection::create(dir.path(), "Inventory").unwrap(),
            Data::default(),
        );
        let mut first = Request::new();
        first.name = "Lookup / Item".into();
        first.url = "https://example.invalid/items".into();
        first.folder = "Catalog/Products".into();
        first.headers = "X-Foo: bar".into();
        first.query = "tag=blue".into();
        first.body = "{\"action\":\"find\"}".into();
        first.outputs = "id = $.items[0].id".into();
        first.test_script = "assert(response.status === 200)".into();
        first.auth = "{\"password\":\"session-value\"}".into();
        first
            .imported_scripts
            .push(Arc::new(("test".into(), "assert(1 + 1 === 2)".into())));
        let mut second = first.clone();
        second.id = Uuid::new_v4().to_string();
        data.requests = vec![first, second];
        data.environments
            .insert("Dev".into(), "base=https://example.invalid".into());
        data.environments
            .insert(String::new(), "region=global".into());
        data.scopes.insert("Catalog".into(), "region=local".into());
        collection.preflight("Inventory", &data).unwrap();
        assert_eq!(fs::read_dir(&collection.root).unwrap().count(), 1);
        assert!(!collection.contains_request(&data.requests[0].id));
        collection.save("Inventory", &data).unwrap();

        let first = data.requests[0].id.clone();
        let second = data.requests[1].id.clone();
        let exported = export_requests(&data.requests).unwrap();
        let rows: Vec<serde_yaml_ng::Value> = serde_yaml_ng::from_str(&exported).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["id"].as_str(), Some(first.as_str()));
        assert_eq!(rows[0]["collection"].as_str(), Some("Default"));
        assert_eq!(rows[0]["folder"].as_str(), Some("Catalog/Products"));
        assert_eq!(
            rows[0]["tests"].as_str(),
            Some("assert(response.status === 200)")
        );
        assert!(!exported.contains("session-value"));
        assert!(collection.contains_request(&first));
        let path = collection.request_path(&first).unwrap().to_owned();
        assert_ne!(Some(path.as_path()), collection.request_path(&second));
        let (stamp, bytes) = read_file(&collection.root, &path).unwrap().unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("session-value"));
        assert!(String::from_utf8_lossy(&bytes).contains("tests: assert(response.status === 200)"));
        assert!(validate_yaml(&path.to_string_lossy().replace('\\', "/"), &bytes).is_ok());
        data.requests.reverse();
        collection.save("Inventory", &data).unwrap();
        assert_eq!(
            read_file(&collection.root, &path).unwrap().unwrap().0,
            stamp
        );
        assert_eq!(collection.reload().unwrap().requests[0].id, second);

        let target = collection.root.join(&path);
        let mut annotated = bytes.to_vec();
        annotated.extend_from_slice(b"# handwritten comment\n");
        fs::write(&target, &annotated).unwrap();
        assert!(collection.changed().unwrap());
        assert!(
            collection
                .save("Inventory", &data)
                .unwrap_err()
                .contains("changed")
        );
        let loaded = collection.reload().unwrap();
        assert_eq!(loaded.requests[1].imported_scripts.len(), 1);
        assert_eq!(loaded.environments, data.environments);
        assert_eq!(loaded.scopes["Catalog"], "region=local");
        collection.save("Inventory", &loaded).unwrap();
        assert_eq!(fs::read(&target).unwrap(), annotated);

        let (mut collection, mut moved) = Collection::open_index(dir.path()).unwrap();
        assert!(!collection.changed().unwrap());
        assert!(export_requests(&moved.requests).is_err());
        let cached_script = moved.requests[1].imported_scripts[0].clone();
        moved = collection.reload_index().unwrap();
        assert!(Arc::ptr_eq(
            &cached_script,
            &moved.requests[1].imported_scripts[0]
        ));
        let indexed = &mut moved.requests[1];
        assert!(indexed.lazy && collection.is_lazy(&first));
        assert!(indexed.body.is_empty() && indexed.headers.is_empty() && indexed.query.is_empty());
        assert!(indexed.test_script.is_empty());
        assert_eq!(indexed.outputs, "id = $.items[0].id");
        assert!(indexed.has_tests());
        collection.hydrate(indexed).unwrap();
        assert_eq!(indexed.body, loaded.requests[1].body);
        assert_eq!(indexed.headers, loaded.requests[1].headers);
        assert_eq!(indexed.query, loaded.requests[1].query);
        assert_eq!(indexed.test_script, "assert(response.status === 200)");
        indexed.body.push(' ');
        collection.evict(indexed);
        assert!(!indexed.lazy);
        indexed.body.pop();
        indexed.test_script.push(';');
        collection.evict(indexed);
        assert!(!indexed.lazy);
        indexed.test_script.pop();
        collection.evict(indexed);
        assert!(indexed.lazy);
        assert!(indexed.has_tests());
        moved.requests[1].folder = "Moved".into();
        collection.save("Inventory", &moved).unwrap();
        assert!(!collection.changed().unwrap());
        let moved_path = collection.request_path(&first).unwrap();
        assert_ne!(moved_path, path);
        assert!(!target.exists());
        assert_eq!(
            fs::read(collection.root.join(moved_path)).unwrap(),
            annotated
        );
        let mut indexed = collection.reload_index().unwrap();
        assert_eq!(indexed.requests[1].folder, "Moved");
        let moved_path = collection.request_path(&first).unwrap().to_owned();
        indexed.requests[1].name = "Moved Lookup".into();
        collection.save("Inventory", &indexed).unwrap();
        assert_eq!(collection.request_path(&first), Some(moved_path.as_path()));
        let mut reopened = collection.reload().unwrap();
        assert_eq!(reopened.requests[1].name, "Moved Lookup");
        assert_eq!(reopened.requests[1].body, loaded.requests[1].body);
        assert_eq!(
            reopened.requests[1].test_script,
            loaded.requests[1].test_script
        );
        reopened.requests[1].test_script = "const api_key = 'fixture-secret';".into();
        assert!(collection.preflight("Inventory", &reopened).is_err());
        reopened.requests[1].test_script = loaded.requests[1].test_script.clone();

        reopened
            .environments
            .insert("Private".into(), "api_key=literal".into());
        assert!(collection.save("Inventory", &reopened).is_err());
        reopened.environments.remove("Private");

        let survivor = collection.request_path(&second).unwrap().to_owned();
        let (before, _) = read_file(&collection.root, &survivor).unwrap().unwrap();
        reopened.requests.retain(|request| request.id != first);
        collection.save("Inventory", &reopened).unwrap();
        assert!(!collection.root.join(moved_path).exists());
        assert!(collection.request_path(&first).is_none());
        assert_eq!(
            read_file(&collection.root, &survivor).unwrap().unwrap().0,
            before
        );
        assert_eq!(collection.reload_index().unwrap().requests[0].id, second);
    }

    #[test]
    fn indexed_reload_rejects_bad_edits_without_replacing_the_last_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let mut collection = Collection::create(dir.path(), "Inventory").unwrap();
        let mut request = Request::new();
        request.folder = "Catalog/Products".into();
        let id = request.id.clone();
        let sibling = Request::new();
        let sibling_id = sibling.id.clone();
        collection
            .save(
                "Inventory",
                &Data {
                    requests: vec![request, sibling],
                    environments: BTreeMap::from([("Dev".into(), "site=local".into())]),
                    scopes: BTreeMap::from([("Catalog".into(), "region=dev".into())]),
                    ..Data::default()
                },
            )
            .unwrap();
        let relative = collection.request_path(&id).unwrap().to_owned();
        let path = collection.root.join(&relative);
        let paths = std::slice::from_ref(&path);
        assert!(collection.reload_paths(paths).unwrap().is_none());
        let (stamp, bytes) = read_file(&collection.root, &relative).unwrap().unwrap();
        atomic_write(&path, &bytes, true).unwrap();
        assert!(collection.reload_paths(paths).unwrap().is_some());
        assert_ne!(collection.stamps[&relative].identity, stamp.identity);
        assert_eq!(collection.stamps[&relative].digest, stamp.digest);

        let edited = format!(
            "id: {id}\nname: Hand edited\nmethod: PATCH\nurl: https://example.invalid/items\nbody:\n  type: text\n  content: changed on disk\n"
        );
        let nil = edited.replace(&id, &Uuid::nil().to_string());
        assert!(parse_request(nil.as_bytes(), "Inventory", "").is_err());
        let unsafe_tests = format!("{edited}tests: const api_key = 'fixture-secret';\n");
        assert!(parse_request(unsafe_tests.as_bytes(), "Inventory", "").is_err());
        fs::write(&path, &edited).unwrap();
        let sibling_path = collection
            .root
            .join(collection.request_path(&sibling_id).unwrap());
        let sibling_bytes = fs::read(&sibling_path).unwrap();
        fs::write(&sibling_path, b"name: [").unwrap();
        let sibling_index = Arc::clone(&collection.index[&sibling_id].request);
        let mut indexed = collection.reload_paths(paths).unwrap().unwrap();
        assert!(Arc::ptr_eq(
            &sibling_index,
            &collection.index[&sibling_id].request
        ));
        assert_eq!(indexed.requests[0].folder, "Catalog/Products");
        assert_eq!(indexed.requests[1].id, sibling_id);
        assert_eq!(indexed.scopes["Catalog"], "region=dev");
        assert_eq!(indexed.environments["Dev"], "site=local");
        fs::write(&sibling_path, sibling_bytes).unwrap();
        assert!(!collection.changed().unwrap());
        assert_eq!(indexed.requests[0].name, "Hand edited");
        assert_eq!(indexed.requests[0].method, "PATCH");
        collection.hydrate(&mut indexed.requests[0]).unwrap();
        assert_eq!(indexed.requests[0].body, "changed on disk");

        let stamps = collection.stamps.clone();
        fs::write(&path, b"name: [").unwrap();
        assert!(collection.changed().unwrap());
        assert!(
            collection
                .reload_paths(paths)
                .unwrap_err()
                .contains("Invalid collection YAML")
        );
        assert_eq!(collection.stamps, stamps);
        assert_eq!(collection.request_path(&id), Some(relative.as_path()));

        fs::write(&path, &edited).unwrap();
        let duplicate = collection.root.join("duplicate.yaml");
        fs::copy(&path, &duplicate).unwrap();
        assert!(collection.changed().unwrap());
        assert!(
            collection
                .reload_paths(&[duplicate.clone()])
                .unwrap_err()
                .contains("duplicate request UUIDs")
        );
        assert_eq!(collection.stamps, stamps);
        fs::remove_file(duplicate).unwrap();

        #[cfg(windows)]
        {
            let linked = collection.root.join("linked.yaml");
            match std::os::windows::fs::symlink_file(&path, &linked) {
                Ok(()) => {
                    assert!(
                        collection
                            .reload_index()
                            .unwrap_err()
                            .contains("regular YAML file")
                    );
                    assert_eq!(collection.stamps, stamps);
                    fs::remove_file(linked).unwrap();
                }
                Err(error) if error.raw_os_error() == Some(1314) => {}
                Err(error) => panic!("Could not create reparse fixture: {error}"),
            }
        }
        assert!(!collection.changed().unwrap());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
        let indexed = collection.reload_paths(paths).unwrap().unwrap();
        assert_eq!(indexed.requests.len(), 1);
        assert_eq!(indexed.requests[0].id, sibling_id);
        assert!(!indexed.scopes.contains_key("Catalog/Products"));
    }
}

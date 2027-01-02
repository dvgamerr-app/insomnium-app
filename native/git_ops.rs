#[path = "git_remote.rs"]
mod git_remote;
pub(crate) use git_remote::ssh_path;
#[path = "git_login.rs"]
pub mod login;

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crate::{
    file_identity::{FileIdentity, file_identity},
    git,
};
use sha2::{Digest, Sha256};

const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
const YAML_LIMIT: usize = 8 * 1024 * 1024;
const JOURNAL_LIMIT: u64 = 4096;
const COMMAND_LIMIT: Duration = Duration::from_secs(120);
const MANIFEST: &str = "workspace.yaml";
const STATUS: &[&str] = &[
    "status",
    "--porcelain=v2",
    "-z",
    "--branch",
    "--no-ahead-behind",
    "--no-renames",
    "--untracked-files=all",
    "--ignore-submodules=none",
];
const REFS: &[&str] = &[
    "for-each-ref",
    "--format=%(objectname) %(refname) %(symref)",
];

#[derive(Clone, Debug)]
pub struct Change {
    pub path: String,
    pub status: char,
}

#[derive(Clone, Debug)]
pub enum Action {
    Init,
    Clone(String),
    Sync(String),
    Commit {
        message: String,
        paths: Vec<String>,
        amend: bool,
        push: bool,
    },
    Pull,
    Push,
    Fetch,
    CheckUpdates,
    Branches,
    Checkout(String),
    NewBranch(String),
    Merge(String),
    History(usize),
    ConnectRemote {
        identity: Option<String>,
        url: String,
        account: Option<HostedAccount>,
        branch: Option<String>,
    },
    SetAccount(String),
    Discard(String),
    Resolve {
        path: String,
        content: String,
    },
    ResolveBatch {
        batch: ConflictBatch,
        team: bool,
    },
    Recovery,
    Remotes,
    RemoteCheckout(String),
    FinishMerge(String),
}

impl Action {
    fn label(&self) -> &'static str {
        match self {
            Self::Init => "Init",
            Self::Clone(_) => "Clone",
            Self::Sync(_) => "Sync",
            Self::Commit { .. } => "Commit",
            Self::Pull => "Pull",
            Self::Push => "Push",
            Self::Fetch | Self::CheckUpdates => "Fetch",
            Self::Branches => "Branches",
            Self::Checkout(_) => "Checkout",
            Self::NewBranch(_) => "New branch",
            Self::Merge(_) => "Merge",
            Self::History(_) => "History",
            Self::ConnectRemote { .. } => "Connect remote",
            Self::SetAccount(_) => "Set account",
            Self::Discard(_) => "Discard",
            Self::Resolve { .. } | Self::ResolveBatch { .. } => "Resolve",
            Self::Recovery => "Recovery",
            Self::Remotes => "Remotes",
            Self::RemoteCheckout(_) => "Remote checkout",
            Self::FinishMerge(_) => "Finish merge",
        }
    }

    fn might_contact_remote(&self) -> bool {
        matches!(
            self,
            Self::Clone(_)
                | Self::Sync(_)
                | Self::Fetch
                | Self::CheckUpdates
                | Self::Pull
                | Self::Push
                | Self::Commit { push: true, .. }
        )
    }
}

struct Repository<'a> {
    root: PathBuf,
    identity: FileIdentity,
    cancel: &'a AtomicBool,
    config: Vec<String>,
    started: Cell<bool>,
}

impl<'a> Repository<'a> {
    fn new(root: PathBuf, cancel: &'a AtomicBool, existing: bool) -> Result<Self, String> {
        let identity = directory_identity(&root)?;
        let config = if existing {
            disable_status_filters(&root, cancel)?
        } else {
            Vec::new()
        };
        Ok(Self {
            root,
            identity,
            cancel,
            config,
            started: Cell::new(false),
        })
    }

    fn command(&self, args: &[&str]) -> Result<String, String> {
        self.execute(args, None, None, &[], false)
    }

    fn mutate(&self, args: &[&str]) -> Result<String, String> {
        self.execute(args, None, None, &[], true)
    }

    fn execute(
        &self,
        args: &[&str],
        index: Option<&Path>,
        input: Option<&[u8]>,
        settings: &[String],
        mutation: bool,
    ) -> Result<String, String> {
        if directory_identity(&self.root)? != self.identity {
            return Err("The Git working directory changed".into());
        }
        let mut config = self.config.clone();
        config.extend_from_slice(settings);
        if matches!(args[0], "commit-tree" | "merge" | "commit") {
            // Keep unconfigured machines usable without publishing the Windows login or hostname.
            for (key, fallback) in [
                ("user.name", "Insomnium"),
                ("user.email", "local@insomnium.invalid"),
            ] {
                if self
                    .command(&["config", "--default", "", "--get", key])?
                    .trim()
                    .is_empty()
                {
                    config.push(format!("{key}={fallback}"));
                }
            }
        }
        execute_git_recorded(
            &self.root,
            args,
            Some(self.cancel),
            OUTPUT_LIMIT,
            index,
            input,
            &config,
            mutation.then_some(&self.started),
        )
    }

    fn status(&self) -> Result<Status, String> {
        Status::parse(&self.command(STATUS)?)
    }

    fn clean_for_transition(&self) -> Result<(), String> {
        self.status()?.clean()?;
        let flags = self.command(&["ls-files", "-v", "-z"])?;
        if flags.split_terminator('\0').any(|entry| {
            entry
                .as_bytes()
                .first()
                .is_some_and(|flag| *flag == b'S' || flag.is_ascii_lowercase())
        }) {
            return Err(
                "Clear skip-worktree and assume-unchanged entries before switching revisions"
                    .into(),
            );
        }
        Ok(())
    }

    fn oid(&self, reference: &str) -> Result<String, String> {
        let output = self.command(&["rev-parse", "--verify", "--end-of-options", reference])?;
        let oid = output.trim();
        if !valid_oid(oid) {
            return Err("Git did not return a valid object identifier".into());
        }
        Ok(oid.into())
    }

    fn optional_oid(&self, reference: &str) -> Result<Option<String>, String> {
        let result = self.oid(reference);
        check_cancel(self.cancel)?;
        match result {
            Ok(oid) => Ok(Some(oid)),
            Err(error) if error.starts_with("Git rev-parse failed.") => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn merge_base(&self, ours: &str, theirs: &str) -> Result<Option<String>, String> {
        let output = self.command(&["merge-base", ours, theirs])?;
        let oid = output.trim();
        if oid.is_empty() {
            return Ok(None);
        }
        if !valid_oid(oid) {
            return Err("Git returned an invalid merge base".into());
        }
        Ok(Some(oid.into()))
    }

    fn validate_attrs(&self, path: &str) -> Result<(), String> {
        let args = [
            "check-attr",
            "-z",
            "filter",
            "working-tree-encoding",
            "merge",
            "--",
            path,
        ];
        let attributes = self.command(&args)?;
        let mut fields = attributes.split_terminator('\0');
        for attr in ["filter", "working-tree-encoding", "merge"] {
            if fields.next() != Some(path) || fields.next() != Some(attr) {
                return Err("Unexpected Git attribute output".into());
            }
            match fields.next() {
                Some("unspecified" | "unset") => {}
                Some("set" | "text") if attr == "merge" => {}
                _ => return Err("Git filters, working-tree encoding and custom merge drivers are unsupported for collection files".into()),
            }
        }
        Ok(())
    }

    fn blob(&self, oid: &str) -> Result<String, String> {
        if !valid_oid(oid) {
            return Err("Invalid Git blob identifier".into());
        }
        self.command(&["cat-file", "blob", oid])
    }

    fn tree(&self, commit: &str) -> Result<BTreeMap<String, Entry>, String> {
        self.tree_paths(commit, &[])
    }

    fn tree_paths(&self, commit: &str, paths: &[&str]) -> Result<BTreeMap<String, Entry>, String> {
        let mut args = vec!["ls-tree", "-rz", commit, "--"];
        args.extend_from_slice(paths);
        let output = self.command(&args)?;
        output
            .split_terminator('\0')
            .map(|record| {
                let (fields, path) = record.split_once('\t').ok_or("Invalid Git tree entry")?;
                let fields: Vec<_> = fields.split(' ').collect();
                if fields.len() != 3 || !valid_oid(fields[2]) {
                    return Err("Invalid Git tree entry".into());
                }
                Ok((
                    path.into(),
                    Entry {
                        mode: fields[0].into(),
                        oid: fields[2].into(),
                    },
                ))
            })
            .collect()
    }

    fn index(&self) -> Result<BTreeMap<(String, u8), Entry>, String> {
        let output = self.command(&["ls-files", "--stage", "-z"])?;
        output
            .split_terminator('\0')
            .map(|record| {
                let (fields, path) = record.split_once('\t').ok_or("Invalid Git index entry")?;
                let fields: Vec<_> = fields.split(' ').collect();
                if fields.len() != 3 || !valid_oid(fields[1]) {
                    return Err("Invalid Git index entry".into());
                }
                let stage = fields[2].parse().map_err(|_| "Invalid Git index stage")?;
                Ok((
                    (path.into(), stage),
                    Entry {
                        mode: fields[0].into(),
                        oid: fields[1].into(),
                    },
                ))
            })
            .collect()
    }

    fn no_operation(&self) -> Result<(), String> {
        for reference in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "REBASE_HEAD",
            "MERGE_AUTOSTASH",
        ] {
            if self.optional_oid(reference)?.is_some() {
                return Err("Complete the active Git operation first".into());
            }
        }
        Ok(())
    }

    fn remote_url(&self, remote: &str, push: bool) -> Result<String, String> {
        let mut args = vec!["remote", "get-url"];
        if push {
            args.push("--push");
        }
        args.extend(["--all", remote]);
        let output = self.command(&args)?;
        let destination = output.trim_end_matches(['\r', '\n']);
        if destination.contains(['\r', '\n']) {
            return Err("Select a remote with one configured Git destination".into());
        }
        Ok(destination.into())
    }

    fn remote(&self, remote: &str, push: bool) -> Result<git_remote::Remote, String> {
        git_remote::capture(&self.remote_url(remote, push)?)
    }

    fn account_key(&self, remote: &str) -> Result<String, String> {
        let url = self.remote_url(remote, false)?;
        git_remote::capture(&url)?;
        hosted_account_key(&url)
    }

    fn set_account(&self, remote: &str, account: &str) -> Result<String, String> {
        if !login::valid_account(account) {
            return Err("Invalid Git account name".into());
        }
        let key = self.account_key(remote)?;
        self.mutate(&["config", "--local", "--replace-all", &key, account])?;
        Ok("Saved Git account for this repository.".into())
    }

    fn set_remote(&self, remote: &str, url: &str) -> Result<String, String> {
        self.command(&[
            "check-ref-format",
            &format!("refs/remotes/{remote}/insomnium-check"),
        ])?;
        let destination = git_remote::capture(url)?;
        let _pinned = destination.pin()?;
        let config = self.command(&["config", "--null", "--list"])?;
        if config.split_terminator('\0').any(|entry| {
            entry.split_once('\n').is_some_and(|(key, prefix)| {
                key.starts_with("url.")
                    && (key.ends_with(".insteadof") || key.ends_with(".pushinsteadof"))
                    && url.starts_with(prefix)
            })
        }) {
            return Err("Git URL rewriting changes the remote destination".into());
        }
        let remotes = self.command(&["remote"])?;
        if remotes
            .lines()
            .any(|name| name != remote && name.eq_ignore_ascii_case(remote))
        {
            return Err("Select a remote name that is distinct on Windows".into());
        }
        if remotes.lines().any(|name| name == remote) {
            let urls = self.command(&["remote", "get-url", "--all", remote])?;
            let push_key = format!("remote.{remote}.pushurl");
            if urls.lines().count() != 1
                || config
                    .split_terminator('\0')
                    .any(|entry| entry.split_once('\n').map_or(entry, |(key, _)| key) == push_key)
            {
                return Err("Use a remote with one shared fetch and push destination".into());
            }
            if self.remote(remote, false).as_ref() == Ok(&destination)
                && self.remote(remote, true).as_ref() == Ok(&destination)
            {
                return Ok(format!(
                    "Remote {remote} already uses {}.",
                    destination.label()
                ));
            }
            let url_key = format!("remote.{remote}.url");
            let local = self.command(&["config", "--local", "--null", "--name-only", "--list"])?;
            if !local.split_terminator('\0').any(|key| key == url_key) {
                return Err("Change the destination of a repository-local remote".into());
            }
            self.mutate(&["remote", "set-url", "--", remote, url])?;
        } else {
            self.mutate(&["remote", "add", "--", remote, url])?;
        }
        if self.remote(remote, false)? != destination || self.remote(remote, true)? != destination {
            return Err("Git remote configuration changed while saving the destination".into());
        }
        Ok(format!("Configured {remote} for {}.", destination.label()))
    }

    fn ssh_identity(&self, remote: &str) -> Result<Option<String>, String> {
        let key = format!("remote.{remote}.insomniumIdentity");
        let path = self.command(&["config", "--local", "--default", "", "--get", &key])?;
        Ok((!path.trim().is_empty()).then(|| path.trim().to_owned()))
    }

    fn transport(
        &self,
        remote: &str,
        push: bool,
        expected: Option<&git_remote::Remote>,
        args: &[&str],
    ) -> Result<String, String> {
        let destination = self.remote(remote, push)?;
        if expected.is_some_and(|expected| expected != &destination) {
            return Err("The Git remote destination changed".into());
        }
        let _pinned = destination.pin()?;
        if destination != self.remote(remote, push)? {
            return Err("The Git remote destination changed".into());
        }
        let identity = if destination.ssh() {
            self.ssh_identity(remote)?
        } else {
            None
        };
        self.execute(
            args,
            None,
            None,
            &destination.transport_config(identity.as_deref())?,
            true,
        )
    }

    fn fetch(&self, remote: &str, sync: Option<&git_remote::Remote>) -> Result<String, String> {
        let refspec = format!("refs/heads/*:refs/remotes/{remote}/*");
        self.transport(
            remote,
            false,
            sync,
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-auto-maintenance",
                "--no-write-fetch-head",
                "--refmap=",
                if sync.is_some() {
                    "--prune"
                } else {
                    "--no-prune"
                },
                "--",
                remote,
                &refspec,
            ],
        )
    }

    fn push(&self, remote: &str) -> Result<String, String> {
        let branch = self.status()?.attached()?.to_owned();
        let oid = self.oid(&format!("refs/heads/{branch}"))?;
        let upstream = upstream_branch(self, &branch, remote)?;
        self.push_revision(remote, &upstream, &oid, None)
    }

    fn push_revision(
        &self,
        remote: &str,
        branch: &str,
        oid: &str,
        expected: Option<&git_remote::Remote>,
    ) -> Result<String, String> {
        let reference = format!("refs/heads/{branch}");
        self.validate_workspace_tree(&self.tree(oid)?, &BTreeMap::new())?;
        let refspec = format!("{oid}:{reference}");
        self.transport(
            remote,
            true,
            expected,
            &[
                "push",
                "--no-mirror",
                "--no-follow-tags",
                "--recurse-submodules=no",
                "--",
                remote,
                &refspec,
            ],
        )
    }

    fn check_transition(
        &self,
        source: Option<&str>,
        target: &str,
        allow_other_files: bool,
    ) -> Result<(), String> {
        let before = match source {
            Some(source) => self.tree(source)?,
            None => BTreeMap::new(),
        };
        let after = self.tree(target)?;
        self.validate_workspace_tree(&after, &before)?;
        let mut names = BTreeSet::new();
        for path in before.keys().chain(after.keys()) {
            if !names.insert(path) || before.get(path) == after.get(path) {
                continue;
            }
            validate_checkout_path(path)?;
            if !allow_other_files {
                validate_path(path)?;
            }
            self.validate_attrs(path)?;
            path_handle(&self.root, path)?;
            for entry in before.get(path).into_iter().chain(after.get(path)) {
                entry.regular()?;
            }
        }
        Ok(())
    }

    fn validate_workspace_tree(
        &self,
        tree: &BTreeMap<String, Entry>,
        before: &BTreeMap<String, Entry>,
    ) -> Result<(), String> {
        let workspace = tree
            .get(MANIFEST)
            .ok_or("A Git workspace requires workspace.yaml")?;
        workspace.regular()?;
        let folders = crate::workspace_git::parse(self.blob(&workspace.oid)?.as_bytes())?;
        let manifests: BTreeSet<_> = folders
            .iter()
            .map(|folder| format!("{folder}/collection.yaml"))
            .collect();
        if manifests.iter().any(|path| !tree.contains_key(path)) {
            return Err("Every declared Git workspace collection requires collection.yaml".into());
        }
        let mut seen_paths = BTreeMap::new();
        for (path, entry) in tree {
            validate_checkout_path(path)?;
            entry.regular()?;
            let collection = path.split_once('/').map(|(folder, _)| folder);
            if path != MANIFEST && is_yaml(path) {
                validate_path(path)?;
                if !collection.is_some_and(|folder| folders.iter().any(|name| name == folder)) {
                    return Err(format!(
                        "YAML path is outside the declared workspace collections: {path}"
                    ));
                }
                if manifests.contains(path) || before.get(path) != Some(entry) {
                    validate_yaml(path, self.blob(&entry.oid)?.as_bytes())?;
                }
            }
            for (index, _) in path.match_indices('/').chain([(path.len(), "")]) {
                let prefix = &path[..index];
                if seen_paths
                    .insert(prefix.to_lowercase(), prefix)
                    .is_some_and(|previous| previous != prefix)
                {
                    return Err(format!(
                        "Git workspace has paths that collide on Windows: {prefix}"
                    ));
                }
            }
        }
        Ok(())
    }

    fn local_branch(&self, branch: &str) -> Result<String, String> {
        let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
        validate_branch(&self.root, branch, self.cancel)?;
        let reference = format!("refs/heads/{branch}");
        let refs = self.command(REFS)?;
        if refs
            .lines()
            .filter_map(|line| line.split(' ').nth(1))
            .any(|other| other != reference && other.eq_ignore_ascii_case(&reference))
        {
            return Err("Branch names differ only by case".into());
        }
        Ok(branch.into())
    }
}

#[derive(Debug)]
struct Status {
    branch: String,
    head: Option<String>,
    upstream: Option<String>,
    tracking: Option<(usize, usize)>,
    changes: Vec<Change>,
}

impl Status {
    fn parse(output: &str) -> Result<Self, String> {
        let mut branch = None;
        let mut head = None;
        let mut upstream = None;
        let mut tracking = None;
        let mut changes = Vec::new();
        for record in output.split_terminator('\0') {
            if let Some(name) = record.strip_prefix("# branch.head ") {
                branch = Some(name.to_owned());
            } else if let Some(oid) = record.strip_prefix("# branch.oid ") {
                if valid_oid(oid) {
                    head = Some(oid.to_owned());
                }
            } else if let Some(reference) = record.strip_prefix("# branch.upstream ") {
                upstream = Some(reference.to_owned());
            } else if record == "# branch.ab +? -?" {
                continue;
            } else if let Some((ahead, behind)) = record
                .strip_prefix("# branch.ab +")
                .and_then(|counts| counts.split_once(" -"))
            {
                tracking = Some((
                    ahead.parse().map_err(|_| "Invalid Git ahead count")?,
                    behind.parse().map_err(|_| "Invalid Git behind count")?,
                ));
            } else if matches!(record.as_bytes().first(), Some(b'1' | b'u')) {
                let count = if record.starts_with('u') { 11 } else { 9 };
                let mut fields = record.splitn(count, ' ');
                let (kind, state) = (fields.next(), fields.next().unwrap_or_default());
                let path = fields.last().ok_or("Invalid Git status entry")?;
                let status = match (kind, state.as_bytes()) {
                    (Some("u"), _) => '!',
                    (_, [_, b'D']) => 'D',
                    (_, [b'A', _]) => 'A',
                    (_, [b'D', b'.']) => 'D',
                    (_, [_, _]) => 'M',
                    _ => return Err("Invalid Git status entry".into()),
                };
                changes.push(Change {
                    path: path.into(),
                    status,
                });
            } else if let Some(path) = record.strip_prefix("? ") {
                changes.push(Change {
                    path: path.into(),
                    status: '?',
                });
            }
        }
        Ok(Self {
            branch: branch.ok_or("Git did not report a branch")?,
            head,
            upstream,
            tracking,
            changes,
        })
    }

    fn attached(&self) -> Result<&str, String> {
        if self.branch.starts_with('(') {
            return Err("Switch to a local branch first".into());
        }
        Ok(&self.branch)
    }

    fn clean(&self) -> Result<(), String> {
        if !self.changes.is_empty() {
            return Err("Commit or discard working changes before switching revisions".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    mode: String,
    oid: String,
}

impl Entry {
    fn regular(&self) -> Result<(), String> {
        if !matches!(self.mode.as_str(), "100644" | "100755") {
            return Err("Git collection entries must be regular files".into());
        }
        Ok(())
    }
}

fn validate_checkout_path(path: &str) -> Result<(), String> {
    if path.len() > 1024
        || path.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
        || path.chars().any(char::is_control)
        || path.split('/').any(|part| {
            let stem = part
                .split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            part.is_empty()
                || matches!(
                    part.to_ascii_lowercase().as_str(),
                    "." | ".." | ".git" | ".env"
                )
                || part.ends_with(['.', ' '])
                || matches!(
                    stem.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                )
                || ["COM", "LPT"].iter().any(|prefix| {
                    matches!(
                        stem.strip_prefix(prefix),
                        Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
                    )
                })
        })
    {
        return Err("Git action requires a safe relative working path".into());
    }
    Ok(())
}

fn validate_path(path: &str) -> Result<(), String> {
    validate_checkout_path(path)?;
    if path != MANIFEST
        && (!path.contains('/')
            || !is_yaml(path)
            || path.split('/').any(|part| part.starts_with('.')))
    {
        return Err(
            "Git action requires workspace.yaml or a YAML file within a collection folder".into(),
        );
    }
    Ok(())
}

fn is_yaml(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("yaml"))
}

fn validate_yaml(path: &str, bytes: &[u8]) -> Result<(), String> {
    validate_path(path)?;
    if path == MANIFEST {
        crate::workspace_git::parse(bytes).map(drop)
    } else {
        let (_, relative) = path.split_once('/').ok_or("Missing collection folder")?;
        crate::collection::validate_yaml(relative, bytes)
    }
}

fn open_no_reparse(path: &Path) -> Result<fs::File, std::io::Error> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0220_0000);
    }
    options.open(path)
}

#[derive(Clone, PartialEq, Eq)]
struct WorkFile {
    identity: FileIdentity,
    text: String,
}

fn path_handle(root: &Path, path: &str) -> Result<Option<fs::File>, String> {
    validate_checkout_path(path)?;
    let mut current = root.to_owned();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        current.push(part);
        let handle = match open_no_reparse(&current) {
            Ok(handle) => handle,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("Could not open Git working path: {error}")),
        };
        file_identity(&handle)?;
        let metadata = handle.metadata().map_err(|error| error.to_string())?;
        if parts.peek().is_some() {
            if !metadata.is_dir() {
                return Err("Git working path requires ordinary directories".into());
            }
        } else {
            if !git::regular_file(&metadata) {
                return Err("Git working path requires a regular file".into());
            }
            return Ok(Some(handle));
        }
    }
    Err("Missing Git working path".into())
}

fn work_file(root: &Path, path: &str) -> Result<Option<WorkFile>, String> {
    validate_path(path)?;
    let Some(handle) = path_handle(root, path)? else {
        return Ok(None);
    };
    let identity = file_identity(&handle)?;
    if handle.metadata().map_err(|error| error.to_string())?.len() > YAML_LIMIT as u64 {
        return Err("Collection YAML exceeds its size limit".into());
    }
    let mut text = String::new();
    handle
        .take(YAML_LIMIT as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|error| format!("Could not read collection YAML: {error}"))?;
    if text.len() > YAML_LIMIT {
        return Err("Collection YAML exceeds its size limit".into());
    }
    Ok(Some(WorkFile { identity, text }))
}

fn validate_branch(root: &Path, branch: &str, cancel: &AtomicBool) -> Result<(), String> {
    if !valid_branch_name(branch) {
        return Err("Specify a valid Git branch name".into());
    }
    command_with_cancel(
        root,
        &["check-ref-format", &format!("refs/heads/{branch}")],
        Some(cancel),
    )?;
    Ok(())
}

fn valid_branch_name(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 256
        && !branch.starts_with('-')
        && !branch.eq_ignore_ascii_case("HEAD")
        && !branch.chars().any(char::is_control)
}

fn existing<'a>(folder: &str, cancel: &'a AtomicBool) -> Result<Repository<'a>, String> {
    check_cancel(cancel)?;
    let root = git::repository_root(folder)?;
    Repository::new(root, cancel, true)
}

pub struct WorkspaceStatus {
    pub recovery_pending: bool,
    pub branch: String,
    pub upstream: Option<String>,
    pub remote: Option<String>,
    pub tracking: Option<(usize, usize)>,
    pub changes: Vec<Change>,
    pub incoming: Vec<Change>,
    pub outgoing: Vec<Change>,
    pub repository: Option<String>,
    pub ssh_identity: Option<String>,
    pub account: Option<String>,
    pub comparison_error: Option<String>,
    pub merging: bool,
    pub recent: Result<String, String>,
}

fn workspace_remote(repo: &Repository<'_>, status: &Status) -> Result<Option<String>, String> {
    let configured_remotes = repo.command(&["remote"])?;
    let remotes: Vec<_> = configured_remotes
        .lines()
        .filter(|name| valid_remote_name(name) && name.len() <= 128)
        .collect();
    if remotes.is_empty() {
        return Ok(None);
    }
    if let [remote] = remotes.as_slice() {
        return Ok(Some((*remote).into()));
    }
    let upstream = repo.command(&[
        "config",
        "--default",
        "",
        "--get",
        &format!("branch.{}.remote", status.branch),
    ])?;
    let upstream = upstream.trim();
    Ok(remotes
        .contains(&upstream)
        .then(|| upstream.to_owned())
        .or_else(|| remotes.contains(&"origin").then(|| "origin".into())))
}

fn upstream_branch(repo: &Repository<'_>, branch: &str, remote: &str) -> Result<String, String> {
    let configured_branch = repo
        .command(&["config", "--get", &format!("branch.{branch}.merge")])
        .ok();
    let configured_remote = repo
        .command(&["config", "--get", &format!("branch.{branch}.remote")])
        .ok();
    check_cancel(repo.cancel)?;
    let upstream = match (configured_branch, configured_remote) {
        (Some(reference), Some(selected)) if selected.trim() == remote => reference
            .trim()
            .strip_prefix("refs/heads/")
            .ok_or("Unsupported upstream branch")?
            .to_owned(),
        _ => branch.into(),
    };
    validate_branch(&repo.root, &upstream, repo.cancel)?;
    Ok(upstream)
}

struct BranchComparison {
    ours: Option<String>,
    theirs: Option<String>,
    base: Option<String>,
}

impl BranchComparison {
    fn read(repo: &Repository<'_>, status: &Status, remote: &str) -> Result<Self, String> {
        let ours = status.head.clone();
        let upstream = upstream_branch(repo, status.attached()?, remote)?;
        let theirs = repo.optional_oid(&format!("refs/remotes/{remote}/{upstream}"))?;
        let base = match (&ours, &theirs) {
            (Some(ours), Some(theirs)) if ours == theirs => Some(ours.clone()),
            (Some(ours), Some(theirs)) => repo.merge_base(ours, theirs)?,
            _ => None,
        };
        Ok(Self { ours, theirs, base })
    }

    fn tip(&self, side: RevisionSide) -> Option<&str> {
        match side {
            RevisionSide::Incoming => self.theirs.as_deref(),
            RevisionSide::Outgoing => self.ours.as_deref(),
        }
    }
}

#[derive(Clone, Copy)]
pub enum RevisionSide {
    Incoming,
    Outgoing,
}

fn revision_tree(
    repo: &Repository<'_>,
    revision: Option<&str>,
) -> Result<(BTreeMap<String, Entry>, BTreeSet<String>), String> {
    let Some(revision) = revision else {
        return Ok((BTreeMap::new(), BTreeSet::new()));
    };
    let tree = repo.tree(revision)?;
    let manifest = tree
        .get(MANIFEST)
        .ok_or("Git revision has no workspace.yaml")?;
    manifest.regular()?;
    let folders = crate::workspace_git::parse(repo.blob(&manifest.oid)?.as_bytes())?;
    Ok((tree, folders.into_iter().collect()))
}

fn revision_changes(
    repo: &Repository<'_>,
    comparison: &BranchComparison,
    side: RevisionSide,
) -> Result<Vec<Change>, String> {
    let tip = comparison.tip(side);
    if tip.is_none() || tip == comparison.base.as_deref() {
        return Ok(Vec::new());
    }
    let (base, base_folders) = revision_tree(repo, comparison.base.as_deref())?;
    let (tip, tip_folders) = revision_tree(repo, tip)?;
    let paths: BTreeSet<_> = base.keys().chain(tip.keys()).collect();
    Ok(paths
        .into_iter()
        .filter(|path| managed_path(path, &base_folders) || managed_path(path, &tip_folders))
        .filter_map(|path| {
            let status = match (base.get(path), tip.get(path)) {
                (None, Some(_)) => 'A',
                (Some(_), None) => 'D',
                (before, after) if before != after => 'M',
                _ => return None,
            };
            Some(Change {
                path: path.clone(),
                status,
            })
        })
        .collect())
}

pub fn revision_diff(
    folder: &str,
    path: &str,
    side: RevisionSide,
    cancel: &AtomicBool,
) -> Result<(String, String), String> {
    validate_path(path)?;
    let repo = existing(folder, cancel)?;
    let status = repo.status()?;
    let remote = workspace_remote(&repo, &status)?.ok_or("No Git remote is configured")?;
    let comparison = BranchComparison::read(&repo, &status, &remote)?;
    let tip = comparison.tip(side).ok_or("Git revision is unavailable")?;
    let read = |revision| {
        let (tree, folders) = revision_tree(&repo, revision)?;
        if let Some(entry) = tree.get(path).filter(|_| managed_path(path, &folders)) {
            entry.regular()?;
            return repo.blob(&entry.oid);
        }
        Ok(String::new())
    };
    Ok((read(comparison.base.as_deref())?, read(Some(tip))?))
}

pub fn workspace_status(folder: &str, cancel: &AtomicBool) -> Result<WorkspaceStatus, String> {
    let repo = existing(folder, cancel)?;
    let args: Vec<_> = STATUS
        .iter()
        .map(|&arg| {
            if arg == "--no-ahead-behind" {
                "--ahead-behind"
            } else {
                arg
            }
        })
        .collect();
    let status = Status::parse(&repo.command(&args)?)?;
    require_workspace(&repo, &status)?;
    let (remote, mut comparison_error) = match workspace_remote(&repo, &status) {
        Ok(remote) => (remote, None),
        Err(error) => (None, Some(error)),
    };
    let mut incoming = Vec::new();
    let mut outgoing = Vec::new();
    let mut tracking = status.tracking.filter(|_| {
        remote
            .as_ref()
            .zip(status.upstream.as_ref())
            .is_some_and(|(remote, upstream)| {
                upstream
                    .strip_prefix(remote.as_str())
                    .is_some_and(|branch| branch.starts_with('/'))
            })
    });
    if let Some(remote) = &remote
        && status.attached().is_ok()
        && tracking != Some((0, 0))
    {
        let compare = || -> Result<_, String> {
            let comparison = BranchComparison::read(&repo, &status, remote)?;
            let tracking = match (tracking, &comparison.ours, &comparison.theirs) {
                (None, Some(ours), Some(theirs)) if ours == theirs => Some((0, 0)),
                (None, Some(ours), Some(theirs)) => {
                    let counts = repo.command(&[
                        "rev-list",
                        "--left-right",
                        "--count",
                        &format!("{ours}...{theirs}"),
                    ])?;
                    let (ahead, behind) = counts
                        .trim()
                        .split_once('\t')
                        .ok_or("Invalid Git tracking counts")?;
                    Some((
                        ahead.parse().map_err(|_| "Invalid Git ahead count")?,
                        behind.parse().map_err(|_| "Invalid Git behind count")?,
                    ))
                }
                _ => tracking,
            };
            Ok((
                tracking,
                revision_changes(&repo, &comparison, RevisionSide::Incoming)?,
                revision_changes(&repo, &comparison, RevisionSide::Outgoing)?,
            ))
        };
        match compare() {
            Ok((counts, incoming_changes, outgoing_changes)) => {
                tracking = counts;
                incoming = incoming_changes;
                outgoing = outgoing_changes;
            }
            Err(error) => comparison_error = Some(error),
        }
    }
    let destination = remote
        .as_ref()
        .and_then(|name| repo.remote_url(name, false).ok())
        .and_then(|url| {
            git_remote::capture(&url)
                .ok()
                .map(|destination| (url, destination))
        });
    let repository = destination
        .as_ref()
        .map(|(_, destination)| destination.label());
    let ssh_identity = match (&destination, remote.as_deref()) {
        (Some((_, dest)), Some(name)) if dest.ssh() => repo.ssh_identity(name)?,
        _ => None,
    };
    let account = destination
        .and_then(|(url, _)| hosted_account_key(&url).ok())
        .and_then(|key| repo.command(&["config", "--local", "--get", &key]).ok())
        .map(|account| account.trim_end_matches(['\r', '\n']).to_owned())
        .filter(|account| login::valid_account(account));
    let merging = repo.optional_oid("MERGE_HEAD")?.is_some();
    let recent = match status.head.as_deref() {
        Some(head) => repo.command(&["log", "-1", "--format=%h %as %s", head, "--"]),
        None => Ok(String::new()),
    };
    check_cancel(cancel)?;
    let changes = workspace_changes(&repo, &status)?;
    let branch = match status.branch.as_str() {
        "(detached)" => "HEAD detached".into(),
        name if name.chars().any(char::is_control) || name.len() > 256 => {
            "[Unsupported branch name]".into()
        }
        name if status.head.is_none() => format!("{name} (no commits)"),
        _ => status.branch,
    };
    Ok(WorkspaceStatus {
        recovery_pending: journal_exists(&journal_path(&repo.root)?)?,
        branch,
        upstream: status.upstream,
        remote,
        tracking,
        changes,
        incoming,
        outgoing,
        repository,
        ssh_identity,
        account,
        comparison_error,
        merging,
        recent,
    })
}

fn workspace_folders(repo: &Repository<'_>, status: &Status) -> Result<BTreeSet<String>, String> {
    let mut folders = BTreeSet::new();
    let working = work_file(&repo.root, MANIFEST)?;
    if let Some(file) = &working
        && !status.changes.iter().any(|c| c.path == MANIFEST)
    {
        return Ok(crate::workspace_git::parse(file.text.as_bytes())?
            .into_iter()
            .collect());
    }
    for revision in [status.head.clone(), repo.optional_oid("MERGE_HEAD")?]
        .into_iter()
        .flatten()
    {
        if let Some(entry) = repo.tree_paths(&revision, &[MANIFEST])?.get(MANIFEST) {
            entry.regular()?;
            folders.extend(crate::workspace_git::parse(
                repo.blob(&entry.oid)?.as_bytes(),
            )?);
        }
    }
    if let Some(manifest) = working {
        // Review remains available when the working manifest needs conflict resolution or repair.
        if let Ok(working_folders) = crate::workspace_git::parse(manifest.text.as_bytes()) {
            folders.extend(working_folders);
        }
    }
    Ok(folders)
}

fn managed_path(path: &str, folders: &BTreeSet<String>) -> bool {
    validate_path(path).is_ok()
        && (path == MANIFEST
            || path
                .split_once('/')
                .is_some_and(|(folder, _)| folders.contains(folder)))
}

fn workspace_changes(repo: &Repository<'_>, status: &Status) -> Result<Vec<Change>, String> {
    let folders = workspace_folders(repo, status)?;
    Ok(status
        .changes
        .iter()
        .filter(|change| managed_path(&change.path, &folders))
        .cloned()
        .collect())
}

pub fn changes(folder: &str, cancel: &AtomicBool) -> Result<Vec<Change>, String> {
    let repo = existing(folder, cancel)?;
    workspace_changes(&repo, &repo.status()?)
}

#[cfg(test)]
pub fn diff(folder: &str, path: &str, cancel: &AtomicBool) -> Result<(String, String), String> {
    let (before, after, _, _) = reviewed_diff(folder, path, cancel)?;
    Ok((before, after))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileReview {
    directory: FileIdentity,
    path: String,
    branch: String,
    head: Option<String>,
    merge: Option<String>,
    index: [Option<Entry>; 4],
    working: Option<(FileIdentity, [u8; 32])>,
}

impl FileReview {
    fn read(repo: &Repository<'_>, path: &str) -> Result<(Self, Option<WorkFile>), String> {
        validate_path(path)?;
        let status = repo.status()?;
        if path != MANIFEST && !managed_path(path, &workspace_folders(repo, &status)?) {
            return Err(
                "The reviewed YAML path is outside the declared workspace collections".into(),
            );
        }
        let mut index = repo.index()?;
        let merge = repo.optional_oid("MERGE_HEAD")?;
        let working = work_file(&repo.root, path)?;
        let review = Self {
            directory: repo.identity,
            path: path.into(),
            branch: status.branch,
            head: status.head,
            merge,
            index: std::array::from_fn(|stage| index.remove(&(path.into(), stage as u8))),
            working: working
                .as_ref()
                .map(|file| (file.identity, Sha256::digest(file.text.as_bytes()).into())),
        };
        Ok((review, working))
    }

    fn verify(&self, repo: &Repository<'_>, path: &str) -> Result<(), String> {
        if self.path != path || Self::read(repo, path)?.0 != *self {
            return Err("The collection file or Git review state changed. Reopen its diff.".into());
        }
        Ok(())
    }

    fn conflict(&self) -> bool {
        self.index[1..].iter().any(Option::is_some)
    }
}

pub const CONFLICT_BATCH_LIMIT: usize = 50;

#[derive(Clone, Debug)]
pub struct ConflictBatch {
    files: Vec<(FileReview, ConflictPreview)>,
}

#[derive(Clone, Debug)]
pub struct ConflictPreview {
    pub summary: String,
    pub mine: String,
    pub team: String,
}

impl ConflictBatch {
    pub fn entries(&self) -> impl ExactSizeIterator<Item = (&str, &ConflictPreview)> {
        self.files
            .iter()
            .map(|(review, preview)| (review.path.as_str(), preview))
    }
}

fn conflict_content(
    repo: &Repository<'_>,
    review: &FileReview,
    team: bool,
) -> Result<String, String> {
    match review.index[if team { 3 } else { 2 }].as_ref() {
        Some(entry) => {
            entry.regular()?;
            let content = repo.blob(&entry.oid)?;
            if content.is_empty() {
                return Err(format!("A version of {} is empty YAML", review.path));
            }
            Ok(content)
        }
        None => Ok(String::new()),
    }
}

fn conflict_version(text: &str, other: &str, request: Option<&crate::model::Request>) -> String {
    if text.is_empty() {
        return "Delete this file".into();
    }
    let Some(request) = request else {
        return if other.is_empty() {
            "Keep this file"
        } else {
            "Keep these file details"
        }
        .into();
    };
    if git::validate_public_request(request).is_err() {
        return "Request details hidden".into();
    }
    let method = match request.method.as_str() {
        "GET" | "QUERY" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS" | "TRACE"
        | "CONNECT" => &request.method,
        _ => return "Keep this request".into(),
    };
    let Ok(url) = url::Url::parse(&request.url) else {
        return format!("{method} · Request URL");
    };
    if !matches!(url.scheme(), "http" | "https" | "ws" | "wss") {
        return format!("{method} · Request URL");
    }
    // Show short literal routes; identifiers and credential-shaped paths stay hidden.
    let path = url.path();
    let safe_path = path.len() <= 80
        && path.split('/').all(|segment| {
            let version = segment.strip_prefix('v').is_some_and(|digits| {
                (1..=2).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
            });
            version
                || (segment.len() <= 18
                    && segment
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
                    && ![
                        "auth",
                        "credential",
                        "key",
                        "login",
                        "pass",
                        "secret",
                        "session",
                        "sign",
                        "token",
                    ]
                    .iter()
                    .any(|marker| segment.contains(marker)))
        });
    let route = if safe_path { path } else { "/…" };
    format!("{method} {}{route}", url.origin().ascii_serialization())
}

pub fn review_conflicts(folder: &str, cancel: &AtomicBool) -> Result<ConflictBatch, String> {
    let repo = existing(folder, cancel)?;
    let status = repo.status()?;
    let merge = repo
        .optional_oid("MERGE_HEAD")?
        .ok_or("There is no merge to review")?;
    let changes = workspace_changes(&repo, &status)?;
    let mut paths: Vec<_> = changes
        .iter()
        .filter(|c| c.status == '!')
        .map(|c| &c.path)
        .collect();
    paths.sort_unstable_by(|a, b| (a.as_str() == MANIFEST, a).cmp(&(b.as_str() == MANIFEST, b)));
    if !(1..=CONFLICT_BATCH_LIMIT).contains(&paths.len()) {
        return Err(format!(
            "Workspace review supports up to {CONFLICT_BATCH_LIMIT} conflicts. Use Advanced to review individual files."
        ));
    }
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let (review, _) = FileReview::read(&repo, path)?;
        if !review.conflict()
            || review.branch != status.branch
            || review.head != status.head
            || review.merge.as_ref() != Some(&merge)
        {
            return Err("The branch or merge changed during conflict review".into());
        }
        let mine = conflict_content(&repo, &review, false)?;
        let team = conflict_content(&repo, &review, true)?;
        let diff = crate::api_diff::Diff::new(path, mine, team, None, true);
        let preview = ConflictPreview {
            summary: diff.summary(),
            mine: conflict_version(&diff.before, &diff.after, diff.before_request.as_ref()),
            team: conflict_version(&diff.after, &diff.before, diff.after_request.as_ref()),
        };
        files.push((review, preview));
    }
    Ok(ConflictBatch { files })
}

pub fn reviewed_diff(
    folder: &str,
    path: &str,
    cancel: &AtomicBool,
) -> Result<(String, String, Option<String>, FileReview), String> {
    validate_path(path)?;
    let repo = existing(folder, cancel)?;
    let get = |entry: Option<&Entry>| -> Result<String, String> {
        if let Some(entry) = entry {
            entry.regular()?;
            return repo.blob(&entry.oid);
        }
        Ok(String::new())
    };
    let (review, working) = FileReview::read(&repo, path)?;
    if review.conflict() {
        let before = get(review.index[2].as_ref())?;
        let after = get(review.index[3].as_ref())?;
        let base = get(review.index[1].as_ref())?;
        return Ok((before, after, Some(base), review));
    }
    let tree = review
        .head
        .as_deref()
        .map(|head| repo.tree_paths(head, &[path]))
        .transpose()?
        .unwrap_or_default();
    let before = get(tree.get(path))?;
    let mut after = match working {
        Some(file) => file.text,
        None => String::new(),
    };
    if after == before {
        after = get(review.index[0].as_ref())?;
    }
    Ok((before, after, None, review))
}
fn command_with_cancel(
    root: &Path,
    args: &[&str],
    cancel: Option<&AtomicBool>,
) -> Result<String, String> {
    execute_git_recorded(root, args, cancel, OUTPUT_LIMIT, None, None, &[], None)
}
fn absolute_directory(folder: &str) -> Result<PathBuf, String> {
    let path = Path::new(folder.trim());
    if !path.is_absolute() {
        return Err("Specify an absolute path to an existing directory".into());
    }
    let root = path
        .canonicalize()
        .map_err(|_| "Could not open the Git destination")?;
    if !root.is_dir() {
        return Err("The Git destination must be a directory".into());
    }
    Ok(root)
}

fn disable_status_filters(root: &Path, cancel: &AtomicBool) -> Result<Vec<String>, String> {
    let keys = command_with_cancel(
        root,
        &["config", "--null", "--name-only", "--list"],
        Some(cancel),
    )?;
    let drivers = keys
        .split_terminator('\0')
        .filter_map(|key| {
            let (driver, field) = key.strip_prefix("filter.")?.rsplit_once('.')?;
            matches!(field, "process" | "clean" | "smudge" | "required").then_some(driver)
        })
        .collect::<std::collections::BTreeSet<_>>();
    if drivers.len() > 64 {
        return Err("Too many Git filter drivers to review this worktree".into());
    }
    let mut config = vec!["core.autocrlf=false".into()];
    for driver in drivers {
        config.extend(
            ["process=", "clean=", "smudge=", "required=false"]
                .map(|setting| format!("filter.{driver}.{setting}")),
        );
    }
    Ok(config)
}

fn valid_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn journal_path(root: &Path) -> Result<PathBuf, String> {
    let parent = root
        .parent()
        .ok_or("The Git destination must have a parent directory")?;
    let name = root
        .file_name()
        .ok_or("The Git destination needs a directory name")?;
    let mut filename = std::ffi::OsString::from(".");
    filename.push(name);
    filename.push(".insomnium-git-transition.yaml");
    Ok(parent.join(filename))
}

fn journal_exists(path: &Path) -> Result<bool, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(format!(
                "Could not inspect the Git transition journal: {error}"
            ));
        }
    };
    if !git::regular_file(&metadata) || metadata.len() > JOURNAL_LIMIT {
        return Err("Unexpected Git transition journal file".into());
    }
    Ok(true)
}

fn journal_file(path: &Path) -> Result<fs::File, String> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = options
        .open(path)
        .map_err(|error| format!("Could not open the Git transition journal: {error}"))?;
    if !git::regular_file(&file.metadata().map_err(|error| error.to_string())?) {
        return Err("Git transition journal changed during review".into());
    }
    Ok(file)
}

fn lock_journal(file: &fs::File) -> Result<(), String> {
    file.try_lock()
        .map_err(|_| "The Git transition journal is in use or could not be locked".into())
}

fn journal_bytes(file: &fs::File) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    file.take(JOURNAL_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Could not read the Git transition journal: {error}"))?;
    if bytes.len() as u64 > JOURNAL_LIMIT {
        return Err("Git transition journal exceeds its size limit".into());
    }
    Ok(bytes)
}

pub(crate) fn directory_identity(root: &Path) -> Result<FileIdentity, String> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.custom_flags(0x0220_0000);
    }
    let directory = options
        .open(root)
        .map_err(|_| "Could not open the Git working directory")?;
    let metadata = directory
        .metadata()
        .map_err(|_| "Could not inspect the Git working directory")?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err("The Git working directory was replaced".into());
    }
    file_identity(&directory)
}

fn remove_journal(path: &Path, file: &fs::File) -> Result<(), String> {
    let current = journal_file(path)?;
    if file_identity(&current)? != file_identity(file)? {
        return Err("The Git transition journal was replaced".into());
    }
    fs::remove_file(path).map_err(|error| error.to_string())
}

fn valid_remote_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

fn execute_git_recorded(
    root: &Path,
    args: &[&str],
    cancel: Option<&AtomicBool>,
    limit: usize,
    index: Option<&Path>,
    input: Option<&[u8]>,
    config: &[String],
    started: Option<&Cell<bool>>,
) -> Result<String, String> {
    let bytes = execute_git_bytes(root, args, cancel, limit, index, input, config, started)?;
    String::from_utf8(bytes).map_err(|_| "Git returned non-UTF-8 output".into())
}

fn execute_git_bytes(
    root: &Path,
    args: &[&str],
    cancel: Option<&AtomicBool>,
    limit: usize,
    index: Option<&Path>,
    input: Option<&[u8]>,
    config: &[String],
    started: Option<&Cell<bool>>,
) -> Result<Vec<u8>, String> {
    if let Some(cancel) = cancel {
        check_cancel(cancel)?;
    }
    let hooks = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut output =
        tempfile::tempfile().map_err(|error| format!("Could not stage Git output: {error}"))?;
    let mut diagnostics = tempfile::tempfile().map_err(|_| "Cannot capture Git diagnostics")?;
    let mut command = git::git_at(root);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let stdin = if let Some(bytes) = input {
        let mut file = tempfile::tempfile().map_err(|_| "Could not reserve Git input")?;
        for chunk in bytes.chunks(128 * 1024) {
            if let Some(cancel) = cancel {
                check_cancel(cancel)?;
            }
            file.write_all(chunk)
                .map_err(|_| "Could not stage the reviewed Git input")?;
        }
        file.rewind()
            .map_err(|_| "Could not rewind the reviewed Git input")?;
        Stdio::from(file)
    } else {
        Stdio::null()
    };
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GCM_INTERACTIVE", "Never")
        .env("GIT_ASKPASS", "")
        .stdin(stdin)
        .stderr(
            diagnostics
                .try_clone()
                .map_err(|_| "Cannot capture Git diagnostics")?,
        )
        .stdout(
            output
                .try_clone()
                .map_err(|error| format!("Could not capture Git output: {error}"))?,
        )
        .args([
            "--no-optional-locks",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.protectNTFS=true",
            "-c",
            &format!("core.hooksPath={hooks}"),
            "-c",
            "core.pager=cat",
            "-c",
            "credential.interactive=false",
            "-c",
            "core.askPass=",
            "-c",
            "http.lowSpeedLimit=1",
            "-c",
            "http.lowSpeedTime=30",
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.file.allow=always",
            "-c",
            "protocol.https.allow=always",
        ]);
    for setting in config {
        command.args(["-c", setting]);
    }
    command.args(args);
    #[cfg(windows)]
    let (mut child, job) = windows_job::spawn(command)?;
    #[cfg(not(windows))]
    let mut child = command
        .spawn()
        .map_err(|error| format!("Could not run Git: {error}"))?;
    if let Some(started) = started {
        started.set(true);
    }
    let started = Instant::now();
    let result = loop {
        if cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
            break Err("Git action canceled".into());
        }
        if started.elapsed() >= COMMAND_LIMIT {
            break Err("Git command timed out".into());
        }
        if diagnostics.metadata().map(|m| m.len()).unwrap_or(u64::MAX) > 1024 * 1024 {
            break Err("Git diagnostics exceeded the size limit".into());
        }
        match output.metadata() {
            Ok(metadata) if metadata.len() > limit as u64 => {
                break Err("Git output exceeds the review limit".into());
            }
            Ok(_) => {}
            Err(error) => break Err(format!("Could not inspect Git output: {error}")),
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                #[cfg(windows)]
                {
                    use std::os::windows::io::AsRawHandle;
                    use windows::Win32::{
                        Foundation::{HANDLE, WAIT_FAILED},
                        System::Threading::WaitForSingleObject,
                    };
                    if unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), 25) }
                        == WAIT_FAILED
                    {
                        break Err(format!(
                            "Could not wait for Git: {}",
                            std::io::Error::last_os_error()
                        ));
                    }
                }
                #[cfg(not(windows))]
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => break Err(format!("Could not wait for Git: {error}")),
        }
    };
    #[cfg(windows)]
    drop(job);
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let status = result?;
    if !status.success() && !(args[0] == "merge-base" && status.code() == Some(1)) {
        diagnostics
            .rewind()
            .map_err(|_| "Cannot rewind Git diagnostics")?;
        let mut bytes = Vec::new();
        diagnostics
            .take(16384)
            .read_to_end(&mut bytes)
            .map_err(|_| "Cannot read Git diagnostics")?;
        // Raw stderr can include credentials and remote-controlled text.
        let detail = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
        let hint = if detail.contains("permission denied")
            || detail.contains("authentication failed")
            || detail.contains("could not read username")
        {
            "Authentication failed. Check the SSH agent, selected key or Git credentials and repository access."
        } else if detail.contains("host key verification failed") {
            "SSH host key not trusted. Verify the host fingerprint in Windows OpenSSH before retrying."
        } else if detail.contains("could not resolve")
            || detail.contains("failed to connect")
            || detail.contains("connection timed out")
            || detail.contains("connection refused")
        {
            "Offline. Check the remote address, network and VPN, then fetch again."
        } else if detail.contains("does not appear to be a git repository") {
            "Offline. Verify that the remote folder exists and contains a Git repository."
        } else if detail.contains("not a git repository") {
            "Not a Git repository. Initialize Git or open a repository."
        } else if detail.contains("repository not found") {
            "Repository not found. Verify the URL and account permissions."
        } else if detail.contains("non-fast-forward") || detail.contains("fetch first") {
            "Remote changes detected. Fetch and review incoming commits before pushing."
        } else {
            "Review Git status or configuration."
        };
        return Err(format!("Git {} failed. {hint}", args[0]));
    }
    output
        .rewind()
        .map_err(|error| format!("Could not rewind Git output: {error}"))?;
    let mut bytes = Vec::new();
    output
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Could not read Git output: {error}"))?;
    if bytes.len() > limit {
        return Err("Git output exceeds the review limit".into());
    }
    Ok(bytes)
}

#[cfg(windows)]
mod windows_job {
    use std::{
        mem::{size_of, zeroed},
        os::windows::{io::AsRawHandle, process::CommandExt},
        process::{Child, Command},
    };

    use windows::{
        Win32::{
            Foundation::{CloseHandle, HANDLE},
            System::{
                Diagnostics::ToolHelp::{
                    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                    Thread32Next,
                },
                JobObjects::{
                    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                    SetInformationJobObject,
                },
                Threading::{
                    CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread,
                    THREAD_SUSPEND_RESUME,
                },
            },
        },
        core::PCWSTR,
    };

    pub(super) struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    pub(super) fn spawn(mut command: Command) -> Result<(Child, Handle), String> {
        let job = unsafe {
            let job = Handle(
                CreateJobObjectW(None, PCWSTR::null())
                    .map_err(|error| format!("Could not create a Git process job: {error}"))?,
            );
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .map_err(|error| format!("Could not configure the Git process job: {error}"))?;
            job
        };
        let mut child = command
            .creation_flags((CREATE_SUSPENDED | CREATE_NO_WINDOW).0)
            .spawn()
            .map_err(|error| format!("Could not run Git: {error}"))?;
        let result = unsafe {
            AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle()))
                .map_err(|error| format!("Could not contain the Git process: {error}"))
        }
        .and_then(|()| resume(child.id()));
        if let Err(error) = result {
            drop(job);
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok((child, job))
    }

    fn resume(process: u32) -> Result<(), String> {
        unsafe {
            let snapshot = Handle(
                CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)
                    .map_err(|error| format!("Could not find the Git process thread: {error}"))?,
            );
            let mut thread = THREADENTRY32 {
                dwSize: size_of::<THREADENTRY32>() as u32,
                ..zeroed()
            };
            let mut entry = Thread32First(snapshot.0, &mut thread);
            while entry.is_ok() {
                if thread.th32OwnerProcessID == process {
                    let handle = Handle(
                        OpenThread(THREAD_SUSPEND_RESUME, false, thread.th32ThreadID).map_err(
                            |error| format!("Could not open the Git process thread: {error}"),
                        )?,
                    );
                    if ResumeThread(handle.0) == 1 {
                        return Ok(());
                    }
                    return Err("Could not resume the contained Git process".into());
                }
                thread.dwSize = size_of::<THREADENTRY32>() as u32;
                entry = Thread32Next(snapshot.0, &mut thread);
            }
        }
        Err("Could not find the suspended Git process thread".into())
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Git action canceled".into());
    }
    Ok(())
}

#[cfg(test)]
pub fn conflict_base(
    folder: &str,
    path: &str,
    cancel: &AtomicBool,
) -> Result<Option<String>, String> {
    validate_path(path)?;
    let repo = existing(folder, cancel)?;
    repo.index()?
        .get(&(path.into(), 1))
        .map(|entry| {
            entry.regular()?;
            repo.blob(&entry.oid)
        })
        .transpose()
}

pub fn merge_in_progress(folder: &str, cancel: &AtomicBool) -> Result<bool, String> {
    Ok(existing(folder, cancel)?
        .optional_oid("MERGE_HEAD")?
        .is_some())
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Journal {
    version: u32,
    directory: FileIdentity,
    operation: String,
    remote: bool,
    before: Option<[u8; 32]>,
}

#[derive(PartialEq, Eq)]
struct RecoveryReview {
    path: PathBuf,
    identity: FileIdentity,
    bytes: Vec<u8>,
    current: Option<[u8; 32]>,
}

static REVIEW: Mutex<Option<RecoveryReview>> = Mutex::new(None);

fn snapshot(repo: &Repository<'_>) -> Result<[u8; 32], String> {
    let mut digest = Sha256::new();
    let status = repo.command(STATUS)?;
    for output in [
        repo.command(REFS)?,
        repo.command(&["ls-files", "--stage", "-z"])?,
        status.clone(),
    ] {
        digest.update((output.len() as u64).to_le_bytes());
        digest.update(output.as_bytes());
    }
    if let Some(merge) = repo.optional_oid("MERGE_HEAD")? {
        digest.update(merge.as_bytes());
    }
    for change in Status::parse(&status)?.changes {
        check_cancel(repo.cancel)?;
        if validate_path(&change.path).is_ok() {
            if let Some(file) = work_file(&repo.root, &change.path)? {
                digest.update(file.identity.bytes());
                digest.update(Sha256::digest(file.text.as_bytes()));
            }
        }
    }
    Ok(digest.finalize().into())
}

fn begin_transition(
    repo: &Repository<'_>,
    action: &Action,
    before: Option<[u8; 32]>,
) -> Result<(PathBuf, fs::File), String> {
    let path = journal_path(&repo.root)?;
    let record = Journal {
        version: 1,
        directory: repo.identity,
        operation: action.label().into(),
        remote: action.might_contact_remote(),
        before,
    };
    let mut staged =
        tempfile::NamedTempFile::new_in(path.parent().ok_or("Missing journal parent")?)
            .map_err(|error| format!("Could not stage Git journal: {error}"))?;
    serde_yaml_ng::to_writer(&mut staged, &record).map_err(|error| error.to_string())?;
    staged
        .as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    lock_journal(staged.as_file())?;
    let file = staged
        .persist_noclobber(&path)
        .map_err(|error| format!("Could not publish Git transition journal: {}", error.error))?;
    file.sync_all().map_err(|error| error.to_string())?;
    Ok((path, file))
}

pub fn recovery(folder: &str, acknowledge: bool, cancel: &AtomicBool) -> Result<String, String> {
    check_cancel(cancel)?;
    let root = absolute_directory(folder)?;
    let path = journal_path(&root)?;
    let mut review = REVIEW
        .lock()
        .map_err(|_| "Git recovery review is unavailable")?;
    if !acknowledge {
        *review = None;
    }
    if !journal_exists(&path)? {
        return Ok("No interrupted Git transition".into());
    }
    let file = journal_file(&path)?;
    lock_journal(&file)?;
    let bytes = journal_bytes(&file)?;
    let journal: Journal =
        serde_yaml_ng::from_slice(&bytes).map_err(|_| "Invalid workspace Git journal")?;
    if journal.version != 1 || journal.directory != directory_identity(&root)? {
        return Err("The Git journal does not match this workspace directory".into());
    }
    let current = existing(folder, cancel)
        .ok()
        .as_ref()
        .map(snapshot)
        .transpose()?;
    let recovery = RecoveryReview {
        path: path.clone(),
        identity: file_identity(&file)?,
        bytes,
        current,
    };
    check_cancel(cancel)?;
    if acknowledge {
        if review.take().as_ref() != Some(&recovery) {
            return Err("Preview the current Git recovery record before acknowledging it".into());
        }
        remove_journal(&path, &file)?;
        return Ok("Git transition acknowledged. The repository was left as-is.".into());
    }
    *review = Some(recovery);
    let state = if journal.before.is_none() {
        "No pre-operation snapshot is available."
    } else if journal.before == current {
        "Repository snapshot matches the original."
    } else {
        "Repository snapshot differs from the original."
    };
    let remote = if journal.operation == "Clone" {
        "\nClone does not publish changes. Check for missing files and staged deletions."
    } else if journal.remote {
        "\nThe remote outcome may be unknown."
    } else {
        ""
    };
    Ok(format!(
        "Interrupted {} operation.\n{state}{remote}\nReview the working files and Git status before acknowledging.",
        journal.operation.escape_default()
    ))
}

fn valid_message(message: &str) -> Result<(), String> {
    if message.trim().is_empty() || message.len() > 4096 || message.contains('\0') {
        return Err("Enter a Git commit message of up to 4 KiB".into());
    }
    Ok(())
}

fn require_workspace(repo: &Repository<'_>, status: &Status) -> Result<(), String> {
    if work_file(&repo.root, MANIFEST)?.is_none()
        && status
            .head
            .as_deref()
            .map(|head| repo.tree_paths(head, &[MANIFEST]))
            .transpose()?
            .is_none_or(|tree| !tree.contains_key(MANIFEST))
    {
        return Err("Select a Git workspace containing workspace.yaml".into());
    }
    Ok(())
}

fn require_empty(root: &Path) -> Result<(), String> {
    if fs::read_dir(root)
        .map_err(|error| error.to_string())?
        .next()
        .is_some()
    {
        return Err("The Git clone destination must be empty".into());
    }
    Ok(())
}

fn commit(
    repo: &Repository<'_>,
    status: &Status,
    message: &str,
    paths: &[String],
    amend: bool,
) -> Result<(String, String), String> {
    valid_message(message)?;
    let branch = status.attached()?;
    repo.no_operation()?;
    let head = status.head.as_deref();
    if amend && head.is_none() {
        return Err("Create a commit before amending it".into());
    }
    let folders = workspace_folders(repo, status)?;
    let before_entries = head
        .map(|head| repo.tree(head))
        .transpose()?
        .unwrap_or_default();
    let selected: BTreeSet<_> = if paths.is_empty() {
        status
            .changes
            .iter()
            .filter(|change| managed_path(&change.path, &folders))
            .map(|change| change.path.as_str())
            .collect()
    } else {
        paths.iter().map(String::as_str).collect()
    };
    if selected.is_empty() && !amend {
        return Err("There are no workspace changes to commit".into());
    }
    let manifest = if selected.contains(MANIFEST) {
        let file = work_file(&repo.root, MANIFEST)?
            .ok_or("A Git workspace commit requires workspace.yaml")?;
        let declared: BTreeSet<_> = crate::workspace_git::parse(file.text.as_bytes())?
            .into_iter()
            .collect();
        Some((file, declared))
    } else {
        None
    };
    let mut removed = BTreeSet::new();
    if let Some((_, declared)) = &manifest {
        removed.extend(
            before_entries
                .keys()
                .map(String::as_str)
                .filter(|path| managed_path(path, &folders) && !managed_path(path, declared)),
        );
    }
    let before = snapshot(repo)?;
    if !removed.is_empty() {
        let index = repo.index()?;
        for path in &removed {
            let key = (path.to_string(), 0);
            if index.get(&key) != before_entries.get(*path) {
                return Err(format!(
                    "Review staged changes before removing {path} from the workspace"
                ));
            }
        }
    }
    let mut files = BTreeMap::new();
    for path in selected {
        validate_path(path)?;
        if !managed_path(path, &folders) {
            return Err(format!(
                "Git path is outside the declared workspace collections: {path}"
            ));
        }
        repo.validate_attrs(path)?;
        if !status
            .changes
            .iter()
            .any(|change| change.path == path && change.status != '!')
        {
            return Err(format!("Git path is no longer changed: {path}"));
        }
        if manifest
            .as_ref()
            .is_some_and(|(_, declared)| !managed_path(path, declared))
        {
            continue;
        }
        let file = if path == MANIFEST {
            manifest.as_ref().map(|(file, _)| file.clone())
        } else {
            let file = work_file(&repo.root, path)?;
            if let Some(file) = &file {
                validate_yaml(path, file.text.as_bytes())?;
            }
            file
        };
        files.insert(path, file);
    }
    let temporary = tempfile::tempdir().map_err(|error| error.to_string())?;
    let index = temporary.path().join("index");
    let isolated = |args: &[&str]| repo.execute(args, Some(&index), None, &[], false);
    isolated(&["read-tree", head.unwrap_or("--empty")])?;
    for (path, file) in &files {
        if let Some(file) = file {
            let oid = repo.execute(
                &["hash-object", "-w", "--stdin", "--no-filters"],
                None,
                Some(file.text.as_bytes()),
                &[],
                false,
            )?;
            let oid = oid.trim();
            if !valid_oid(oid) {
                return Err("Git did not return a valid blob for the reviewed YAML".into());
            }
            let entry = format!("100644,{oid},{path}");
            isolated(&["update-index", "--add", "--cacheinfo", &entry])?;
        } else {
            isolated(&["update-index", "--force-remove", "--", path])?;
        }
    }
    for path in &removed {
        isolated(&["update-index", "--force-remove", "--", path])?;
    }
    let tree = isolated(&["write-tree"])?;
    let tree = tree.trim();
    if !valid_oid(tree) {
        return Err("Git did not return a valid workspace tree".into());
    }
    repo.validate_workspace_tree(&repo.tree(tree)?, &before_entries)?;
    let before_tree = head
        .map(|oid| repo.oid(&format!("{oid}^{{tree}}")))
        .transpose()?;
    if !amend && before_tree.as_deref() == Some(tree) {
        return Err("The workspace working files already match HEAD".into());
    }
    let parents = if amend {
        repo.command(&[
            "show",
            "-s",
            "--format=%P",
            head.ok_or("Missing commit to amend")?,
        ])?
    } else {
        head.unwrap_or_default().into()
    };
    let mut args = vec!["commit-tree", tree, "--no-gpg-sign", "-m", message];
    for parent in parents.split_whitespace() {
        if !valid_oid(parent) {
            return Err("Git returned an invalid parent commit".into());
        }
        args.extend(["-p", parent]);
    }
    let oid = repo.command(&args)?;
    let oid = oid.trim();
    if !valid_oid(oid) || snapshot(repo)? != before {
        return Err("Git state changed before publishing the commit".into());
    }
    for (path, file) in &files {
        if &work_file(&repo.root, path)? != file {
            return Err("A selected collection file changed before publishing the commit".into());
        }
    }
    let reference = format!("refs/heads/{branch}");
    let missing = "0".repeat(oid.len());
    repo.mutate(&[
        "update-ref",
        "--no-deref",
        "-m",
        "Insomnium: commit workspace",
        &reference,
        oid,
        head.unwrap_or(&missing),
    ])?;
    if !files.is_empty() || !removed.is_empty() {
        let mut args = vec!["reset", "--quiet", oid, "--"];
        args.extend(files.keys().copied());
        args.extend(removed);
        repo.mutate(&args)?;
    }
    Ok((
        format!("Committed workspace files as {}.", &oid[..12]),
        oid.into(),
    ))
}

fn replace_file(
    repo: &Repository<'_>,
    path: &str,
    review: &FileReview,
    content: &[u8],
) -> Result<FileIdentity, String> {
    review.verify(repo, path)?;
    let target = repo.root.join(path);
    let parent = target
        .parent()
        .ok_or("Collection file has no parent directory")?;
    let mut staged = tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    for chunk in content.chunks(128 * 1024) {
        check_cancel(repo.cancel)?;
        staged.write_all(chunk).map_err(|error| error.to_string())?;
    }
    staged
        .as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    let identity = file_identity(staged.as_file())?;
    review.verify(repo, path)?;
    check_cancel(repo.cancel)?;
    repo.started.set(true);
    if review.working.is_some() {
        staged
            .persist(target)
            .map_err(|error| error.error.to_string())?;
    } else {
        staged
            .persist_noclobber(target)
            .map_err(|error| error.error.to_string())?;
    }
    Ok(identity)
}

fn remove_reviewed_file(
    repo: &Repository<'_>,
    path: &str,
    review: &FileReview,
) -> Result<(), String> {
    review.verify(repo, path)?;
    if review.working.is_some() {
        check_cancel(repo.cancel)?;
        repo.started.set(true);
        fs::remove_file(repo.root.join(path)).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn branch_target(
    repo: &Repository<'_>,
    branch: &str,
    remote: Option<&str>,
) -> Result<(String, String), String> {
    let (branch, prefix) = if let Some(remote) = remote {
        let prefix = format!("refs/remotes/{remote}/");
        let short = branch.strip_prefix(&prefix).unwrap_or(branch);
        (repo.local_branch(short)?, prefix)
    } else {
        (repo.local_branch(branch)?, "refs/heads/".into())
    };
    let reference = format!("{prefix}{branch}");
    let refs = repo.command(REFS)?;
    if !refs.lines().any(|record| {
        let mut fields = record.splitn(3, ' ');
        fields.next().is_some_and(valid_oid)
            && fields.next() == Some(reference.as_str())
            && fields.next().unwrap_or_default().is_empty()
    }) {
        return Err("Select an existing non-symbolic Git branch".into());
    }
    Ok((branch, reference))
}

fn merge(
    repo: &Repository<'_>,
    status: &Status,
    oid: &str,
    fast_forward: bool,
) -> Result<String, String> {
    repo.no_operation()?;
    status.clean()?;
    let branch = status.attached()?;
    let head = status
        .head
        .as_deref()
        .ok_or("Create a commit before merging")?;
    let base = repo
        .merge_base(head, oid)?
        .ok_or("The Git branches have unrelated histories")?;
    repo.check_transition(Some(head), oid, fast_forward)?;
    if base != head {
        repo.check_transition(Some(&base), oid, fast_forward)?;
    }
    let keys = repo.command(&["config", "--null", "--name-only", "--list"])?;
    if keys
        .split_terminator('\0')
        .any(|key| key.starts_with("merge.") && key.ends_with(".driver"))
    {
        return Err("Git merge refuses configured custom merge drivers".into());
    }
    let current = repo.status()?;
    if current.branch != status.branch || current.head != status.head {
        return Err("The Git branch or HEAD changed before merge".into());
    }
    repo.clean_for_transition()?;
    let settings = [
        format!("branch.{branch}.mergeOptions="),
        "merge.default=text".into(),
        "merge.autoStash=false".into(),
        "merge.renormalize=false".into(),
        "merge.renames=false".into(),
        "rerere.enabled=false".into(),
        "rerere.autoupdate=false".into(),
        "submodule.recurse=false".into(),
    ];
    let mode = if fast_forward { "--ff-only" } else { "--no-ff" };
    let result = repo.execute(
        &[
            "merge",
            mode,
            "--no-commit",
            "--no-edit",
            "--no-overwrite-ignore",
            oid,
        ],
        None,
        None,
        &settings,
        true,
    );
    if result.is_err()
        && repo.optional_oid("MERGE_HEAD")?.as_deref() == Some(oid)
        && repo.index()?.keys().any(|(_, stage)| *stage != 0)
    {
        return Ok(
            "Merge has collection conflicts. Resolve them before finishing the merge.".into(),
        );
    }
    result?;
    let message = if repo.optional_oid("MERGE_HEAD")?.is_some() {
        "Merge staged. Finish the merge to create its commit."
    } else if fast_forward {
        "Pull completed."
    } else {
        "The selected branch is already merged."
    };
    Ok(message.into())
}

fn finish_merge(repo: &Repository<'_>, status: &Status, message: &str) -> Result<String, String> {
    valid_message(message)?;
    let merge = repo
        .optional_oid("MERGE_HEAD")?
        .ok_or("There is no merge to finish")?;
    status.attached()?;
    let head = status.head.as_deref().ok_or("There is no merge base")?;
    let before = repo.tree(head)?;
    let index = repo.index()?;
    if index.keys().any(|(_, stage)| *stage != 0) {
        return Err("Resolve all Git conflicts before finishing the merge".into());
    }
    for ((path, _), entry) in &index {
        if before.get(path) != Some(entry) {
            validate_path(path)?;
            entry.regular()?;
        }
    }
    for path in before.keys() {
        if !index.contains_key(&(path.clone(), 0)) {
            validate_path(path)?;
        }
    }
    let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
    let index_path = temp.path().join("index");
    repo.execute(&["read-tree", head], Some(&index_path), None, &[], false)?;
    for ((path, _), entry) in &index {
        if before.get(path) != Some(entry) {
            let cache = format!("{},{},{}", entry.mode, entry.oid, path);
            repo.execute(
                &["update-index", "--add", "--cacheinfo", &cache],
                Some(&index_path),
                None,
                &[],
                false,
            )?;
        }
    }
    for path in before.keys() {
        if !index.contains_key(&(path.clone(), 0)) {
            repo.execute(
                &["update-index", "--force-remove", "--", path],
                Some(&index_path),
                None,
                &[],
                false,
            )?;
        }
    }
    let merged = index
        .iter()
        .map(|((path, _), entry)| (path.clone(), entry.clone()))
        .collect();
    repo.validate_workspace_tree(&merged, &before)?;
    if repo.index()? != index
        || repo.status()?.head != status.head
        || repo.status()?.branch != status.branch
        || repo.optional_oid("MERGE_HEAD")?.as_deref() != Some(merge.as_str())
    {
        return Err("The Git merge changed before completion".into());
    }
    repo.execute(
        &["commit", "--no-gpg-sign", "--no-status", "-m", message],
        Some(&index_path),
        None,
        &["rerere.enabled=false".into()],
        true,
    )?;
    Ok("Completed the workspace merge.".into())
}

fn hosted_account_key(url: &str) -> Result<String, String> {
    let provider = url::Url::parse(url).map_err(|_| "Invalid hosted clone URL")?;
    if provider.scheme() != "https"
        || !matches!(provider.host_str(), Some("github.com" | "gitlab.com"))
        || provider.port().is_some()
        || !provider.username().is_empty()
        || provider.password().is_some()
    {
        return Err("A Git account requires a matching hosted HTTPS repository".into());
    }
    Ok(format!(
        "credential.{}.username",
        provider.origin().ascii_serialization()
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostedAccount {
    pub username: String,
    pub github_cli: bool,
}

impl HostedAccount {
    fn settings(&self, url: &str) -> Result<Vec<(String, String)>, String> {
        if !login::valid_account(&self.username) {
            return Err("Invalid Git account name".into());
        }
        let key = hosted_account_key(url)?;
        let mut settings = vec![(key.clone(), self.username.clone())];
        if self.github_cli {
            if key != "credential.https://github.com.username" {
                return Err("GitHub CLI requires a github.com repository".into());
            }
            // Reset inherited helpers for this host only, then let gh supply the credential.
            let helper = "credential.https://github.com.helper";
            settings.push((helper.into(), String::new()));
            settings.push((helper.into(), "!gh auth git-credential".into()));
        }
        Ok(settings)
    }

    pub(crate) fn clone_options(&self, url: &str) -> Result<Vec<String>, String> {
        Ok(self
            .settings(url)?
            .into_iter()
            .map(|(key, value)| format!("--config={key}={value}"))
            .collect())
    }
}

fn sync(
    repo: &Repository<'_>,
    status: &Status,
    remote: &str,
    message: &str,
) -> Result<String, String> {
    repo.no_operation()?;
    let branch = status.attached()?;
    let remotes = repo.command(&["remote"])?;
    let destination = if remotes.is_empty() {
        None
    } else {
        let fetch = repo.remote(remote, false)?;
        if repo.remote(remote, true)? != fetch {
            return Err("Sync requires one shared Git fetch and push destination".into());
        }
        Some(fetch)
    };
    let changes = workspace_changes(repo, status)?;
    let output = if changes.is_empty() {
        None
    } else {
        Some(commit(repo, status, message, &[], false)?)
    };
    let Some(destination) = destination.as_ref() else {
        return Ok(output
            .map(|(message, _)| message)
            .unwrap_or_else(|| "No workspace changes to commit.".into()));
    };
    let upstream = upstream_branch(repo, branch, remote)?;
    let before_fetch = repo.status()?;
    let expected_head = output.as_ref().map(|(_, oid)| oid).or(status.head.as_ref());
    if before_fetch.branch.as_str() != branch || before_fetch.head.as_ref() != expected_head {
        return Err("The Git branch or HEAD changed before syncing".into());
    }
    // Retry a completed transfer failure only when Git left the reviewed checkout intact.
    let transfer = |result: Result<String, String>, expected: &Status| -> Result<(), String> {
        if let Err(error) = result {
            check_cancel(repo.cancel)?;
            let current = repo.status()?;
            if current.head == expected.head
                && current.branch == expected.branch
                && current.clean().is_ok()
                && repo.no_operation().is_ok()
            {
                repo.started.set(false);
            }
            return Err(error);
        }
        Ok(())
    };
    transfer(repo.fetch(remote, Some(destination)), &before_fetch)?;
    let mut current = repo.status()?;
    if current.branch != before_fetch.branch || current.head != before_fetch.head {
        return Err("The Git branch or HEAD changed during fetch".into());
    }
    let comparison = BranchComparison::read(repo, &current, remote)?;
    if comparison.theirs != comparison.base
        && let Some(theirs) = &comparison.theirs
    {
        let fast_forward = comparison.base == comparison.ours;
        let merge_output = merge(repo, &current, theirs, fast_forward)?;
        if repo.optional_oid("MERGE_HEAD")?.is_some() {
            current = repo.status()?;
            if current.changes.iter().any(|change| change.status == '!') {
                return Ok(merge_output);
            }
            finish_merge(repo, &current, "Merge remote workspace changes")?;
        }
        current = repo.status()?;
    }
    if current.branch.as_str() != branch {
        return Err("The Git branch changed before publishing".into());
    }
    let Some(ref head) = current.head else {
        return Ok("No workspace commits to publish.".into());
    };
    if Some(head) == comparison.theirs.as_ref() {
        return Ok("Workspace is up to date.".into());
    }
    transfer(
        repo.push_revision(remote, &upstream, head, Some(destination)),
        &current,
    )?;
    Ok(match output {
        Some((output, _)) => format!("{output} Synced workspace with {remote}."),
        None => format!("Synced workspace with {remote}."),
    })
}

fn validate_resolution(
    repo: &Repository<'_>,
    review: &FileReview,
    content: &str,
) -> Result<(), String> {
    let path = &review.path;
    validate_path(path)?;
    repo.validate_attrs(path)?;
    review.verify(repo, path)?;
    if review.merge.is_none() {
        return Err("There is no merge to resolve".into());
    }
    if !review.conflict() {
        return Err("The collection file has no merge conflict".into());
    }
    for entry in review.index[1..].iter().flatten() {
        entry.regular()?;
    }
    if content.is_empty() {
        if path.eq_ignore_ascii_case(MANIFEST)
            || (review.index[2].is_some() && review.index[3].is_some())
        {
            return Err("Choose a valid collection YAML resolution for this conflict".into());
        }
        return Ok(());
    }
    validate_yaml(path, content.as_bytes())
}

fn resolve_file(
    repo: &Repository<'_>,
    mut review: FileReview,
    content: &str,
) -> Result<String, String> {
    validate_resolution(repo, &review, content)?;
    let path = review.path.clone();
    if content.is_empty() {
        remove_reviewed_file(repo, &path, &review)?;
        review.working = None;
        review.verify(repo, &path)?;
        repo.mutate(&["update-index", "--force-remove", "--", &path])?;
        return Ok(format!("Resolved and staged the deletion of {path}."));
    }
    let oid = repo.execute(
        &["hash-object", "-w", "--stdin", "--no-filters"],
        None,
        Some(content.as_bytes()),
        &[],
        false,
    )?;
    if !valid_oid(oid.trim()) {
        return Err("Git did not return a valid resolution blob".into());
    }
    let identity = replace_file(repo, &path, &review, content.as_bytes())?;
    review.working = Some((identity, Sha256::digest(content.as_bytes()).into()));
    review.verify(repo, &path)?;
    let entry = format!("100644,{},{}", oid.trim(), path);
    repo.mutate(&["update-index", "--add", "--cacheinfo", &entry])?;
    Ok(format!("Resolved and staged {path}."))
}

fn apply(
    repo: &Repository<'_>,
    remote: &str,
    action: Action,
    status: Option<Status>,
    reviewed: Option<&FileReview>,
    clone_account: Option<&HostedAccount>,
) -> Result<String, String> {
    match &action {
        Action::Init => {
            let manifest = work_file(&repo.root, MANIFEST)?
                .ok_or("Select a Git workspace containing workspace.yaml")?;
            for folder in crate::workspace_git::parse(manifest.text.as_bytes())? {
                let path = format!("{folder}/collection.yaml");
                let file = work_file(&repo.root, &path)?
                    .ok_or("Every declared Git workspace collection requires collection.yaml")?;
                validate_yaml(&path, file.text.as_bytes())?;
            }
            repo.mutate(&["init", "--template=", "."])?;
            return Ok("Initialized Git in the workspace folder.".into());
        }
        Action::Clone(url) => {
            require_empty(&repo.root)?;
            let expanded = repo.command(&["ls-remote", "--get-url", "--", url])?;
            let destination = git_remote::capture(url)?;
            if git_remote::capture(expanded.trim_end_matches(['\r', '\n']))? != destination {
                return Err("Git URL rewriting changed the clone destination".into());
            }
            let _pinned = destination.pin()?;
            let options = clone_account
                .map(|a| a.clone_options(url))
                .transpose()?
                .unwrap_or_default();
            let mut args = vec![
                "clone",
                "--template=",
                "--no-recurse-submodules",
                "--no-checkout",
                "--no-local",
            ];
            args.extend(options.iter().map(String::as_str));
            args.extend(["--", url.as_str(), "."]);
            repo.execute(
                &args,
                None,
                None,
                &destination.transport_config(None)?,
                true,
            )?;
            let copied = Repository::new(repo.root.clone(), repo.cancel, true)?;
            let head = copied.oid("HEAD")?;
            copied.check_transition(None, &head, true)?;
            copied.mutate(&["read-tree", "-m", "-u", &head])?;
            return Ok("Cloned the Git workspace.".into());
        }
        _ => {}
    }
    let status = status.ok_or("Missing workspace Git status")?;
    let from_remote = matches!(action, Action::RemoteCheckout(_));
    match action {
        Action::Sync(message) => sync(repo, &status, remote, &message),
        Action::Commit {
            message,
            paths,
            amend,
            push,
        } => {
            let (output, _) = commit(repo, &status, &message, &paths, amend)?;
            if push {
                repo.push(remote)
                    .map_err(|error| format!("{output} {error}"))?;
                return Ok(format!("{output} Pushed the commit."));
            }
            Ok(output)
        }
        Action::Push => {
            repo.push(remote)?;
            Ok("Pushed the current branch.".into())
        }
        Action::ConnectRemote {
            identity,
            url,
            account,
            branch,
        } => {
            repo.no_operation()?;
            let local = status.attached()?;
            let branch = branch.as_deref().unwrap_or(local);
            validate_branch(&repo.root, local, repo.cancel)?;
            validate_branch(&repo.root, branch, repo.cancel)?;
            let settings = account
                .map(|a| a.settings(&url))
                .transpose()?
                .unwrap_or_default();
            let destination = git_remote::capture(&url)?;
            destination.transport_config(identity.as_deref())?;
            let result = repo.set_remote(remote, &url)?;
            if destination.ssh() {
                repo.mutate(&[
                    "config",
                    "--local",
                    "--replace-all",
                    &format!("remote.{remote}.insomniumIdentity"),
                    identity.as_deref().unwrap_or(""),
                ])?;
            }
            for (key, value) in settings {
                let flag = if key.ends_with(".helper") && !value.is_empty() {
                    "--add"
                } else {
                    "--replace-all"
                };
                repo.mutate(&["config", "--local", flag, &key, &value])?;
            }
            for (setting, value) in [
                ("merge", format!("refs/heads/{branch}")),
                ("remote", remote.to_owned()),
            ] {
                repo.mutate(&[
                    "config",
                    "--local",
                    "--replace-all",
                    &format!("branch.{local}.{setting}"),
                    &value,
                ])?;
            }
            Ok(result)
        }
        Action::SetAccount(account) => repo.set_account(remote, &account),
        Action::Fetch | Action::CheckUpdates => {
            repo.fetch(remote, None)?;
            Ok("Fetched remote branches.".into())
        }
        Action::Pull => {
            repo.no_operation()?;
            status.clean()?;
            let branch = status.attached()?;
            let upstream = upstream_branch(repo, branch, remote)?;
            if status.head.is_none() {
                return Err(
                    "Create a local commit or check out a remote branch before pulling".into(),
                );
            }
            repo.fetch(remote, None)?;
            let current = repo.status()?;
            if current.head != status.head || current.branch != status.branch {
                return Err("The Git branch or HEAD changed during fetch".into());
            }
            current.clean()?;
            let oid = repo.oid(&format!("refs/remotes/{remote}/{upstream}"))?;
            merge(repo, &status, &oid, true)
        }
        Action::Checkout(branch) | Action::RemoteCheckout(branch) => {
            repo.no_operation()?;
            status.clean()?;
            let (branch, reference) = branch_target(repo, &branch, from_remote.then_some(remote))?;
            let oid = repo.oid(&reference)?;
            repo.check_transition(status.head.as_deref(), &oid, true)?;
            if repo.oid(&reference)? != oid {
                return Err("The target branch changed before checkout".into());
            }
            repo.clean_for_transition()?;
            if from_remote {
                repo.mutate(&[
                    "checkout",
                    "--no-overwrite-ignore",
                    "--no-recurse-submodules",
                    "--no-track",
                    "-b",
                    &branch,
                    &oid,
                    "--",
                ])?;
                if repo.oid(&reference)? != oid {
                    return Err("The remote tracking branch changed during checkout".into());
                }
                repo.mutate(&[
                    "branch",
                    &format!("--set-upstream-to={reference}"),
                    "--",
                    &branch,
                ])?;
            } else {
                repo.mutate(&[
                    "checkout",
                    "--no-overwrite-ignore",
                    "--no-recurse-submodules",
                    "--no-guess",
                    &branch,
                    "--",
                ])?;
            }
            Ok(format!("Checked out {branch}."))
        }
        Action::NewBranch(branch) => {
            repo.no_operation()?;
            let branch = repo.local_branch(&branch)?;
            let head = status
                .head
                .as_deref()
                .ok_or("Create a commit before creating a branch")?;
            let reference = format!("refs/heads/{branch}");
            repo.mutate(&[
                "update-ref",
                "--no-deref",
                "-m",
                "Insomnium: create branch",
                &reference,
                head,
                &"0".repeat(head.len()),
            ])?;
            Ok(format!("Created branch {branch}."))
        }
        Action::Merge(reference) => {
            if !reference.starts_with("refs/heads/") && !reference.starts_with("refs/remotes/") {
                return Err("Select a full refs/heads or refs/remotes branch reference".into());
            }
            repo.command(&["check-ref-format", &reference])?;
            let oid = repo.oid(&reference)?;
            merge(repo, &status, &oid, false)
        }
        Action::Discard(path) => {
            let mut review = reviewed
                .cloned()
                .ok_or("Open and review the file diff first")?;
            repo.no_operation()?;
            validate_path(&path)?;
            repo.validate_attrs(&path)?;
            if !status
                .changes
                .iter()
                .any(|change| change.path == path && change.status != '!')
            {
                return Err("The collection file has no changes to discard".into());
            }
            review.verify(repo, &path)?;
            if review.branch != status.branch
                || review.head != status.head
                || review.merge.is_some()
            {
                return Err("The branch or Git operation changed before discard".into());
            }
            let tree = review
                .head
                .as_deref()
                .map(|head| repo.tree(head))
                .transpose()?
                .unwrap_or_default();
            if let Some(entry) = tree.get(&path) {
                entry.regular()?;
                let oid = status.head.as_deref().ok_or("Missing HEAD for discard")?;
                let original = repo.blob(&entry.oid)?;
                validate_yaml(&path, original.as_bytes())?;
                review.verify(repo, &path)?;
                repo.mutate(&[
                    "restore",
                    "--source",
                    oid,
                    "--staged",
                    "--worktree",
                    "--",
                    &path,
                ])?;
            } else {
                if path == MANIFEST {
                    return Err("The workspace manifest cannot be discarded".into());
                }
                remove_reviewed_file(repo, &path, &review)?;
                if review.index[0].is_some() {
                    review.working = None;
                    review.verify(repo, &path)?;
                    repo.mutate(&["update-index", "--force-remove", "--", &path])?;
                }
            }
            Ok(format!("Discarded changes to {path}."))
        }
        Action::Resolve { path, content } => {
            let review = reviewed
                .filter(|review| review.path == path)
                .cloned()
                .ok_or("Open and review the file diff first")?;
            resolve_file(repo, review, &content)
        }
        Action::ResolveBatch { batch, team } => {
            let paths: BTreeSet<_> = batch.entries().map(|(path, _)| path).collect();
            let index = repo.index()?;
            let unresolved: BTreeSet<_> = index
                .keys()
                .filter(|(_, stage)| *stage != 0)
                .map(|(path, _)| path.as_str())
                .collect();
            if paths != unresolved {
                return Err(
                    "The set of unresolved files changed. Review the conflicts again.".into(),
                );
            }
            for (review, _) in &batch.files {
                let content = conflict_content(repo, review, team)?;
                validate_resolution(repo, review, &content)?;
            }
            for (i, (review, _)) in batch.files.iter().enumerate() {
                let result = conflict_content(repo, review, team)
                    .and_then(|content| resolve_file(repo, review.clone(), &content));
                if let Err(error) = result {
                    return Err(format!(
                        "Staged {i} of {} reviewed files. {}: {error}",
                        batch.files.len(),
                        review.path
                    ));
                }
            }
            Ok(format!("Resolved and staged {} files.", batch.files.len()))
        }
        Action::FinishMerge(message) => finish_merge(repo, &status, &message),
        _ => Err("Unsupported mutating Git action".into()),
    }
}

pub fn run(
    folder: &str,
    remote: &str,
    action: Action,
    cancel: &AtomicBool,
) -> Result<String, String> {
    if let Action::Discard(path) | Action::Resolve { path, .. } = &action {
        validate_path(path)?;
        return Err("Open and review the file diff first".into());
    }
    run_with_review(folder, remote, action, None, None, cancel)
}

pub fn clone_for_account(
    folder: &str,
    url: String,
    account: Option<HostedAccount>,
    cancel: &AtomicBool,
) -> Result<String, String> {
    run_with_review(
        folder,
        "",
        Action::Clone(url),
        None,
        account.as_ref(),
        cancel,
    )
}

pub(super) fn verify_destination(
    folder: &str,
    remote: &str,
    expected: &str,
    push: bool,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let repo = existing(folder, cancel)?;
    if repo.remote(remote, push)?.label() != expected {
        return Err("The Git destination differs from the displayed repository. Refresh and check the remote before continuing.".into());
    }
    Ok(())
}

pub fn probe_remote(
    identity: Option<&str>,
    url: &str,
    account: Option<&HostedAccount>,
    cancel: &AtomicBool,
) -> Result<Vec<String>, String> {
    check_cancel(cancel)?;
    let destination = git_remote::capture(url)?;
    let _pinned = destination.pin()?;
    let mut settings = destination.transport_config(identity)?;
    if let Some(account) = account {
        settings.extend(
            account
                .settings(url)?
                .into_iter()
                .map(|(key, value)| format!("{key}={value}")),
        );
    }
    let folder = tempfile::tempdir().map_err(|_| "Could not stage the Git remote check")?;
    let repo = Repository::new(folder.path().to_owned(), cancel, false)?;
    let expanded = repo.command(&["ls-remote", "--get-url", "--", url])?;
    if git_remote::capture(expanded.trim_end_matches(['\r', '\n']))? != destination {
        return Err("Git URL rewriting changed the remote destination".into());
    }
    let output = repo.execute(
        &["ls-remote", "--symref", "--", url, "HEAD", "refs/heads/*"],
        None,
        None,
        &settings,
        false,
    )?;
    let mut branches = BTreeSet::new();
    let mut default = None;
    for line in output.lines() {
        let (value, reference) = line
            .split_once('\t')
            .ok_or("Invalid Git remote reference")?;
        if let Some(branch) = reference.strip_prefix("refs/heads/") {
            if valid_oid(value) && valid_branch_name(branch) {
                branches.insert(branch);
                if branches.len() > 512 {
                    return Err("The Git remote has more than 512 selectable branches".into());
                }
            }
        } else if reference == "HEAD" {
            default = value.strip_prefix("ref: refs/heads/").or(default);
        }
    }
    let default = default.and_then(|name| branches.take(name));
    Ok(default
        .into_iter()
        .chain(branches)
        .map(str::to_owned)
        .collect())
}

pub fn connect_remote(
    identity: Option<String>,
    folder: &str,
    url: &str,
    account: Option<&HostedAccount>,
    branch: Option<&str>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    run(
        folder,
        "origin",
        Action::ConnectRemote {
            identity,
            url: url.into(),
            account: account.cloned(),
            branch: branch.map(str::to_owned),
        },
        cancel,
    )
    .map(|_| ())
}

pub fn run_with_changed_paths(
    folder: &str,
    remote: &str,
    action: Action,
    cancel: &AtomicBool,
) -> Result<(String, Vec<PathBuf>), String> {
    let repo = existing(folder, cancel)?;
    let before = repo.optional_oid("HEAD")?;
    let output = run(folder, remote, action, cancel)?;
    let paths = (|| {
        let before = before.ok_or("The previous Git revision is unavailable")?;
        let after = repo.oid("HEAD")?;
        let diff = repo.command(&[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "--no-renames",
            "-r",
            "-z",
            &before,
            &after,
            "--",
        ])?;
        diff.split_terminator('\0')
            .map(|path| {
                validate_path(path)?;
                Ok(Path::new(folder).join(path))
            })
            .collect::<Result<Vec<_>, String>>()
    })();
    // An unavailable path list requires the caller to reload the whole workspace.
    Ok((output, paths.unwrap_or_default()))
}

pub fn run_reviewed(
    folder: &str,
    remote: &str,
    action: Action,
    review: &FileReview,
    cancel: &AtomicBool,
) -> Result<String, String> {
    if !matches!(&action, Action::Discard(path) | Action::Resolve { path, .. } if path == &review.path)
    {
        return Err("The reviewed file does not match the Git action".into());
    }
    run_with_review(folder, remote, action, Some(review), None, cancel)
}

fn run_with_review(
    folder: &str,
    remote: &str,
    action: Action,
    review: Option<&FileReview>,
    clone_account: Option<&HostedAccount>,
    cancel: &AtomicBool,
) -> Result<String, String> {
    check_cancel(cancel)?;
    if matches!(action, Action::Recovery) {
        return recovery(folder, false, cancel);
    }
    let remote = if remote.trim().is_empty() {
        "origin"
    } else {
        remote.trim()
    };
    if !valid_remote_name(remote) || remote.len() > 128 {
        return Err("Invalid Git remote name".into());
    }
    let creating = matches!(action, Action::Init | Action::Clone(_));
    let repo = if creating {
        Repository::new(absolute_directory(folder)?, cancel, false)?
    } else {
        existing(folder, cancel)?
    };
    match action {
        Action::Branches => {
            let refs = repo.command(&[
                "for-each-ref",
                "--format=%(refname) %(symref)",
                "refs/heads",
                "refs/remotes",
            ])?;
            return Ok(refs
                .lines()
                .filter_map(|line| line.strip_suffix(' '))
                .filter(|line| !line.chars().any(char::is_control))
                .collect::<Vec<_>>()
                .join("\n"));
        }
        Action::History(page) => {
            let skip = format!("--skip={}", page.saturating_mul(50));
            return repo.command(&["log", "-n", "51", &skip, "--format=%h %as %s", "HEAD", "--"]);
        }
        Action::Remotes => return repo.command(&["remote"]),
        _ => {}
    }
    if journal_exists(&journal_path(&repo.root)?)? {
        return Err("Review the interrupted Git transition before continuing".into());
    }
    if matches!(action, Action::Init) {
        let probe = repo.command(&["rev-parse", "--show-toplevel"]);
        check_cancel(cancel)?;
        if probe.is_ok() {
            return Err("The workspace directory is already inside a Git repository".into());
        }
    }
    let status = if creating { None } else { Some(repo.status()?) };
    if let Some(status) = &status {
        require_workspace(&repo, status)?;
    }
    let before = if creating {
        None
    } else {
        Some(snapshot(&repo)?)
    };
    let checking = matches!(action, Action::CheckUpdates);
    let (path, journal) = begin_transition(&repo, &action, before)?;
    let result = (|| {
        check_cancel(cancel)?;
        if before.is_some() && Some(snapshot(&repo)?) != before {
            return Err("Git state changed before the action started".into());
        }
        apply(&repo, remote, action, status, review, clone_account)
    })();
    if result.is_ok()
        || !repo.started.get()
        || (checking && !cancel.load(Ordering::Relaxed) && Some(snapshot(&repo)?) == before)
    {
        remove_journal(&path, &journal)?;
        return result;
    }
    result.map_err(|error| format!("{error} The transition journal was kept for recovery."))
}

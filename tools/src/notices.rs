use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    env, fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    process::Command,
};
use walkdir::WalkDir;

const TARGET: &str = "x86_64-pc-windows-msvc";
pub(super) const NOTICE_NAME: &str = "THIRD_PARTY_NOTICES.txt";
pub(super) const MISSING_NAME: &str = "THIRD_PARTY_NOTICES_MISSING.txt";
const VENDOR_DIR: &str = "target/locked-vendor/sources";
const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";
const STANDARD_DIGESTS: &[(&str, &[&str])] = &[
    (
        "Apache-2.0",
        &["074e6e32c86a4c0ef8b3ed25b721ca23aca83df277cd88106ef7177c354615ff"],
    ),
    (
        "BSD-3-Clause",
        &["5a93d5831e1297ab10fe643e1a631e83be392896da14ee2951285a79012df69d"],
    ),
    (
        "CC0-1.0",
        &["a2010f343487d3f7618affe54f789f5487602331c0a8d03f49e9a7c547cf0499"],
    ),
    (
        "MIT",
        &[
            "b05785f9f18e6716bab63424b11454513b9943a222595b70411009202fc592b5",
            "b85dcd3e453d05982552c52b5fc9e0bdd6d23c6f8e844b984a88af32570b0cc0",
        ],
    ),
];

struct Published {
    package: &'static str,
    license: &'static str,
    repository: &'static str,
    archive: &'static str,
    files: &'static [(&'static str, &'static str)],
    terms: (&'static str, &'static str, &'static str),
}

const CC0_TERMS: (&str, &str, &str) = (
    "CC0-1.0 legal code for the published dedication",
    "https://creativecommons.org/publicdomain/zero/1.0/legalcode.txt",
    "a2010f343487d3f7618affe54f789f5487602331c0a8d03f49e9a7c547cf0499",
);

const PUBLISHED: &[Published] = &[
    Published {
        package: "convert_case@0.4.0",
        license: "MIT",
        repository: "https://github.com/rutrum/convert-case",
        archive: "6245d59a3e82a7fc217c5828a6692dbc6dfb63a0c8c90495621f7b9d79704a0e",
        files: &[(
            "Cargo.toml.orig",
            "5f821f7641c67da8a4e0eb2ebf994f5ba88ad811a3529cb91017d26c8075aea2",
        )],
        terms: (
            "MIT supplement first added upstream two commits after the published crate revision 300d9eef9e8c970e15f324afbc3df8b6a4ebbf71",
            "https://raw.githubusercontent.com/rutrum/convert-case/f72ca63c9d579fbab22e361c76e39d31d1e86a2e/LICENSE",
            "797087750c4103075e96bb7a60202a040812f8679ae2f7263148a1cc0b298d28",
        ),
    },
    Published {
        package: "hexf-parse@0.2.1",
        license: "CC0-1.0",
        repository: "https://github.com/lifthrasiir/hexf",
        archive: "dfa686283ad6dd069f105e5ab091b04c62850d3e4cf5d67debad1933f55023df",
        files: &[(
            "Cargo.toml.orig",
            "4a56dbdbc12054fd33b7a2634a45cbbe6fe12f5e6f4081002cbfa527f7220c70",
        )],
        terms: CC0_TERMS,
    },
    Published {
        package: "mac@0.1.1",
        license: "MIT/Apache-2.0",
        repository: "https://github.com/reem/rust-mac.git",
        archive: "c41e0c4fef86961ac6d6f8a82609f55f31b05e4fce149ac5710e439df7619ba4",
        files: &[
            (
                "Cargo.toml",
                "6d465c5e5a4b3e197049e9fb7393b2f996c1c654e6ded700afce046fac2f7969",
            ),
            (
                "README.md",
                "8edb7a912d295acf1e1cfeafdd19a6813a63b301c7bbfda3c67f65509bd8d8cc",
            ),
        ],
        terms: (
            "Apache-2.0 terms selected for this distribution under the published dual-license declaration",
            "https://www.apache.org/licenses/LICENSE-2.0.txt",
            "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30",
        ),
    },
    Published {
        package: "workspace-hack@0.1.0",
        license: "CC0-1.0",
        repository: "https://github.com/facebookincubator/cargo-guppy",
        archive: "beffa227304dbaea3ad6a06ac674f9bc83a3dec3b7f63eeb442de37e7cb6bb01",
        files: &[
            (
                "Cargo.toml.orig",
                "65ecde059b4a46f1c71e2b1de82bd11d7a51b4ea2da3823170caa80ed2bb0ed7",
            ),
            (
                "README.md",
                "c85e81b068631828edc677b4ae90c51191e620ac3b98c6d0b43a7bf068278afd",
            ),
            (
                "src/lib.rs",
                "5eb10ab324a0e3b2a5ed5d5ad6f2900fb83dcd4831876923bf90cf9e7ac149ac",
            ),
        ],
        terms: CC0_TERMS,
    },
];

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .with_context(|| format!("Cargo metadata has no {field}"))
}

fn items(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .context("Expected Cargo metadata array")
}

fn registry(package: &Value) -> bool {
    package["source"]
        .as_str()
        .is_some_and(|src| src.starts_with("registry+"))
}

fn manifest(package: &Value) -> Result<&Path> {
    Ok(Path::new(text(package, "manifest_path")?))
}

fn directory(package: &Value) -> Result<PathBuf> {
    Ok(manifest(package)?
        .parent()
        .context("Cargo manifest has no directory")?
        .canonicalize()?)
}

fn sort_ascii(left: &str, right: &str, numeric: bool) -> Ordering {
    let mut a = left.bytes().peekable();
    let mut b = right.bytes().peekable();
    let weight = |byte: u8| match byte {
        b'_' => 1,
        b'-' => 2,
        b'.' => 3,
        byte => byte.to_ascii_lowercase(),
    };
    loop {
        let (x, y) = match (a.next(), b.next()) {
            (Some(x), Some(y)) => (x, y),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (None, None) => return right.cmp(left),
        };
        let order = if numeric && x.is_ascii_digit() && y.is_ascii_digit() {
            let digits = |first, iter: &mut std::iter::Peekable<std::str::Bytes<'_>>| {
                let mut run = vec![first];
                while iter.peek().is_some_and(u8::is_ascii_digit) {
                    run.push(iter.next().unwrap());
                }
                run
            };
            let x = digits(x, &mut a);
            let y = digits(y, &mut b);
            let significant = |run: &[u8]| run.iter().position(|&c| c != b'0').unwrap_or(run.len());
            let x = &x[significant(&x)..];
            let y = &y[significant(&y)..];
            x.len().cmp(&y.len()).then_with(|| x.cmp(y))
        } else {
            weight(x).cmp(&weight(y))
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

fn selected_packages(metadata: &Value) -> Result<Vec<&Value>> {
    let by_id = items(&metadata["packages"])?
        .iter()
        .map(|package| Ok((text(package, "id")?, package)))
        .collect::<Result<HashMap<_, _>>>()?;
    let nodes = items(&metadata["resolve"]["nodes"])?
        .iter()
        .map(|node| Ok((text(node, "id")?, node)))
        .collect::<Result<HashMap<_, _>>>()?;
    let root = metadata["resolve"]["root"]
        .as_str()
        .filter(|id| nodes.contains_key(id))
        .context("Cargo metadata has no root package")?;
    let mut pending = vec![root];
    let mut visited = HashSet::new();
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        let node = nodes
            .get(id)
            .filter(|_| by_id.contains_key(id))
            .context("Cargo metadata has an incomplete dependency graph")?;
        for dep in items(&node["deps"])? {
            if items(&dep["dep_kinds"])?.iter().any(|item| {
                item.get("kind")
                    .is_some_and(|kind| kind.is_null() || kind == "build")
            }) {
                pending.push(text(dep, "pkg")?);
            }
        }
    }
    let mut selected = visited
        .into_iter()
        .filter(|id| *id != root)
        .map(|id| {
            let package = by_id[id];
            Ok((
                text(package, "name")?,
                text(package, "version")?,
                id,
                package,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    selected.sort_by(|left, right| {
        sort_ascii(left.0, right.0, false)
            .then_with(|| sort_ascii(left.1, right.1, true))
            .then_with(|| sort_ascii(left.2, right.2, false))
    });
    Ok(selected
        .into_iter()
        .map(|(_, _, _, package)| package)
        .collect())
}

fn protected(name: &std::ffi::OsStr) -> bool {
    name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(".env")
}

fn inside(parent: &Path, path: &Path) -> bool {
    path.strip_prefix(parent).is_ok_and(|rel| {
        !rel.as_os_str().is_empty()
            && rel
                .components()
                .all(|component| matches!(component, Component::Normal(part) if !protected(part)))
    })
}

fn resolve(parent: &Path, path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in parent.join(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            _ => normal.push(component),
        }
    }
    normal
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn published_attribution(root: &Path, package: &Value) -> Result<Option<String>> {
    let key = format!("{}@{}", text(package, "name")?, text(package, "version")?);
    let Some(evidence) = PUBLISHED.iter().find(|evidence| evidence.package == key) else {
        return Ok(None);
    };
    ensure!(
        package["source"] == REGISTRY
            && package["license"] == evidence.license
            && package["repository"] == evidence.repository,
        "metadata mismatch"
    );
    let directory = directory(package)?;
    let mut blocks = vec![
        "Verified published package evidence (not package-level license text).".into(),
        format!("Registry archive SHA-256 verified during evidence collection: {}", evidence.archive),
        "Authors and README statements are reproduced as published; authorship does not establish copyright ownership.".into(),
    ];
    for (name, digest) in evidence.files {
        let path = directory.join(name);
        ensure!(
            inside(&directory, &path) && path.canonicalize()? == path && path.metadata()?.is_file(),
            "invalid evidence file"
        );
        let bytes = fs::read(path)?;
        ensure!(
            bytes.len() <= 16384 && sha(&bytes) == *digest,
            "evidence digest mismatch"
        );
        blocks.extend([
            String::new(),
            format!("--- Published {name} ---"),
            format!("SHA-256 (exact bytes): {digest}"),
            String::from_utf8(bytes)?,
        ]);
    }
    let (label, source, digest) = evidence.terms;
    let directory = root.join("tools/dependency-licenses");
    let path = directory.join(format!("{digest}.txt"));
    ensure!(
        inside(&directory, &path) && path.canonicalize()? == path,
        "invalid supplemental license path"
    );
    let metadata = path.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= 32 * 1024,
        "invalid supplemental license file"
    );
    let bytes = fs::read(path)?;
    ensure!(
        sha(&bytes) == digest,
        "supplemental license digest mismatch"
    );
    blocks.extend([
        String::new(),
        format!("--- {label} ---"),
        format!("Source: {source}"),
        format!("SHA-256 (exact bytes): {digest}"),
        String::from_utf8(bytes)?,
    ]);
    Ok(Some(blocks.join("\n")))
}

struct TextFile {
    label: String,
    text: String,
    package_license: bool,
}

struct Patterns {
    license: Regex,
    notice: Regex,
    folder: Regex,
    license_path: Regex,
    ids: Regex,
    id: Regex,
}

impl Patterns {
    fn new() -> Result<Self> {
        Ok(Self {
            license: Regex::new(
                r"(?i-u)^(?:licen[cs]es?|copying|unlicense|copyright|mit|apache-?2(?:\.0)?|bsd(?:[-_.][\w.-]+)?|mpl-?2(?:\.0)?)(?:$|[-_.])",
            )?,
            notice: Regex::new(
                r"(?i-u)^(?:notices?|third[-_. ]*party[-_. ]*(?:notices?|licenses?))(?:$|[-_. ])",
            )?,
            folder: Regex::new(r"(?i-u)^(?:licen[cs]es?|notices?)$")?,
            license_path: Regex::new(r"(?i-u)^licen[cs]es?/")?,
            ids: Regex::new(r"\s+(?:AND|OR)\s+|\s*/\s*")?,
            id: Regex::new(r"^[A-Za-z0-9][A-Za-z0-9.+-]*$")?,
        })
    }

    fn declared_ids<'a>(&self, expression: Option<&'a str>) -> Vec<&'a str> {
        let Some(expression) = expression else {
            return Vec::new();
        };
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        for id in self.ids.split(expression.trim()) {
            if !self.id.is_match(id) {
                return Vec::new();
            }
            if seen.insert(id) {
                ids.push(id);
            }
        }
        ids
    }
}

fn package_texts(package: &Value, patterns: &Patterns) -> Result<(Vec<TextFile>, Vec<String>)> {
    let directory = directory(package)?;
    let mut candidates = BTreeSet::new();
    let mut warnings = Vec::new();
    let explicit = package["license_file"]
        .as_str()
        .filter(|path| !path.is_empty())
        .map(|path| resolve(&directory, Path::new(path)));
    if let Some(explicit) = explicit.as_ref() {
        if inside(&directory, explicit) {
            candidates.insert(explicit.clone());
        } else {
            warnings.push(
                "The declared license-file lies outside the published crate directory.".into(),
            );
        }
    }
    for entry in WalkDir::new(&directory)
        .min_depth(1)
        .into_iter()
        .filter_entry(|entry| !protected(entry.file_name()))
    {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type().is_file()
            && (path
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                .is_some_and(|name| patterns.folder.is_match(name))
                || entry.file_name().to_str().is_some_and(|name| {
                    patterns.license.is_match(name) || patterns.notice.is_match(name)
                }))
        {
            candidates.insert(path.to_owned());
        }
    }
    let mut candidates: Vec<_> = candidates.into_iter().collect();
    candidates.sort_by(|left, right| left.as_os_str().cmp(right.as_os_str()));
    let mut texts = Vec::new();
    for candidate in candidates {
        let label = candidate
            .strip_prefix(&directory)?
            .to_string_lossy()
            .replace('\\', "/");
        let get = || -> Result<String> {
            let actual = candidate.canonicalize()?;
            ensure!(
                actual == candidate && inside(&directory, &actual) && actual.metadata()?.is_file(),
                "invalid license file"
            );
            let text = fs::read_to_string(actual)?;
            ensure!(
                !text.trim_matches(js_whitespace).is_empty(),
                "empty license file"
            );
            Ok(text)
        };
        match get() {
            Ok(text) => {
                let package_license = explicit.as_ref() == Some(&candidate)
                    || patterns.license_path.is_match(&label)
                    || (!label.contains('/') && patterns.license.is_match(&label));
                texts.push(TextFile {
                    label,
                    text,
                    package_license,
                });
            }
            Err(_) => warnings.push(format!(
                "{label} is missing, empty, linked, unreadable, or not UTF-8."
            )),
        }
    }
    Ok((texts, warnings))
}

fn js_whitespace(ch: char) -> bool {
    ch.is_whitespace() && ch != '\u{85}' || ch == '\u{feff}'
}

struct StandardText {
    label: String,
    text: String,
    digest: String,
}

fn standard_text(
    id: &str,
    digests: &[&str],
    directory: &Path,
    label: &str,
    rust: bool,
) -> Option<StandardText> {
    let base = directory.canonicalize().ok()?;
    let name = if rust {
        id.to_owned()
    } else {
        format!("{id}.txt")
    };
    let candidate = base.join(&name);
    let actual = candidate.canonicalize().ok()?;
    if actual != candidate || !inside(&base, &actual) {
        return None;
    }
    let info = actual.metadata().ok()?;
    if !info.is_file() || info.len() > 32 * 1024 {
        return None;
    }
    let raw = fs::read_to_string(actual).ok()?;
    let text = if rust {
        let literal = raw
            .strip_suffix("\r\n")
            .or_else(|| raw.strip_suffix('\n'))
            .unwrap_or(&raw);
        literal
            .strip_prefix("r#\"")?
            .strip_suffix("\"#")?
            .to_owned()
    } else {
        raw
    };
    let digest = sha(text.replace("\r\n", "\n").as_bytes());
    (!text.is_empty() && digests.contains(&digest.as_str())).then(|| StandardText {
        label: format!("{label}/{name}"),
        text,
        digest,
    })
}

fn standard_texts(
    root: &Path,
    packages: &[&Value],
) -> Result<BTreeMap<&'static str, StandardText>> {
    let mut registry_dirs = BTreeSet::new();
    for package in packages.iter().filter(|package| registry(package)) {
        let parent = manifest(package)?
            .parent()
            .and_then(Path::parent)
            .context("Cargo manifest has no registry directory")?;
        registry_dirs.insert(parent.to_owned());
    }
    let cargo_home = env::var_os("CARGO_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("USERPROFILE")
                .or_else(|| env::var_os("HOME"))
                .map(|home| PathBuf::from(home).join(".cargo"))
        });
    if let Some(home) = cargo_home.filter(|home| home.is_absolute()) {
        let cache = Regex::new(r"^(?:index\.crates\.io|github\.com)-[0-9a-f]+$")?;
        match fs::read_dir(home.join("registry/src")) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry?;
                    if entry.file_type()?.is_dir()
                        && entry
                            .file_name()
                            .to_str()
                            .is_some_and(|name| cache.is_match(name))
                    {
                        registry_dirs.insert(entry.path());
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    let mut sources: Vec<_> = registry_dirs
        .into_iter()
        .map(|dir| {
            (
                dir.join("spdx-0.10.9/src/text/licenses"),
                "Cargo cache spdx-0.10.9/src/text/licenses",
                true,
            )
        })
        .collect();
    if let Ok(result) = Command::new("rustc")
        .args(["--print", "sysroot"])
        .current_dir(root)
        .output()
        && result.status.success()
    {
        let stdout = String::from_utf8_lossy(&result.stdout);
        let sysroot = Path::new(stdout.trim());
        if sysroot.is_absolute() {
            sources.push((
                sysroot.join("share/doc/rust/licenses"),
                "Rust toolchain share/doc/rust/licenses",
                false,
            ));
        }
    }
    let mut references = BTreeMap::new();
    for &(id, digests) in STANDARD_DIGESTS {
        if let Some(text) = sources.iter().find_map(|(directory, label, rust)| {
            standard_text(id, digests, directory, label, *rust)
        }) {
            references.insert(id, text);
        }
    }
    Ok(references)
}

const PSL_VERSION: &str = "2.1.282";
const PSL_REPOSITORY: &str = "https://github.com/addr-rs/psl";
const PSL_REVISION: &str = "e218d8eef0c17c83656e04ddbd793b341d407431";
const RULES_HASH: &str = "338567b90b7f41724b5322309ab4a524fb89a841157e701844de40d04c6f43df";
const GENERATED_HASH: &str = "336660d3e9c46173a15723b2a1b66cc969bd7cf044bb79f80712afb22be5e10f";
const UPSTREAM_PSL: &str =
    "https://github.com/publicsuffix/list/blob/12c041cdee5e0c1f58bbb79e9b5bb8866d556023";
const UPSTREAM_HASH: &str = "4354ae7182c0999108c563b45831db34692a7deb5c1721cff458be0be115eb0e";
const PSL_LICENSE_HASH: &str = "66a3107d5ad6a058aab753eaac2047ccb2ed0e39465dd0fe5844da3e300d5172";

fn audited_psl_file(
    directory: &Path,
    name: &str,
    max: u64,
    digest: Option<&str>,
) -> Result<Vec<u8>> {
    let path = directory.join(name);
    ensure!(
        path.canonicalize()? == path,
        "Linked PSL evidence file: {name}."
    );
    let info = path.metadata()?;
    ensure!(
        info.is_file() && info.len() <= max,
        "Invalid PSL evidence file: {name}."
    );
    let bytes = fs::read(path)?;
    ensure!(
        digest.is_none_or(|digest| sha(&bytes) == digest),
        "PSL evidence bytes changed: {name}."
    );
    Ok(bytes)
}

fn psl_evidence(
    root: &Path,
    package: &Value,
    label: &str,
    notices: &mut Vec<String>,
) -> Result<()> {
    ensure!(
        package["version"] == PSL_VERSION && package["repository"] == PSL_REPOSITORY,
        "PSL package metadata differs from the audited snapshot."
    );
    let directory = directory(package)?;
    let vcs: Value = serde_json::from_slice(&audited_psl_file(
        &directory,
        ".cargo_vcs_info.json",
        1024,
        None,
    )?)?;
    ensure!(
        vcs["git"]["sha1"] == PSL_REVISION
            && vcs["git"]["dirty"] != true
            && vcs["path_in_vcs"] == "",
        "PSL package source revision differs from the audited snapshot."
    );
    let snapshot = root.join("tools/notices/public-suffix-list");
    let rules = audited_psl_file(&directory, "data/rules.txt", 512 * 1024, Some(RULES_HASH))?;
    let generated = audited_psl_file(
        &directory,
        "src/list.rs",
        3 * 1024 * 1024,
        Some(GENERATED_HASH),
    )?;
    let upstream = audited_psl_file(
        &snapshot,
        "public_suffix_list.dat",
        512 * 1024,
        Some(UPSTREAM_HASH),
    )?;
    let license = audited_psl_file(&snapshot, "LICENSE", 32 * 1024, Some(PSL_LICENSE_HASH))?;
    let lines: Vec<_> = std::str::from_utf8(&upstream)?.lines().collect();
    let mut positions = HashMap::new();
    let mut grouped: Vec<Vec<&str>> = Vec::new();
    let mut count = 0;
    for rule in lines
        .iter()
        .copied()
        .filter(|line| !line.trim_matches(js_whitespace).is_empty() && !line.starts_with("//"))
    {
        let key = rule.rsplit('.').next().unwrap_or(rule);
        let position = *positions.entry(key).or_insert_with(|| {
            grouped.push(Vec::new());
            grouped.len() - 1
        });
        grouped[position].push(rule);
        count += 1;
    }
    let recreated = grouped
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\r\n");
    ensure!(
        rules == recreated.as_bytes(),
        "The pinned Public Suffix List does not reproduce the packaged rule bytes."
    );
    ensure!(
        lines
            .first()
            .is_some_and(|line| line.starts_with("// This Source Code Form"))
            && lines
                .get(2)
                .is_some_and(|line| line.contains("https://mozilla.org/MPL/2.0/")),
        "The pinned Public Suffix List no longer contains the expected license notice."
    );
    notices.extend([
        String::new(), label.into(),
        format!("Matching upstream source: {UPSTREAM_PSL}/public_suffix_list.dat"),
        format!("Upstream source SHA-256: {UPSTREAM_HASH}"),
        format!("Package source: {PSL_REPOSITORY}/tree/{PSL_REVISION}"),
        format!("Packaged data/rules.txt SHA-256: {RULES_HASH}"),
        format!("Packaged src/list.rs SHA-256: {GENERATED_HASH}"),
        format!("Reproduced {count} packaged rules byte-for-byte by dropping comments and blank lines, grouping by final label in first-seen order, and joining with CRLF without a trailing separator."),
        String::new(), "--- Upstream data notice ---".into(),
    ]);
    notices.extend(lines.iter().take(3).map(|line| (*line).to_owned()));
    notices.extend([
        String::new(), "--- Upstream data license (MPL-2.0) ---".into(),
        format!("Source: {UPSTREAM_PSL}/LICENSE"), format!("SHA-256: {PSL_LICENSE_HASH}"),
        String::from_utf8(license)?, String::new(),
        "The following source sections preserve the original UTF-8 bytes. Read the stated byte count after the heading LF.".into(),
    ]);
    for (name, bytes) in [
        ("public_suffix_list.dat", upstream),
        ("data/rules.txt", rules),
        ("src/list.rs", generated),
    ] {
        let len = bytes.len();
        let text = String::from_utf8(bytes)?;
        notices.extend([
            String::new(),
            format!("--- PSL source: {name} ({len} bytes) ---"),
            text,
        ]);
    }
    Ok(())
}

fn psl_notices(
    root: &Path,
    packages: &[&Value],
    notices: &mut Vec<String>,
    missing: &mut Vec<String>,
) {
    for package in packages.iter().filter(|package| package["name"] == "psl") {
        let version = package["version"].as_str().unwrap_or_default();
        let label = format!("=== Embedded data: Public Suffix List in psl {version} ===");
        match psl_evidence(root, package, &label, notices) {
            Ok(()) => missing.extend([
                String::new(), label,
                "- The verified upstream list, notice, license, packaged rules and generated source are included in the notices. Review distribution obligations before publication.".into(),
            ]),
            Err(error) => {
                notices.extend([
                    String::new(), label.clone(), "Upstream project: https://publicsuffix.org/".into(),
                    "The pinned data snapshot and license supplement could not be verified.".into(),
                ]);
                let reason = if error.downcast_ref::<io::Error>().is_some() {
                    "Missing or unreadable PSL evidence file.".into()
                } else {
                    error.to_string()
                };
                missing.extend([String::new(), label, format!("- {reason}"),
                    "- Confirm the upstream list revision and the matching data notice and license.".into()]);
            }
        }
    }
}

fn write_reports(output: &Path, reports: [(&str, Vec<String>); 2]) -> Result<()> {
    fs::create_dir_all(output)?;
    let mut stages = Vec::new();
    for (name, lines) in reports {
        let mut stage = tempfile::Builder::new()
            .prefix(&format!(".{name}."))
            .suffix(".tmp")
            .tempfile_in(output)?;
        stage.write_all(lines.join("\n").as_bytes())?;
        stage.write_all(b"\n")?;
        stages.push((output.join(name), stage));
    }
    for (path, stage) in stages {
        stage.persist(path)?;
    }
    Ok(())
}

pub fn run(root: &Path, vendor: bool) -> Result<()> {
    let mut command = Command::new("cargo");
    command
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--filter-platform",
            TARGET,
            "--format-version",
            "1",
        ])
        .current_dir(root);
    if vendor {
        command.args([
            "--config",
            "source.crates-io.replace-with=\"vendored-sources\"",
            "--config",
            "source.vendored-sources.directory=\"target/locked-vendor/sources\"",
        ]);
    }
    let result = command.output().context("Could not run Cargo metadata")?;
    if !result.status.success() {
        let code = result
            .status
            .code()
            .map_or_else(|| "null".into(), |code| code.to_string());
        bail!(
            "Cargo could not resolve locked Windows metadata offline (exit {code}). Restore locked dependencies before generating notices."
        );
    }
    let metadata: Value = serde_json::from_slice(&result.stdout)?;
    let packages = selected_packages(&metadata)?;
    if vendor {
        let vendor = root.join(VENDOR_DIR).canonicalize()?;
        for package in packages.iter().filter(|package| registry(package)) {
            ensure!(
                inside(&vendor, &manifest(package)?.canonicalize()?),
                "Cargo resolved a registry dependency outside the selected vendor tree."
            );
        }
    }
    let mut notices = vec![
        "Insomnium Windows third-party notices".into(),
        format!("Target: {TARGET}"),
        format!("Selected Cargo dependencies including build dependencies: {}", packages.len()),
        "License declarations come from Cargo metadata. Package files and generic SPDX reference texts are identified separately.".into(),
        if vendor { "Source resolution: locked Windows graph from vendored sources." } else { "Source resolution: locked Windows graph from the local Cargo cache." }.into(),
        format!("See {MISSING_NAME} for unresolved crate and embedded-resource attribution."),
        "Git for Windows is installed separately for optional Git actions.".into(),
        format!(
            "The portable artifact includes Grafana k6 v2.4.0 for collection Runner scripts and performance tests. See {} for the GNU Affero General Public License v3.0. Corresponding source: {}",
            crate::release::K6_LICENSE_NAME,
            crate::release::K6_SOURCE,
        ),
    ];
    let mut missing = vec![
        "Insomnium Windows third-party license file gaps".into(),
        format!("Target: {TARGET}"),
    ];
    let patterns = Patterns::new()?;
    let standards = standard_texts(root, &packages)?;
    let mut used = BTreeSet::new();
    let mut gaps = 0;
    let mut supplemented = 0;
    for package in &packages {
        let label = format!("{} {}", text(package, "name")?, text(package, "version")?);
        let license = package["license"].as_str();
        let (files, mut warnings) = package_texts(package, &patterns)?;
        let has_package_text = files.iter().any(|file| file.package_license);
        notices.extend([
            String::new(),
            format!("=== {label} ==="),
            format!("Declared license: {}", license.unwrap_or("(none)")),
        ]);
        for file in files {
            notices.extend([String::new(), format!("--- {} ---", file.label), file.text]);
        }
        if !has_package_text {
            let ids = patterns.declared_ids(license);
            let (found, unavailable): (Vec<_>, Vec<_>) = ids
                .iter()
                .copied()
                .partition(|id| standards.contains_key(id));
            let published = match published_attribution(root, package) {
                Ok(evidence) => evidence,
                Err(error) => {
                    warnings.push(format!("Pinned published license evidence failed: {error}"));
                    None
                }
            };
            if let Some(evidence) = published {
                notices.extend([String::new(), evidence]);
            } else if let Some(upstream) = crate::evidence::upstream(root, package)? {
                notices.extend([String::new(), upstream]);
                if !found.is_empty() {
                    used.extend(found.iter().copied());
                    notices.push(format!(
                        "Additional standard texts: {} (see appendix).",
                        found.join(", ")
                    ));
                }
            } else {
                warnings.push(
                    "No package-level license text file found in the published crate.".into(),
                );
                if !found.is_empty() {
                    used.extend(found.iter().copied());
                    supplemented += 1;
                    let names = found.join(", ");
                    notices.push(format!(
                        "Generic SPDX reference text: {names} (see appendix)."
                    ));
                    warnings.push(format!("Generic reference supplied for {names}. Crate-specific attribution and notices still require review."));
                }
                if ids.is_empty() {
                    warnings.push("No generic reference selected for this absent or unsupported license expression.".into());
                }
                if !unavailable.is_empty() {
                    warnings.push(format!(
                        "No verified local generic text for {}.",
                        unavailable.join(", ")
                    ));
                }
            }
        }
        if !warnings.is_empty() {
            gaps += 1;
            missing.extend([
                String::new(),
                format!("{label} ({})", license.unwrap_or("no license declaration")),
            ]);
            missing.extend(warnings.into_iter().map(|warning| format!("- {warning}")));
        }
    }
    missing.insert(2, format!("Dependencies with gaps: {gaps}"));
    missing.insert(
        3,
        format!("Dependencies supplemented with generic text: {supplemented}"),
    );
    if !used.is_empty() {
        notices.extend([
            String::new(), "=== Generic SPDX reference texts ===".into(),
            "These standard texts retain any template placeholders and are provided for the declared identifiers.".into(),
            "Crate-specific copyrights, notices, exceptions and other requirements must be verified separately.".into(),
        ]);
        for id in used {
            let text = &standards[id];
            notices.extend([
                String::new(),
                format!("--- {id} (generic) ---"),
                format!("Source: {}", text.label),
                format!("SHA-256 (LF): {}", text.digest),
                text.text.clone(),
            ]);
        }
    }
    ensure!(
        !packages
            .iter()
            .any(|package| package["name"] == "gpui-component-assets"),
        "Reintroducing the GPUI SVG bundle requires a separate asset inventory and verified notices."
    );
    psl_notices(root, &packages, &mut notices, &mut missing);
    write_reports(
        &root.join("target/release"),
        [(NOTICE_NAME, notices), (MISSING_NAME, missing)],
    )?;
    println!(
        "Wrote Windows notices for {} dependencies ({gaps} with gaps) to target/release.",
        packages.len()
    );
    Ok(())
}

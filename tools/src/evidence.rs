use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};
use walkdir::WalkDir;

const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";
const ACCESSKIT_REPO: &str = "https://github.com/AccessKit/accesskit";
const ADAPTER_REVISION: &str = "6d0a5fef47a2b4a4395b8689eb6db9d35874f7f8";
const ACCESSKIT_LICENSES: &[(&str, &str)] = &[
    (
        "LICENSE-MIT",
        "23f18e03dc49df91622fe2a76176497404e46ced8a715d9d2b67a7446571cca3",
    ),
    (
        "LICENSE-APACHE",
        "62c7a1e35f56406896d7aa7ca52d0cc0d272ac022b5d2796e7d6905db8a3636a",
    ),
    (
        "LICENSE.chromium",
        "845022e0c1db1abb41a6ba4cd3c4b674ec290f3359d9d3c78ae558d4c0ed9308",
    ),
];
const ACCESSKIT: &[(&str, &str)] = &[
    (
        "lib",
        "3014e8b9d23833a52dfb9ef8a69b8f4aebeb8ae431d7571b351e682aa73080ea",
    ),
    (
        "geometry",
        "2f2c37da6a856f1463c593bd2c01d07f237951556c3f72594cb05a2561afa7ed",
    ),
];
const CONSUMER: &[(&str, &str)] = &[
    (
        "lib",
        "3791dbc253d60a2c5dc7020b6f49e483d3ea3f7d8ff4244966e1bd9c08270581",
    ),
    (
        "text",
        "8f348b42c8683b5c8c25d4ec85cc6887242558eca3e1ecb2bbfe9f38b7307d0e",
    ),
    (
        "node",
        "e5711fe255e611dc527c09a6b803c4ace3effecdab7c3a0712a92123718c38f1",
    ),
    (
        "iterators",
        "454de6ccb571e7bd831c721b8ba4eb76dbefbe97043abfc727b917c2bcc28a1a",
    ),
    (
        "filters",
        "0511ef395f702095a0add38d3659492bf646dfd120eaa75232275bcfadb963b3",
    ),
];
const WINDOWS: &[(&str, &str)] = &[
    (
        "lib",
        "8a6f20ed5354c9834d88a59091c764f65aa31359f81c57386fe06e9d806e9396",
    ),
    (
        "window_handle",
        "dec1d78c81784a18c50f066e89d57d0fe02a7c9199a11e47a0833f8b9113d8c2",
    ),
    (
        "util",
        "9a8eda748e568ea480d7bc5d406d868f4ca0fd245ed18557707d219d43ddcd9a",
    ),
    (
        "context",
        "c03df25bdec7f70c0b2fd90ea5308d9dc27032bec73005ac57712d33f12e6a73",
    ),
    (
        "node",
        "97c73e0e11eadc2fcd01c98f1cd3ec24541c89e1dd9c4a753ea09deddaa01c6e",
    ),
];

fn absolute(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => (),
            Component::ParentDir => {
                result.pop();
            }
            _ => result.push(part.as_os_str()),
        }
    }
    Ok(result)
}

fn outside_git(path: &Path) -> bool {
    !path
        .components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
}

fn comparable(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
    }
}

fn checked_text(path: &Path, limit: u64, sha256: Option<&str>) -> Result<String> {
    let path = absolute(path)?;
    ensure!(outside_git(&path), "Unexpected evidence path");
    let canonical = fs::canonicalize(&path)?;
    ensure!(
        outside_git(&canonical) && comparable(&canonical) == comparable(&path),
        "Unexpected evidence path"
    );
    let metadata = fs::metadata(&path)?;
    ensure!(
        metadata.is_file() && metadata.len() > 0 && metadata.len() <= limit,
        "Invalid evidence file size"
    );
    let mut bytes = Vec::new();
    fs::File::open(&path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == metadata.len(),
        "Evidence size changed"
    );
    if let Some(hash) = sha256 {
        ensure!(
            format!("{:x}", Sha256::digest(&bytes)) == hash,
            "Evidence bytes differ from the audited snapshot"
        );
    }
    Ok(String::from_utf8(bytes)?)
}

fn package(path: &Path, limit: u64) -> Result<toml::Value> {
    let manifest: toml::Value = toml::from_str(&checked_text(path, limit, None)?)?;
    Ok(manifest.get("package").context("Missing package")?.clone())
}

fn package_matches(package: &toml::Value, crate_info: &Value) -> bool {
    ["name", "version", "repository", "license"]
        .iter()
        .all(|key| package.get(*key).and_then(toml::Value::as_str) == crate_info[*key].as_str())
}

fn crate_folder(crate_info: &Value) -> Result<PathBuf> {
    ensure!(crate_info["source"] == REGISTRY, "Unexpected crate source");
    let path = Path::new(
        crate_info["manifest_path"]
            .as_str()
            .context("Missing manifest path")?,
    );
    ensure!(
        path.file_name().is_some_and(|name| name == "Cargo.toml"),
        "Unexpected manifest name"
    );
    absolute(path.parent().context("Missing manifest directory")?)
}

fn vcs_matches(folder: &Path, revision: &str, path: &str, missing_path_ok: bool) -> Result<bool> {
    let vcs: Value = serde_json::from_str(&checked_text(
        &folder.join(".cargo_vcs_info.json"),
        4096,
        None,
    )?)?;
    let dirty = &vcs["git"]["dirty"];
    let dirty = match dirty {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::String(value) => !value.is_empty(),
        Value::Number(value) => value.as_f64() != Some(0.0),
        _ => true,
    };
    let actual_path = if vcs["path_in_vcs"].is_null() && missing_path_ok {
        Some("")
    } else {
        vcs["path_in_vcs"].as_str()
    };
    Ok(vcs["git"]["sha1"] == revision && !dirty && actual_path == Some(path))
}

fn first_units(text: &str, limit: usize) -> &str {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > limit {
            return &text[..index];
        }
    }
    text
}

fn accesskit(root: &Path, krate: &Value) -> Result<Option<String>> {
    let (version, revision, path, sources) = match krate["name"].as_str() {
        Some("accesskit") => (
            "0.25.2",
            "f3026222559c7f5f46d8f25cb7404de68eb149f0",
            "accesskit",
            ACCESSKIT,
        ),
        Some("accesskit_consumer") => ("0.39.3", ADAPTER_REVISION, "accesskit_consumer", CONSUMER),
        Some("accesskit_windows") => ("0.35.3", ADAPTER_REVISION, "adapters/windows", WINDOWS),
        _ => return Ok(None),
    };
    if krate["version"] != version
        || krate["repository"] != ACCESSKIT_REPO
        || krate["license"] != "MIT OR Apache-2.0"
    {
        return Ok(None);
    }
    let folder = crate_folder(krate)?;
    if !vcs_matches(&folder, revision, path, false)?
        || !package_matches(&package(&folder.join("Cargo.toml"), 32 * 1024)?, krate)
    {
        return Ok(None);
    }
    let copyright = Regex::new(r"(?m)^// Copyright [^\r\n]+")?;
    let mut attribution = Vec::new();
    let mut chromium = false;
    for (stem, hash) in sources {
        let text = checked_text(
            &folder.join("src").join(format!("{stem}.rs")),
            512 * 1024,
            Some(hash),
        )?;
        let head = first_units(&text, 4096);
        chromium |= head.contains("LICENSE.chromium");
        for found in copyright.find_iter(head) {
            let line = found.as_str()[3..].to_owned();
            if !attribution.contains(&line) {
                attribution.push(line);
            }
        }
    }
    if attribution.is_empty() || !chromium {
        return Ok(None);
    }
    let source = format!("{ACCESSKIT_REPO}/blob/{revision}");
    let mut lines = vec![
        "--- AccessKit upstream license evidence ---".into(),
        format!("Published crate source: {ACCESSKIT_REPO}/tree/{revision}/{path}"),
        "Copyright notices from verified crate source headers:".into(),
    ];
    lines.extend(attribution);
    lines.push(String::new());
    for (name, hash) in ACCESSKIT_LICENSES {
        let text = checked_text(
            &root.join("tools/accesskit-licenses").join(name),
            32 * 1024,
            Some(hash),
        )?;
        lines.push(format!(
            "--- {name} ({source}/{name}) ---\nSHA-256: {hash}\n{text}"
        ));
    }
    Ok(Some(lines.join("\n")))
}

fn verify_sources(folder: &Path, expected: &Value) -> Result<()> {
    let dirs: Vec<&str> = match expected["sourceDirectories"].as_array() {
        Some(values) => values
            .iter()
            .map(|v| v.as_str().context("Invalid source directory"))
            .collect::<Result<_>>()?,
        None => vec!["src"],
    };
    let valid = Regex::new(r"^[a-z][a-z0-9_-]*$")?;
    ensure!(
        !dirs.is_empty()
            && dirs.len() <= 8
            && dirs.iter().collect::<HashSet<_>>().len() == dirs.len()
            && dirs.iter().all(|dir| valid.is_match(dir)),
        "Invalid matched source directories"
    );
    let mut entries = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("Invalid source name"))?;
        ensure!(
            !kind.is_symlink() && (!kind.is_dir() || dirs.contains(&name.as_str())),
            "Unexpected package layout"
        );
        if kind.is_file() && name.ends_with(".rs") {
            entries.push(name);
        }
    }
    for dir in &dirs {
        for entry in WalkDir::new(folder.join(dir)).follow_links(false) {
            let entry = entry?;
            let kind = entry.file_type();
            ensure!(kind.is_file() || kind.is_dir(), "Unexpected source entry");
            if kind.is_file() {
                let relative = entry.path().strip_prefix(folder)?;
                let parts = relative
                    .iter()
                    .map(|part| part.to_str().context("Invalid source name"))
                    .collect::<Result<Vec<_>>>()?;
                entries.push(parts.join("/"));
            }
        }
    }
    entries.sort();
    let proofs = expected["sourceProofs"]
        .as_array()
        .context("Missing source proofs")?;
    let mut files = proofs
        .iter()
        .map(|p| p["file"].as_str().context("Missing source file"))
        .collect::<Result<Vec<_>>>()?;
    files.sort();
    ensure!(
        !entries.is_empty() && entries.iter().map(String::as_str).eq(files),
        "Published source files differ"
    );
    for proof in proofs {
        checked_text(
            &folder.join(proof["file"].as_str().context("Missing source file")?),
            512 * 1024,
            Some(proof["sha256"].as_str().context("Missing source hash")?),
        )?;
    }
    Ok(())
}

fn dependency(root: &Path, krate: &Value) -> Result<Option<String>> {
    let evidence: Value =
        serde_json::from_str(include_str!("../dependency-licenses/evidence.json"))?;
    let Some(expected) = evidence
        .as_array()
        .and_then(|entries| entries.iter().find(|e| e["name"] == krate["name"]))
    else {
        return Ok(None);
    };
    if ["version", "repository", "license"]
        .iter()
        .any(|key| krate[*key] != expected[*key])
    {
        return Ok(None);
    }
    let folder = crate_folder(krate)?;
    if !package_matches(&package(&folder.join("Cargo.toml"), 128 * 1024)?, krate)
        || !vcs_matches(
            &folder,
            expected["revision"].as_str().context("Missing revision")?,
            expected["path"].as_str().context("Missing path")?,
            true,
        )?
    {
        return Ok(None);
    }
    let proof = &expected["proof"];
    let packaged = checked_text(
        &folder.join(proof["file"].as_str().context("Missing proof file")?),
        512 * 1024,
        Some(proof["sha256"].as_str().context("Missing proof hash")?),
    )?;
    if let Some(hash) = proof["upstreamSha256"].as_str() {
        ensure!(
            format!(
                "{:x}",
                Sha256::digest(packaged.replace("\r\n", "\n").as_bytes())
            ) == hash,
            "Upstream proof differs"
        );
    }
    let source_revision = expected["sourceRevision"].as_str();
    if source_revision.is_some() {
        verify_sources(&folder, expected)?;
    }
    let repository = expected["repository"]
        .as_str()
        .context("Missing repository")?;
    let (scheme, rest) = repository.split_once("://").context("Invalid repository")?;
    let mut parts = rest.split('/');
    let host = parts.next().context("Invalid repository")?;
    let owner = parts.next().context("Invalid repository")?;
    let project = parts.next().context("Invalid repository")?;
    let blob = if host == "gitlab.redox-os.org" {
        "/-/blob/"
    } else {
        "/blob/"
    };
    let revision = format!(
        "{scheme}://{host}/{owner}/{project}{blob}{}",
        source_revision.unwrap_or(expected["revision"].as_str().context("Missing revision")?)
    );
    let mut lines = Vec::new();
    lines.push(
        if source_revision.is_some() {
            "--- Byte-matched upstream source license evidence ---"
        } else {
            "--- Published-revision upstream license evidence ---"
        }
        .into(),
    );
    if let Some(source_revision) = source_revision {
        lines.push(format!(
            "Registry crate VCS revision: {}",
            expected["revision"].as_str().unwrap_or_default()
        ));
        lines.push(format!("Upstream source revision: {source_revision}"));
        let count = expected["sourceProofs"]
            .as_array()
            .context("Missing source proofs")?
            .len();
        lines.push(format!("The original manifest and all {count} packaged source files match the source revision byte for byte."));
        if expected["licenseAddedLater"] == true {
            lines.push("The license file was added after the published crate revision. The upstream notice is reproduced verbatim without adding a copyright statement.".into());
        }
    }
    lines.push(format!(
        "Verified crate source file: {revision}/{}",
        proof["path"].as_str().context("Missing proof path")?
    ));
    lines.push(format!(
        "Published crate file SHA-256: {}",
        proof["sha256"].as_str().context("Missing proof hash")?
    ));
    if let Some(hash) = proof["upstreamSha256"].as_str() {
        lines.push(format!(
            "Upstream file SHA-256 (after matching CRLF to LF): {hash}"
        ));
    }
    lines.push("Files below are verbatim upstream evidence. A license notice may refer to additional license text.".into());
    lines.push(String::new());
    for file in expected["files"]
        .as_array()
        .context("Missing license files")?
    {
        let path = file["path"].as_str().context("Missing license path")?;
        let hash = file["sha256"].as_str().context("Missing license hash")?;
        let text = checked_text(
            &root
                .join("tools/dependency-licenses")
                .join(format!("{hash}.txt")),
            32 * 1024,
            Some(hash),
        )?;
        lines.push(format!(
            "--- {path} ({revision}/{path}) ---\nSHA-256: {hash}\n{text}"
        ));
    }
    Ok(Some(lines.join("\n")))
}

pub fn upstream(root: &Path, krate: &Value) -> Result<Option<String>> {
    if !outside_git(root) {
        bail!("Unexpected repository root");
    }
    Ok(accesskit(root, krate)
        .ok()
        .flatten()
        .or_else(|| dependency(root, krate).ok().flatten()))
}

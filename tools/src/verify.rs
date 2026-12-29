use anyhow::{Context, Result, bail, ensure};
use flate2::read::MultiGzDecoder;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File, Metadata},
    io::{self, BufReader, Read},
    path::{Path, PathBuf},
};

const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";
const BLOCK: usize = 512;
const MAX_TAR_EXTENSION: u64 = 1024 * 1024;

pub struct Package {
    pub name: String,
    pub version: String,
    pub archive: String,
    pub checksum: String,
}

impl Package {
    fn folder(&self) -> String {
        format!("{}-{}", self.name, self.version)
    }
}

pub fn packages(root: &Path) -> Result<Vec<Package>> {
    let lock = root.join("Cargo.lock");
    let lock: toml::Value = toml::from_str(&fs::read_to_string(&lock)?)?;
    let records = lock
        .get("package")
        .and_then(toml::Value::as_array)
        .context("Cargo.lock has no package list")?;
    let valid_name = Regex::new(r"\A[A-Za-z0-9_-]+\z")?;
    let valid_version = Regex::new(r"\A[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.+-]+)?\z")?;
    let valid_checksum = Regex::new(r"\A[0-9a-f]{64}\z")?;
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for record in records {
        let record = record
            .as_table()
            .context("Cargo.lock contains an invalid package record")?;
        let Some(source) = record.get("source") else {
            continue;
        };
        if source.as_str() == Some("") {
            continue;
        }
        ensure!(
            source.as_str() == Some(REGISTRY),
            "Only the crates.io registry is supported for vendoring"
        );
        let field = |key, pattern: &Regex| {
            record
                .get(key)
                .and_then(toml::Value::as_str)
                .filter(|value| pattern.is_match(value))
                .context("Cargo.lock contains an invalid registry package identity")
        };
        let name = field("name", &valid_name)?;
        let version = field("version", &valid_version)?;
        let checksum = field("checksum", &valid_checksum)?;
        let folder = format!("{name}-{version}");
        ensure!(
            seen.insert(folder.to_ascii_lowercase()),
            "Duplicate vendor directory: {folder}"
        );
        result.push(Package {
            name: name.to_owned(),
            version: version.to_owned(),
            archive: format!("{folder}.crate"),
            checksum: checksum.to_owned(),
        });
    }
    Ok(result)
}

fn safe_path(name: &str) -> bool {
    name.split('/').all(|part| {
        !part.is_empty()
            && !part.ends_with(['.', ' '])
            && !part.eq_ignore_ascii_case(".git")
            && !part.contains(['\\', ':', '<', '>', '|', '"', '*', '?'])
            && !part.bytes().any(|byte| byte < 32)
    })
}

fn checked_path(path: &Path, directory: bool) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let kind = if directory { "directory" } else { "file" };
    let failure = || format!("Expected a regular {kind}: {}", absolute.display());
    let meta = fs::symlink_metadata(&absolute).with_context(failure)?;
    ensure!(
        !is_link(&meta)
            && if directory {
                meta.is_dir()
            } else {
                meta.is_file()
            },
        "{}",
        failure()
    );
    let canonical = absolute.canonicalize().with_context(failure)?;
    ensure!(
        comparable_path(&canonical) == comparable_path(&absolute),
        "{}",
        failure()
    );
    Ok(canonical)
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn comparable_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(text) = path.to_str() {
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(disk) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(disk);
        }
    }
    path.to_owned()
}

fn names(directory: &Path) -> Result<Vec<String>> {
    fs::read_dir(directory)?
        .map(|entry| {
            entry?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("Non-Unicode path in {}", directory.display()))
        })
        .collect()
}

fn exact_entries(
    names: impl IntoIterator<Item = impl AsRef<str>>,
    expected: impl IntoIterator<Item = impl AsRef<str>>,
    label: &str,
) -> Result<()> {
    let mut remaining: BTreeSet<String> = expected
        .into_iter()
        .map(|name| name.as_ref().to_owned())
        .collect();
    for name in names {
        let name = name.as_ref();
        ensure!(
            remaining.remove(name),
            "Unexpected entry in {label}: {name}"
        );
    }
    if let Some(name) = remaining.first() {
        bail!("Missing entry in {label}: {name}");
    }
    Ok(())
}

fn hash_reader(reader: &mut impl Read) -> Result<String> {
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            return Ok(format!("{:x}", digest.finalize()));
        }
        digest.update(&buffer[..count]);
    }
}

pub fn hash_file(path: &Path) -> Result<String> {
    let path = checked_path(path, false)?;
    hash_reader(&mut File::open(path)?)
}

fn tar_field(bytes: &[u8]) -> &[u8] {
    bytes.split(|&byte| byte == 0).next().unwrap_or_default()
}

fn tar_number(bytes: &[u8]) -> Result<u64> {
    if bytes[0] & 0x80 != 0 {
        ensure!(bytes[0] & 0x40 == 0, "Negative TAR number");
        return bytes
            .iter()
            .enumerate()
            .try_fold(0_u64, |value, (index, &byte)| {
                value
                    .checked_mul(256)
                    .and_then(|value| {
                        value.checked_add(u64::from(if index == 0 { byte & 0x7f } else { byte }))
                    })
                    .context("TAR number exceeds 64 bits")
            });
    }
    let text = std::str::from_utf8(bytes)?.trim_matches([' ', '\0']);
    ensure!(!text.is_empty(), "Missing TAR number");
    u64::from_str_radix(text, 8).context("Invalid TAR number")
}

fn tar_name(header: &[u8; BLOCK]) -> Result<String> {
    let name = std::str::from_utf8(tar_field(&header[..100]))?;
    if &header[257..263] == b"ustar\0" {
        let prefix = std::str::from_utf8(tar_field(&header[345..500]))?;
        if !prefix.is_empty() {
            return Ok(format!("{prefix}/{name}"));
        }
    }
    Ok(name.to_owned())
}

#[derive(Default)]
struct ExtendedTar {
    path: Option<String>,
    size: Option<u64>,
}

fn parse_pax(mut data: &[u8], extensions: &mut ExtendedTar, global: bool) -> Result<()> {
    while !data.is_empty() {
        let space = data
            .iter()
            .position(|&byte| byte == b' ')
            .context("Invalid PAX record length")?;
        let count: usize = std::str::from_utf8(&data[..space])?.parse()?;
        ensure!(
            count > space + 2 && count <= data.len(),
            "Invalid PAX record bounds"
        );
        ensure!(data[count - 1] == b'\n', "Invalid PAX record terminator");
        let assignment = &data[space + 1..count - 1];
        let equals = assignment
            .iter()
            .position(|&byte| byte == b'=')
            .context("Invalid PAX assignment")?;
        let value = &assignment[equals + 1..];
        match &assignment[..equals] {
            b"path" => {
                ensure!(!global && extensions.path.is_none(), "Unexpected PAX path");
                extensions.path = Some(std::str::from_utf8(value)?.to_owned());
            }
            b"size" => {
                ensure!(!global && extensions.size.is_none(), "Unexpected PAX size");
                extensions.size = Some(std::str::from_utf8(value)?.parse()?);
            }
            key if key == b"linkpath" || key.starts_with(b"GNU.sparse.") => {
                bail!("Unsupported PAX file type");
            }
            _ => {}
        }
        data = &data[count..];
    }
    Ok(())
}

fn skip(reader: &mut impl Read, count: u64) -> Result<()> {
    let read = io::copy(&mut reader.take(count), &mut io::sink())?;
    ensure!(read == count, "Invalid TAR member bounds in locked archive");
    Ok(())
}

fn tar_files(mut reader: impl Read, folder: &str) -> Result<BTreeMap<String, String>> {
    let prefix = format!("{folder}/");
    let mut result = BTreeMap::new();
    let mut folded = HashSet::new();
    let mut extensions = ExtendedTar::default();
    loop {
        let mut header = [0; BLOCK];
        reader
            .read_exact(&mut header)
            .context("Truncated TAR header")?;
        if header == [0; BLOCK] {
            ensure!(
                extensions.path.is_none() && extensions.size.is_none(),
                "Unapplied TAR extension"
            );
            let mut rest = [0; 8192];
            loop {
                let count = reader.read(&mut rest)?;
                if count == 0 {
                    return Ok(result);
                }
                ensure!(
                    rest[..count].iter().all(|&byte| byte == 0),
                    "Data after TAR end"
                );
            }
        }
        let checksum = header[..148]
            .iter()
            .chain(&header[156..])
            .map(|&byte| u64::from(byte))
            .sum::<u64>()
            + 8 * u64::from(b' ');
        ensure!(
            tar_number(&header[148..156])? == checksum,
            "Invalid TAR header checksum"
        );
        let header_size = tar_number(&header[124..136])?;
        let kind = header[156];
        let length = if matches!(kind, b'x' | b'g' | b'L') {
            ensure!(
                header_size <= MAX_TAR_EXTENSION,
                "TAR extension exceeds 1 MiB"
            );
            let mut body = vec![0; header_size as usize];
            reader.read_exact(&mut body)?;
            if kind == b'L' {
                ensure!(extensions.path.is_none(), "Duplicate TAR path extension");
                extensions.path = Some(std::str::from_utf8(tar_field(&body))?.to_owned());
            } else {
                parse_pax(&body, &mut extensions, kind == b'g')?;
            }
            header_size
        } else {
            let name = match extensions.path.take() {
                Some(path) => path,
                None => tar_name(&header)?,
            };
            let length = extensions.size.take().unwrap_or(header_size);
            if kind == b'5' {
                let directory = name.strip_suffix('/').unwrap_or(&name);
                ensure!(
                    length == 0
                        && (directory == folder
                            || directory.strip_prefix(&prefix).is_some_and(safe_path)),
                    "Unsafe TAR directory path: {name}"
                );
            } else {
                ensure!(matches!(kind, 0 | b'0'), "Unsupported TAR member type");
                let export = name.strip_prefix(&prefix).filter(|name| safe_path(name));
                let name = export.context("Unsafe TAR member path")?;
                let key = name.to_lowercase();
                ensure!(
                    key != ".cargo-checksum.json" && folded.insert(key),
                    "Unsafe or duplicate path in locked archive"
                );
                let leaf = name.rsplit('/').next().unwrap_or_default();
                if matches!(leaf, ".gitignore" | ".gitattributes") || name == ".cargo-ok" {
                    skip(&mut reader, length)?;
                } else {
                    let mut data = (&mut reader).take(length);
                    let digest = hash_reader(&mut data)?;
                    ensure!(
                        data.limit() == 0,
                        "Invalid TAR member bounds in locked archive"
                    );
                    result.insert(name.to_owned(), digest);
                }
            }
            length
        };
        skip(
            &mut reader,
            (BLOCK as u64 - length % BLOCK as u64) % BLOCK as u64,
        )?;
    }
}

fn archive_manifest(path: &Path, package: &Package) -> Result<BTreeMap<String, String>> {
    let path = checked_path(path, false)?;
    let bytes = fs::read(path)?;
    ensure!(
        format!("{:x}", Sha256::digest(&bytes)) == package.checksum,
        "Locked archive checksum mismatch: {}",
        package.archive
    );
    let folder = package.folder();
    let entries = if bytes.starts_with(&[0x1f, 0x8b]) {
        tar_files(MultiGzDecoder::new(bytes.as_slice()), &folder)
    } else {
        tar_files(bytes.as_slice(), &folder)
    }
    .with_context(|| format!("Invalid locked archive: {}", package.archive))?;
    ensure!(
        entries.contains_key("Cargo.toml"),
        "Locked archive has no Cargo.toml: {}",
        package.archive
    );
    Ok(entries)
}

fn inventory(directory: &Path, prefix: &str, files: &mut Vec<String>) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let leaf = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("Non-Unicode path in {}", directory.display()))?;
        let name = format!("{prefix}{leaf}");
        ensure!(
            !leaf.contains('/') && safe_path(&leaf),
            "Unsafe path in vendor tree: {name}"
        );
        let kind = entry.file_type()?;
        if kind.is_dir() {
            let directory = checked_path(&entry.path(), true)?;
            let before = files.len();
            inventory(&directory, &format!("{name}/"), files)?;
            ensure!(files.len() > before, "Unexpected empty directory: {name}");
        } else if kind.is_file() {
            checked_path(&entry.path(), false)?;
            files.push(name);
        } else {
            bail!("Unsupported vendor file type: {name}");
        }
    }
    Ok(())
}

pub fn verify(folder: &Path, packages: &[Package]) -> Result<()> {
    let folder = checked_path(folder, true)?;
    let sources = checked_path(&folder.join("sources"), true)?;
    let archives = checked_path(&folder.join("archives"), true)?;
    exact_entries(names(&folder)?, ["sources", "archives"], "vendor root")?;
    exact_entries(
        names(&sources)?,
        packages.iter().map(Package::folder),
        "vendor sources",
    )?;
    exact_entries(
        names(&archives)?,
        packages.iter().map(|package| &package.archive),
        "vendor archives",
    )?;
    for package in packages {
        let name = package.folder();
        let directory = checked_path(&sources.join(&name), true)?;
        let expected = archive_manifest(&archives.join(&package.archive), package)?;
        let checksum = checked_path(&directory.join(".cargo-checksum.json"), false)?;
        let manifest: Value = serde_json::from_reader(BufReader::new(File::open(checksum)?))?;
        ensure!(
            manifest.get("package").and_then(Value::as_str) == Some(package.checksum.as_str()),
            "Invalid Cargo checksum manifest: {name}"
        );
        let manifest = manifest
            .get("files")
            .and_then(Value::as_object)
            .with_context(|| format!("Invalid Cargo checksum manifest: {name}"))?;
        exact_entries(
            manifest.keys(),
            expected.keys(),
            &format!("{name} checksum manifest"),
        )?;
        let mut files = Vec::new();
        inventory(&directory, "", &mut files)?;
        exact_entries(
            files,
            std::iter::once(".cargo-checksum.json").chain(expected.keys().map(String::as_str)),
            &name,
        )?;
        for (file, hash) in expected {
            ensure!(
                manifest.get(&file).and_then(Value::as_str) == Some(hash.as_str())
                    && hash_file(&directory.join(&file))? == hash,
                "Vendor file checksum mismatch: {name}/{file}"
            );
        }
    }
    Ok(())
}

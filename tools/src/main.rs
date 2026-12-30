mod evidence;
mod notices;
mod release;
mod verify;

use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};
use verify::Package;

#[test]
#[ignore = "requires the application's locked itoa archive and sparse index in the Cargo cache"]
fn offline_vendor_is_repeatable_and_refuses_modified_inputs() -> Result<()> {
    let app = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let package = verify::packages(app)?
        .into_iter()
        .find(|p| p.name == "itoa")
        .context("Missing itoa in application lockfile")?;
    let fixture = tempfile::tempdir()?;
    let root = &fixture.path().canonicalize()?;
    fs::create_dir(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "")?;
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nitoa='={}'\n",
            package.version
        ),
    )?;
    let lock = format!(
        "version = 4\n[[package]]\nname='fixture'\nversion='0.1.0'\ndependencies=['itoa']\n[[package]]\nname='itoa'\nversion='{}'\nsource='registry+https://github.com/rust-lang/crates.io-index'\nchecksum='{}'\n",
        package.version, package.checksum
    );
    fs::write(root.join("Cargo.lock"), &lock)?;
    vendor(root, false)?;
    vendor(root, false)?;
    vendor(root, true)?;
    let tree = root.join("target/locked-vendor");
    let source = tree.join(format!("sources/itoa-{}/src/lib.rs", package.version));
    let original = fs::read(&source)?;
    fs::write(&source, b"modified")?;
    assert!(
        vendor(root, true)
            .unwrap_err()
            .to_string()
            .contains("Vendor file checksum mismatch")
    );
    fs::write(source, original)?;
    let archive = tree.join("archives").join(package.archive);
    fs::write(archive, b"modified")?;
    assert!(
        vendor(root, false)
            .unwrap_err()
            .to_string()
            .contains("Locked archive checksum mismatch")
    );
    assert_eq!(fs::read_to_string(root.join("Cargo.lock"))?, lock);
    Ok(())
}

fn main() -> Result<()> {
    let root = env::current_dir()?.canonicalize()?;
    require_path(&root.join("Cargo.toml"), false)?;
    let args: Vec<_> = env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["vendor"] => vendor(&root, false),
        ["vendor", "--check"] => vendor(&root, true),
        ["dev"] => release::build_dev(&root),
        ["release"] => release::build(&root),
        ["portable", output] => {
            vendor(&root, false)?;
            release::build(&root)?;
            notices::run(&root, true)?;
            release::stage(&root, Path::new(output))
        }
        ["notices"] => notices::run(&root, false),
        ["notices", "--vendor"] => notices::run(&root, true),
        _ => bail!(
            "Usage: insomnium-tools vendor [--check] | dev | release | notices [--vendor] | portable <new-directory>"
        ),
    }
}

fn index_record(name: &str) -> PathBuf {
    let name = name.to_ascii_lowercase();
    let prefix = match name.len() {
        1 | 2 => name.len().to_string(),
        3 => format!("3/{}", &name[..1]),
        _ => format!("{}/{}", &name[..2], &name[2..4]),
    };
    Path::new(&prefix).join(name)
}

fn require_path(path: &Path, dir: bool) -> Result<()> {
    let meta = path
        .symlink_metadata()
        .with_context(|| format!("Missing {}", path.display()))?;
    ensure!(
        (if dir { meta.is_dir() } else { meta.is_file() }) && path.canonicalize()? == path,
        "Unexpected path: {}",
        path.display()
    );
    Ok(())
}

fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn seed(home: &Path, archives: &Path, packages: &[Package]) -> Result<()> {
    let source = env::var_os("CARGO_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|p| p.join(".cargo")))
        .context("Cargo home not found")?;
    let safe = |p: &Path| {
        !p.components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
    };
    ensure!(safe(&source), "Invalid cache");
    let source = source.canonicalize()?;
    ensure!(safe(&source), "Invalid cache");
    let registry = source.join("registry");
    require_path(&registry, true)?;
    let index = registry.join("index");
    require_path(&index, true)?;
    let pattern = regex::Regex::new(r"^index\.crates\.io-[0-9a-f]+$")?;
    let mut entries = fs::read_dir(index)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let key = entry.file_name();
        if !entry.file_type()?.is_dir() || !pattern.is_match(&key.to_string_lossy()) {
            continue;
        }
        let cache = registry.join("cache").join(&key);
        if !cache.try_exists()? {
            continue;
        }
        require_path(&cache, true)?;
        require_path(&entry.path(), true)?;
        let local_index = home.join("registry/index").join(&key);
        let local_cache = home.join("registry/cache").join(&key);
        fs::create_dir_all(&local_index)?;
        fs::create_dir_all(&local_cache)?;
        let config = entry.path().join("config.json");
        require_path(&config, false)?;
        fs::copy(config, local_index.join("config.json"))?;
        for package in packages {
            let record = Path::new(".cache").join(index_record(&package.name));
            let src = entry.path().join(&record);
            let installed = cache.join(&package.archive);
            if !src.try_exists()? || !installed.try_exists()? {
                continue;
            }
            require_path(&src, false)?;
            require_path(&installed, false)?;
            let archive = archives.join(&package.archive);
            if !archive.try_exists()? {
                fs::copy(installed, &archive)?;
                ensure!(
                    verify::hash_file(&archive)? == package.checksum,
                    "Checksum mismatch for {}",
                    package.archive
                );
            }
            fs::copy(archive, local_cache.join(&package.archive))?;
            let dest = local_index.join(record);
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::copy(src, dest)?;
        }
    }
    for package in packages {
        require_path(&archives.join(&package.archive), false)?;
    }
    Ok(())
}

fn vendor(root: &Path, check: bool) -> Result<()> {
    let lock = root.join("Cargo.lock");
    let snapshot = fs::read(&lock)?;
    let packages = verify::packages(root)?;
    let target = root.join("target");
    if !check {
        fs::create_dir_all(&target)?;
    }
    require_path(&target, true)?;
    let destination = target.join("locked-vendor");
    if exists(&destination)? {
        require_path(&destination, true)?;
        verify::verify(&destination, &packages)?;
    } else {
        ensure!(
            !check,
            "No prepared vendor tree. Run the vendor command first."
        );
        let stage = tempfile::Builder::new()
            .prefix(".locked-vendor-")
            .tempdir_in(&target)?;
        let folder = stage.path().join("vendor");
        let archives = folder.join("archives");
        let sources = folder.join("sources");
        let home = stage.path().join("cargo-home");
        let tmp = stage.path().join("tmp");
        for dir in [&archives, &sources, &home, &tmp] {
            fs::create_dir_all(dir)?;
        }
        seed(&home, &archives, &packages)?;
        let mut command = Command::new("cargo");
        for (key, _) in env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("CARGO_")
            {
                command.env_remove(key);
            }
        }
        let output = command
            .current_dir(&tmp)
            .env("CARGO_HOME", home)
            .env("CARGO_TARGET_DIR", stage.path().join("build"))
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_REGISTRIES_CRATES_IO_PROTOCOL", "sparse")
            .env("TMP", &tmp)
            .env("TEMP", &tmp)
            .env("TMPDIR", &tmp)
            .args([
                "vendor",
                "--locked",
                "--offline",
                "--versioned-dirs",
                "--manifest-path",
            ])
            .arg(root.join("Cargo.toml"))
            .arg(sources)
            .output()?;
        ensure!(
            output.status.success(),
            "Offline vendor failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        verify::verify(&folder, &packages)?;
        ensure!(
            fs::read(&lock)? == snapshot,
            "Cargo.lock changed during preparation"
        );
        ensure!(
            !exists(&destination)?,
            "Vendor destination appeared during preparation"
        );
        fs::rename(folder, destination)?;
        stage.close()?;
    }
    ensure!(
        fs::read(lock)? == snapshot,
        "Cargo.lock changed during verification"
    );
    println!(
        "Verified {} locked crates in target/locked-vendor.",
        packages.len()
    );
    Ok(())
}

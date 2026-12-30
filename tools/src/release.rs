use anyhow::{Context, Result, ensure};
use std::{fs, path::Path, process::Command};
use walkdir::WalkDir;

const K6_ARCHIVE: &str =
    "https://github.com/grafana/k6/releases/download/v2.4.0/k6-v2.4.0-windows-amd64.zip";
const K6_ARCHIVE_SHA256: &str = "aaa90b3afc336faf90172c7addf45c4f41305f6f188e3d564f79466e80ac68e3";
const K6_LICENSE: &str = "https://raw.githubusercontent.com/grafana/k6/dd9395906d48437a8d7ab53e309afa47ad8d67e0/LICENSE.md";
const K6_LICENSE_SHA256: &str = "45bd5efa5e66840e253253f3cc172d07213cb812206cda7bb71cd5b9dbd5a985";
pub(super) const K6_LICENSE_NAME: &str = "K6-LICENSE.md";
pub(super) const K6_SOURCE: &str =
    "https://github.com/grafana/k6/archive/dd9395906d48437a8d7ab53e309afa47ad8d67e0.tar.gz";

fn download_verified(dir: &Path, name: &str, url: &str, sha256: &str) -> Result<()> {
    let status = Command::new("curl.exe")
        .current_dir(dir)
        .args([
            "--disable",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            "120",
            "--output",
            name,
            url,
        ])
        .status()
        .with_context(|| format!("Cannot run curl.exe to download {name}"))?;
    ensure!(status.success(), "Download of {name} failed with {status}");
    ensure!(
        crate::verify::hash_file(&dir.join(name))? == sha256,
        "SHA-256 checksum mismatch for {name}"
    );
    Ok(())
}

fn extract_executable(dir: &Path, archive: &str, member: &str) -> Result<()> {
    let status = Command::new("tar.exe")
        .current_dir(dir)
        .args(["-xf", archive, member])
        .status()
        .with_context(|| format!("Cannot run tar.exe to extract {member}"))?;
    ensure!(
        status.success(),
        "Extraction of {member} failed with {status}"
    );
    Ok(())
}

pub fn stage(root: &Path, output: &Path) -> Result<()> {
    use crate::notices::{MISSING_NAME, NOTICE_NAME};
    let release = root.join("target/release");
    let output = std::path::absolute(output)?;
    ensure!(
        !crate::exists(&output)?,
        "Output already exists: {}",
        output.display()
    );
    let parent = output.parent().context("Missing output parent directory")?;
    let staging = tempfile::tempdir_in(parent)?;
    let download = tempfile::tempdir()?;
    download_verified(download.path(), "k6.zip", K6_ARCHIVE, K6_ARCHIVE_SHA256)?;
    download_verified(
        staging.path(),
        K6_LICENSE_NAME,
        K6_LICENSE,
        K6_LICENSE_SHA256,
    )?;
    extract_executable(download.path(), "k6.zip", "k6-v2.4.0-windows-amd64/k6.exe")?;
    let mut sums = String::new();
    for (source, name) in [
        (release.as_path(), "insomnium.exe"),
        (&download.path().join("k6-v2.4.0-windows-amd64"), "k6.exe"),
        (root, "LICENSE"),
        (root, "README.md"),
        (&release, NOTICE_NAME),
        (&release, MISSING_NAME),
    ] {
        let file = staging.path().join(name);
        fs::copy(source.join(name), &file).with_context(|| format!("Cannot stage {name}"))?;
        sums.push_str(&format!("{}  {name}\n", crate::verify::hash_file(&file)?));
    }
    sums.push_str(&format!("{K6_LICENSE_SHA256}  {K6_LICENSE_NAME}\n"));
    fs::write(staging.path().join("SHA256SUMS.txt"), sums)?;
    fs::rename(staging.path(), &output)
        .with_context(|| format!("Cannot publish {}", output.display()))?;
    Ok(())
}

// GPUI 0.2.2 probes each adapter by creating a fully validated device and discarding it.
fn reuse_device(source: &str) -> Result<String> {
    let (prefix, rest) = source
        .split_once("        let adapter =\n            get_adapter(")
        .context("GPUI device initialization changed")?;
    let (_, rest) = rest
        .split_once("        Ok(Self {")
        .context("GPUI device fields changed")?;
    let (adapter, rest) = rest
        .split_once("        // Check to see whether the adapter")
        .context("GPUI adapter probe changed")?;
    let (_, suffix) = rest
        .split_once("            return Ok(adapter);")
        .context("GPUI adapter selection changed")?;
    let adapter = adapter.replace(
        "-> Result<IDXGIAdapter1>",
        "-> Result<(IDXGIAdapter1, ID3D11Device, ID3D11DeviceContext)>",
    );
    let adapter = adapter.replacen("    for adapter_index in 0.. {", r#"    if crate::INSOMNIUM_WARP.get() == Some(&true) {
        let warp = unsafe { dxgi_factory.EnumWarpAdapter::<IDXGIAdapter1>() };
        let mut context = None;
        if let Some(adapter) = warp.log_err() {
            if let Some(device) = get_device(&adapter, Some(&mut context), None, debug_layer_available).log_err() {
                return Ok((adapter, device, context.context("Missing WARP device context")?));
            }
        }
        log::warn!("WARP unavailable, falling back to automatic adapter selection");
    }
    for adapter_index in 0.. {"#, 1);
    ensure!(
        adapter.contains("crate::INSOMNIUM_WARP"),
        "GPUI adapter loop changed"
    );
    Ok(format!(
        r#"{prefix}        // Modified by Insomnium to keep the validated Direct3D device and context.
        let (adapter, device, device_context) = get_adapter(&dxgi_factory, debug_layer_available)
            .context("Getting DXGI adapter")?;
        Ok(Self {{{adapter}        let mut context = None;
        if let Some(device) = get_device(&adapter, Some(&mut context), None, debug_layer_available).log_err() {{
            return Ok((adapter, device, context.context("Missing Direct3D device context")?));{suffix}"#
    ))
}

pub fn build(root: &Path) -> Result<()> {
    super::vendor(root, true)?;
    let source = root.join("target/locked-vendor/sources/gpui-0.2.2");
    build_with_gpui(root, &source, true)
}

pub fn build_dev(root: &Path) -> Result<()> {
    let output = Command::new("cargo")
        .current_dir(root)
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--format-version",
            "1",
            "--filter-platform",
            "x86_64-pc-windows-msvc",
        ])
        .output()
        .context("Cannot run Cargo metadata")?;
    ensure!(
        output.status.success(),
        "Cargo metadata failed with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let packages = metadata["packages"]
        .as_array()
        .context("Cargo metadata is missing packages")?;
    let source = packages
        .iter()
        .find(|package| {
            package["name"] == "gpui"
                && package["version"] == "0.2.2"
                && package["source"] == "registry+https://github.com/rust-lang/crates.io-index"
        })
        .and_then(|package| package["manifest_path"].as_str())
        .and_then(|manifest| Path::new(manifest).parent())
        .context("Cargo metadata is missing the locked GPUI 0.2.2 registry source")?;
    fs::create_dir_all(root.join("target"))?;
    build_with_gpui(root, source, false)
}

fn build_with_gpui(root: &Path, source: &Path, release: bool) -> Result<()> {
    let stage = tempfile::Builder::new()
        .prefix("gpui-")
        .tempdir_in(root.join("target"))?;
    for entry in WalkDir::new(source).min_depth(1) {
        let entry = entry?;
        let relative = entry.path().strip_prefix(source)?;
        let dest = stage.path().join(relative);
        if entry.file_type().is_dir() {
            fs::create_dir(dest)?;
        } else {
            ensure!(entry.file_type().is_file(), "Unexpected GPUI source entry");
            if relative == Path::new("src/platform/windows/directx_devices.rs") {
                fs::write(dest, reuse_device(&fs::read_to_string(entry.path())?)?)?;
            } else if relative == Path::new("src/platform/windows/directx_renderer.rs") {
                // Settings only needs the adapter name and mode. Avoid loading vendor DLLs when DXGI can report the version.
                let source = fs::read_to_string(entry.path())?;
                let (before, probe) = source
                    .split_once("let driver_version = match desc.VendorId {")
                    .context("GPUI driver lookup changed")?;
                let (fallbacks, after) = probe
                    .split_once("_ => dxgi::get_driver_version(&self.devices.adapter),\n        }")
                    .context("GPUI driver fallback changed")?;
                fs::write(
                    dest,
                    format!(
                        "{before}let driver_version = dxgi::get_driver_version(&self.devices.adapter).or_else(|error| match desc.VendorId {{{fallbacks}_ => Err(error),\n        }}){after}"
                    ),
                )?;
            } else if relative == Path::new("src/gpui.rs") {
                let mut source = fs::read_to_string(entry.path())?;
                source.push_str("\n/// Insomnium renderer preference set before Direct3D initialization.\npub static INSOMNIUM_WARP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();\n");
                fs::write(dest, source)?;
            } else if relative != Path::new(".cargo-checksum.json") {
                fs::copy(entry.path(), dest)?;
            }
        }
    }
    let folder = stage
        .path()
        .file_name()
        .unwrap()
        .to_str()
        .context("Invalid staging path")?;
    let mut cargo = Command::new("cargo");
    cargo
        .current_dir(root)
        .args(["rustc", "--bin", "insomnium", "--locked", "--offline"]);
    if release {
        cargo.args([
            "--release",
            "--config",
            r#"source.crates-io.replace-with="vendored-sources""#,
            "--config",
            r#"source.vendored-sources.directory="target/locked-vendor/sources""#,
        ]);
    } else {
        // Embed shaders because the temporary GPUI source tree disappears after the build.
        cargo.args([
            "--config",
            "profile.dev.package.gpui.debug-assertions=false",
            "--config",
            "profile.dev.package.gpui-component.debug-assertions=false",
        ]);
    }
    let status = cargo
        .args([
            "--config",
            &format!(r#"paths=["target/{folder}"]"#),
            "--",
            "--cfg",
            "insomnium_warp",
        ])
        .status()?;
    let profile = if release { "Release" } else { "Debug" };
    ensure!(status.success(), "{profile} build failed with {status}");
    stage.close()?;
    Ok(())
}

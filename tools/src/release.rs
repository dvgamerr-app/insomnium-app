use anyhow::{Context, Result, ensure};
use std::{fs, path::Path, process::Command};
use walkdir::WalkDir;

pub fn stage(root: &Path, output: &Path) -> Result<()> {
    use crate::notices::{MISSING_NAME, NOTICE_NAME};
    let release = root.join("target/release");
    fs::create_dir(output).with_context(|| format!("Cannot create {}", output.display()))?;
    let mut sums = String::new();
    for (source, name) in [
        (release.as_path(), "insomnium.exe"),
        (root, "LICENSE"),
        (root, "README.md"),
        (&release, NOTICE_NAME),
        (&release, MISSING_NAME),
    ] {
        let file = output.join(name);
        fs::copy(source.join(name), &file).with_context(|| format!("Cannot stage {name}"))?;
        sums.push_str(&format!("{}  {name}\n", crate::verify::hash_file(&file)?));
    }
    fs::write(output.join("SHA256SUMS.txt"), sums)?;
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
    let stage = tempfile::Builder::new()
        .prefix("gpui-")
        .tempdir_in(root.join("target"))?;
    for entry in WalkDir::new(&source).min_depth(1) {
        let entry = entry?;
        let relative = entry.path().strip_prefix(&source)?;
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
    let status = Command::new("cargo")
        .current_dir(root)
        .args([
            "rustc",
            "--bin",
            "insomnium",
            "--release",
            "--locked",
            "--offline",
            "--config",
            r#"source.crates-io.replace-with="vendored-sources""#,
            "--config",
            r#"source.vendored-sources.directory="target/locked-vendor/sources""#,
            "--config",
            &format!(r#"paths=["target/{folder}"]"#),
            "--",
            "--cfg",
            "insomnium_warp",
        ])
        .status()?;
    ensure!(status.success(), "Release build failed with {status}");
    stage.close()?;
    Ok(())
}

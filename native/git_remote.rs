use std::{
    fs::{File, OpenOptions},
    os::windows::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf, Prefix},
};

use windows::{Win32::Storage::FileSystem::GetDriveTypeW, core::PCWSTR};

#[derive(PartialEq, Eq)]
pub(super) struct Remote {
    destination: String,
    local: Option<(PathBuf, super::FileIdentity)>,
}

pub(super) fn capture(expanded: &str) -> Result<Remote, String> {
    if expanded.is_empty()
        || expanded.len() > 8192
        || expanded.trim() != expanded
        || expanded.chars().any(char::is_control)
    {
        return Err("Git remote must be a bounded destination without control characters".into());
    }
    if let Ok(url) = url::Url::parse(expanded)
        && url.scheme() == "https"
        && url.host_str().is_some()
        && url.port() != Some(0)
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
    {
        if url.path().contains('=') {
            return Err("Percent-encode literal = characters in an HTTPS Git remote path".into());
        }
        return Ok(Remote {
            destination: url.into(),
            local: None,
        });
    }
    let path = Path::new(expanded);
    let handles = local_handles(path)?;
    let identity =
        super::file_identity(handles.last().ok_or("Missing local Git remote directory")?)?;
    Ok(Remote {
        destination: expanded.into(),
        local: Some((path.to_owned(), identity)),
    })
}

impl Remote {
    pub(super) fn pin(&self) -> Result<Vec<File>, String> {
        let Some((path, expected)) = &self.local else {
            return Ok(Vec::new());
        };
        let handles = local_handles(path)?;
        let identity =
            super::file_identity(handles.last().ok_or("Missing local Git remote directory")?)?;
        if &identity != expected {
            return Err("Local Git remote directory changed; review the destination again".into());
        }
        Ok(handles)
    }

    pub(super) fn transport_config(&self) -> Vec<String> {
        let mut settings = vec!["http.followRedirects=false".into()];
        if self.local.is_none() {
            settings.push(format!("http.{}.followRedirects=false", self.destination));
        }
        settings
    }

    pub(super) fn label(&self) -> String {
        let kind = if self.local.is_some() {
            "Local folder"
        } else {
            "HTTPS"
        };
        format!("{kind} {}", self.destination)
    }
}

fn local_handles(path: &Path) -> Result<Vec<File>, String> {
    let invalid =
        "Git remote must be a credential-free HTTPS URL or an ordinary absolute local folder";
    if !path.is_absolute() || path.components().count() > 128 {
        return Err(invalid.into());
    }
    let drive = match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive,
            _ => return Err(invalid.into()),
        },
        _ => return Err(invalid.into()),
    };
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {}
            Component::Normal(name) => {
                let name = name.to_str().ok_or(invalid)?;
                let stem = name
                    .split('.')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_uppercase();
                if name.eq_ignore_ascii_case(".git")
                    || name.ends_with(['.', ' '])
                    || name.contains(':')
                    || matches!(
                        stem.as_str(),
                        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                    )
                    || ["COM", "LPT"].iter().any(|prefix| {
                        stem.strip_prefix(prefix).is_some_and(|suffix| {
                            suffix.len() == 1 && matches!(suffix.as_bytes()[0], b'1'..=b'9')
                        })
                    })
                {
                    return Err(invalid.into());
                }
            }
            _ => return Err(invalid.into()),
        }
    }
    let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    if !matches!(
        unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) },
        2 | 3 | 5 | 6
    ) {
        return Err("Local Git remote must be on local media".into());
    }
    let ancestors: Vec<_> = path.ancestors().collect();
    let mut handles = Vec::with_capacity(ancestors.len());
    for ancestor in ancestors.into_iter().rev() {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(3)
            .custom_flags(0x0220_0000)
            .open(ancestor)
            .map_err(|_| "Could not pin the local Git remote directory")?;
        if !file
            .metadata()
            .map_err(|_| "Could not inspect the local Git remote directory")?
            .is_dir()
        {
            return Err("Local Git remote must be an ordinary directory".into());
        }
        super::file_identity(&file)?;
        handles.push(file);
    }
    Ok(handles)
}

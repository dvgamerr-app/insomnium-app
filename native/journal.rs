use super::{
    FileIdentity, MAX_PROFILE_BYTES, ProfileBase, backup_path, file_identity, profile_directory,
    read_profile_base, read_workspace_checked, replace,
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

const MAGIC: &[u8] = b"INSOMNIUM-PROFILE-2\n";
const IDENTITIES: usize = MAGIC.len() + 3 * 32;
const HEADER: usize = IDENTITIES + 3 * 16;

pub(super) fn digest(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn backup_id(path: &Path) -> Result<([u8; 32], [u8; 16]), String> {
    Ok(read_workspace_checked(&backup_path(path), None)?
        .map(|base| (digest(&base.bytes), base.identity.bytes()))
        .unwrap_or_default())
}

fn journal(path: &Path) -> std::path::PathBuf {
    path.with_file_name("profile.pending")
}

pub(super) fn begin(path: &Path, previous: &ProfileBase, next: &ProfileBase) -> Result<(), String> {
    let before = backup_id(path)?;
    let mut file =
        tempfile::NamedTempFile::new_in(profile_directory(path)).map_err(|e| e.to_string())?;
    for part in [
        MAGIC,
        &digest(&previous.bytes),
        &digest(&next.bytes),
        &before.0,
        &previous.identity.bytes(),
        &next.identity.bytes(),
        &before.1,
        &previous.bytes,
    ] {
        file.write_all(part)
            .map_err(|e| format!("Could not journal profile: {e}"))?;
    }
    file.as_file()
        .sync_all()
        .map_err(|e| format!("Could not sync profile journal: {e}"))?;
    file.persist_noclobber(journal(path))
        .map_err(|e| format!("Could not install profile journal: {e}"))?;
    Ok(())
}

fn read_pending(pending: &Path) -> Result<Option<ProfileBase>, String> {
    let file = match super::open_profile_file(pending, &mut fs::OpenOptions::new()) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Could not read profile journal: {e}")),
    };
    let identity = file_identity(&file)?;
    let mut data = Vec::new();
    file.take(MAX_PROFILE_BYTES + HEADER as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() > HEADER + MAX_PROFILE_BYTES as usize {
        return Err(
            "Oversized profile.pending. Preserve the profile directory for recovery.".into(),
        );
    }
    Ok(Some(ProfileBase {
        identity,
        bytes: data.into(),
    }))
}

type PendingId = (FileIdentity, [u8; 32]);

fn pending_stamp(path: &Path) -> Result<Option<PendingId>, String> {
    Ok(read_pending(path)?.map(|file| (file.identity, digest(&file.bytes))))
}

pub(super) fn pending_id(path: &Path) -> Result<Option<PendingId>, String> {
    pending_stamp(&journal(path))
}

pub(super) fn quarantine(path: &Path, expected: PendingId) -> Result<(), String> {
    let pending = journal(path);
    let archive = path.with_file_name(format!(
        "profile.quarantine-{}.pending",
        uuid::Uuid::new_v4()
    ));
    if pending_id(path)? != Some(expected) || archive.try_exists().map_err(|e| e.to_string())? {
        return Err("Journal changed. Review backup again.".into());
    }
    fs::rename(&pending, &archive)
        .map_err(|e| format!("Could not preserve interrupted save: {e}"))?;
    if pending_stamp(&archive)? != Some(expected) {
        return Err(
            "Interrupted save changed while being preserved. Inspect the archived journal.".into(),
        );
    }
    Ok(())
}

pub(super) fn recover(
    path: &Path,
    saved: Option<(&ProfileBase, &ProfileBase)>,
) -> Result<(), String> {
    let pending = journal(path);
    let Some(record) = read_pending(&pending)? else {
        return Ok(());
    };
    let invalid = "Invalid profile.pending. Preserve the profile directory for recovery.";
    let data = &record.bytes;
    if !data.starts_with(MAGIC) || data.len() <= HEADER {
        return Err(invalid.into());
    }
    let hashes = &data[MAGIC.len()..IDENTITIES];
    let ids = &data[IDENTITIES..HEADER];
    let previous = &data[HEADER..];
    let old = digest(previous);
    if old != hashes[..32] {
        return Err(invalid.into());
    }
    let conflict = "Profile changed during interrupted save. Preserved profile.pending and backup.";
    let primary = read_workspace_checked(path, saved.map(|(_, next)| next))?.ok_or(conflict)?;
    let unchanged = primary.bytes.as_slice() == previous;
    let identity = primary.identity.bytes();
    if identity != ids[16..32] && !(unchanged && identity == ids[..16]) {
        return Err(conflict.into());
    }
    if !unchanged {
        if digest(&primary.bytes) != hashes[32..64] {
            return Err(conflict.into());
        }
        let current = backup_id(path)?;
        if current.0 != old {
            if current.0 != hashes[64..] || current.1 != ids[32..] {
                return Err(conflict.into());
            }
            if !saved.is_some_and(|(base, _)| base.bytes.as_slice() == previous) {
                super::library::decode(previous)
                    .map_err(|_| invalid)?
                    .validate()?;
            }
            let mut file = tempfile::NamedTempFile::new_in(profile_directory(path))
                .map_err(|e| e.to_string())?;
            file.write_all(previous)
                .and_then(|_| file.as_file().sync_all())
                .map_err(|e| format!("Could not stage backup: {e}"))?;
            if backup_id(path)? != current
                || read_profile_base(path)?.as_ref() != Some(&primary)
                || read_pending(&pending)?.as_ref() != Some(&record)
            {
                return Err(conflict.into());
            }
            replace(file, &backup_path(path))?;
        }
    }
    if read_pending(&pending)?.as_ref() != Some(&record) {
        return Err(conflict.into());
    }
    fs::remove_file(pending).map_err(|e| format!("Could not complete profile journal: {e}"))
}

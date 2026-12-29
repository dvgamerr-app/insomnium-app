use std::fs;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FileIdentity {
    volume: u64,
    file: u64,
}

impl FileIdentity {
    pub(crate) fn bytes(self) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&self.volume.to_le_bytes());
        bytes[8..].copy_from_slice(&self.file.to_le_bytes());
        bytes
    }
}

#[cfg(windows)]
pub(crate) fn file_identity(file: &fs::File) -> Result<FileIdentity, String> {
    use std::os::windows::io::AsRawHandle as _;
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle},
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| "Could not identify the opened file")?;
    if info.dwFileAttributes & 0x400 != 0 {
        return Err("Expected a file or directory without reparse points".into());
    }
    Ok(FileIdentity {
        volume: info.dwVolumeSerialNumber.into(),
        file: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    })
}

#[cfg(unix)]
pub(crate) fn file_identity(file: &fs::File) -> Result<FileIdentity, String> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = file
        .metadata()
        .map_err(|_| "Could not identify the opened file")?;
    Ok(FileIdentity {
        volume: metadata.dev(),
        file: metadata.ino(),
    })
}

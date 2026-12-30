use std::{
    fs::OpenOptions,
    io::Read,
    path::{Component, Path, Prefix},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui::{App, PathPromptOptions, Task};

#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

const MAX_IMPORT_BYTES: usize = 32 * 1024 * 1024;
const MAX_UPLOAD_BYTES: usize = 20 * 1024 * 1024;

pub fn pick_csv(
    cx: &App,
    cancel: Arc<AtomicBool>,
) -> Task<Result<Option<crate::runner::Csv>, String>> {
    let dialog = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Use CSV".into()),
    });
    cx.background_executor().spawn(async move {
        let selected = dialog
            .await
            .map_err(|_| "CSV dialog closed unexpectedly")?
            .map_err(|e| e.to_string())?;
        let Some(path) = selected.and_then(|paths| paths.into_iter().next()) else {
            return Ok(None);
        };
        if !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("csv"))
        {
            return Err("Choose a .csv file".into());
        }
        let bytes = read_selected(&path, 4 * 1024 * 1024, "CSV exceeds 4 MiB", &cancel)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| "Choose a UTF-8 CSV file")?;
        crate::runner::Csv::parse(
            path.file_name().unwrap().to_string_lossy().into_owned(),
            text,
        )
        .map(Some)
    })
}

pub fn pick_import(
    cx: &App,
    binary: bool,
    cancel: Arc<AtomicBool>,
) -> Task<Result<Option<String>, String>> {
    select_import(cx, binary, None, cancel)
}

pub fn pick_part(
    cx: &App,
    body: String,
    cancel: Arc<AtomicBool>,
) -> Task<Result<Option<String>, String>> {
    select_import(cx, true, Some(body), cancel)
}

fn select_import(
    cx: &App,
    binary: bool,
    body: Option<String>,
    cancel: Arc<AtomicBool>,
) -> Task<Result<Option<String>, String>> {
    let selection = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(
            if binary {
                "Attach file"
            } else {
                "Import Requests"
            }
            .into(),
        ),
    });
    cx.background_executor().spawn(async move {
        let paths = selection
            .await
            .map_err(|_| "Import file dialog closed unexpectedly")?
            .map_err(|error| format!("Could not open import file dialog: {error}"))?;
        paths
            .and_then(|paths| paths.into_iter().next())
            .map(|path| {
                let value = read_import(&path, binary, &cancel)?;
                match body {
                    Some(body) => append_part(&body, &path, value),
                    None => Ok(value),
                }
            })
            .transpose()
    })
}

pub(crate) fn append_part(body: &str, path: &Path, value: String) -> Result<String, String> {
    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|name| safe_filename(name) && !name.contains("{{") && !name.contains("{%"))
        .ok_or("Choose a file with a valid literal filename")?;
    if body.len() > MAX_UPLOAD_BYTES || value.len() > MAX_UPLOAD_BYTES {
        return Err("Multipart body exceeds 20 MiB".into());
    }
    let mut output = String::from("[");
    if body.trim_start().starts_with('[') {
        let rows = body
            .trim()
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .ok_or("Invalid multipart array")?;
        serde_json::from_str::<Vec<serde::de::IgnoredAny>>(body)
            .map_err(|_| "Invalid multipart array")?;
        if !rows.trim().is_empty() {
            output.push_str(rows);
            output.push(',');
        }
    } else {
        for (row, line) in body
            .lines()
            .filter(|line| !line.trim().is_empty())
            .enumerate()
        {
            if row >= 255 {
                return Err("Cannot append more than 256 multipart fields".into());
            }
            let (name, text) = line
                .split_once('=')
                .filter(|(name, _)| {
                    !name.trim().is_empty() && !name.trim().chars().any(char::is_control)
                })
                .ok_or("Expected multipart name=value")?;
            output.push_str(&serde_json::json!({"name":name.trim(),"value":text}).to_string());
            output.push(',');
            if output.len() > MAX_UPLOAD_BYTES {
                return Err("Multipart body exceeds 20 MiB".into());
            }
        }
    }
    output.push_str(&serde_json::json!({"name":"file","value":value,"filename":filename,"mime":"application/octet-stream","base64":true}).to_string());
    output.push(']');
    if output.len() > MAX_UPLOAD_BYTES {
        return Err("Multipart body exceeds 20 MiB".into());
    }
    crate::http::enabled_multipart_parts(&output)?;
    Ok(output)
}

type Assets = Vec<(String, Vec<u8>)>;

fn pick_assets(
    cx: &App,
    upload: Option<&'static str>,
    cancel: Arc<AtomicBool>,
) -> Task<Result<Option<Assets>, String>> {
    let selection = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some(upload.unwrap_or("Select API reference files").into()),
    });
    cx.background_executor().spawn(async move {
        let paths = selection
            .await
            .map_err(|_| "File selection closed unexpectedly")?
            .map_err(|e| e.to_string())?;
        let Some(paths) = paths.filter(|p| !p.is_empty()) else {
            return Ok(None);
        };
        if paths.len() > 32 {
            return Err("Select up to 32 files".into());
        }
        let mut selected = Vec::with_capacity(paths.len());
        let mut remaining = if upload.is_some() {
            20 * 1024 * 1024
        } else {
            8 * 1024 * 1024
        };
        for path in paths {
            check_cancel(&cancel)?;
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or("Invalid input filename")?;
            let limit = if upload.is_some() {
                remaining
            } else {
                remaining.min(1024 * 1024)
            };
            let data = read_selected(
                &path,
                limit,
                if upload.is_some() {
                    "Upload assets exceed 20 MiB"
                } else {
                    "References exceed 1 MiB per file or 8 MiB total"
                },
                &cancel,
            )?;
            remaining -= data.len();
            selected.push((name.to_owned(), data))
        }
        Ok(Some(selected))
    })
}

pub fn pick_import_files(
    postman: bool,
    cx: &App,
    source: String,
    cancel: Arc<AtomicBool>,
) -> Task<Result<Option<Vec<crate::model::Request>>, String>> {
    let prompt = if postman {
        "Choose Postman upload files"
    } else {
        "Choose cURL input files"
    };
    let task = pick_assets(cx, Some(prompt), cancel.clone());
    cx.background_executor().spawn(async move {
        task.await?
            .map(|assets| {
                if postman {
                    crate::transfer::postman_files(&source, assets, &cancel)
                } else {
                    crate::transfer::curl_import::parse_selected(&source, assets)
                }
            })
            .transpose()
    })
}

pub fn pick_references(
    cx: &App,
    source: String,
    cancel: Arc<AtomicBool>,
) -> Task<Result<Option<String>, String>> {
    let task = pick_assets(cx, None, cancel);
    cx.background_executor().spawn(async move {
        let Some(assets) = task.await? else {
            return Ok(None);
        };
        let selected = assets
            .into_iter()
            .map(|(name, data)| {
                String::from_utf8(data)
                    .map(|s| (name, s))
                    .map_err(|_| "References must use UTF-8")
            })
            .collect::<Result<Vec<_>, _>>()?;
        if source
            .trim_start_matches('\u{feff}')
            .trim_start()
            .starts_with('<')
        {
            crate::wsdl::bundle(&source, selected).map(Some)
        } else {
            crate::references::bundle(&source, selected).map(Some)
        }
    })
}

pub fn pick_save(cx: &App, suggested_name: &str) -> Task<Result<Option<String>, String>> {
    let directory = dirs::document_dir()
        .filter(|path| path.is_dir())
        .or_else(|| dirs::home_dir().filter(|path| path.is_dir()))
        .or_else(|| std::env::current_dir().ok());
    let Some(directory) = directory else {
        return Task::ready(Err(
            "Could not locate a starting folder for the save dialog".into(),
        ));
    };
    let selection = cx.prompt_for_new_path(&directory, Some(suggested_name));
    cx.background_executor().spawn(async move {
        let path = selection
            .await
            .map_err(|_| "Save dialog closed unexpectedly")?
            .map_err(|error| format!("Could not open save dialog: {error}"))?;
        let Some(path) = path else {
            return Ok(None);
        };
        validate_path(&path)?;
        path.into_os_string()
            .into_string()
            .map(Some)
            .map_err(|_| "The selected save path cannot be represented as text".into())
    })
}

pub(crate) fn local_drive(path: &Path) -> bool {
    use windows::{Win32::Storage::FileSystem::GetDriveTypeW, core::PCWSTR};
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
        return false;
    };
    let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    matches!(
        unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) },
        2 | 3 | 5 | 6
    )
}

pub fn read_dropped(path: &Path, cancel: &AtomicBool) -> Result<String, String> {
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    check_cancel(cancel)?;
    validate_path(path)?;
    if !local_drive(path) || path.components().count() > 128 {
        return Err("Drop a file from a local drive with at most 128 path components".into());
    }
    // Pin each directory against replacement until the file has been read.
    let ancestors: Vec<_> = path.ancestors().skip(1).collect();
    let mut handles = Vec::with_capacity(ancestors.len());
    for directory in ancestors.into_iter().rev() {
        check_cancel(cancel)?;
        let handle = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(directory)
            .map_err(|_| "Could not open the dropped file's directory")?;
        let meta = handle
            .metadata()
            .map_err(|_| "Could not inspect the dropped file's directory")?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err("Drop a file from a local directory without links".into());
        }
        handles.push(handle);
    }
    read_import(path, false, cancel)
}

pub fn read_import(path: &Path, binary: bool, cancel: &AtomicBool) -> Result<String, String> {
    let (limit, error) = if binary {
        (MAX_UPLOAD_BYTES, "Upload exceeds 20 MiB")
    } else {
        (MAX_IMPORT_BYTES, "The import file exceeds the 32 MiB limit")
    };
    let data = read_selected(path, limit, error, cancel)?;
    let result = if binary {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        Ok(STANDARD.encode(data))
    } else {
        String::from_utf8(data).map_err(|_| "The import file must be UTF-8 text".into())
    };
    check_cancel(cancel)?;
    result
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

fn read_selected(
    path: &Path,
    limit: usize,
    too_large: &str,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, String> {
    check_cancel(cancel)?;
    validate_path(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    let file = options
        .open(path)
        .map_err(|error| format!("Could not open selected file: {error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("Could not inspect selected file: {error}"))?;
    #[cfg(windows)]
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("Choose a regular file rather than a linked file".into());
    }
    if !metadata.is_file() {
        return Err("The import source must be a regular file".into());
    }
    if metadata.len() > limit as u64 {
        return Err(too_large.to_owned());
    }
    let mut data = Vec::with_capacity(metadata.len() as usize);
    let mut file = file.take(limit as u64 + 1);
    let mut chunk = [0; 128 * 1024];
    loop {
        check_cancel(cancel)?;
        let size = file
            .read(&mut chunk)
            .map_err(|error| format!("Could not read selected file: {error}"))?;
        if size == 0 {
            break;
        }
        if data.len() + size > limit {
            return Err(too_large.to_owned());
        }
        data.extend_from_slice(&chunk[..size]);
    }
    check_cancel(cancel)?;
    Ok(data)
}

pub(crate) fn validate_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err("Choose an absolute path that includes a filename".into());
    }
    let text = path
        .to_str()
        .ok_or("The file path cannot be represented as text")?;
    if text.chars().any(char::is_control) {
        return Err("The file path contains a control character".into());
    }
    if text
        .rsplit(['/', '\\'])
        .next()
        .is_none_or(|part| matches!(part, "" | "." | ".."))
    {
        return Err("Choose a path that ends in a filename".into());
    }
    for component in path.components() {
        match component {
            Component::Prefix(prefix)
                if matches!(prefix.kind(), Prefix::DeviceNS(_) | Prefix::Verbatim(_)) =>
            {
                return Err("Windows device paths are unavailable for files".into());
            }
            Component::ParentDir => {
                return Err("The file path cannot contain parent traversal".into());
            }
            Component::Normal(name) if !name.to_str().is_some_and(safe_filename) => {
                return Err("The file path contains an invalid or reserved name".into());
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn safe_filename(name: &str) -> bool {
    if name.trim().is_empty() || name.ends_with(['.', ' '])
        || name.encode_utf16().count() > 255
        || name.chars().any(|character| character.is_control() || matches!(character,
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            | '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2"
                    | "3"
                    | "4"
                    | "5"
                    | "6"
                    | "7"
                    | "8"
                    | "9"
                    | "\u{00b9}"
                    | "\u{00b2}"
                    | "\u{00b3}"
            )
        })
}

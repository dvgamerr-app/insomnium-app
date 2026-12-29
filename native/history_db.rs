use crate::vault;
use std::{
    ffi::{CString, c_char, c_void},
    fs,
    io::{self, Write},
    marker::PhantomData,
    path::Path,
    ptr,
};

type Handle = *mut c_void;
const OPEN_READWRITE: i32 = 0x0000_0002;
const OPEN_CREATE: i32 = 0x0000_0004;
const DONE: i32 = 101;
const ROW: i32 = 100;
const MAX_ENTRIES: usize = 250;
const MAX_BYTES: usize = 64 * 1024 * 1024;

#[link(name = "winsqlite3")]
unsafe extern "C" {
    fn sqlite3_open_v2(
        name: *const c_char,
        out: *mut Handle,
        flags: i32,
        vfs: *const c_char,
    ) -> i32;
    fn sqlite3_close(db: Handle) -> i32;
    fn sqlite3_prepare_v2(
        db: Handle,
        query: *const c_char,
        n: i32,
        out: *mut Handle,
        tail: *mut *const c_char,
    ) -> i32;
    fn sqlite3_step(stmt: Handle) -> i32;
    fn sqlite3_finalize(stmt: Handle) -> i32;
    fn sqlite3_bind_blob(
        stmt: Handle,
        index: i32,
        data: *const u8,
        len: i32,
        free: Option<unsafe extern "C" fn(Handle)>,
    ) -> i32;
    fn sqlite3_column_bytes(stmt: Handle, index: i32) -> i32;
    fn sqlite3_column_blob(stmt: Handle, index: i32) -> *const u8;
    fn sqlite3_column_int64(stmt: Handle, index: i32) -> i64;
    fn sqlite3_column_type(stmt: Handle, index: i32) -> i32;
}

struct Database(Handle);
struct Statement<'db>(Handle, PhantomData<&'db Database>);
impl Drop for Database {
    fn drop(&mut self) {
        unsafe {
            sqlite3_close(self.0);
        }
    }
}
impl Drop for Statement<'_> {
    fn drop(&mut self) {
        unsafe {
            sqlite3_finalize(self.0);
        }
    }
}

impl Database {
    fn open(dir: &Path, create: bool) -> Result<Option<Self>, String> {
        use std::os::windows::fs::MetadataExt;
        let path = dir.join("history.sqlite");
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 => {
                return Err("Invalid history database path".into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !create {
                    return Ok(None);
                }
            }
            Err(error) => return Err(format!("Could not inspect history database: {error}")),
        }
        let name = CString::new(path.to_str().ok_or("History database path is not UTF-8")?)
            .map_err(|_| "Invalid history database path")?;
        let flags = OPEN_READWRITE | if create { OPEN_CREATE } else { 0 };
        let mut db = Database(ptr::null_mut());
        if unsafe { sqlite3_open_v2(name.as_ptr(), &mut db.0, flags, ptr::null()) } != 0 {
            return Err("Cannot open Windows SQLite history".into());
        }
        db.execute("PRAGMA trusted_schema=OFF", None)?;
        if create {
            db.execute("CREATE TABLE IF NOT EXISTS entries (batch TEXT, position INTEGER, value BLOB NOT NULL, PRIMARY KEY(batch,position))",None)?;
        }
        Ok(Some(db))
    }
    fn prepare(&self, query: &str) -> Result<Statement<'_>, String> {
        let query = CString::new(query).map_err(|_| "Invalid history query")?;
        let mut stmt = Statement(ptr::null_mut(), PhantomData);
        if unsafe { sqlite3_prepare_v2(self.0, query.as_ptr(), -1, &mut stmt.0, ptr::null_mut()) }
            != 0
        {
            return Err("Invalid history database schema".into());
        }
        Ok(stmt)
    }
    fn execute(&self, sql: &str, bytes: Option<&[u8]>) -> Result<(), String> {
        let stmt = self.prepare(sql)?;
        if let Some(data) = bytes
            && unsafe {
                sqlite3_bind_blob(
                    stmt.0,
                    1,
                    data.as_ptr(),
                    data.len()
                        .try_into()
                        .map_err(|_| "History entry too large")?,
                    None,
                )
            } != 0
        {
            return Err("Could not store history bytes".into());
        }
        if unsafe { sqlite3_step(stmt.0) } != DONE {
            return Err("Could not update history".into());
        }
        Ok(())
    }
}

pub const PAGE: usize = 25;

struct BoundedRow {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for BoundedRow {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other("Saved history too large"));
        }
        self.bytes.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn save<T: serde::Serialize>(
    dir: &Path,
    count: usize,
    mut row: impl FnMut(usize) -> Result<T, String>,
) -> Result<Option<uuid::Uuid>, String> {
    if count == 0 {
        return Ok(None);
    }
    if count > MAX_ENTRIES {
        return Err("Saved history has too many entries".into());
    }
    let db = Database::open(dir, true)?.ok_or("History database is missing")?;
    let batch = uuid::Uuid::new_v4();
    db.execute("BEGIN IMMEDIATE", None)?;
    let mut remaining = MAX_BYTES;
    for i in 0..count {
        let mut entry = BoundedRow {
            bytes: Vec::new(),
            limit: remaining,
        };
        serde_json::to_writer(&mut entry, &row(i)?)
            .map_err(|e| format!("Could not serialize history: {e}"))?;
        let bytes = vault::protect(&entry.bytes)?;
        remaining = remaining
            .checked_sub(bytes.len())
            .ok_or("Saved history too large")?;
        db.execute(
            &format!("INSERT INTO entries VALUES ('{batch}',{i},?)"),
            Some(&bytes),
        )?;
    }
    db.execute("COMMIT", None)?;
    Ok(Some(batch))
}

pub fn prune(
    dir: &Path,
    current: Option<uuid::Uuid>,
    backup: Option<uuid::Uuid>,
) -> Result<(), String> {
    let Some(db) = Database::open(dir, false)? else {
        return Ok(());
    };
    let batches = [current, backup]
        .into_iter()
        .flatten()
        .map(|batch| format!("'{batch}'"))
        .collect::<Vec<_>>()
        .join(",");
    if batches.is_empty() {
        db.execute("DELETE FROM entries", None)
    } else {
        db.execute(
            &format!("DELETE FROM entries WHERE batch IS NULL OR batch NOT IN ({batches})"),
            None,
        )
    }
}

pub fn load_page<T: serde::de::DeserializeOwned>(
    dir: &Path,
    batch: uuid::Uuid,
    start: usize,
    count: usize,
    summaries: Option<usize>,
) -> Result<Vec<T>, String> {
    if start > MAX_ENTRIES || !(1..=PAGE).contains(&count) {
        return Err("Invalid history page bounds".into());
    }
    let db = Database::open(dir, false)?.ok_or("Saved history is missing")?;
    if start == 0 {
        db.execute("BEGIN", None)?;
        let stmt = db.prepare(&format!(
            "SELECT COUNT(*), SUM(length(value)), MIN(position), MAX(position),
                SUM(typeof(position) != 'integer' OR typeof(value) != 'blob' OR length(value) = 0)
             FROM entries WHERE batch='{batch}'"
        ))?;
        if unsafe { sqlite3_step(stmt.0) } != ROW {
            return Err("Could not validate saved history".into());
        }
        let read = |index| unsafe { sqlite3_column_int64(stmt.0, index) };
        let entries = read(0);
        if entries == 0 {
            return Err("Saved history is missing".into());
        }
        if entries > MAX_ENTRIES as i64 || read(2) != 0 || read(3) != entries - 1 || read(4) != 0 {
            return Err("Invalid history entries".into());
        }
        if summaries.is_some_and(|n| n != (entries as usize).saturating_sub(PAGE)) {
            return Err("Saved history index does not match database".into());
        }
        if read(1) > MAX_BYTES as i64 {
            return Err("Saved history too large".into());
        }
    }
    let stmt = db.prepare(&format!(
        "SELECT position, length(value), value FROM entries
         WHERE batch='{batch}' AND position>={start} ORDER BY position LIMIT {count}"
    ))?;
    let mut page = Vec::new();
    let mut total = 0;
    loop {
        match unsafe { sqlite3_step(stmt.0) } {
            DONE => return Ok(page),
            ROW => {
                const INTEGER: i32 = 1;
                const BLOB: i32 = 4;
                if unsafe { sqlite3_column_type(stmt.0, 0) } != INTEGER
                    || unsafe { sqlite3_column_type(stmt.0, 2) } != BLOB
                {
                    return Err("Invalid history entry".into());
                }
                let expected = start + page.len();
                let position = unsafe { sqlite3_column_int64(stmt.0, 0) };
                let len = unsafe { sqlite3_column_int64(stmt.0, 1) };
                if position != expected as i64
                    || expected >= MAX_ENTRIES
                    || len <= 0
                    || len > MAX_BYTES as i64
                {
                    return Err("Invalid history entry".into());
                }
                total += len as usize;
                if total > MAX_BYTES {
                    return Err("Saved history too large".into());
                }
                let bytes = unsafe { sqlite3_column_blob(stmt.0, 2) };
                if bytes.is_null() || i64::from(unsafe { sqlite3_column_bytes(stmt.0, 2) }) != len {
                    return Err("Missing history entry".into());
                }
                let bytes = unsafe { std::slice::from_raw_parts(bytes, len as usize) };
                page.push(
                    serde_json::from_slice(&vault::unprotect(bytes)?)
                        .map_err(|_| "Invalid history data")?,
                );
            }
            _ => return Err("Could not read history page".into()),
        }
    }
}

#[cfg(test)]
#[allow(dead_code)]
pub fn load<T: serde::de::DeserializeOwned>(
    dir: &Path,
    batch: uuid::Uuid,
) -> Result<Vec<T>, String> {
    let mut history = Vec::new();
    loop {
        let page = load_page(dir, batch, history.len(), PAGE, None)?;
        let complete = page.len() < PAGE;
        history.extend(page);
        if complete {
            return Ok(history);
        }
    }
}

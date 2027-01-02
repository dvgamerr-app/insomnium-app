use std::{
    fs::File,
    io::{BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write},
    sync::{Arc, Mutex, MutexGuard},
};

pub const MAX_DOWNLOAD: usize = 2 * 1024 * 1024 * 1024;
pub const PAGE: usize = 64 * 1024;

// Bound layout cost for minified responses without changing the bytes used by Copy or Download.
pub fn preview(text: &str, json: bool) -> String {
    let mut output = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let mut rest = line;
        while rest.len() > 256 {
            let mut end = rest.floor_char_boundary(256);
            if json && let Some(at) = rest[..end].rfind("},") {
                end = at + 2;
            }
            output.push_str(&rest[..end]);
            output.push('\n');
            rest = &rest[end..];
        }
        output.push_str(rest);
    }
    output
}

fn storage_error(error: std::io::Error) -> String {
    format!("Temporary response file: {error}")
}

#[derive(Default)]
pub struct Buffer {
    memory: Vec<u8>,
    file: Option<BufWriter<File>>,
    len: usize,
}

impl Buffer {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn in_memory(&self) -> Result<&[u8], String> {
        if self.file.is_some() {
            return Err("Digest verification requires a response within 20 MiB".into());
        }
        Ok(&self.memory)
    }

    pub fn spill(&mut self) -> Result<(), String> {
        let mut file =
            BufWriter::with_capacity(256 * 1024, tempfile::tempfile().map_err(storage_error)?);
        file.write_all(&self.memory).map_err(storage_error)?;
        self.memory = Vec::new();
        self.file = Some(file);
        Ok(())
    }

    pub fn append(&mut self, bytes: &[u8], limit: usize) -> Result<(), String> {
        if bytes.len() > limit - self.len {
            return Err(format!("Response body exceeds {limit} bytes"));
        }
        if self.file.is_none() && self.len + bytes.len() > crate::http::MAX_BODY {
            self.spill()?;
        }
        if let Some(file) = &mut self.file {
            file.write_all(bytes).map_err(storage_error)?;
        } else {
            self.memory.extend_from_slice(bytes);
        }
        self.len += bytes.len();
        Ok(())
    }

    fn rewind(writer: BufWriter<File>) -> Result<File, String> {
        let mut file = writer
            .into_inner()
            .map_err(|e| storage_error(e.into_error()))?;
        file.rewind().map_err(storage_error)?;
        Ok(file)
    }

    pub fn reader(self) -> Result<Box<dyn Read>, String> {
        Ok(match self.file {
            Some(writer) => Box::new(BufReader::with_capacity(128 * 1024, Self::rewind(writer)?)),
            None => Box::new(Cursor::new(self.memory)),
        })
    }

    pub fn finish(self) -> Result<(String, bool, Option<LargeBody>), String> {
        let Some(writer) = self.file else {
            let (body, binary) = crate::http::response_body(self.memory);
            return Ok((body, binary, None));
        };
        let source = LargeBody {
            file: Arc::new(Mutex::new(Self::rewind(writer)?)),
            len: self.len,
        };
        let first = source.read_page(0)?;
        let binary = first.contains(&0) || std::str::from_utf8(&first).is_err();
        let text = if binary {
            "Binary response · Use Download to save the full file.".into()
        } else {
            String::from_utf8(first).map_err(|e| e.to_string())?
        };
        Ok((text, binary, Some(source)))
    }
}

#[derive(Clone, Debug)]
pub struct LargeBody {
    file: Arc<Mutex<File>>,
    pub len: usize,
}

impl std::hash::Hash for LargeBody {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.file).hash(state);
    }
}

impl LargeBody {
    pub fn reader(&self, offset: usize) -> Result<MutexGuard<'_, File>, String> {
        let mut file = self.file.lock().map_err(|_| "Response file unavailable")?;
        file.seek(SeekFrom::Start(offset as u64))
            .map_err(storage_error)?;
        Ok(file)
    }

    pub fn read_page(&self, page: usize) -> Result<Vec<u8>, String> {
        if page >= self.len.div_ceil(PAGE) {
            return Err("Page outside response".into());
        }
        let offset = page * PAGE;
        let mut data = vec![0; (self.len - offset).min(PAGE + 3)];
        self.reader(offset)?
            .read_exact(&mut data)
            .map_err(storage_error)?;
        // The page containing a UTF-8 leading byte owns its continuation bytes.
        let continuation = |b: &&u8| **b & 0xc0 == 0x80;
        let start = if offset == 0 {
            0
        } else {
            data.iter().take(3).take_while(continuation).count()
        };
        let end = PAGE.min(data.len());
        let extra = data[end..].iter().take_while(continuation).count();
        data.truncate(end + extra);
        data.drain(..start);
        Ok(data)
    }
}

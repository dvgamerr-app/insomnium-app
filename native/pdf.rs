use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use windows::{
    Data::Pdf::{PdfDocument, PdfPage, PdfPageRenderOptions},
    Storage::Streams::{DataReader, DataWriter, InMemoryRandomAccessStream},
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::GUID,
};

const PDF_LIMIT: usize = 20 * 1024 * 1024;
const PNG_LIMIT: u64 = 12 * 1024 * 1024;
const PAGE_EDGE: u32 = 1536;
const DEADLINE: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(10);
const PNG_ENCODER: GUID = GUID::from_u128(0x27949969_876a_41d7_9447_568f6a35a4dc);
const ASYNC_STARTED: i32 = 0;
static ACTIVE: Mutex<()> = Mutex::new(());

/// Render a zero-based PDF page on a background thread without using a temporary file.
pub fn render(bytes: &[u8], index: u32, cancel: &AtomicBool) -> Result<(Vec<u8>, u32), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("PDF preview cancelled".into());
    }
    if bytes.len() > PDF_LIMIT {
        return Err("PDF preview exceeds the 20 MiB input limit".into());
    }
    if !bytes[..bytes.len().min(1024)]
        .windows(5)
        .any(|window| window == b"%PDF-")
    {
        return Err("Response is missing a PDF header".into());
    }
    let _active = ACTIVE
        .try_lock()
        .map_err(|_| "A PDF preview is already active")?;
    let _apartment = Apartment::new()?;
    let deadline = Instant::now() + DEADLINE;

    let input =
        InMemoryRandomAccessStream::new().map_err(|_| "Could not create a PDF input stream")?;
    let stream = input
        .GetOutputStreamAt(0)
        .map_err(|_| "Could not open the PDF input stream")?;
    let writer = DataWriter::CreateDataWriter(&stream)
        .map_err(|_| "Could not create the PDF input writer")?;
    writer
        .WriteBytes(bytes)
        .map_err(|_| "Could not write PDF input")?;
    let store = writer
        .StoreAsync()
        .map_err(|_| "Could not start writing PDF input")?;
    let stored = wait(
        deadline,
        cancel,
        || store.Status().map(|status| status.0),
        || store.Cancel(),
        || store.GetResults(),
        "Could not write PDF input",
    )?;
    if stored as usize != bytes.len() {
        return Err("Could not write all PDF input bytes".into());
    }
    writer
        .DetachStream()
        .map_err(|_| "Could not release the PDF input writer")?;
    input
        .Seek(0)
        .map_err(|_| "Could not rewind the PDF input")?;

    let load =
        PdfDocument::LoadFromStreamAsync(&input).map_err(|_| "Could not open the PDF document")?;
    let document = wait(
        deadline,
        cancel,
        || load.Status().map(|status| status.0),
        || load.Cancel(),
        || load.GetResults(),
        "Could not open the PDF document",
    )?;
    let count = document
        .PageCount()
        .map_err(|_| "Could not read the PDF page count")?;
    if index >= count {
        return Err("PDF page index is out of range".into());
    }
    let page = Page(
        document
            .GetPage(index)
            .map_err(|_| "Could not open the PDF page")?,
    );
    let size = page
        .0
        .Size()
        .map_err(|_| "Could not read PDF page dimensions")?;
    let (width, height) = dimensions(size.Width, size.Height)?;
    let options = PdfPageRenderOptions::new().map_err(|_| "Could not create PDF render options")?;
    options
        .SetDestinationWidth(width)
        .and_then(|()| options.SetDestinationHeight(height))
        .and_then(|()| options.SetBitmapEncoderId(PNG_ENCODER))
        .map_err(|_| "Could not set PDF preview dimensions and PNG encoding")?;

    let output =
        InMemoryRandomAccessStream::new().map_err(|_| "Could not create the PDF output stream")?;
    let raster = page
        .0
        .RenderWithOptionsToStreamAsync(&output, &options)
        .map_err(|_| "Could not start rendering the PDF page")?;
    wait(
        deadline,
        cancel,
        || raster.Status().map(|status| status.0),
        || raster.Cancel(),
        || raster.GetResults(),
        "Could not render the PDF page",
    )?;

    let length = output
        .Size()
        .map_err(|_| "Could not measure the PDF preview output")?;
    if !(24..=PNG_LIMIT).contains(&length) {
        return Err("PDF preview produced an invalid or oversized PNG".into());
    }
    let stream = output
        .GetInputStreamAt(0)
        .map_err(|_| "Could not open the PDF preview output")?;
    let reader = DataReader::CreateDataReader(&stream)
        .map_err(|_| "Could not create a PDF preview reader")?;
    let read = reader
        .LoadAsync(length as u32)
        .map_err(|_| "Could not start reading the PDF preview")?;
    let loaded = wait(
        deadline,
        cancel,
        || read.Status().map(|status| status.0),
        || read.Cancel(),
        || read.GetResults(),
        "Could not read the PDF preview",
    )?;
    if u64::from(loaded) != length {
        return Err("PDF preview output was incomplete".into());
    }
    let mut png = vec![0; loaded as usize];
    reader
        .ReadBytes(&mut png)
        .map_err(|_| "Could not read PDF preview bytes")?;
    verify_png(&png)?;
    Ok((png, count))
}

fn dimensions(width: f32, height: f32) -> Result<(u32, u32), String> {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Err("Invalid PDF page dimensions".into());
    }
    let width = f64::from(width);
    let height = f64::from(height);
    let edge = f64::from(PAGE_EDGE);
    let scale = (edge / width.max(height)).min(1.0);
    let size = |value: f64| (value * scale).round().clamp(1.0, edge) as u32;
    Ok((size(width), size(height)))
}

fn verify_png(bytes: &[u8]) -> Result<(), String> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR") {
        return Err("PDF preview output is not PNG".into());
    }
    let width = u32::from_be_bytes(
        bytes[16..20]
            .try_into()
            .expect("minimum PNG length checked"),
    );
    let height = u32::from_be_bytes(
        bytes[20..24]
            .try_into()
            .expect("minimum PNG length checked"),
    );
    if !(1..=PAGE_EDGE).contains(&width) || !(1..=PAGE_EDGE).contains(&height) {
        return Err("PDF preview exceeded its pixel bounds".into());
    }
    Ok(())
}

fn wait<T>(
    deadline: Instant,
    cancelled: &AtomicBool,
    status: impl Fn() -> windows::core::Result<i32>,
    cancel: impl FnOnce() -> windows::core::Result<()>,
    result: impl FnOnce() -> windows::core::Result<T>,
    message: &str,
) -> Result<T, String> {
    loop {
        let started = status().map_err(|_| message)? == ASYNC_STARTED;
        if cancelled.load(Ordering::Relaxed) {
            if started {
                cancel().map_err(|_| "Could not cancel PDF preview")?;
                while Instant::now() < deadline && status().map_err(|_| message)? == ASYNC_STARTED {
                    thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
                }
            }
            return Err("PDF preview cancelled".into());
        }
        if !started {
            return result().map_err(|_| message.into());
        }
        if Instant::now() >= deadline {
            cancel().map_err(|_| "Could not cancel timed-out PDF preview")?;
            return Err("PDF preview timed out".into());
        }
        thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
    }
}

struct Apartment;

impl Apartment {
    fn new() -> Result<Self, String> {
        // WinRT objects are dropped before this balanced call on the same worker.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
            .map_err(|_| "Could not initialize the Windows PDF worker")?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

struct Page(PdfPage);

impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, fmt::Write as _};

    #[test]
    fn wait_drains_cancelled_operation_without_reading_results() {
        let cancelled = AtomicBool::new(false);
        let polls = Cell::new(0);
        let cancel_calls = Cell::new(0);
        let outcome = wait(
            Instant::now() + Duration::from_secs(2),
            &cancelled,
            || {
                polls.set(polls.get() + 1);
                if polls.get() == 1 {
                    cancelled.store(true, Ordering::Relaxed);
                }
                Ok(if polls.get() < 3 { ASYNC_STARTED } else { 2 })
            },
            || {
                cancel_calls.set(cancel_calls.get() + 1);
                Ok(())
            },
            || -> windows::core::Result<()> { panic!("Read results after cancellation") },
            "Fixture operation failed",
        );
        assert_eq!(outcome.unwrap_err(), "PDF preview cancelled");
        assert_eq!(polls.get(), 3);
        assert_eq!(cancel_calls.get(), 1);
    }

    #[test]
    fn renders_a_generated_pdf_page_as_png() {
        let content = "0 0 0 rg\n0 0 32 16 re f\n";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 32 16] /Resources << >> /Contents 4 0 R >>"
                .to_owned(),
            format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
        ];
        let mut pdf = "%PDF-1.4\n".to_owned();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            writeln!(pdf, "{} 0 obj\n{object}\nendobj", index + 1).unwrap();
        }
        let xref = pdf.len();
        pdf.push_str("xref\n0 5\n0000000000 65535 f \n");
        for offset in offsets {
            writeln!(pdf, "{offset:010} 00000 n ").unwrap();
        }
        write!(
            pdf,
            "trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .unwrap();

        let cancelled = AtomicBool::new(false);
        let (png, pages) = render(pdf.as_bytes(), 0, &cancelled).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(pages, 1);
        cancelled.store(true, Ordering::Relaxed);
        assert_eq!(
            render(pdf.as_bytes(), 0, &cancelled).unwrap_err(),
            "PDF preview cancelled"
        );
    }
}

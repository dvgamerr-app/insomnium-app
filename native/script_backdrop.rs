use gpui::{RenderImage, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::Arc;
use windows::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::*,
    Storage::Xps::{PRINT_WINDOW_FLAGS, PW_CLIENTONLY, PrintWindow},
    UI::WindowsAndMessaging::GetClientRect,
};

struct Surface(HDC, HBITMAP, HGDIOBJ);

impl Surface {
    fn new(width: i32, height: i32) -> Option<(Self, *mut u8)> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let mut pixels = std::ptr::null_mut();
            let bitmap =
                CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0).ok()?;
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                let _ = DeleteObject(bitmap.into());
                return None;
            }
            let old = SelectObject(dc, bitmap.into());
            let surface = Self(dc, bitmap, old);
            (!old.is_invalid() && !pixels.is_null()).then_some((surface, pixels.cast()))
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.0, self.2);
            let _ = DeleteDC(self.0);
            let _ = DeleteObject(self.1.into());
        }
    }
}

// Capture only our client area, once per opening. No desktop pixels or disk cache.
pub(super) fn capture(window: &Window) -> Option<Arc<RenderImage>> {
    let RawWindowHandle::Win32(raw) = HasWindowHandle::window_handle(window).ok()?.as_raw() else {
        return None;
    };
    let hwnd = HWND(raw.hwnd.get() as _);
    let mut rect = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rect) }.ok()?;
    let (w, h) = (rect.right, rect.bottom);
    if w < 6 || h < 6 || w.checked_mul(h)? > 16_777_216 {
        return None;
    }
    let (source, _) = Surface::new(w, h)?;
    let (width, height) = (w / 6, h / 6);
    let (small, pixels) = Surface::new(width, height)?;
    let mut data = unsafe {
        const RENDER_FULL_CONTENT: u32 = 2;
        PrintWindow(
            hwnd,
            source.0,
            PRINT_WINDOW_FLAGS(PW_CLIENTONLY.0 | RENDER_FULL_CONTENT),
        )
        .ok()
        .ok()?;
        SetStretchBltMode(small.0, HALFTONE);
        StretchBlt(
            small.0,
            0,
            0,
            width,
            height,
            Some(source.0),
            0,
            0,
            w,
            h,
            SRCCOPY,
        )
        .ok()
        .ok()?;
        GdiFlush().ok().ok()?;
        // The selected top-down 32-bit DIB owns exactly four bytes per pixel until small drops.
        std::slice::from_raw_parts(pixels, (width * height * 4) as usize).to_vec()
    };
    for pixel in data.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    let image = image::RgbaImage::from_raw(width as u32, height as u32, data)?;
    let blurred = image::imageops::fast_blur(&image, 1.);
    Some(Arc::new(RenderImage::new([image::Frame::new(blurred)])))
}

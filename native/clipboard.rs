use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::{ERROR_SUCCESS, GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND, SetLastError},
    System::{
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        Ole::CF_UNICODETEXT,
    },
};

struct Buffer(HGLOBAL);
impl Drop for Buffer {
    fn drop(&mut self) {
        // GlobalFree returns NULL on success, the opposite of the generated binding.
        unsafe {
            if GlobalFree(Some(self.0)).is_ok() {
                eprintln!("Could not free clipboard memory")
            }
        }
    }
}

pub fn copy(window: &Window, text: &str) -> Result<(), String> {
    if text.contains('\0') {
        return Err(
            "Clipboard text contains a NUL byte. Save the response to a file instead.".into(),
        );
    }
    let RawWindowHandle::Win32(raw) = HasWindowHandle::window_handle(window)
        .map_err(|_| "Window unavailable for clipboard copy")?
        .as_raw()
    else {
        unreachable!()
    };
    let units = text.encode_utf16().count() + 1;
    unsafe {
        let data = Buffer(
            GlobalAlloc(GMEM_MOVEABLE, units * 2)
                .map_err(|_| "Could not allocate clipboard text")?,
        );
        let dest = GlobalLock(data.0).cast::<u16>();
        if dest.is_null() {
            return Err("Could not lock clipboard text".into());
        }
        for (i, ch) in text.encode_utf16().chain([0]).enumerate() {
            dest.add(i).write(ch)
        }
        // The last unlock returns zero with ERROR_SUCCESS.
        SetLastError(ERROR_SUCCESS);
        if GlobalUnlock(data.0).is_err() && GetLastError() != ERROR_SUCCESS {
            return Err("Could not prepare clipboard text".into());
        }
        OpenClipboard(Some(HWND(raw.hwnd.get() as _)))
            .map_err(|_| "Clipboard unavailable. Close other clipboard tools and retry.")?;
        let published = EmptyClipboard()
            .and_then(|_| SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(data.0.0))));
        let closed = CloseClipboard();
        published.map_err(|_| "Could not place text on the Windows clipboard")?;
        std::mem::forget(data);
        closed
            .map_err(|_| "Copied text but Windows could not release the clipboard lock".to_string())
    }
}

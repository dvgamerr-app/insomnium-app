#[path = "file_drop.rs"]
pub mod file_drop;

use super::{Client, display_placement};
use gpui::{App, Context, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::{
        Weak,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::mpsc;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                AppendMenuW, CreateMenu, CreatePopupMenu, DestroyMenu, GetWindowPlacement, HMENU,
                IsIconic, MF_POPUP, MF_STRING, PBT_APMSUSPEND, SetMenu, WINDOWPLACEMENT,
                WM_COMMAND, WM_NCDESTROY, WM_POWERBROADCAST, WPF_RESTORETOMAXIMIZED,
            },
        },
    },
    core::{HSTRING, Result},
};

pub fn request_close(window: &Window) -> std::result::Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    let RawWindowHandle::Win32(raw) = HasWindowHandle::window_handle(window)
        .map_err(|e| e.to_string())?
        .as_raw()
    else {
        return Err("Missing Windows handle".into());
    };
    unsafe {
        PostMessageW(
            Some(HWND(raw.hwnd.get() as _)),
            WM_CLOSE,
            WPARAM(0),
            LPARAM(0),
        )
    }
    .map_err(|e| e.to_string())
}
pub fn restore_maximized(window: &Window) -> bool {
    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Win32(raw) = handle.as_raw()
    {
        let hwnd = HWND(raw.hwnd.get() as _);
        if unsafe { IsIconic(hwnd) }.as_bool() {
            let mut placement = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if unsafe { GetWindowPlacement(hwnd, &mut placement) }.is_ok() {
                return placement.flags.contains(WPF_RESTORETOMAXIMIZED);
            }
        }
    }
    window.is_maximized()
}

pub fn monitor_id(window: &Window, cx: &App) -> Option<String> {
    display_placement::window_monitor_id(window)
        .or_else(|| window.display(cx)?.uuid().ok())
        .map(|id| id.to_string())
}

type Command = (&'static str, &'static str);
const MENUS: &[(&str, &[Command])] = &[
    (
        "&File",
        &[
            ("&New request\tCtrl+N", "New"),
            ("&Open for import…\tCtrl+O", "Open"),
            ("&Save workspace\tCtrl+S", "Save"),
            ("&Duplicate request\tCtrl+D", "Duplicate"),
            ("&Close tab\tCtrl+W", "Close tab"),
            ("Se&ttings", "Settings"),
        ],
    ),
    (
        "&Request",
        &[
            ("&Send\tCtrl+Enter", "Send"),
            ("&Cancel\tEsc", "Cancel"),
            ("&Open URL…", "Open URL"),
            ("&Delete request…", "Delete"),
        ],
    ),
    (
        "&View",
        &[
            ("Switch &theme", "Theme"),
            ("Zoom &in\tCtrl++", "Zoom +"),
            ("Zoom &out\tCtrl+-", "Zoom −"),
            ("&Narrower editor\tCtrl+Alt+Left", "Narrower"),
            ("&Wider editor\tCtrl+Alt+Right", "Wider"),
        ],
    ),
    ("&Help", &[("&About Insomnium", "About")]),
];
const FIRST: usize = 0x4100;
pub type StreamJob = Rc<Cell<Weak<AtomicBool>>>;
struct WindowRoute {
    actions: mpsc::Sender<&'static str>,
    stream: StreamJob,
}
thread_local! {
    static HANDLERS:RefCell<HashMap<usize,WindowRoute>>=RefCell::new(HashMap::new());
}

unsafe extern "system" fn command(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    let key = hwnd.0 as usize;
    if msg == WM_NCDESTROY {
        HANDLERS.with(|routes| routes.borrow_mut().remove(&key));
        unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(command), id);
        }
    } else if msg == WM_POWERBROADCAST && w.0 == PBT_APMSUSPEND as usize {
        // Signal the current stream before sleep, never queue cancellation against a later job.
        HANDLERS.with(|routes| {
            if let Some(route) = routes.borrow().get(&key)
                && let Some(job) = route.stream.take().upgrade()
            {
                job.store(true, Ordering::Release);
            }
        });
        return LRESULT(1);
    } else if msg == WM_COMMAND
        && l.0 == 0
        && (FIRST..=0xffff).contains(&w.0)
        && let Some((_, action)) = MENUS
            .iter()
            .flat_map(|(_, items)| items.iter())
            .nth(w.0 - FIRST)
    {
        HANDLERS.with(|routes| {
            if let Some(route) = routes.borrow().get(&key)
                && route.actions.try_send(action).is_err()
            {
                eprintln!("Window command queue unavailable");
            }
        });
        return LRESULT(0);
    }
    unsafe { DefSubclassProc(hwnd, msg, w, l) }
}

struct Menu(HMENU);
impl Drop for Menu {
    fn drop(&mut self) {
        if let Err(e) = unsafe { DestroyMenu(self.0) } {
            eprintln!("Could not release menu: {e}")
        }
    }
}

pub fn install(window: &Window, cx: &mut Context<Client>, stream: StreamJob) -> Result<()> {
    let RawWindowHandle::Win32(raw) = HasWindowHandle::window_handle(window)
        .expect("native window")
        .as_raw()
    else {
        unreachable!()
    };
    let hwnd = HWND(raw.hwnd.get() as _);
    let (tx, mut rx) = mpsc::channel(32);
    // Each successful attachment transfers ownership to the parent menu or window.
    unsafe {
        let bar = Menu(CreateMenu()?);
        let mut index = FIRST;
        for (title, items) in MENUS {
            let submenu = Menu(CreatePopupMenu()?);
            for (label, _) in *items {
                AppendMenuW(submenu.0, MF_STRING, index, &HSTRING::from(*label))?;
                index += 1;
            }
            AppendMenuW(
                bar.0,
                MF_POPUP,
                submenu.0.0 as usize,
                &HSTRING::from(*title),
            )?;
            std::mem::forget(submenu);
        }
        SetWindowSubclass(hwnd, Some(command), FIRST, 0).ok()?;
        if let Err(error) = SetMenu(hwnd, Some(bar.0)) {
            let _ = RemoveWindowSubclass(hwnd, Some(command), FIRST);
            return Err(error);
        }
        std::mem::forget(bar);
    }
    HANDLERS.with(|routes| {
        routes.borrow_mut().insert(
            hwnd.0 as usize,
            WindowRoute {
                actions: tx,
                stream,
            },
        )
    });
    cx.spawn_in(window, async move |this, cx| {
        while let Some(action) = rx.recv().await {
            if this
                .update_in(cx, |app, win, cx| app.dispatch(action, 0, win, cx))
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
    Ok(())
}

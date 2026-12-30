use gpui::{Bounds, Pixels, PlatformDisplay, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use uuid::Uuid;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT},
        Graphics::Gdi::{
            EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONULL,
            MONITORINFOEXW, MonitorFromWindow,
        },
        UI::{
            HiDpi::{
                AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI,
            },
            WindowsAndMessaging::{
                GWL_EXSTYLE, GWL_STYLE, GetMenu, GetWindowLongW, GetWindowPlacement,
                IsWindowVisible, SetWindowPlacement, WINDOW_EX_STYLE, WINDOW_STYLE,
                WINDOWPLACEMENT, WS_EX_TOOLWINDOW,
            },
        },
    },
    core::BOOL,
};

struct MonitorMatch {
    id: Uuid,
    found: Option<(HMONITOR, MONITORINFOEXW)>,
}

fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFOEXW> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast()) }
        .as_bool()
        .then_some(info)
}

fn monitor_uuid(info: &MONITORINFOEXW) -> Uuid {
    // GPUI derives the display UUID from the full, padded Win32 device name.
    let name: Vec<_> = info
        .szDevice
        .iter()
        .flat_map(|ch| ch.to_be_bytes())
        .collect();
    Uuid::new_v5(&Uuid::NAMESPACE_DNS, &name)
}

pub(crate) fn window_monitor_id(window: &Window) -> Option<Uuid> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return None;
    };
    let hwnd = HWND(raw.hwnd.get() as _);
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
    monitor_info(monitor).as_ref().map(monitor_uuid)
}

unsafe extern "system" fn match_monitor(
    monitor: HMONITOR,
    _: HDC,
    _: *mut RECT,
    state: LPARAM,
) -> BOOL {
    let state = unsafe { &mut *(state.0 as *mut MonitorMatch) };
    if let Some(info) = monitor_info(monitor)
        && monitor_uuid(&info) == state.id
    {
        state.found = Some((monitor, info));
    }
    BOOL(1)
}

pub(crate) fn physical_rect(bounds: Bounds<Pixels>, dpi: u32) -> Option<RECT> {
    let scale = f64::from(dpi) / 96.0;
    let edges = [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()]
        .map(|value| (f64::from(f32::from(value)) * scale).round());
    let [left, top, right, bottom] = edges;
    (left < right
        && top < bottom
        && edges
            .iter()
            .all(|edge| (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(edge)))
    .then(|| RECT {
        left: left as i32,
        top: top as i32,
        right: right as i32,
        bottom: bottom as i32,
    })
}

pub enum Placement {
    Hidden,
    Unchanged,
    Move(HWND, WINDOWPLACEMENT),
}

impl Placement {
    pub fn apply(self) -> Result<(), String> {
        if let Self::Move(hwnd, placement) = self {
            // Win32 synchronously notifies GPUI, so move only after leaving the app update.
            unsafe { SetWindowPlacement(hwnd, &placement) }.map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

// GPUI measures the frame before we install the menu. Use the same native frame in both directions.
fn frame_size(hwnd: HWND, dpi: u32) -> Result<(i32, i32), String> {
    let mut frame = RECT::default();
    unsafe {
        AdjustWindowRectExForDpi(
            &mut frame,
            WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32),
            !GetMenu(hwnd).is_invalid(),
            WINDOW_EX_STYLE(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32),
            dpi,
        )
    }
    .map_err(|e| e.to_string())?;
    Ok((frame.right - frame.left, frame.bottom - frame.top))
}

pub fn saved_geometry(window: &Window) -> Option<[i32; 4]> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return None;
    };
    let hwnd = HWND(raw.hwnd.get() as _);
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        return None;
    }
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut placement) }.ok()?;
    let r = placement.rcNormalPosition;
    let (width, height) = frame_size(hwnd, dpi).ok()?;
    Some(
        [
            r.left + width / 2,
            r.top + height / 2,
            r.right - r.left - width,
            r.bottom - r.top - height,
        ]
        .map(|v| (f64::from(v) * 96.0 / f64::from(dpi)).round() as i32),
    )
}

pub fn prepare(
    window: &mut Window,
    display: &dyn PlatformDisplay,
    bounds: Bounds<Pixels>,
) -> Result<Placement, String> {
    let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
    let RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return Ok(Placement::Unchanged);
    };
    let hwnd = HWND(raw.hwnd.get() as _);
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return Ok(Placement::Hidden);
    }
    let mut target = MonitorMatch {
        id: display.uuid().map_err(|e| e.to_string())?,
        found: None,
    };
    unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(match_monitor),
            LPARAM(&mut target as *mut MonitorMatch as isize),
        )
        .ok()
    }
    .map_err(|e| e.to_string())?;
    let Some((monitor, info)) = target.found else {
        return Ok(Placement::Unchanged);
    };
    let (mut dpi_x, mut dpi_y) = (0, 0);
    unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
        .map_err(|e| e.to_string())?;
    let Some(mut normal) = physical_rect(bounds, dpi_x).filter(|_| dpi_x == dpi_y) else {
        return Ok(Placement::Unchanged);
    };

    let ex_style = WINDOW_EX_STYLE(unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32);
    let work = info.monitorInfo.rcWork;
    let screen = info.monitorInfo.rcMonitor;
    let (mut x, mut y) = (
        (i64::from(normal.left) + i64::from(normal.right)) / 2,
        (i64::from(normal.top) + i64::from(normal.bottom)) / 2,
    );
    if !ex_style.contains(WS_EX_TOOLWINDOW) {
        x += i64::from(work.left) - i64::from(screen.left);
        y += i64::from(work.top) - i64::from(screen.top);
    }
    if !(i64::from(screen.left)..i64::from(screen.right)).contains(&x)
        || !(i64::from(screen.top)..i64::from(screen.bottom)).contains(&y)
    {
        return Ok(Placement::Unchanged);
    }
    let (width, height) = frame_size(hwnd, dpi_x)?;
    normal.left -= width / 2;
    normal.top -= height / 2;
    normal.right += width - width / 2;
    normal.bottom += height - height / 2;
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut placement) }.map_err(|e| e.to_string())?;
    if unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) } == monitor
        && placement.rcNormalPosition == normal
    {
        return Ok(Placement::Unchanged);
    }
    placement.rcNormalPosition = normal;
    Ok(Placement::Move(hwnd, placement))
}

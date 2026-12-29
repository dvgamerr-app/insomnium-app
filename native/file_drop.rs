use crate::Client;
use gpui::{Context, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{cell::Cell, ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
use tokio::sync::mpsc;
use windows::{
    Win32::{
        Foundation::{E_POINTER, HWND, POINTL, S_OK},
        System::{
            Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL},
            Ole::{
                CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget,
                IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
            },
            SystemServices::MODIFIERKEYS_FLAGS,
        },
        UI::Shell::{DragQueryFileW, HDROP},
    },
    core::{Ref, Result, implement},
};

fn format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..Default::default()
    }
}

fn single_path(drop: HDROP) -> Option<PathBuf> {
    unsafe {
        if drop.is_invalid() || DragQueryFileW(drop, u32::MAX, None) != 1 {
            return None;
        }
        let length = DragQueryFileW(drop, 0, None);
        if !(1..=32767).contains(&length) {
            return None;
        }
        let mut path = vec![0; length as usize + 1];
        if DragQueryFileW(drop, 0, Some(&mut path)) != length {
            return None;
        }
        Some(OsString::from_wide(&path[..length as usize]).into())
    }
}

#[test]
fn shell_drop_reads_one_unicode_file_for_review_and_honors_cancellation() {
    use std::{fs, sync::atomic::AtomicBool};
    use windows::{
        Win32::{
            System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName},
        },
        core::HSTRING,
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("คำขอ demo.json");
    let json = r#"{"info":{"name":"Drop"},"item":[{"name":"Dropped","request":{"method":"GET","url":"https://example.test/"}}]}"#;
    fs::write(&path, json).unwrap();
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
    let _apartment = Apartment;
    let dropped = unsafe {
        let item: IShellItem =
            SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).unwrap();
        let data: IDataObject = item.BindToHandler(None, &BHID_DataObject).unwrap();
        assert_eq!(data.QueryGetData(&format()), S_OK);
        let (sender, mut receiver) = mpsc::channel(1);
        let target: IDropTarget = FileDrop {
            sender: sender.downgrade(),
            _closed: gpui::Subscription::new(|| {}),
            supported: Cell::new(false),
        }
        .into();
        let point = POINTL { x: -450, y: 200 };
        let mut effect = DROPEFFECT_COPY;
        target
            .DragEnter(&data, Default::default(), point, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_COPY);
        target.DragLeave().unwrap();
        target
            .DragOver(Default::default(), point, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);
        assert!(receiver.try_recv().is_err());
        effect = DROPEFFECT_COPY;
        target
            .DragEnter(&data, Default::default(), point, &mut effect)
            .unwrap();
        target
            .Drop(&data, Default::default(), point, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_COPY);
        target
            .DragEnter(&data, Default::default(), point, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);
        let file = receiver.try_recv().unwrap().unwrap();
        drop(sender);
        effect = DROPEFFECT_COPY;
        target
            .DragOver(Default::default(), point, &mut effect)
            .unwrap();
        assert_eq!(effect, DROPEFFECT_NONE);
        file
    };
    assert_eq!(
        dropped.canonicalize().unwrap(),
        path.canonicalize().unwrap()
    );
    let cancel = AtomicBool::new(false);
    let input = crate::files::read_dropped(&dropped, &cancel).unwrap();
    let requests = crate::transfer::import(&cancel, &input).unwrap();
    assert_eq!(requests[0].name, "Dropped");
    assert!(crate::files::read_dropped(&dropped, &AtomicBool::new(true)).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), json);
}

#[implement(IDropTarget)]
struct FileDrop {
    sender: mpsc::WeakSender<Option<PathBuf>>,
    _closed: gpui::Subscription,
    supported: Cell<bool>,
}

impl IDropTarget_Impl for FileDrop_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.supported
            .set(unsafe { data.ok()?.QueryGetData(&format()) == S_OK });
        self.DragOver(keys, point, effect)
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let effect = unsafe { effect.as_mut() }.ok_or(E_POINTER)?;
        *effect = if self.supported.get()
            && self
                .sender
                .upgrade()
                .is_some_and(|sender| sender.capacity() > 0)
        {
            *effect & DROPEFFECT_COPY
        } else {
            DROPEFFECT_NONE
        };
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.supported.set(false);
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let effect = unsafe { effect.as_mut() }.ok_or(E_POINTER)?;
        let allowed = *effect & DROPEFFECT_COPY;
        *effect = DROPEFFECT_NONE;
        if !self.supported.replace(false) || allowed == DROPEFFECT_NONE {
            return Ok(());
        }
        if self.sender.strong_count() == 0 {
            return Ok(());
        }
        let path = unsafe {
            let mut medium = data.ok()?.GetData(&format())?;
            // CF_HDROP is the handle itself, never a pointer to another handle.
            let path = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
                single_path(HDROP(medium.u.hGlobal.0))
            } else {
                None
            };
            ReleaseStgMedium(&mut medium);
            path
        };
        let valid = path.is_some();
        if self
            .sender
            .upgrade()
            .is_some_and(|sender| sender.try_send(path).is_ok())
            && valid
        {
            *effect = DROPEFFECT_COPY;
        }
        Ok(())
    }
}

pub fn install(window: &Window, cx: &mut Context<Client>) -> Result<IDropTarget> {
    let RawWindowHandle::Win32(raw) = HasWindowHandle::window_handle(window)
        .expect("native window")
        .as_raw()
    else {
        unreachable!()
    };
    let hwnd = HWND(raw.hwnd.get() as _);
    let (sender, mut receiver) = mpsc::channel(1);
    let handle = window.window_handle();
    let weak = sender.downgrade();
    let mut owner = Some(sender);
    let target: IDropTarget = FileDrop {
        sender: weak,
        _closed: cx.on_window_closed(move |cx| {
            if !cx.windows().contains(&handle) {
                owner.take();
            }
        }),
        supported: Cell::new(false),
    }
    .into();
    // Replace GPUI 0.2.2's CF_HDROP reader. GPUI revokes the registration on window destruction.
    unsafe {
        RevokeDragDrop(hwnd)?;
        RegisterDragDrop(hwnd, &target)?;
    }
    cx.spawn_in(window, async move |this, cx| {
        while let Some(path) = receiver.recv().await {
            if this
                .update_in(cx, |app, window, cx| {
                    app.drop_files(path.as_slice(), window, cx)
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
    Ok(target)
}

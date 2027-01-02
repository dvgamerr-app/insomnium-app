#![cfg(windows)]

#[path = "../native/background.rs"]
mod background;
#[allow(dead_code)]
#[path = "../native/history_db.rs"]
mod history_db;
#[allow(dead_code)]
#[path = "../native/vault.rs"]
mod vault;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM},
        Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromWindow},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            StationsAndDesktops::{CloseDesktop, CreateDesktopW, EnumDesktopWindows, HDESK},
            Threading::{
                CreateProcessW, GetExitCodeProcess, PROCESS_INFORMATION, STARTUPINFOW,
                TerminateProcess, WaitForSingleObject,
            },
            Variant::VARIANT,
        },
        UI::Accessibility::{
            CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
            IUIAutomationInvokePattern, TreeScope_Children, UIA_ExpandCollapsePatternId,
            UIA_InvokePatternId, UIA_NamePropertyId,
        },
        UI::WindowsAndMessaging::{
            GetMenu, GetMenuItemID, GetSubMenu, GetWindowRect, GetWindowThreadProcessId,
            IsWindowVisible, MoveWindow, PostMessageW, WM_CLOSE, WM_COMMAND,
        },
    },
    core::{BOOL, HSTRING, PCWSTR, PWSTR},
};

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

struct Controls {
    ui: IUIAutomation,
    root: IUIAutomationElement,
    _apartment: Apartment,
}

impl Controls {
    fn new(app: &Session) -> Self {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let apartment = Apartment;
            let ui: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap();
            let root = ui.ElementFromHandle(app.window).unwrap();
            Self {
                ui,
                root,
                _apartment: apartment,
            }
        }
    }

    fn find(&self, name: &str) -> IUIAutomationElement {
        unsafe {
            let filter = self
                .ui
                .CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(name))
                .unwrap();
            wait_for(name, || {
                self.root.FindFirst(TreeScope_Children, &filter).ok()
            })
        }
    }

    fn assert_tool_page(&self, tool: &str) {
        self.find(&format!("Tool · {tool}"));
        self.find(&format!("Close tool · Close {tool}"));
        for name in [
            "Request URL",
            "Send",
            "Tab · Body",
            "Tab · Headers",
            "Request body",
        ] {
            unsafe {
                let filter = self
                    .ui
                    .CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(name))
                    .unwrap();
                assert!(
                    self.root.FindFirst(TreeScope_Children, &filter).is_err(),
                    "{name} leaked into the {tool} page"
                );
            }
        }
    }

    fn assert_no_control_prefix(&self, prefix: &str) {
        unsafe {
            let all = self.ui.CreateTrueCondition().unwrap();
            let names = wait_for("stable accessibility snapshot", || {
                let elements = self.root.FindAll(TreeScope_Children, &all).ok()?;
                (0..elements.Length().ok()?)
                    .map(|i| Some(elements.GetElement(i).ok()?.CurrentName().ok()?.to_string()))
                    .collect::<Option<Vec<_>>>()
            });
            for name in names {
                assert!(!name.starts_with(prefix), "{name} is visible");
            }
        }
    }

    fn enabled(&self, name: &str) -> IUIAutomationElement {
        unsafe {
            let filter = self
                .ui
                .CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(name))
                .unwrap();
            wait_for(name, || {
                let element = self.root.FindFirst(TreeScope_Children, &filter).ok()?;
                element
                    .CurrentIsEnabled()
                    .ok()?
                    .as_bool()
                    .then_some(element)
            })
        }
    }
    fn invoke(&self, name: &str) {
        unsafe {
            let button = self.enabled(name);
            assert!(button.CurrentIsEnabled().unwrap().as_bool(), "{name}");
            let pattern: IUIAutomationInvokePattern =
                button.GetCurrentPatternAs(UIA_InvokePatternId).unwrap();
            pattern.Invoke().unwrap();
        }
    }

    fn expand_menu(&self) {
        let trigger = self.enabled("Insomnium menu");
        unsafe {
            let pattern: IUIAutomationExpandCollapsePattern = trigger
                .GetCurrentPatternAs(UIA_ExpandCollapsePatternId)
                .unwrap();
            pattern.Expand().unwrap();
        }
    }

    fn open_environment(&self) {
        self.invoke_prefix("Tab · Environment · ");
        self.invoke("Tab · Manage environments");
    }

    fn open_request_authorization(&self) {
        self.invoke("Tab · Headers");
        self.invoke("Request authorization · Authorization");
    }

    fn open_bulk_edit(&self, field: &str) {
        let bulk_visible = unsafe {
            let condition = |name: &str| {
                self.ui
                    .CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(name))
                    .unwrap()
            };
            let bulk = condition("Bulk edit");
            let editor = condition(field);
            wait_for(field, || {
                if self.root.FindFirst(TreeScope_Children, &bulk).is_ok() {
                    Some(true)
                } else {
                    self.root
                        .FindFirst(TreeScope_Children, &editor)
                        .ok()
                        .map(|_| false)
                }
            })
        };
        if bulk_visible {
            self.invoke("Bulk edit");
        }
        self.find(field);
    }

    fn assert_request_rows(&self) {
        self.find("Row value");
        self.find("Add row");
        self.find("Bulk edit");
    }

    fn open_import(&self) {
        self.expand_menu();
        self.invoke("Menu · Import");
    }

    fn open_collection_section(&self, collection: &str, action: &str) {
        self.invoke(&format!("Collection:tools · {collection}"));
        self.invoke("Tree:manage · Collection settings");
        self.invoke(&format!("Manage section · {action}"));
        self.assert_tool_page(collection);
    }

    fn find_prefix(&self, prefix: &str) {
        self.control_name(prefix, false);
    }
    fn invoke_prefix(&self, prefix: &str) {
        self.invoke(&self.control_name(prefix, true));
    }
    fn control_name(&self, prefix: &str, enabled: bool) -> String {
        unsafe {
            let all = self.ui.CreateTrueCondition().unwrap();
            wait_for(prefix, || {
                let elements = self.root.FindAll(TreeScope_Children, &all).ok()?;
                (0..elements.Length().ok()?).find_map(|index| {
                    let element = elements.GetElement(index).ok()?;
                    let name = element.CurrentName().ok()?.to_string();
                    (name.starts_with(prefix)
                        && (!enabled || element.CurrentIsEnabled().ok()?.as_bool()))
                    .then_some(name)
                })
            })
        }
    }

    fn focus(&self, name: &str) -> IUIAutomationElement {
        let field = self.enabled(name);
        unsafe {
            field
                .SetFocus()
                .unwrap_or_else(|e| panic!("Focus {name}: {e}"))
        };
        wait_for(name, || unsafe {
            field
                .CurrentHasKeyboardFocus()
                .ok()?
                .as_bool()
                .then_some(())
        });
        field
    }
}

struct Session {
    desktop: HDESK,
    process: PROCESS_INFORMATION,
    window: HWND,
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            let handle = self.process.hProcess;
            if !handle.is_invalid() {
                if WaitForSingleObject(handle, 0) == WAIT_TIMEOUT {
                    let _ = TerminateProcess(handle, 1);
                    let _ = WaitForSingleObject(handle, 5000);
                }
                let _ = CloseHandle(handle);
                let _ = CloseHandle(self.process.hThread);
            }
            let _ = CloseDesktop(self.desktop);
        }
    }
}

unsafe extern "system" fn find_window(hwnd: HWND, data: LPARAM) -> BOOL {
    // EnumDesktopWindows calls synchronously while the session is exclusively borrowed.
    let session = unsafe { &mut *(data.0 as *mut Session) };
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == session.process.dwProcessId
            && IsWindowVisible(hwnd).as_bool()
            && !GetMenu(hwnd).is_invalid()
        {
            session.window = hwnd;
        }
    }
    BOOL(1)
}

fn wait_for<T>(label: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "Timed out waiting for {label}");
        thread::sleep(Duration::from_millis(30));
    }
}

impl Session {
    fn press(&self, key: usize) {
        use windows::Win32::UI::WindowsAndMessaging::{WM_KEYDOWN, WM_KEYUP};
        for event in [WM_KEYDOWN, WM_KEYUP] {
            unsafe { PostMessageW(Some(self.window), event, WPARAM(key), LPARAM(1)).unwrap() }
        }
    }

    fn type_text(&self, text: &str) {
        use windows::Win32::UI::WindowsAndMessaging::{
            SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_CHAR,
        };
        for unit in text.encode_utf16() {
            let sent = unsafe {
                SendMessageTimeoutW(
                    self.window,
                    WM_CHAR,
                    WPARAM(unit as usize),
                    LPARAM(1),
                    SMTO_ABORTIFHUNG,
                    3000,
                    None,
                )
            };
            assert_ne!(sent.0, 0);
        }
    }

    fn open(root: &Path) -> Self {
        let name = format!("Insomnium-{}", uuid::Uuid::new_v4());
        let mut desktop: Vec<_> = name.encode_utf16().chain([0]).collect();
        let exe = root.join("insomnium.exe");
        let mut command: Vec<_> = format!("\"{}\" --portable", exe.display())
            .encode_utf16()
            .chain([0])
            .collect();
        let start = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            ..Default::default()
        };
        unsafe {
            let mut session = Self {
                desktop: CreateDesktopW(
                    &HSTRING::from(name),
                    PCWSTR::null(),
                    None,
                    Default::default(),
                    0x1ff,
                    None,
                )
                .unwrap(),
                process: Default::default(),
                window: HWND::default(),
            };
            CreateProcessW(
                &HSTRING::from(exe.as_os_str()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                Default::default(),
                None,
                &HSTRING::from(root.as_os_str()),
                &start,
                &mut session.process,
            )
            .unwrap();
            wait_for("visible GPUI window with native menu", || {
                assert_eq!(
                    WaitForSingleObject(session.process.hProcess, 0),
                    WAIT_TIMEOUT,
                    "early exit"
                );
                let data = LPARAM(std::ptr::from_mut(&mut session) as isize);
                windows::Win32::Foundation::SetLastError(windows::Win32::Foundation::ERROR_SUCCESS);
                if let Err(error) =
                    EnumDesktopWindows(Some(session.desktop), Some(find_window), data)
                {
                    // A new desktop can have no windows before GPUI starts.
                    assert_eq!(error.code().0, 0, "{error}");
                }
                (!session.window.is_invalid()).then_some(())
            });
            session
        }
    }

    fn dimensions(&self) -> (i32, i32) {
        let mut rect = RECT::default();
        unsafe { GetWindowRect(self.window, &mut rect).unwrap() }
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    fn command(&self, menu: i32, position: i32) {
        unsafe {
            let id = GetMenuItemID(GetSubMenu(GetMenu(self.window), menu), position);
            assert_ne!(id, u32::MAX);
            PostMessageW(
                Some(self.window),
                WM_COMMAND,
                WPARAM(id as usize),
                LPARAM(0),
            )
            .unwrap();
        }
    }

    fn close_request(&self) {
        unsafe { PostMessageW(Some(self.window), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap() }
    }

    fn exit(self) {
        self.close_request();
        self.wait_exit();
    }

    fn wait_exit(self) {
        unsafe {
            assert_eq!(
                WaitForSingleObject(self.process.hProcess, 15000),
                WAIT_OBJECT_0
            );
            let mut code = 1;
            GetExitCodeProcess(self.process.hProcess, &mut code).unwrap();
            assert_eq!(code, 0);
        }
    }
}

fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::copy(
        env!("CARGO_BIN_EXE_insomnium"),
        root.path().join("insomnium.exe"),
    )
    .unwrap();
    root
}

fn write_yaml(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_yaml_ng::to_string(value).unwrap()).unwrap();
}

fn seed(root: &Path, data: Value) -> std::path::PathBuf {
    let mut collections = Vec::<(String, Vec<Value>)>::new();
    for (index, request) in data["requests"].as_array().unwrap().iter().enumerate() {
        let collection = request["collection"].as_str().unwrap_or("Default");
        let slot = collections.iter().position(|(name, _)| name == collection);
        let slot = slot.unwrap_or_else(|| {
            collections.push((collection.to_owned(), Vec::new()));
            collections.len() - 1
        });
        collections[slot].1.push(request.clone());
        let mut directory = root.join(collection);
        for name in request["folder"]
            .as_str()
            .unwrap_or_default()
            .split('/')
            .filter(|part| !part.is_empty())
        {
            directory.push(name);
            write_yaml(
                &directory.join("folder.yaml"),
                &serde_json::json!({"name":name}),
            );
        }
        let mut file = serde_json::json!({
            "id":request["id"],
            "name":request["name"].as_str().unwrap_or("New Request"),
            "method":request["method"].as_str().unwrap_or("GET"),
            "url":request["url"].as_str().unwrap_or_default()
        });
        for key in ["headers", "query", "kind", "pinned", "outputs"] {
            if let Some(value) = request.get(key) {
                file[key] = value.clone();
            }
        }
        if let Some(body) = request.get("body") {
            file["body"] = serde_json::json!({"type":"text","content":body});
        }
        write_yaml(&directory.join(format!("request-{index}.yaml")), &file);
    }
    let mut roots = Vec::new();
    for (name, requests) in collections {
        let directory = root.join(&name);
        write_yaml(
            &directory.join("collection.yaml"),
            &serde_json::json!({
                "id":uuid::Uuid::new_v4().to_string(),
                "name":name,
                "order":requests.iter().map(|request| &request["id"]).collect::<Vec<_>>()
            }),
        );
        roots.push(directory);
    }
    let profile = root.join("profile/profile.yaml");
    let selected = data["selected"].as_u64().unwrap_or(0) as usize;
    let mut preferences = data
        .get("preferences")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    if preferences.get("tabs").is_none() {
        preferences["tabs"] = serde_json::json!([data["requests"][selected]["id"]]);
    }
    write_yaml(
        &profile,
        &serde_json::json!({
            "collections":roots,
            "selected":selected,
            "preferences":preferences,
            "environment":data["environment"].as_str().unwrap_or_default()
        }),
    );
    profile
}

fn read_yaml(path: &Path) -> Option<Value> {
    serde_yaml_ng::from_slice(&fs::read(path).ok()?).ok()
}

fn saved_fixture(root: &Path) -> Option<Value> {
    fn requests(
        directory: &Path,
        docs: &mut std::collections::HashMap<String, Value>,
    ) -> Option<()> {
        for entry in fs::read_dir(directory).ok()? {
            let path = entry.ok()?.path();
            let name = path.file_name()?.to_str()?;
            if name.starts_with('.')
                || matches!(name, "collection.yaml" | "folder.yaml" | "environments")
            {
                continue;
            }
            if path.is_dir() && path.join("folder.yaml").is_file() {
                requests(&path, docs)?;
            } else if path.extension().is_some_and(|ext| ext == "yaml") {
                let mut value = read_yaml(&path)?;
                assert!(value.get("auth").is_none(), "{}", path.display());
                let id = value["id"].as_str()?.to_owned();
                if let Some(body) = value["body"]["content"].as_str() {
                    value["body"] = Value::String(body.to_owned());
                }
                docs.insert(id, value);
            }
        }
        Some(())
    }
    let profile = root.join("profile");
    let mut state = read_yaml(&profile.join("profile.yaml"))?;
    let history = if let Some(id) = state["history"].as_str() {
        let batch = uuid::Uuid::parse_str(id).ok()?;
        history_db::load::<Value>(&profile, batch).ok()?
    } else {
        Vec::new()
    };
    assert!(
        history
            .iter()
            .all(|entry| { entry["request"]["auth"].is_null() || entry["request"]["auth"] == "" })
    );
    state["history"] = Value::Array(history);
    let mut documents = Vec::new();
    for collection in state["collections"].as_array()? {
        let directory = Path::new(collection.as_str()?);
        let manifest = read_yaml(&directory.join("collection.yaml"))?;
        let mut docs = std::collections::HashMap::new();
        requests(directory, &mut docs)?;
        if let Some(order) = manifest["order"].as_array() {
            for id in order {
                documents.push(docs.remove(id.as_str()?)?);
            }
        }
        if !docs.is_empty() {
            return None;
        }
    }
    state["requests"] = Value::Array(documents);
    Some(state)
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn dismissing_import_and_attachment_dialogs_keeps_the_workspace_unchanged() {
    unsafe extern "system" fn find_dialog(hwnd: HWND, data: LPARAM) -> BOOL {
        use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
        let (owner, dialog) = unsafe { &mut *(data.0 as *mut (u32, HWND)) };
        let mut pid = 0;
        let mut name = [0; 32];
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == *owner && IsWindowVisible(hwnd).as_bool() {
                let len = GetClassNameW(hwnd, &mut name);
                if String::from_utf16_lossy(&name[..len as usize]) == "#32770" {
                    *dialog = hwnd;
                }
            }
        }
        BOOL(1)
    }
    let root = fixture();
    let profile = seed(
        root.path(),
        serde_json::json!({"requests":[{"id":uuid::Uuid::new_v4(),"name":"Attachment fixture"}]}),
    );
    let original_profile = fs::read(&profile).unwrap();
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    let dialog = || {
        wait_for("Windows file dialog", || unsafe {
            let mut query = (app.process.dwProcessId, HWND::default());
            let data = LPARAM(std::ptr::from_mut(&mut query) as isize);
            EnumDesktopWindows(Some(app.desktop), Some(find_dialog), data).unwrap();
            (!query.1.is_invalid()).then_some(query.1)
        })
    };
    app.command(0, 1);
    unsafe { PostMessageW(Some(dialog()), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap() };
    ui.find("Cancelled");
    assert!(unsafe { ui.find("Send").CurrentIsEnabled().unwrap().as_bool() });
    ui.invoke("Tab · Body");
    ui.invoke("Attach");
    let attachment = dialog();
    ui.find("Cancel");
    assert!(!unsafe {
        ui.find("Tab · Headers")
            .CurrentIsEnabled()
            .unwrap()
            .as_bool()
    });
    app.close_request();
    ui.find("Cancelling work. Close again when it stops.");
    unsafe { PostMessageW(Some(attachment), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap() };
    ui.find("Cancelled");
    assert!(unsafe { ui.find("Send").CurrentIsEnabled().unwrap().as_bool() });
    ui.focus("Request body");
    drop(ui);
    app.exit();
    assert_eq!(fs::read(profile).unwrap(), original_profile);
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn missing_primary_announces_recovery_and_refuses_to_overwrite_backup() {
    let root = fixture();
    let profile = root.path().join("profile");
    fs::create_dir(&profile).unwrap();
    let backup = profile.join("profile.backup.yaml");
    let primary = seed(
        root.path(),
        serde_json::json!({"requests":[{
            "id":uuid::Uuid::new_v4().to_string(),"name":"Backup only"
        }]}),
    );
    fs::rename(&primary, &backup).unwrap();
    let data = fs::read(&backup).unwrap();
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.find("Workspace missing. Restore the backup before saving.");
    ui.invoke("New · New request");
    ui.focus("Request URL");
    app.type_text("https://example.test/unsaved");
    app.command(0, 2);
    ui.find("Restore the backup before saving");
    assert!(!profile.join("profile.yaml").exists());
    app.close_request();
    ui.invoke("Exit:save · Save & Exit");
    ui.find("Restore the backup before saving");
    ui.enabled("Exit:discard · Exit Without Saving");
    ui.invoke("Exit:discard · Exit Without Saving");
    drop(ui);
    app.wait_exit();
    assert_eq!(fs::read(backup).unwrap(), data);
    assert!(!profile.join("profile.yaml").exists());
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn accessible_panels_bind_a_confirmed_os_snapshot_and_send_edited_rows() {
    let root = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let data = serde_json::json!({"requests":[{
        "id":uuid::Uuid::new_v4().to_string(),
        "url":format!("http://{}/panel",listener.local_addr().unwrap()),
        "headers":r#"X-Platform: {{ os.info "platform" }}"#
    }]});
    seed(root.path(), data);
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke("Tab · Headers");
    ui.assert_request_rows();
    ui.assert_no_control_prefix("Collection:auth");
    for (query, result, field) in [
        ("query", "Jump · Params", "Query parameters"),
        ("scripts", "Jump · Scripts", "Test script"),
    ] {
        ui.invoke("Search commands · Search commands (Ctrl+K)");
        ui.focus("Search panels");
        app.type_text(query);
        ui.find(result);
        app.press(0x28);
        app.press(0x26);
        app.press(0x0d);
        if result == "Jump · Params" {
            ui.assert_request_rows();
            ui.open_bulk_edit(field);
        } else {
            ui.find(field);
        }
        ui.assert_no_control_prefix("Search panels");
    }
    ui.invoke("Tab · Headers");
    ui.invoke("Search commands · Search commands (Ctrl+K)");
    ui.find("Jump · Body");
    ui.focus("Search panels");
    app.type_text("sttngs");
    ui.invoke("Jump · Settings");
    ui.assert_tool_page("Settings");
    ui.assert_no_control_prefix("Jump · ");
    ui.invoke_prefix("SelectTab · ");
    ui.invoke("History panel · History");
    ui.assert_tool_page("History");
    ui.invoke("Console");
    ui.assert_tool_page("Console");
    ui.invoke("Tool · History");
    ui.find("History scope · All requests");
    ui.invoke("Close tool · Close History");
    ui.assert_tool_page("Console");
    ui.invoke_prefix("SelectTab · ");
    ui.open_bulk_edit("Request headers");
    ui.invoke("Collection:menu · Add");
    ui.find_prefix("SelectTab · ");
    ui.find("Collection:open · Open folder");
    ui.find("Collection:create · New collection");
    ui.find("Collection:reload · Reload from disk");
    ui.assert_no_control_prefix("Collection:clone");
    ui.assert_no_control_prefix("Collection:connect");
    ui.assert_no_control_prefix("Workspace:clone");
    ui.invoke("Tab · Headers");
    ui.assert_request_rows();
    ui.open_bulk_edit("Request headers");
    ui.invoke_prefix("Workspace · ");
    ui.invoke("Workspace:menu · Manage workspaces");
    ui.invoke("Workspace:add · Add workspace");
    ui.invoke("Workspace:clone · Clone from Git");
    ui.find("Collection:github · GitHub");
    ui.invoke("Collection:gitlab · GitLab");
    ui.focus("GitLab account username");
    ui.assert_tool_page("Workspace");
    ui.find("Collection:account · Use saved account");
    ui.find("Collection:another · Connect to GitLab");
    ui.invoke("Collection:url · Git URL");
    ui.focus("Git clone URL");
    app.press(0x1b);
    ui.enabled("Close tool · Close Workspace");
    ui.assert_no_control_prefix("Git clone URL");
    ui.invoke("Close tool · Close Workspace");
    ui.open_bulk_edit("Request headers");
    ui.invoke("Workspace · Local workspace");
    ui.find("Workspace:recent · Local workspace");
    ui.find("Workspace:open · Open workspace");
    ui.find("Workspace:settings · Workspace settings");
    ui.invoke("Workspace:menu · Manage workspaces");
    ui.invoke("Workspace:preview · Local workspace");
    ui.invoke_prefix("SelectTab · ");
    ui.find("Search requests");
    ui.invoke("Tool · Workspace");
    let search_top = || unsafe {
        ui.find("Find workspace")
            .CurrentBoundingRectangle()
            .unwrap()
            .top
    };
    let before = search_top();
    ui.invoke("Workspace:add · Add workspace");
    ui.find("Workspace:open · Open folder");
    assert_eq!(search_top(), before);
    ui.find("Workspace:clone · Clone from Git");
    ui.find("Workspace:git · Git");
    app.press(0x1b);
    ui.invoke("Workspace:git · Git");
    ui.assert_tool_page("Workspace");
    ui.assert_no_control_prefix("Git:general");
    ui.assert_no_control_prefix("Git:environments");
    ui.invoke("Workspace:general · General");
    ui.find("Workspace:preview · Local workspace");
    ui.invoke("Workspace:actions · Actions for Local workspace");
    ui.find("Workspace:recent · Open workspace");
    ui.invoke("Workspace:preview · Settings");
    ui.invoke("Close tool · Close Workspace");
    ui.invoke_prefix("Workspace · ");
    ui.invoke("Workspace:menu · Manage workspaces");
    ui.invoke("Workspace:add · Add workspace");
    ui.invoke("Workspace:clone · Clone from Git");
    ui.assert_no_control_prefix("Workspace:menu · Back to workspaces");
    ui.invoke("Clone:cancel · Cancel");
    ui.invoke("Workspace:preview · Local workspace");
    ui.invoke("Workspace:add · Add workspace");
    ui.find("Workspace:open · Open folder");
    ui.invoke("Close tool · Close Workspace");
    ui.open_bulk_edit("Request headers");
    ui.invoke("Search commands · Search commands (Ctrl+K)");
    ui.focus("Search panels");
    app.type_text("dflt");
    ui.invoke("Collection · Default");
    ui.assert_tool_page("Default");
    ui.invoke("Manage section · Cookies");
    ui.invoke("Cookie:add · Add cookie");
    ui.focus("Name");
    app.type_text("test");
    ui.focus("Value");
    app.type_text("fixture");
    ui.invoke("Cookie:save · Save cookie");
    ui.find("Cookie:edit · test");
    ui.invoke("Manage section · Settings");
    ui.invoke("Clear cookies");
    ui.find("This will clear session cookies for collection “Default” only.");
    ui.invoke("Cancel");
    ui.find("Cancelled");
    ui.invoke("Clear cookies");
    ui.invoke("Confirm action · Delete");
    ui.find("Cookies cleared");
    ui.open_collection_section("Default", "Variables");
    ui.invoke("Var:bulk · Bulk Edit");
    ui.focus("Group variables");
    ui.assert_no_control_prefix("Collection:connect");
    ui.invoke("Close tool · Close Default");
    ui.open_bulk_edit("Request headers");
    ui.assert_no_control_prefix("Tab · Runner");
    ui.invoke("Search commands · Search commands (Ctrl+K)");
    ui.invoke("Jump · Runner");
    ui.assert_tool_page("Runner");
    ui.assert_no_control_prefix("Tab · Runner");
    ui.find("Choose CSV");
    ui.assert_no_control_prefix("Request URL");
    ui.assert_no_control_prefix("Tab · Body");
    ui.invoke("Advanced settings");
    ui.focus("Runner settings");
    ui.invoke_prefix("SelectTab · ");
    ui.invoke("Search commands · Search commands (Ctrl+K)");
    ui.focus("Search panels");
    app.type_text("import");
    ui.invoke("Jump · Import / Spec");
    ui.assert_tool_page("Import / Spec");
    ui.focus("Import data");
    ui.invoke("Close tool · Close Import / Spec");
    ui.invoke("Tab · Settings");
    ui.invoke("Settings section · Network");
    ui.enabled("Request timeout (s)");
    ui.assert_no_control_prefix("Clear cookies");
    ui.invoke("SettingsUI:advanced · Advanced defaults");
    ui.focus("Network defaults");
    ui.invoke("Close tool · Close Settings");
    ui.find("Request URL");
    for (panel, field) in [
        ("Headers", "Request headers"),
        ("Scripts", "Test script"),
        ("Signing", "Signing settings"),
        ("Body", "Request body"),
        ("Params", "Query parameters"),
    ] {
        if panel == "Headers" {
            ui.assert_no_control_prefix("Tab · Auth");
            ui.open_request_authorization();
            ui.find("Collection auth · Not set");
            ui.assert_no_control_prefix("Select netrc");
            ui.assert_no_control_prefix("Auth setup");
            ui.assert_no_control_prefix("Edit auth · Edit ↗");
            ui.invoke("Auth mode · Inherit from collection");
            ui.invoke("Auth choice · OAuth 2.0");
            ui.invoke("Auth mode · OAuth 2.0");
            ui.invoke("Auth choice · Authorization header");
            ui.find("Auth mode · Authorization header");
            ui.focus("Authorization header");
            ui.invoke("Auth cancel override · Cancel override");
            ui.find("Auth mode · Inherit from collection");
        }
        ui.invoke(&format!("Tab · {panel}"));
        if matches!(panel, "Headers" | "Params") {
            ui.assert_request_rows();
            ui.open_bulk_edit(field);
        }
        ui.focus(field);
    }
    app.type_text("key=first");
    ui.invoke("Rows");
    ui.focus("Row value");
    app.type_text("key=second");
    ui.invoke("Add row");
    ui.find("Select row · 2 · On  key");
    ui.find("Changes saved");
    ui.invoke("Bulk edit");
    ui.invoke("Tab · Settings");
    ui.invoke("Settings section · Appearance");
    ui.assert_no_control_prefix("Narrower");
    ui.assert_no_control_prefix("Wider");
    ui.find("Zoom +");
    ui.open_environment();
    ui.assert_tool_page("Environment");
    ui.assert_no_control_prefix("Session inputs");
    ui.assert_no_control_prefix("OS info");
    ui.assert_no_control_prefix("Collection auth");
    ui.assert_no_control_prefix("Auth setup");
    ui.assert_no_control_prefix("Settings section · ");
    ui.invoke("Close tool · Close Environment");
    ui.assert_tool_page("Settings");
    ui.invoke_prefix("SelectTab · ");
    ui.invoke("Request options");
    ui.invoke("Tab · Request network");
    ui.invoke("Session inputs");
    ui.focus("Input name");
    app.type_text("platform");
    ui.invoke("OS info");
    let prompt = "Click again to share this Windows snapshot with this request. Use arch, platform, hostname, release, freemem, cpus or userInfo.";
    ui.find(prompt);
    ui.invoke("Cancel");
    ui.find("Cancelled");
    ui.invoke("OS info");
    ui.find(prompt);
    ui.invoke("OS info");
    ui.find("Session input bound. Choose Insert tag to use it.");
    ui.invoke("Tab · Params");
    ui.assert_request_rows();
    ui.open_bulk_edit("Query parameters");
    ui.invoke("Send");
    let mut stream = accept_request(&listener);
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        let mut buf = [0; 1024];
        let n = stream.read(&mut buf).unwrap();
        assert!(n > 0 && bytes.len() < 65536);
        bytes.extend_from_slice(&buf[..n]);
    }
    let sent = String::from_utf8(bytes).unwrap().to_ascii_lowercase();
    assert!(
        sent.starts_with("get /panel?key=first&key=second http/1.1\r\n"),
        "{sent}"
    );
    assert!(sent.contains("\r\nx-platform: win32\r\n"), "{sent}");
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
        .unwrap();
    drop(stream);
    ui.find("Send");
    app.command(0, 2);
    ui.find("Saved locally");
    let persisted = saved_fixture(root.path()).unwrap().to_string();
    assert!(!persisted.contains("win32"));
    assert!(persisted.contains("os.info"));
    drop(ui);
    app.exit();
}

fn git_at(directory: &Path, args: &[&str]) -> String {
    let output = background::command("git")
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "NUL")
        .args([
            "-c",
            "core.hooksPath=NUL",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop and Git for Windows"]
fn source_control_switches_branches_and_reopens_a_workspace_repository() {
    let root = fixture();
    let workspace = root.path().join("workspace");
    seed(
        &workspace,
        serde_json::json!({
            "requests":[
                {"id":uuid::Uuid::new_v4().to_string(),"name":"Alpha request","collection":"Alpha","url":"https://alpha.test/"},
                {"id":uuid::Uuid::new_v4().to_string(),"name":"Beta request","collection":"Beta","url":"https://beta.test/"}
            ]
        }),
    );
    fs::rename(workspace.join("profile"), root.path().join("profile")).unwrap();
    let profile_path = root.path().join("profile/profile.yaml");
    let mut profile = read_yaml(&profile_path).unwrap();
    profile["workspace"] = serde_json::json!(workspace);
    write_yaml(&profile_path, &profile);
    write_yaml(
        &workspace.join("workspace.yaml"),
        &serde_json::json!({"collections":["Alpha","Beta"]}),
    );

    let git = |args: &[&str]| git_at(&workspace, args);
    git(&["init", "-b", "main", "--template="]);
    git(&["config", "--local", "user.name", "Fixture"]);
    git(&["config", "--local", "user.email", "fixture@example.test"]);
    git(&["add", "--all"]);
    git(&["commit", "-m", "Fixture workspace"]);
    git(&["branch", "workspace-topic"]);

    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.find("Select · GET  Alpha request");
    ui.find("Select · GET  Beta request");
    ui.assert_no_control_prefix("Collection:source");
    ui.find("Workspace · workspace");
    ui.assert_no_control_prefix("Git:branches");
    ui.invoke_prefix("Dock:open · Saved locally · main");
    ui.invoke("Dock:branches · main");
    ui.invoke("Dock:checkout · workspace-topic");
    ui.find("Dock:branches · workspace-topic");
    ui.invoke("Dock:all · View all changes");
    ui.invoke("Git:advanced · Advanced");
    ui.invoke("Git:branches · workspace-topic");
    ui.find("Git:checkout · main");
    ui.invoke("Git:advanced · Back to advanced");
    wait_for("checked out workspace-topic", || {
        (git(&["branch", "--show-current"]).trim() == "workspace-topic").then_some(())
    });
    ui.find("Git:branches · workspace-topic");
    ui.invoke("Close tool · Close Sync Changes");

    ui.focus("Request URL");
    app.type_text("alpha-changed");
    app.command(0, 2);
    ui.find("Saved locally");

    ui.invoke("Select · GET  Beta request");
    ui.find("SelectTab · Beta request");
    ui.find("Workspace · workspace");
    ui.focus("Request URL");
    app.type_text("beta-changed");
    app.command(0, 2);
    ui.find("Saved locally");
    for (file, value) in [
        ("Alpha/request-0.yaml", "alpha-changed"),
        ("Beta/request-1.yaml", "beta-changed"),
    ] {
        wait_for(file, || {
            read_yaml(&workspace.join(file))?["url"]
                .as_str()?
                .contains(value)
                .then_some(())
        });
    }
    assert_eq!(
        git(&["diff", "--name-only"]).lines().collect::<Vec<_>>(),
        ["Alpha/request-0.yaml", "Beta/request-1.yaml"]
    );
    ui.invoke_prefix("Dock:open · Save version (2) · ");
    ui.find("Dock:diff · Alpha/request-0.yaml");
    ui.find("Dock:commit · Save version on this device (2)");
    ui.invoke("Dock:all · View all changes");
    ui.find("Git:sync · Save version");
    ui.assert_no_control_prefix("Commit message");
    ui.invoke("Git:edit-message · Edit message");
    ui.focus("Commit message");
    ui.invoke("Git:edit-message · Hide message");
    ui.invoke("Git:advanced · Advanced");
    ui.find("Git:branches · workspace-topic");
    ui.invoke("Git:refresh · Refresh");
    ui.invoke("Git:changes · Expanded Your changes (2)");
    ui.invoke("Git:changes · Collapsed Your changes (2)");
    ui.assert_no_control_prefix("Git:conflicts");
    ui.invoke("Git:recent · Collapsed Recent commits");
    ui.invoke("Git:recent · Expanded Recent commits");
    ui.find("Git:diff · Beta/request-1.yaml");
    ui.invoke("Git:diff · Alpha/request-0.yaml");
    ui.find("Git:diff-tab · Overview");
    ui.assert_no_control_prefix("Git:diff-tab · Headers");
    ui.assert_no_control_prefix("Git:diff-tab · YAML");
    ui.invoke("Git:diff-all · Show all sections");
    for tab in ["Overview", "Query", "Headers", "Body", "Tests", "YAML"] {
        ui.find(&format!("Git:diff-tab · {tab}"));
    }
    ui.invoke("Git:diff-tab · Headers");
    ui.invoke("Git:diff-tab · YAML");
    ui.invoke("Git:review-discard · Discard changes…");
    ui.invoke("Git:review-keep · Keep changes");
    ui.invoke("Git:close-diff · Done");
    ui.invoke("Git:commit · Commit");
    ui.find_prefix("Committed workspace files as ");
    assert_eq!(
        git(&["log", "-1", "--format=%s"]).trim(),
        "Update Alpha and Beta"
    );
    assert_eq!(
        git(&["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"])
            .lines()
            .collect::<Vec<_>>(),
        ["Alpha/request-0.yaml", "Beta/request-1.yaml"]
    );
    ui.invoke("Close tool · Close Sync Changes");
    ui.open_collection_section("Beta", "Variables");
    ui.invoke("Var:bulk · Bulk Edit");
    ui.find("Group variables");
    ui.open_collection_section("Alpha", "Variables");
    ui.invoke("Tool · Beta");
    ui.invoke("Var:bulk · Bulk Edit");
    ui.find("Group variables");
    ui.invoke("Close tool · Close Beta");
    ui.assert_tool_page("Alpha");
    ui.invoke("Close tool · Close Alpha");
    ui.find("Request URL");
    app.command(0, 2);
    ui.find("Saved locally");
    drop(ui);
    app.exit();

    let reopened = Session::open(root.path());
    let ui = Controls::new(&reopened);
    ui.invoke("Select · GET  Alpha request");
    ui.find_prefix("Dock:open · Saved locally · ");
    assert_eq!(git(&["branch", "--show-current"]).trim(), "workspace-topic");
    let alpha = read_yaml(&workspace.join("Alpha/request-0.yaml")).unwrap();
    let beta = read_yaml(&workspace.join("Beta/request-1.yaml")).unwrap();
    assert!(alpha["url"].as_str().unwrap().contains("alpha-changed"));
    assert!(beta["url"].as_str().unwrap().contains("beta-changed"));
    reopened.command(0, 2);
    ui.find("Saved locally");
    drop(ui);
    reopened.exit();

    let clean = fixture();
    let remote = clean.path().join("workspace.git");
    git_at(
        clean.path(),
        &[
            "clone",
            "--bare",
            workspace.to_str().unwrap(),
            remote.to_str().unwrap(),
        ],
    );
    let destination = clean.path().join("cloned workspace");
    fs::create_dir(&destination).unwrap();
    let app = Session::open(clean.path());
    let ui = Controls::new(&app);
    ui.invoke("Clone from Git");
    ui.invoke("Collection:url · Git URL");
    ui.assert_no_control_prefix("Tool · Workspace");
    ui.focus("Workspace folder");
    app.type_text(workspace.to_str().unwrap());
    ui.enabled("Clone:existing · Open existing");
    ui.assert_no_control_prefix("Clone:submit");
    ui.invoke("Clone:cancel · Cancel");
    ui.invoke("Clone from Git");
    ui.invoke("Collection:url · Git URL");
    ui.focus("Workspace folder");
    app.type_text(destination.to_str().unwrap());
    ui.focus("Git clone URL");
    app.type_text(remote.to_str().unwrap());
    ui.invoke("Clone:submit · Clone & Open");
    ui.find("Select · GET  Alpha request");
    ui.find("Select · GET  Beta request");
    ui.find_prefix("Dock:open · Synced · ");
    assert_eq!(
        git_at(&destination, &["branch", "--show-current"]).trim(),
        "workspace-topic"
    );
    assert_eq!(
        read_yaml(&destination.join("Alpha/request-0.yaml")).unwrap(),
        alpha
    );
    assert_eq!(
        read_yaml(&destination.join("Beta/request-1.yaml")).unwrap(),
        beta
    );

    ui.invoke("Workspace · cloned workspace");
    ui.invoke("Workspace:settings · Workspace settings");
    ui.assert_tool_page("Workspace");
    ui.invoke("Workspace:git · Git");
    ui.find("Git:open-repo · workspace.git");
    ui.assert_no_control_prefix("Git:auto-message");
    ui.invoke("Git:advanced · Repository settings");
    ui.find("Git:auto-message · Suggest a version message");
    ui.find("Git:auto-check · Check for team updates");
    ui.invoke("Close tool · Close Workspace");
    git_at(&destination, &["config", "--local", "user.name", "Fixture"]);
    git_at(
        &destination,
        &["config", "--local", "user.email", "fixture@example.test"],
    );
    ui.enabled("Request URL");
    ui.find("SelectTab · Alpha request");
    ui.focus("Request URL");
    app.type_text("synced");
    app.command(0, 2);
    ui.find("Saved locally");
    assert_eq!(
        git_at(&destination, &["diff", "--name-only"]).trim(),
        "Alpha/request-0.yaml"
    );
    ui.find_prefix("Dock:open · Sync (1) · ");
    let before_sync = git_at(&destination, &["rev-parse", "HEAD"]);
    ui.invoke_prefix("Dock:open · Sync (1) · ");
    ui.invoke("Dock:sync · Sync now");
    ui.find_prefix("Dock:open · Working… · ");
    ui.assert_no_control_prefix("Git:commit");
    ui.assert_no_control_prefix("Commit message");
    ui.assert_no_control_prefix("Git:sync · Sync now");
    wait_for("one-click local version", || {
        (git_at(&destination, &["rev-parse", "HEAD"]) != before_sync).then_some(())
    });
    wait_for("one-click team update", || {
        (git_at(&remote, &["rev-parse", "refs/heads/workspace-topic"]) != before_sync).then_some(())
    });
    ui.find_prefix("Dock:open · Synced · ");
    assert_eq!(
        git_at(&destination, &["rev-parse", "HEAD"]),
        git_at(&remote, &["rev-parse", "refs/heads/workspace-topic"])
    );
    let published = git_at(
        &remote,
        &["show", "refs/heads/workspace-topic:Alpha/request-0.yaml"],
    );
    assert!(published.contains("synced"), "{published}");

    drop(ui);
    app.exit();

    let reopened = Session::open(clean.path());
    let ui = Controls::new(&reopened);
    ui.find("Select · GET  Alpha request");
    ui.find("Select · GET  Beta request");
    ui.find_prefix("Dock:open · Synced · ");
    assert_eq!(
        git_at(&destination, &["branch", "--show-current"]).trim(),
        "workspace-topic"
    );
    let other = clean.path().join("alternate.git");
    git_at(
        clean.path(),
        &[
            "clone",
            "--bare",
            remote.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    let before = git_at(&other, &["rev-parse", "refs/heads/workspace-topic"]);
    git_at(
        &destination,
        &["remote", "add", "alternate", other.to_str().unwrap()],
    );
    ui.invoke_prefix("Dock:open · Synced · ");
    ui.invoke("Dock:all · View all changes");
    ui.invoke("Git:advanced · Advanced");
    ui.focus("Source Control remote");
    reopened.type_text("alternate");
    ui.invoke("Close tool · Close Sync Changes");
    ui.focus("Request URL");
    reopened.type_text("origin-only");
    reopened.command(0, 2);
    ui.invoke_prefix("Dock:open · Sync (1) · ");
    ui.invoke("Dock:commit-options · More save options");
    ui.invoke("Dock:commit-push · Save and share (1)");
    wait_for("published to displayed remote", || {
        (git_at(&remote, &["rev-parse", "refs/heads/workspace-topic"]) != before).then_some(())
    });
    ui.find_prefix("Dock:open · Synced · ");
    assert_eq!(
        git_at(&other, &["rev-parse", "refs/heads/workspace-topic"]),
        before
    );
    drop(ui);
    reopened.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop and Git for Windows"]
fn workspace_sync_recovers_offline_and_reviews_both_versions_before_sharing() {
    let team = fixture();
    let root = fixture();
    let remote = team.path().join("Team.git");
    let peer = team.path().join("peer");
    let checkout = root.path().join("profile/workspaces/Team");
    let path = "API/request-0.yaml";
    fs::create_dir(&peer).unwrap();
    seed(
        &peer,
        serde_json::json!({"requests":[
            {"id": uuid::Uuid::new_v4().to_string(), "name":"List users", "collection":"API", "url":"https://example.test/v1/users"}
        ]}),
    );
    write_yaml(
        &peer.join("workspace.yaml"),
        &serde_json::json!({"collections":["API"]}),
    );
    let git = |args: &[&str]| git_at(&peer, args);
    git(&["init", "-b", "team-default", "--template="]);
    git(&["add", "--", "workspace.yaml", "API"]);
    git(&["commit", "-m", "Team workspace"]);
    git(&["clone", "--bare", ".", remote.to_str().unwrap()]);

    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke("Clone from Git");
    ui.invoke("Collection:url · Git URL");
    ui.focus("Git clone URL");
    app.type_text(remote.to_str().unwrap());
    ui.find("Workspace folder");
    ui.invoke("Clone:submit · Clone & Open");
    ui.find("Select · GET  List users");
    ui.find_prefix("Dock:open · Synced · ");
    let local = |args: &[&str]| git_at(&checkout, args);
    assert_eq!(local(&["branch", "--show-current"]).trim(), "team-default");
    local(&["config", "--local", "user.name", "Teammate"]);
    local(&["config", "--local", "user.email", "user@example.test"]);
    let mut request = read_yaml(&peer.join(path)).unwrap();
    request["url"] = serde_json::json!("https://example.test/v3/users");
    write_yaml(&peer.join(path), &request);
    git(&["commit", "-am", "Team URL"]);
    git(&["push", remote.to_str().unwrap(), "team-default"]);
    let team_head = git(&["rev-parse", "HEAD"]);
    ui.invoke_prefix("Dock:open · Synced · ");
    ui.invoke("Dock:refresh · Refresh Git status");
    ui.find("Dock:pull · Get updates (1)");
    assert_eq!(local(&["rev-parse", "origin/team-default"]), team_head);
    drop(ui);
    app.exit();
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.find_prefix("Dock:open · Updates (1) · ");
    ui.invoke_prefix("Dock:open · ");
    ui.invoke("Dock:all · View all changes");
    ui.invoke("Git:incoming · GET   List users");
    ui.find("Git:diff-tab · Overview");
    ui.invoke("Git:close-diff · Done");
    ui.invoke("Close tool · Close Sync Changes");
    drop(ui);
    app.exit();

    let unavailable = root.path().join("unavailable");
    fs::create_dir(&unavailable).unwrap();
    local(&["remote", "set-url", "origin", unavailable.to_str().unwrap()]);
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.find_prefix("Dock:open · Offline · ");
    ui.find("SelectTab · List users");
    ui.focus("Request URL");
    app.type_text("offline-edit");
    app.command(0, 2);
    ui.find("Saved locally");
    wait_for("offline URL saved", || {
        read_yaml(&checkout.join(path))?["url"]
            .as_str()?
            .contains("offline-edit")
            .then_some(())
    });
    ui.invoke_prefix("Dock:open · ");
    ui.invoke("Dock:all · View all changes");
    ui.invoke("Git:edit-message · Edit message");
    ui.focus("Commit message");
    app.type_text("custom-note");
    ui.invoke("Git:sync · Sync now");
    ui.find_prefix("Dock:open · Working… · ");
    wait_for("local commit", || {
        local(&["log", "-1", "--format=%s"])
            .contains("custom-note")
            .then_some(())
    });
    ui.find_prefix("Dock:open · Offline · ");
    let mine = local(&["rev-parse", "HEAD"]);
    local(&["remote", "set-url", "origin", remote.to_str().unwrap()]);
    ui.invoke("Git:sync · Sync now");
    wait_for("unresolved team edit", || {
        local(&["ls-files", "-u", "--", path])
            .contains(path)
            .then_some(())
    });
    ui.find("Git:batch-side · Mine");
    ui.assert_no_control_prefix("Git:sync · Sync");
    ui.invoke("Git:batch-advanced · Advanced");
    ui.invoke(&format!("Git:diff · {path}"));
    ui.find("Git:review-all · Use all mine");
    ui.assert_no_control_prefix("Kept last valid collection:");
    ui.assert_no_control_prefix("Git:review-field");
    ui.assert_no_control_prefix("Git:resolve-sync");
    ui.invoke("Git:review-advanced · Advanced options");
    ui.find("Git:review-field · Team version");
    ui.invoke("Git:review-advanced · Hide advanced options");
    ui.invoke("Git:review-all · Use all mine");
    ui.invoke("Git:review-all · Use all team");
    assert_eq!(git_at(&remote, &["rev-parse", "HEAD"]), team_head);
    ui.find("Git:resolve-sync · Resolve & sync");
    ui.invoke("Git:close-diff · Close");
    ui.invoke("Git:batch-side · Team");
    ui.invoke("Git:sync · Sync");
    wait_for("team version written", || {
        (read_yaml(&checkout.join(path))?["url"] == request["url"]).then_some(())
    });
    wait_for("resolved merge created", || {
        (local(&["rev-parse", "HEAD"]) != mine).then_some(())
    });
    wait_for("resolved merge shared", || {
        (git_at(&remote, &["rev-parse", "HEAD"]) != team_head).then_some(())
    });
    ui.find_prefix("Dock:open · Synced · ");
    assert_eq!(local(&["rev-parse", "HEAD^1"]), mine);
    assert_eq!(local(&["rev-parse", "HEAD^2"]), team_head);
    assert_eq!(
        local(&["rev-parse", "HEAD"]),
        git_at(&remote, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        read_yaml(&checkout.join(path)).unwrap()["url"],
        request["url"]
    );
    assert!(local(&["status", "--porcelain"]).is_empty());
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop and Git for Windows"]
fn source_control_connects_multiple_collections_to_an_empty_workspace() {
    let root = fixture();
    let destination = root.path().join("connected workspace");
    fs::create_dir(&destination).unwrap();
    seed(
        root.path(),
        serde_json::json!({
            "requests":[
                {"id":uuid::Uuid::new_v4().to_string(),"name":"Alpha request","collection":"Alpha","url":"https://alpha.test/"},
                {"id":uuid::Uuid::new_v4().to_string(),"name":"Beta request","collection":"Beta","url":"https://beta.test/"}
            ]
        }),
    );

    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke_prefix("Workspace · ");
    ui.invoke("Workspace:settings · Workspace settings");
    ui.assert_tool_page("Workspace");
    ui.invoke("Workspace:git · Git");
    ui.invoke("Workspace:connect · Set up Git");
    ui.invoke("Dock:close · Close");
    ui.invoke("Close tool · Close Workspace");
    ui.invoke("Dock:open · Set up Git");
    assert!(matches!(
        ui.control_name("Dock:github · ", true).as_str(),
        "Dock:github · Connect to GitHub"
            | "Dock:github · Choose repository"
            | "Dock:github · Choose GitHub account"
            | "Dock:github · Retry GitHub"
    ));
    ui.find("Dock:gitlab · Connect to GitLab");
    ui.invoke("Dock:init · Initialize Git Repository");
    ui.focus("Workspace folder");
    app.type_text(destination.to_str().unwrap());
    ui.invoke("Dock:init · Initialize Git Repository");
    ui.find_prefix("Dock:open · Save version (");
    ui.find("Select · GET  Alpha request");
    ui.find("Select · GET  Beta request");

    let manifest = read_yaml(&destination.join("workspace.yaml")).unwrap();
    assert_eq!(
        manifest["collections"],
        serde_json::json!(["Alpha", "Beta"])
    );
    for name in ["Alpha", "Beta"] {
        let folder = destination.join(name);
        let local = read_yaml(&root.path().join(name).join("collection.yaml")).unwrap();
        let copied = read_yaml(&folder.join("collection.yaml")).unwrap();
        assert_eq!(copied["name"], name);
        assert_eq!(copied["order"], local["order"]);
        assert!(fs::read_dir(&folder).unwrap().any(|file| {
            let path = file.unwrap().path();
            read_yaml(&path).is_some_and(|value| value["id"] == local["order"][0])
        }));
    }
    drop(ui);
    app.exit();

    let reopened = Session::open(root.path());
    let ui = Controls::new(&reopened);
    ui.find("Select · GET  Alpha request");
    ui.find("Select · GET  Beta request");
    ui.find_prefix("Dock:open · Save version (");
    ui.invoke_prefix("Workspace · ");
    ui.invoke("Workspace:recent · Local workspace");
    ui.find("Select · GET  Alpha request");
    ui.invoke("Select · GET  Alpha request");
    ui.invoke("Home");
    ui.find("Alpha request · Local workspace · GET");
    let second = root.path().join("second workspace");
    fs::create_dir(&second).unwrap();
    ui.invoke("Dock:open · Set up Git");
    ui.invoke("Dock:init · Initialize Git Repository");
    ui.focus("Workspace folder");
    reopened.type_text(second.to_str().unwrap());
    ui.invoke("Dock:init · Initialize Git Repository");
    ui.find_prefix("Dock:open · Save version (");
    ui.find_prefix("second workspace · ");
    ui.invoke("Actions for Alpha request");
    ui.find("Open workspace");
    ui.assert_no_control_prefix("Pin request");
    ui.invoke_prefix("second workspace · ");
    ui.find("Workspace · second workspace");
    ui.invoke_prefix("Workspace · ");
    ui.invoke("Workspace:recent · Local workspace");
    ui.find("Workspace · Local workspace");
    ui.find("Select · GET  Beta request");
    ui.invoke("Workspace · Local workspace");
    ui.invoke("Workspace:recent · connected workspace");
    ui.find("Workspace · connected workspace");
    ui.find("Select · GET  Alpha request");
    drop(ui);
    reopened.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn collection_workspace_and_git_keep_separate_folder_drafts() {
    let root = fixture();
    let profile = seed(
        root.path(),
        serde_json::json!({"requests":[{"id":uuid::Uuid::new_v4(),"name":"Orders"}]}),
    );
    write_yaml(
        &profile.with_file_name("startup.yaml"),
        &serde_json::json!({"mode":"home"}),
    );
    let [collection, workspace, git] =
        ["New collection", "New workspace", "Git folder"].map(|name| {
            let path = root.path().join(name);
            fs::create_dir(&path).unwrap();
            path
        });
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke("Collection:create · New collection");
    ui.focus("Collection name");
    app.type_text("Independent");
    ui.focus("Collection folder");
    app.type_text(collection.to_str().unwrap());
    ui.invoke("SelectTab · Orders");
    ui.invoke("Workspace · Local workspace");
    ui.invoke("Workspace:new · New workspace");
    ui.focus("Workspace name");
    app.type_text("Separate");
    ui.invoke("Workspace:new-options · Advanced options");
    ui.focus("Workspace folder");
    app.type_text(workspace.to_str().unwrap());
    ui.invoke("Workspace:cancel · Cancel");
    ui.find("SelectTab · Orders");
    assert!(!workspace.join("workspace.yaml").exists());
    ui.invoke("Dock:open · Set up Git");
    ui.invoke("Dock:init · Initialize Git Repository");
    ui.focus("Workspace folder");
    app.type_text(git.to_str().unwrap());
    ui.invoke("Dock:close · Close");
    ui.invoke("Tool · Collections");
    ui.invoke("Collection:submit · Create");
    ui.find("Collection opened");
    assert!(collection.join("collection.yaml").is_file());
    ui.invoke_prefix("Workspace · ");
    ui.invoke("Workspace:new · New workspace");
    ui.focus("Workspace name");
    app.type_text("Separate");
    ui.invoke("Workspace:new-options · Advanced options");
    ui.focus("Workspace folder");
    app.type_text(workspace.to_str().unwrap());
    ui.invoke("Workspace:create · Create");
    ui.find("Workspace · Separate");
    assert!(workspace.join("workspace.yaml").is_file());
    assert_eq!(fs::read_dir(git).unwrap().count(), 0);
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop and Git for Windows"]
fn workspace_creates_local_and_git_projects_and_reconnects_after_reopen() {
    let root = fixture();
    let local = root.path().join("profile/workspaces/Personal APIs");
    let repository = root.path().join("git project");
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.enabled("New · New request");
    for prefix in ["SelectTab · ", "Request URL", "Send"] {
        ui.assert_no_control_prefix(prefix);
    }
    ui.invoke("New · New request");
    ui.find("Request URL");

    ui.invoke("Workspace · Local workspace");
    ui.invoke("Workspace:new · New workspace");
    ui.assert_no_control_prefix("Tool · Workspace");
    ui.focus("Workspace name");
    app.type_text("Discard");
    app.press(0x1b);
    ui.find("Request URL");
    ui.assert_no_control_prefix("Workspace name");
    assert!(!root.path().join("profile/workspaces/Discard").exists());
    ui.invoke("Workspace · Local workspace");
    ui.invoke("Workspace:new · New workspace");
    ui.focus("Workspace name");
    app.type_text("Personal APIs");
    ui.assert_no_control_prefix("Workspace:new-git");
    ui.assert_no_control_prefix("Workspace folder");
    app.press(0x0d);
    ui.find("Workspace · Personal APIs");
    let local_manifest = read_yaml(&local.join("workspace.yaml")).unwrap();
    assert_eq!(local_manifest["name"], "Personal APIs");
    assert_eq!(
        local_manifest["collections"],
        serde_json::json!(["Default"])
    );
    ui.assert_no_control_prefix("Dock:open · Save version");
    ui.assert_no_control_prefix("Dock:open · Saved locally");
    ui.assert_no_control_prefix("Dock:open · Synced");

    ui.invoke("Workspace · Personal APIs");
    ui.invoke("Workspace:new · New workspace");
    ui.focus("Workspace name");
    app.type_text("Team APIs");
    ui.invoke("Workspace:new-options · Advanced options");
    ui.invoke("Workspace:new-git · Initialize Git");
    ui.focus("Workspace folder");
    app.type_text(repository.to_str().unwrap());
    ui.invoke("Workspace:create · Create");
    ui.find("Workspace · Team APIs");
    ui.find_prefix("Dock:open · Save version (");
    let git_manifest = read_yaml(&repository.join("workspace.yaml")).unwrap();
    assert_eq!(git_manifest["name"], "Team APIs");
    assert_eq!(git_manifest["collections"], serde_json::json!(["Default"]));
    ui.invoke("New · New request");
    ui.find("Request URL");
    app.command(0, 2);
    ui.find("Saved locally");

    ui.invoke("Workspace · Team APIs");
    ui.invoke("Workspace:recent · Personal APIs");
    ui.find("Workspace · Personal APIs");
    ui.assert_no_control_prefix("Dock:open · Save version");
    ui.assert_no_control_prefix("Dock:open · Saved locally");
    ui.assert_no_control_prefix("Dock:open · Synced");
    ui.invoke("Workspace · Personal APIs");
    ui.invoke("Workspace:recent · Team APIs");
    ui.find("Workspace · Team APIs");
    ui.find_prefix("Dock:open · Save version (");
    ui.find("SelectTab · New Request");

    ui.invoke("Workspace · Team APIs");
    ui.invoke("Workspace:settings · Workspace settings");
    ui.assert_tool_page("Workspace");
    ui.invoke("Workspace:git · Git");
    ui.find("Workspace:connect · Set up team sync");
    ui.invoke("Git:advanced · Repository settings");
    ui.invoke_prefix("SelectTab · ");
    ui.find("Request URL");
    ui.invoke("Tool · Workspace");
    ui.invoke("Git:disconnect · Disconnect Git…");
    ui.invoke("Git:disconnect-confirm · Disconnect Git");
    ui.find("Git:reconnect · Reconnect Git");
    ui.invoke("Close tool · Close Workspace");
    ui.enabled("Workspace · Team APIs");
    ui.assert_no_control_prefix("Dock:open · Save version");
    ui.assert_no_control_prefix("Dock:open · Saved locally");
    ui.assert_no_control_prefix("Dock:open · Synced");
    assert_eq!(
        read_yaml(&repository.join("workspace.yaml")).unwrap(),
        git_manifest
    );
    drop(ui);
    app.exit();

    let reopened = Session::open(root.path());
    let ui = Controls::new(&reopened);
    ui.find("Workspace · Team APIs");
    ui.assert_no_control_prefix("Dock:open · Save version");
    ui.assert_no_control_prefix("Dock:open · Saved locally");
    ui.assert_no_control_prefix("Dock:open · Synced");
    ui.invoke("Workspace · Team APIs");
    ui.find("Workspace:recent · Personal APIs");
    ui.invoke("Workspace:settings · Workspace settings");
    ui.assert_tool_page("Workspace");
    ui.invoke("Workspace:git · Git");
    ui.invoke("Git:reconnect · Reconnect Git");
    ui.find("Workspace:connect · Set up team sync");
    ui.invoke("Git:advanced · Repository settings");
    ui.find("Git:disconnect · Disconnect Git…");
    ui.invoke("Close tool · Close Workspace");
    ui.find_prefix("Dock:open · Save version (");
    drop(ui);
    reopened.exit();
}
#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn search_inside_collapsed_collection_then_pin_and_reopen() {
    let root = fixture();
    let requests = (0..1000)
        .map(|index| {
            serde_json::json!({
                "id":uuid::Uuid::new_v4().to_string(),
                "name":match index { 998 => "Needle", 999 => "Other Needle", _ => "Example" },
                "method":"GET","collection":if index == 999 { "Archive" } else { "Catalog" },"folder":format!("Parent/Group{index}")
            })
        })
        .collect::<Vec<_>>();
    let tabs = requests
        .iter()
        .take(12)
        .map(|r| &r["id"])
        .collect::<Vec<_>>();
    seed(
        root.path(),
        serde_json::json!({
            "requests":requests,"preferences":{"collapsed":["Catalog/"],"tabs":tabs}
        }),
    );
    write_yaml(
        &root.path().join("Archive/environments/staging.yaml"),
        &serde_json::json!({"name":"Archive staging","variables":"mode=staging"}),
    );
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke("Search commands · Search commands (Ctrl+K)");
    ui.focus("Search panels");
    app.type_text("Archive staging");
    ui.invoke("Environment · Archive · Archive staging");
    ui.assert_tool_page("Environment");
    ui.assert_no_control_prefix("SelectTab · Other Needle");
    ui.invoke("Close tool · Close Environment");
    ui.find("Request URL");
    ui.find("Fold · Collapsed Catalog");
    ui.invoke("Fold · Collapsed Catalog");
    let last = ui.focus("Select · GET  Needle");
    wait_for("focused row scrolled into view", || unsafe {
        let row = last.CurrentBoundingRectangle().ok()?;
        let area = ui.root.CurrentBoundingRectangle().ok()?;
        (row.top >= area.top && row.bottom <= area.bottom && row.bottom > row.top).then_some(())
    });
    drop(last);
    ui.invoke("Fold · Expanded Catalog");
    ui.find("Fold · Collapsed Catalog");
    let search = ui.focus("Search requests");
    app.type_text("nEeDle");
    ui.find("Select · GET  Other Needle");
    ui.invoke("Filter collection · All");
    ui.find("Filter collection · Current");
    unsafe {
        let other = ui
            .ui
            .CreatePropertyCondition(
                UIA_NamePropertyId,
                &VARIANT::from("Select · GET  Other Needle"),
            )
            .unwrap();
        assert!(ui.root.FindFirst(TreeScope_Children, &other).is_err());
    }
    unsafe { MoveWindow(app.window, 18, 22, 1200, 760, true).unwrap() };
    ui.invoke("Select · GET  Needle");
    let needle = ui.find("Close request · Close Needle");
    let new_tab = ui.find("New");
    let wide_edge = wait_for("active tab visible in wide window", || unsafe {
        let tab = needle.CurrentBoundingRectangle().ok()?;
        let new = new_tab.CurrentBoundingRectangle().ok()?;
        (tab.right > tab.left && tab.right <= new.left).then_some(new.left)
    });
    unsafe { MoveWindow(app.window, 18, 22, 760, 600, true).unwrap() };
    wait_for(
        "active tab still visible after shrinking the window",
        || unsafe {
            let tab = needle.CurrentBoundingRectangle().ok()?;
            let new = new_tab.CurrentBoundingRectangle().ok()?;
            (new.left < wide_edge && tab.right > tab.left && tab.right <= new.left).then_some(())
        },
    );
    unsafe { MoveWindow(app.window, 18, 22, 1200, 760, true).unwrap() };
    ui.invoke("Pin");
    ui.find("Select · Pinned GET  Needle");
    ui.invoke("Filter collection · Current");
    ui.find("Select · GET  Other Needle");
    app.command(0, 2);
    let saved = wait_for("saved pinned request", || {
        let v: Value = saved_fixture(root.path())?;
        (v["requests"][998]["pinned"] == true
            && v["selected"] == 998
            && v["selected_id"] == requests[998]["id"])
            .then_some(v)
    });
    assert_eq!(saved["selected"], 998);
    assert_eq!(saved["requests"][998]["id"], requests[998]["id"]);
    assert_ne!(saved["requests"][999]["pinned"], true);
    drop(search);
    drop(ui);
    app.exit();
    let reopened = Session::open(root.path());
    Controls::new(&reopened).find("SelectTab · Needle");
    reopened.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn native_menu_saves_edits_and_reopens_selected_request_and_theme() {
    let root = fixture();
    seed(
        root.path(),
        serde_json::json!({"requests":[{"id":uuid::Uuid::new_v4().to_string()}]}),
    );
    let first = Session::open(root.path());
    unsafe { MoveWindow(first.window, 18, 22, 900, 680, true).unwrap() }
    let size = first.dimensions();
    assert_eq!(size, (900, 680));
    let ui = Controls::new(&first);
    ui.expand_menu();
    ui.find("Menu · New collection");
    ui.find("Menu · Keyboard shortcuts");
    ui.invoke("Menu · New request");
    drop(ui);
    first.command(2, 0); // Switch theme
    first.command(2, 1); // Zoom in
    first.command(2, 3); // Narrower editor
    first.command(0, 2); // Save workspace
    let saved: Value = wait_for("first atomic save", || {
        let state = saved_fixture(root.path())?;
        (state["requests"].as_array()?.len() == 2 && state["preferences"]["split"] == 45)
            .then_some(state)
    });
    assert_eq!(saved["requests"].as_array().unwrap().len(), 2);
    assert_eq!(saved["selected"], 1);
    assert_eq!(saved["preferences"]["light"], true);
    assert_eq!(saved["preferences"]["zoom"], 1);
    assert_eq!(saved["preferences"]["split"], 45);
    first.exit();

    let second = Session::open(root.path());
    wait_for("restored window size", || {
        let (width, height) = second.dimensions();
        (width.abs_diff(size.0) <= 2 && height.abs_diff(size.1) <= 2).then_some(())
    });
    second.command(0, 3); // Duplicate the restored selection
    second.command(0, 2);
    let updated = wait_for("saved duplicate", || {
        let v: Value = saved_fixture(root.path())?;
        (v["requests"].as_array()?.len() == 3
            && v["selected"] == 2
            && v["selected_id"] == v["requests"][2]["id"])
            .then_some(v)
    });
    assert_eq!(updated["selected"], 2);
    assert_eq!(updated["requests"][1]["id"], saved["requests"][1]["id"]);
    assert_ne!(updated["requests"][2]["id"], saved["requests"][1]["id"]);
    assert_eq!(updated["preferences"]["light"], true);
    assert_eq!(updated["preferences"]["zoom"], 1);
    assert_eq!(updated["preferences"]["split"], 45);
    second.command(0, 4); // Close tab without deleting the request
    second.command(0, 2);
    let closed = wait_for("closed tab saved", || {
        let v: Value = saved_fixture(root.path())?;
        (v["selected"] == 1).then_some(v)
    });
    assert_eq!(closed["requests"], updated["requests"]);
    assert_eq!(closed["preferences"]["tabs"], saved["preferences"]["tabs"]);
    let ui = Controls::new(&second);
    second.command(0, 4);
    wait_for("one remaining request tab", || {
        let v = saved_fixture(root.path())?;
        (v["preferences"]["tabs"].as_array()?.len() == 1).then_some(())
    });
    ui.invoke_prefix("Close request · ");
    ui.find("New · New request");
    ui.assert_no_control_prefix("SelectTab · ");
    ui.assert_no_control_prefix("Request URL");
    second.command(1, 0);
    ui.find("Open a request first");
    second.command(0, 2);
    let empty = wait_for("saved empty tab strip", || {
        let v = saved_fixture(root.path())?;
        v["preferences"]["tabs"].as_array()?.is_empty().then_some(v)
    });
    assert_eq!(empty["requests"], updated["requests"]);
    drop(ui);
    second.exit();
    let third = Session::open(root.path());
    let ui = Controls::new(&third);
    ui.find("New · New request");
    ui.assert_no_control_prefix("Send");
    ui.invoke("Tab · Settings");
    ui.assert_tool_page("Settings");
    ui.invoke("Close tool · Close Settings");
    ui.find("New · New request");
    ui.invoke_prefix("Select · GET ");
    ui.find("Request URL");
    ui.invoke("Tab · Settings");
    ui.invoke_prefix("Close request · ");
    ui.assert_tool_page("Settings");
    ui.invoke("Close tool · Close Settings");
    ui.invoke("New · New request");
    ui.find("Request URL");
    third.command(0, 2);
    wait_for("new request saved after reopening an empty strip", || {
        let v = saved_fixture(root.path())?;
        (v["requests"].as_array()?.len() == 4 && v["preferences"]["tabs"].as_array()?.len() == 1)
            .then_some(())
    });
    drop(ui);
    third.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn cancel_disarms_delete_until_a_fresh_confirmation() {
    let root = fixture();
    seed(
        root.path(),
        serde_json::json!({"requests":[{"id":uuid::Uuid::new_v4().to_string()}]}),
    );
    let app = Session::open(root.path());
    let saved = || saved_fixture(root.path());
    let ui = Controls::new(&app);
    ui.invoke("Request options");
    ui.invoke("Delete");
    ui.find("Confirm action · Delete");
    let cancel = ui.find("Cancel");
    wait_for("keyboard focus on Cancel", || unsafe {
        cancel
            .CurrentHasKeyboardFocus()
            .ok()?
            .as_bool()
            .then_some(())
    });
    app.press(0x1b);
    ui.find("Cancelled");
    ui.assert_no_control_prefix("Confirm action");
    app.command(0, 0);
    app.command(1, 3); // Review Delete
    app.command(1, 1); // Cancel
    app.command(1, 3); // Must start a new review
    app.command(0, 2);
    let before = wait_for("save after cancelled deletion", || {
        let state = saved()?;
        (state["requests"].as_array()?.len() == 2
            && state["selected"] == 1
            && state["selected_id"] == state["requests"][1]["id"])
            .then_some(state)
    });
    assert_eq!(before["requests"].as_array().unwrap().len(), 2);
    assert_eq!(before["selected"], 1);
    ui.find("Confirm action · Delete");
    ui.invoke("Confirm action · Delete");
    app.command(0, 2);
    let after = wait_for("confirmed delete", || {
        let current = saved()?;
        (current["requests"].as_array()?.len() == 1
            && current["selected_id"] == current["requests"][0]["id"])
            .then_some(current)
    });
    assert_eq!(after["requests"][0]["id"], before["requests"][0]["id"]);
    drop(ui);
    app.exit();
}

fn accept_request(listener: &TcpListener) -> TcpStream {
    listener.set_nonblocking(true).unwrap();
    let stream = wait_for("HTTP request", || match listener.accept() {
        Ok((s, _)) => Some(s),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => None,
        Err(e) => panic!("{e}"),
    });
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn runner_presets_confirm_only_the_selected_request_and_save_the_report() {
    let root = fixture();
    fs::copy(
        Path::new(env!("CARGO_BIN_EXE_insomnium")).with_file_name("k6.exe"),
        root.path().join("k6.exe"),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    seed(
        root.path(),
        serde_json::json!({"requests":[
            {"id":uuid::Uuid::new_v4(),"name":"First","url":format!("http://{addr}/first")},
            {"id":uuid::Uuid::new_v4(),"name":"Other","url":format!("http://{addr}/other")}
        ]}),
    );
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.assert_no_control_prefix("Tab · Runner");
    ui.invoke("Search commands · Search commands (Ctrl+K)");
    ui.invoke("Jump · Runner");
    ui.assert_tool_page("Runner");
    ui.assert_no_control_prefix("Tab · Runner");
    ui.invoke("Runner collection · All collections");
    ui.invoke("Pick collection · Default");
    ui.invoke("Run all · Run");
    ui.find("Run all · Confirm Run");
    ui.invoke("Cancel");
    ui.find("Cancelled");
    ui.invoke_prefix("Runner down · ");
    ui.invoke_prefix("Runner up · ");
    ui.invoke_prefix("Runner toggle · Checked Other");
    ui.find_prefix("Runner toggle · Unchecked Other");
    ui.invoke("Runner rounds · Increase");
    ui.invoke("Advanced settings");
    ui.invoke("Run all · Run");
    ui.find("Run all · Confirm Run");
    ui.invoke("Expected · 201");
    ui.invoke("Run all · Run");
    ui.invoke("Run all · Confirm Run");
    let respond = |mut stream: TcpStream, code: &str| {
        let mut request = String::new();
        let mut reader = std::io::BufReader::new(&stream);
        while !request.ends_with("\r\n\r\n") {
            assert!(std::io::BufRead::read_line(&mut reader, &mut request).unwrap() > 0);
        }
        assert!(request.starts_with("GET /first HTTP/1.1"));
        write!(
            stream,
            "HTTP/1.1 {code}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
    };
    let first = accept_request(&listener);
    ui.invoke("SelectTab · First");
    ui.find("Request URL");
    ui.assert_no_control_prefix("Choose CSV");
    respond(first, "201 Created");
    respond(accept_request(&listener), "200 OK");
    ui.find("Run complete. Save to retain the report.");
    ui.assert_no_control_prefix("Report view");
    ui.invoke("Tool · Runner");
    ui.find("Report view · Results");
    ui.invoke("Report view · Failed only");
    ui.invoke("Report view · Edit run");
    ui.find("Report view · Last results");
    ui.assert_no_control_prefix("Report view · Failed only");
    ui.invoke("Report view · Last results");
    ui.find("Report view · Failed only");
    ui.invoke_prefix("Runner expand · ");
    ui.invoke("Runner detail · Response");
    ui.invoke("Runner open request · Open request");
    ui.find("Request URL");
    ui.invoke("Tool · Runner");
    ui.find("Report view · Results");
    app.command(0, 2);
    ui.find("Saved locally");
    let saved = saved_fixture(root.path()).unwrap();
    assert_eq!(
        saved["history"][0]["response"]["status"],
        "1 passed, 1 failed, 0 skipped"
    );
    ui.invoke("Runner retry · Retry");
    respond(accept_request(&listener), "200 OK");
    ui.find("Run complete. Save to retain the report.");
    ui.invoke("Runner failed · Rerun failed");
    ui.invoke("Run all · Confirm rerun");
    respond(accept_request(&listener), "201 Created");
    ui.find("Run complete. Save to retain the report.");
    app.command(0, 2);
    ui.find("Saved locally");
    let replay = wait_for("the saved retry report", || {
        let saved = saved_fixture(root.path())?;
        saved["history"]
            .as_array()?
            .iter()
            .find(|entry| entry["response"]["status"] == "1 passed, 0 failed, 0 skipped")
            .cloned()
    });
    let replay_body = replay["response"]["body"].as_str().unwrap();
    assert_eq!(replay_body.lines().count(), 1);
    assert!(replay_body.contains("step 2 · iteration 2"));
    ui.invoke("Close tool · Close Runner");
    ui.assert_no_control_prefix("Tab · Runner");
    ui.invoke("Search commands · Search commands (Ctrl+K)");
    ui.enabled("Jump · Runner");
    ui.assert_no_control_prefix("Tool · Runner");
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn blank_app_creates_linked_collection_and_restores_autosaved_scripts_and_outputs() {
    let root = fixture();
    let folder = root.path().join("linked collection");
    fs::create_dir(&folder).unwrap();
    let folder = folder.canonicalize().unwrap();
    let name = "Linked requests";
    let script = "throw new Error('unexpected_test_execution');";
    let outputs = "token = $.access_token";
    let profile = root.path().join("profile/profile.yaml");
    assert!(!profile.exists());

    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.find("Home");
    ui.find("Paste cURL");
    ui.assert_no_control_prefix("Request URL");
    ui.invoke("Collection:create · New collection");
    ui.assert_tool_page("Collections");
    ui.focus("Collection name");
    app.type_text(name);
    ui.focus("Collection folder");
    app.type_text(folder.to_str().unwrap());
    ui.invoke("Collection:submit · Create");
    ui.find("Collection opened");

    let manifest_path = folder.join("collection.yaml");
    let manifest = read_yaml(&manifest_path).unwrap();
    assert_eq!(manifest["name"], name);
    assert!(
        manifest
            .get("order")
            .is_none_or(|order| order.as_array().is_some_and(Vec::is_empty))
    );
    for prefix in ["SelectTab · ", "Request URL", "Send"] {
        ui.assert_no_control_prefix(prefix);
    }
    ui.invoke("New · New request");
    ui.find("Request URL");
    app.command(0, 2);
    ui.find("Saved locally");
    let manifest = wait_for("first request saved in the linked collection", || {
        let manifest = read_yaml(&manifest_path)?;
        (manifest["order"].as_array()?.len() == 1).then_some(manifest)
    });
    let order = manifest["order"].as_array().unwrap();
    let id = order[0].as_str().unwrap();
    let request_path = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name != "collection.yaml")
                && path.extension().is_some_and(|ext| ext == "yaml")
        })
        .unwrap();
    assert_eq!(read_yaml(&request_path).unwrap()["id"], id);
    let assert_linked = || {
        let state = saved_fixture(root.path()).unwrap();
        assert_eq!(state["collections"].as_array().unwrap().len(), 1);
        assert_eq!(Path::new(state["collections"][0].as_str().unwrap()), folder);
        assert_eq!(state["selected_id"], id);
        assert_eq!(state["requests"].as_array().unwrap().len(), 1);
        assert!(state["history"].as_array().unwrap().is_empty());
        assert!(!root.path().join("profile/collections").exists());
    };
    assert_linked();

    ui.invoke("Tab · Scripts");
    ui.focus("Test script");
    app.type_text(script);
    wait_for("test script in request YAML", || {
        (read_yaml(&request_path)?["tests"] == script).then_some(())
    });
    ui.assert_no_control_prefix("Request chaining outputs");
    ui.invoke("Response variables · Variables");
    ui.invoke("Edit outputs · Edit rules");
    ui.focus("Request chaining outputs");
    app.type_text(outputs);
    wait_for("chaining outputs in request YAML", || {
        (read_yaml(&request_path)?["outputs"] == outputs).then_some(())
    });
    ui.find("Changes saved");
    drop(ui);
    app.exit();

    let reopened = Session::open(root.path());
    let ui = Controls::new(&reopened);
    ui.invoke("Search commands · Search commands (Ctrl+K)");
    ui.focus("Search panels");
    reopened.type_text("linked");
    ui.invoke("Collection · Linked requests");
    ui.assert_tool_page("Linked requests");
    ui.invoke("Close tool · Close Linked requests");
    assert_linked();
    ui.invoke("Tab · Scripts");
    ui.focus("Test script");
    reopened.type_text(" /* restored */");
    wait_for("restored and edited test script in request YAML", || {
        let saved = read_yaml(&request_path)?;
        let source = saved["tests"].as_str()?;
        (source.contains(script) && source.contains("/* restored */")).then_some(())
    });
    ui.assert_no_control_prefix("Request chaining outputs");
    ui.invoke("Response variables · Variables");
    ui.invoke("Edit outputs · Edit rules");
    ui.focus("Request chaining outputs");
    reopened.type_text("edited");
    wait_for(
        "restored and edited chaining outputs in request YAML",
        || {
            let saved = read_yaml(&request_path)?;
            let value = saved["outputs"].as_str()?;
            (value == format!("edited{outputs}") || value == format!("{outputs}edited"))
                .then_some(())
        },
    );
    ui.find("Changes saved");
    assert_linked();
    drop(ui);
    reopened.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn yaml_autosave_reloads_external_edits_and_protects_editor_conflicts() {
    use std::io::{BufRead, BufReader};

    let root = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let id = uuid::Uuid::new_v4().to_string();
    seed(
        root.path(),
        serde_json::json!({"requests":[{
            "id":id,"name":"File first","url":format!("{endpoint}/initial")
        }]}),
    );
    let path = root.path().join("Default/request-0.yaml");
    let app = Session::open(root.path());
    let ui = Controls::new(&app);

    ui.focus("Request URL");
    app.type_text("fixture-edit");
    let mut external = wait_for("debounced URL edit in request YAML", || {
        if read_yaml(&root.path().join("profile/profile.yaml"))?["selected_id"] != id {
            return None;
        }
        let request = read_yaml(&path)?;
        request["url"]
            .as_str()?
            .contains("fixture-edit")
            .then_some(request)
    });
    assert_eq!(external["id"], id);
    ui.find("Changes saved");

    external["url"] = format!("{endpoint}/reloaded").into();
    write_yaml(&path, &external);
    ui.find("Reloaded collection from YAML");

    let invalid = b"name: [";
    fs::write(&path, invalid).unwrap();
    ui.find_prefix("Kept last valid collection:");
    assert_eq!(fs::read(&path).unwrap(), invalid);
    ui.invoke("Send");
    let mut stream = accept_request(&listener);
    {
        let mut lines = BufReader::new(&mut stream);
        let mut line = String::new();
        lines.read_line(&mut line).unwrap();
        assert_eq!(line, "GET /reloaded HTTP/1.1\r\n");
        while line != "\r\n" {
            line.clear();
            assert_ne!(lines.read_line(&mut line).unwrap(), 0);
        }
    }
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
        .unwrap();
    drop(stream);
    ui.find("Send");

    ui.focus("Request URL");
    app.type_text("local-draft");
    ui.find_prefix("Not saved · Collection files changed");
    ui.find("Close request · Close File first · Unsaved changes");
    assert_eq!(fs::read(&path).unwrap(), invalid);

    external["name"] = "Competing external edit".into();
    external["url"] = format!("{endpoint}/competing").into();
    write_yaml(&path, &external);
    ui.find("Files changed while editing. Review the changes before reloading.");
    ui.find("SelectTab · File first");
    app.command(0, 2);
    ui.find_prefix("Collection files changed on disk.");
    assert_eq!(read_yaml(&path).unwrap(), external);

    app.close_request();
    let [cancel, discard, save] = [
        "Exit:cancel · Cancel",
        "Exit:discard · Exit Without Saving",
        "Exit:save · Save & Exit",
    ]
    .map(|name| unsafe { ui.enabled(name).CurrentBoundingRectangle().unwrap() });
    assert_eq!((cancel.top, cancel.bottom), (save.top, save.bottom));
    assert_eq!((discard.top, discard.bottom), (save.top, save.bottom));
    assert!(cancel.right < discard.left && discard.right < save.left);
    app.press(0x1B); // Escape
    ui.enabled("SelectTab · File first");
    app.close_request();
    ui.enabled("Exit:save · Save & Exit");
    app.close_request();
    ui.invoke("Exit:discard · Exit Without Saving");
    drop(ui);
    app.wait_exit();
    assert_eq!(read_yaml(&path).unwrap(), external);

    let reopened = Session::open(root.path());
    let ui = Controls::new(&reopened);
    fs::write(&path, invalid).unwrap();
    ui.find_prefix("Kept last valid collection:");
    ui.focus("Request URL");
    reopened.type_text("another-draft");
    ui.find_prefix("Not saved · Collection files changed");
    external["name"] = "Reviewed version".into();
    write_yaml(&path, &external);
    ui.find("Files changed while editing. Review the changes before reloading.");
    ui.find("SelectTab · Competing external edit");
    ui.invoke("Collection:menu · Add");
    ui.invoke("Collection:reload · Reload from disk");
    ui.find("This will discard unsaved request and variable edits in this collection.");
    ui.find("Cancel");
    ui.find("Select · GET  Competing external edit");
    ui.invoke("Confirm action · Reload from disk");
    ui.find("SelectTab · Reviewed version");
    ui.find("Changes saved");
    assert_eq!(read_yaml(&path).unwrap(), external);
    ui.find("Close request · Close Reviewed version");
    ui.focus("Request URL");
    reopened.type_text("save-on-exit");
    reopened.close_request();
    ui.invoke("Exit:save · Save & Exit");
    drop(ui);
    reopened.wait_exit();
    assert!(
        read_yaml(&path).unwrap()["url"]
            .as_str()
            .unwrap()
            .contains("save-on-exit")
    );
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn timed_out_body_drops_the_peer_and_saves_only_a_failure_summary() {
    let root = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let data = serde_json::json!({"requests":[{
        "id":uuid::Uuid::new_v4().to_string(),"name":"Timed request",
        "url":format!("http://{}/slow?code=fixture",listener.local_addr().unwrap())
    }]});
    seed(root.path(), data);
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke("Request options");
    ui.invoke("Tab · Request network");
    ui.invoke("ReqNet:advanced · Advanced overrides");
    ui.focus("Network");
    app.type_text("timeout_ms=1500");
    app.command(1, 0);
    let mut socket = accept_request(&listener);
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut b = [0];
        socket.read_exact(&mut b).unwrap();
        head.push(b[0]);
        assert!(head.len() < 65536);
    }
    assert!(head.starts_with(b"GET /slow?code=fixture HTTP/1.1"));
    socket
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npartial-result")
        .unwrap();
    ui.find("Cancel");
    assert_closed(&mut socket);
    ui.find("Send");
    ui.invoke("Timeline");
    ui.find("Response preview");
    app.command(0, 2);
    ui.find("Saved locally");
    let state = saved_fixture(root.path()).unwrap();
    let history = &state["history"][0];
    assert_eq!(history["response"]["status"], "Error");
    assert_eq!(history["response"]["body"], "Request timed out");
    let timeline = history["response"]["timeline"].as_str().unwrap();
    assert!(
        timeline
            .lines()
            .last()
            .unwrap()
            .starts_with("* Request timed out · ")
    );
    assert!(!timeline.lines().any(|line| line == "* Start"));
    assert!(!history.to_string().contains("code=fixture"));
    assert!(!history.to_string().contains("partial-result"));
    ui.focus("Request URL");
    app.type_text("changed");
    app.command(0, 2);
    ui.find("Saved locally");
    drop(ui);
    app.exit();

    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.find("Send");
    ui.assert_no_control_prefix("Response preview");
    assert_eq!(
        saved_fixture(root.path()).unwrap()["history"][0]["response"]["status"],
        "Error"
    );
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn graphql_discards_introspection_if_endpoint_changes_while_loading() {
    let root = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/graphql", listener.local_addr().unwrap());
    let data = serde_json::json!({"requests":[{
        "id":uuid::Uuid::new_v4().to_string(),"kind":"GraphQL","url":url,"method":"POST",
        "body":"query Lookup { lookup }"
    }]});
    seed(root.path(), data);
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke("Schema");
    let mut stream = accept_request(&listener);
    let mut data = Vec::new();
    let mut buffer = [0; 4096];
    while !data.windows(8).any(|b| b == b"__schema") {
        let count = stream.read(&mut buffer).unwrap();
        assert!(count > 0 && data.len() < 65536);
        data.extend_from_slice(&buffer[..count]);
    }
    assert!(data.starts_with(b"POST /graphql HTTP/1.1"));
    for panel in [
        "Headers",
        "Environment · Base environment",
        "Settings",
        "Signing",
    ] {
        let tab = ui.find(&format!("Tab · {panel}"));
        assert!(
            !unsafe { tab.CurrentIsEnabled().unwrap().as_bool() },
            "{panel}"
        );
    }
    let field = ui.focus("Request URL");
    app.type_text("x");
    let json = r#"{"data":{"__schema":{"queryType":{"name":"Query"},"types":[{"kind":"OBJECT","name":"Query","fields":[{"name":"lookup","args":[],"type":{"kind":"SCALAR","name":"String"}}]}]}}}"#;
    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",json.len()).unwrap();
    drop(stream);
    ui.find("Endpoint or environment changed. Refresh the schema.");
    ui.enabled("Tab · Headers");
    ui.assert_no_control_prefix("Tab · Auth");
    assert!(unsafe { field.CurrentHasKeyboardFocus().unwrap().as_bool() });
    app.command(0, 2);
    ui.find("Saved locally");
    let saved = saved_fixture(root.path()).unwrap();
    assert_ne!(saved["requests"][0]["url"], url);
    assert_eq!(saved["requests"][0]["body"], "query Lookup { lookup }");
    assert!(saved["history"].as_array().unwrap().is_empty());
    for panel in ["Headers", "Params"] {
        ui.invoke(&format!("Tab · {panel}"));
        ui.assert_request_rows();
        if panel == "Headers" {
            ui.find("Request authorization · Authorization");
        }
    }
    drop(field);
    drop(ui);
    app.exit();
}

fn held_send(root: &Path, kind: &str) -> (Session, TcpListener, TcpStream, Vec<u8>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let first = uuid::Uuid::new_v4().to_string();
    let second = uuid::Uuid::new_v4().to_string();
    let data = serde_json::json!({"requests":[{
        "id":first,"name":"Held request","kind":kind,
        "url":format!("http://{}/held",l.local_addr().unwrap())
    },{"id":second,"name":"Other tab","url":"https://example.test/"}],"selected":0,
        "preferences":{"tabs":[first,second],"geometry":[-30000,-30000,940,620]}});
    let data = fs::read(seed(root, data)).unwrap();
    let app = Session::open(root);
    assert!(!unsafe { MonitorFromWindow(app.window, MONITOR_DEFAULTTONULL) }.is_invalid());
    app.command(1, 0); // Send
    let mut socket = accept_request(&l);
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        let mut b = [0];
        socket.read_exact(&mut b).unwrap();
        bytes.push(b[0]);
        assert!(bytes.len() < 65536);
    }
    assert!(bytes.starts_with(b"GET /held HTTP/1.1"));
    (app, l, socket, data)
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn clipboard_contention_preserves_the_full_response_beyond_the_preview() {
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardSequenceNumber, OpenClipboard,
    };
    struct Lock;
    impl Drop for Lock {
        fn drop(&mut self) {
            unsafe { CloseClipboard().unwrap() }
        }
    }
    let root = fixture();
    let lock;
    let (app, _listener, mut socket, _) = held_send(root.path(), "HTTP");
    let ui = Controls::new(&app);
    let body = format!("{}end", "ข้อมูล".repeat(8192));
    write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
    drop(socket);
    ui.find("Send");
    wait_for("clipboard lock", || unsafe { OpenClipboard(None).ok() });
    lock = Lock;
    let sequence = unsafe { GetClipboardSequenceNumber() };
    ui.invoke("Copy");
    ui.find("Clipboard unavailable. Close other clipboard tools and retry.");
    assert_eq!(unsafe { GetClipboardSequenceNumber() }, sequence);
    drop(lock);
    app.command(0, 2);
    ui.find("Saved locally");
    let saved = saved_fixture(root.path()).unwrap();
    assert_eq!(
        saved["history"][0]["response"]["body"].as_str(),
        Some(body.as_str())
    );
    let database = fs::read(root.path().join("profile/history.sqlite")).unwrap();
    let marker = "ข้อมูลข้อมูลข้อมูล".as_bytes();
    assert!(!database.windows(marker.len()).any(|bytes| bytes == marker));
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn changing_route_retires_the_visible_stream_preview_when_the_peer_closes() {
    let root = fixture();
    let (app, _listener, mut socket, _) = held_send(root.path(), "SSE");
    let ui = Controls::new(&app);
    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: first\n\n").unwrap();
    wait_for("live SSE preview", || unsafe {
        ui.find("Copy")
            .CurrentIsEnabled()
            .ok()?
            .as_bool()
            .then_some(())
    });
    ui.focus("Request URL");
    app.type_text("x");
    drop(socket);
    ui.find("Send");
    assert!(!unsafe { ui.find("Copy").CurrentIsEnabled().unwrap().as_bool() });
    app.command(0, 2);
    ui.find("Saved locally");
    let saved = saved_fixture(root.path()).unwrap();
    assert_eq!(saved["history"][0]["detached"], true);
    assert!(
        saved["history"][0]["response"]["body"]
            .as_str()
            .unwrap()
            .contains("first")
    );
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn shadowing_a_selected_global_tag_before_insertion_preserves_the_url() {
    let root = fixture();
    let url = "https://example.test/";
    let data = serde_json::json!({"environment":"region=public","requests":[
        {"id":uuid::Uuid::new_v4().to_string(),"url":url}
    ]});
    seed(root.path(), data);
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke("Pick tag · URL tags");
    ui.invoke("Edit tag · region · Global");
    ui.open_environment();
    ui.assert_no_control_prefix("EnvUI:bulk");
    ui.invoke("EnvUI:private-bulk · Show private variables");
    ui.focus("Private environment");
    app.type_text("region=temporary_fixture");
    ui.invoke("Close tool · Close Environment");
    ui.invoke("Insert expression");
    ui.find("Template source changed. Reopen the tag picker.");
    app.command(0, 2);
    ui.find("Saved locally");
    let saved = saved_fixture(root.path()).unwrap();
    let profile = fs::read_to_string(root.path().join("profile/profile.yaml")).unwrap();
    assert!(!profile.contains("temporary_fixture"));
    let protected = STANDARD.decode(saved["private"].as_str().unwrap()).unwrap();
    let private: Value = serde_json::from_slice(&vault::unprotect(&protected).unwrap()).unwrap();
    assert_eq!(private["variables"], "region=temporary_fixture");
    assert_eq!(saved["requests"][0]["url"], url);
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn live_grpc_replaces_the_test_results_tab_even_on_failure() {
    let root = fixture();
    seed(
        root.path(),
        serde_json::json!({"requests":[{
            "id":uuid::Uuid::new_v4().to_string(), "kind":"gRPC",
            "url":"http://127.0.0.1:1/demo.Chat/Stream", "query":"{invalid"
        }]}),
    );
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke("Tab · Body");
    ui.invoke("Test Results");
    ui.find("Response preview");
    ui.invoke("Live gRPC");
    ui.find("Response options · Filter response");
    ui.find("Response preview");
    ui.enabled("Copy");
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn request_drafts_follow_the_row_and_protocol_across_navigation() {
    let root = fixture();
    seed(
        root.path(),
        serde_json::json!({"requests":[{
            "id":uuid::Uuid::new_v4().to_string(), "url":"https://example.test/",
            "query":"page=1", "body":"http-only"
        }]}),
    );
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke("Tab · Params");
    ui.invoke("Select row · 1 · On  page");
    ui.invoke("Pick tag · Insert tag");
    ui.open_environment();
    ui.invoke("Close tool · Close Environment");
    ui.focus("Template expression");
    app.type_text("region");
    ui.invoke("Insert expression");
    ui.invoke("Replace row");
    ui.invoke("Request options");
    ui.invoke("Tab · Request network");
    ui.invoke("ReqNet:edit · Edit redirect limit");
    ui.find("ReqNet:apply · Apply");
    ui.invoke_prefix("Protocol · HTTP");
    ui.invoke("Change type");
    ui.invoke("Choose protocol · WebSocket");
    ui.find("Protocol · WebSocket");
    ui.assert_no_control_prefix("ReqNet:apply");
    ui.open_request_authorization();
    ui.find("Auth mode · No Auth");
    app.command(0, 2);
    ui.find("Saved locally");
    let saved = saved_fixture(root.path()).unwrap();
    let request = &saved["requests"][0];
    assert_eq!(request["kind"], "WebSocket");
    assert!(request["query"].as_str().unwrap().contains("region"));
    assert!(!saved.to_string().contains("http-only"));
    drop(ui);
    app.exit();

    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke("Request options");
    ui.invoke("Delete");
    ui.invoke("Confirm action · Delete");
    ui.find("Row:undo · Undo");
    app.command(0, 2);
    ui.find("Saved locally");
    let deleted = saved_fixture(root.path()).unwrap();
    let protected = STANDARD
        .decode(deleted["private"].as_str().unwrap())
        .unwrap();
    let private: Value = serde_json::from_slice(&vault::unprotect(&protected).unwrap()).unwrap();
    assert!(private.get("body_drafts").is_none());
    ui.invoke("Row:undo · Undo");
    ui.find("Request restored");
    ui.invoke("Protocol · WebSocket");
    ui.invoke("Choose protocol · HTTP");
    app.command(0, 2);
    ui.find("Saved locally");
    assert_eq!(
        saved_fixture(root.path()).unwrap()["requests"][0]["body"],
        "http-only"
    );
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn switching_tabs_retires_the_url_tag_picker() {
    let root = fixture();
    let first = uuid::Uuid::new_v4().to_string();
    let second = uuid::Uuid::new_v4().to_string();
    let original = serde_json::json!({"requests":[
        {"id":first,"name":"First","url":"https://first.test/"},
        {"id":second,"name":"Other tab","url":"https://second.test/"}],
        "selected":0,"preferences":{"tabs":[first,second]}});
    seed(root.path(), original.clone());
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke("Pick tag · URL tags");
    ui.focus("Template expression");
    app.type_text("old_value");
    let insert: IUIAutomationInvokePattern = unsafe {
        ui.find("Insert expression")
            .GetCurrentPatternAs(UIA_InvokePatternId)
            .unwrap()
    };
    ui.invoke("SelectTab · Other tab");
    wait_for("new tab focus", || unsafe {
        ui.find("SelectTab · Other tab")
            .CurrentHasKeyboardFocus()
            .ok()?
            .as_bool()
            .then_some(())
    });
    // AccessKit may reject the retired node before dispatching the invocation.
    let _stale_action = unsafe { insert.Invoke() };
    app.command(0, 2);
    let saved: Value = wait_for("save new tab", || {
        let state: Value = saved_fixture(root.path())?;
        (state["selected"] == 1).then_some(state)
    });
    for index in 0..2 {
        assert_eq!(
            saved["requests"][index]["url"],
            original["requests"][index]["url"]
        );
    }
    drop(insert);
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn environment_import_reviews_each_collision_before_send() {
    let root = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    seed(
        root.path(),
        serde_json::json!({"requests":[{"id":id,"name":"Check","url":format!("http://{addr}/")+"{{city}}/{{alias}}/{{newcity}}"}],"selected":0,"preferences":{"tabs":[id]}}),
    );
    let environments = root.path().join("Default/environments");
    fs::create_dir_all(&environments).unwrap();
    write_yaml(
        &environments.join("base.yaml"),
        &serde_json::json!({"name":"","variables":"city=old\nsame=unchanged"}),
    );
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.open_import();
    ui.focus("Import data");
    app.type_text(
        r#"{"name":"Imported test","_postman_variable_scope":"environment","values":[{"key":"city","value":"new"},{"key":"alias","value":""},{"key":"same","value":"unchanged"},{"key":"secret","value":"hidden","type":"secret"}]}"#,
    );
    ui.invoke("Import section · Environment");
    ui.invoke("Import env · Review variables");
    ui.invoke("Env destination · Base environment");
    ui.invoke("Env changes · View changes");
    ui.invoke("Env policy · Update all");
    ui.invoke("Env policy · Keep existing values");
    ui.focus("New name for city");
    app.type_text("new");
    ui.focus("Incoming value for city");
    app.type_text("re");
    ui.find("New name for alias");
    ui.focus("Incoming value for alias");
    app.type_text("new");
    ui.invoke("Env apply · Import");
    ui.find("Environment imported.");
    ui.assert_tool_page("Environment");
    ui.invoke("SelectTab · Check");
    ui.invoke("Send");
    let mut socket = accept_request(&listener);
    const EXPECTED: &[u8] = b"GET /old/new/renew ";
    let mut buffer = [0; EXPECTED.len()];
    socket.read_exact(&mut buffer).unwrap();
    assert_eq!(&buffer, EXPECTED);
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    ui.find_prefix("Complete ");
    ui.open_environment();
    ui.invoke("Env undo · Undo");
    ui.find("Environment import undone.");
    ui.open_import();
    ui.invoke("Import section · Environment");
    ui.invoke("Import env · Review variables");
    ui.focus("Import as");
    ui.invoke("Env apply · Import");
    ui.find("Environment imported.");
    ui.find("Choose env · Imported test");
    ui.invoke("Env undo · Undo");
    ui.find("Environment import undone.");
    app.command(0, 2);
    ui.find("Saved locally");
    let base = read_yaml(&environments.join("base.yaml")).unwrap();
    assert_eq!(base["variables"], "city=old\nsame=unchanged");
    assert_eq!(fs::read_dir(environments).unwrap().count(), 1);
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn collection_auth_migrates_conflicting_environment_defaults_only_after_confirmation() {
    let root = fixture();
    let origin = "https://example.invalid";
    let request = uuid::Uuid::new_v4().to_string();
    let profile = seed(
        root.path(),
        serde_json::json!({
            "requests":[{"id":request,"name":"Login","url":origin}]
        }),
    );
    let collection = read_yaml(&root.path().join("Default/collection.yaml")).unwrap();
    let credential = |env: &str, token: &str| {
        serde_json::json!({
            "collection_id": collection["id"], "environment":env, "origin":origin,
            "value":format!("Bearer {token}"), "excluded":[]
        })
    };
    let secrets = serde_json::json!({
        "variables":"", "cookies":{}, "credentials":{}, "messages":{},
        "collection_auth":[credential("", "base-fixture"), credential("QA", "qa-fixture")]
    });
    let mut data = read_yaml(&profile).unwrap();
    data["private"] = STANDARD
        .encode(vault::protect(&serde_json::to_vec(&secrets).unwrap()).unwrap())
        .into();
    write_yaml(&profile, &data);
    let saved = || {
        let data = read_yaml(&profile).unwrap();
        let bytes = STANDARD.decode(data["private"].as_str().unwrap()).unwrap();
        let private: Value = serde_json::from_slice(&vault::unprotect(&bytes).unwrap()).unwrap();
        private["collection_auth"].clone()
    };
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.open_request_authorization();
    ui.find_prefix("Choose a saved credential in Collection");
    app.command(0, 2);
    ui.find("Saved locally");
    drop(ui);
    app.exit();
    assert_eq!(saved().as_array().unwrap().len(), 2);
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.open_collection_section("Default", "Authentication");
    ui.invoke_prefix("Auth adopt · Use Base");
    ui.invoke_prefix("Auth adopt · Use QA");
    ui.find_prefix("Auth adopt · Use Base");
    ui.invoke_prefix("Auth adopt · Use QA");
    ui.find("Authentication saved on this device.");
    drop(ui);
    app.exit();
    let entries = saved();
    assert_eq!(entries.as_array().unwrap().len(), 1);
    assert_eq!(entries[0]["value"], "Bearer qa-fixture");
    assert!(entries[0].get("environment").is_none());
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn collection_auth_shares_on_send_and_can_be_skipped() {
    let root = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let first = uuid::Uuid::new_v4().to_string();
    let second = uuid::Uuid::new_v4().to_string();
    let third = uuid::Uuid::new_v4().to_string();
    let other_origin = uuid::Uuid::new_v4().to_string();
    seed(
        root.path(),
        serde_json::json!({"requests":[
        {"id":first,"name":"Login","url":format!("http://{addr}/login")},
        {"id":second,"name":"Profile","url":format!("http://{addr}/profile")},
        {"id":third,"collection":"Other","name":"Public","url":format!("http://{addr}/public")},
        {"id":other_origin,"name":"External","url":"https://example.test/"}
    ],"selected":0,"preferences":{"tabs":[first,second,third,other_origin]}}),
    );
    let environments = root.path().join("Default/environments");
    fs::create_dir_all(&environments).unwrap();
    write_yaml(
        &environments.join("qa.yaml"),
        &serde_json::json!({"name":"QA","variables":"region=local"}),
    );
    let choose_environment = |ui: &Controls, name| {
        ui.invoke_prefix("Tab · Environment · ");
        ui.invoke(name);
    };
    let check_send = |ui: &Controls, expected: Option<&str>, private: bool| {
        ui.invoke("Send");
        let mut socket = accept_request(&listener);
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            let mut b = [0];
            socket.read_exact(&mut b).unwrap();
            bytes.push(b[0]);
            assert!(bytes.len() < 65536);
        }
        let headers = String::from_utf8(bytes).unwrap().to_ascii_lowercase();
        let auth: Vec<_> = headers
            .lines()
            .filter_map(|line| line.strip_prefix("authorization: "))
            .collect();
        assert_eq!(auth, expected.into_iter().collect::<Vec<_>>());
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        if private {
            ui.find("Complete · Result kept out of history");
        } else {
            ui.find_prefix("Complete ");
        }
    };
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.open_collection_section("Default", "Authentication");
    ui.find("Collection token");
    ui.invoke("Auth types · Bearer Token");
    ui.invoke("Auth type · OAuth 2.0");
    ui.find("Token · Get token for collection");
    ui.invoke("Auth types · OAuth 2.0");
    ui.invoke("Auth type · Bearer Token");
    ui.assert_no_control_prefix("Choose env · ");
    ui.assert_no_control_prefix("Base environment");
    ui.focus("Collection token");
    app.type_text("fixture-shared");
    choose_environment(&ui, "Choose env · QA");
    ui.find("Save or cancel your authentication changes before switching environments.");
    ui.find("Collection token");
    ui.find("Tab · Environment · Base environment");
    ui.invoke("Auth save · Save changes");
    ui.find("Authentication saved on this device.");
    ui.invoke("Close tool · Close Default");
    ui.invoke("SelectTab · Profile");
    check_send(&ui, Some("bearer fixture-shared"), true);
    choose_environment(&ui, "Choose env · QA");
    check_send(&ui, Some("bearer fixture-shared"), true);
    app.command(0, 2);
    ui.find("Saved locally");
    drop(ui);
    app.exit();
    for path in [
        "profile/profile.yaml",
        "Default/request-0.yaml",
        "Default/request-1.yaml",
    ] {
        assert!(
            !fs::read_to_string(root.path().join(path))
                .unwrap()
                .contains("fixture-shared")
        );
    }
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke("SelectTab · Public");
    check_send(&ui, None, false);
    ui.invoke("SelectTab · External");
    ui.open_request_authorization();
    ui.find_prefix("Collection auth · Origin mismatch · ");
    ui.invoke("SelectTab · Profile");
    ui.find("Tab · Environment · QA");
    check_send(&ui, Some("bearer fixture-shared"), true);
    choose_environment(&ui, "Base environment");
    check_send(&ui, Some("bearer fixture-shared"), true);
    ui.open_request_authorization();
    ui.find_prefix("Collection auth · Restricted to · ");
    ui.assert_no_control_prefix("Auth setup");
    ui.assert_no_control_prefix("Base environment · ");
    ui.invoke("Auth mode · Inherit from collection");
    ui.invoke("Auth choice · No Auth");
    ui.find("Auth mode · No Auth");
    check_send(&ui, None, false);
    choose_environment(&ui, "Choose env · QA");
    ui.open_request_authorization();
    ui.find("Auth mode · No Auth");
    check_send(&ui, None, false);
    app.command(0, 2);
    ui.find("Saved locally");
    drop(ui);
    app.exit();
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.open_request_authorization();
    ui.find("Auth mode · No Auth");
    check_send(&ui, None, false);
    choose_environment(&ui, "Base environment");
    ui.open_request_authorization();
    ui.find("Auth mode · No Auth");
    check_send(&ui, None, false);
    ui.invoke("SelectTab · Login");
    check_send(&ui, Some("bearer fixture-shared"), true);
    ui.open_collection_section("Default", "Authentication");
    ui.invoke("Auth clear · Remove authentication");
    ui.invoke("Confirm action · Delete");
    ui.find("Not set");
    ui.find("Collection token");
    ui.invoke("Close tool · Close Default");
    check_send(&ui, None, false);
    choose_environment(&ui, "Choose env · QA");
    check_send(&ui, None, false);
    ui.invoke("SelectTab · Profile");
    app.command(0, 2);
    ui.find("Saved locally");
    drop(ui);
    app.exit();
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    choose_environment(&ui, "Base environment");
    ui.open_request_authorization();
    ui.find("Collection auth · Not set");
    ui.invoke("Auth mode · No Auth");
    ui.invoke("Auth choice · Authorization header");
    ui.focus("Authorization header");
    app.type_text("Bearer fixture-request");
    ui.invoke("Tab · Body");
    ui.find("Apply or cancel the Authorization header override before leaving Authorization.");
    ui.invoke("Send");
    ui.find("Apply or cancel the Authorization header override before sending.");
    ui.invoke("Auth apply override · Apply override");
    ui.find("Auth mode · Authorization header");
    check_send(&ui, Some("bearer fixture-request"), false);
    ui.invoke("Auth edit override · Edit Authorization header");
    ui.invoke("Auth cancel override · Cancel override");
    ui.invoke("Auth mode · Authorization header");
    ui.invoke("Auth choice · No Auth");
    ui.find("Auth mode · No Auth");
    check_send(&ui, None, false);
    app.command(0, 2);
    ui.find("Saved locally");
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn send_chains_outputs_across_tabs_and_clears_them_without_saving_values() {
    let root = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let first = uuid::Uuid::new_v4().to_string();
    let second = uuid::Uuid::new_v4().to_string();
    seed(
        root.path(),
        serde_json::json!({"requests":[
        {"id":first,"name":"Login","url":format!("http://{addr}/login"),"outputs":"userId = $.id"},
        {"id":second,"name":"Profile","url":format!("http://{addr}/users/{{{{userId}}}}")}
    ],"selected":0,"preferences":{"tabs":[first,second]}}),
    );
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    let respond = |path: &str, body: &str| {
        let mut socket = accept_request(&listener);
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            let mut b = [0];
            socket.read_exact(&mut b).unwrap();
            bytes.push(b[0]);
            assert!(bytes.len() < 65536);
        }
        assert!(
            String::from_utf8(bytes)
                .unwrap()
                .starts_with(&format!("GET {path} HTTP/1.1"))
        );
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
    };
    ui.invoke("Send");
    respond("/login", r#"{"id":"local-only-483"}"#);
    ui.find_prefix("Outputs ready");
    ui.invoke("SelectTab · Profile");
    ui.invoke("Send");
    respond("/users/local-only-483", "{}");
    ui.find("Complete · Result kept out of history");
    ui.invoke("Response variables · Variables");
    ui.invoke("Clear outputs");
    ui.find("Session outputs cleared");
    ui.invoke("Send");
    ui.find_prefix("Unknown environment variable");
    app.command(0, 2);
    ui.find("Saved locally");
    drop(ui);
    app.exit();
    assert!(
        !fs::read_to_string(root.path().join("Default/request-1.yaml"))
            .unwrap()
            .contains("local-only-483")
    );
    assert!(
        saved_fixture(root.path()).unwrap()["history"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn saves_a_clicked_response_value_and_sends_it_from_another_tab() {
    use std::io::{BufRead, BufReader};
    use windows::Win32::{
        Foundation::POINT,
        Graphics::Gdi::ScreenToClient,
        System::SystemServices::MK_RBUTTON,
        UI::{
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{
                SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP,
            },
        },
    };

    let root = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let producer = uuid::Uuid::new_v4().to_string();
    let consumer = uuid::Uuid::new_v4().to_string();
    seed(
        root.path(),
        serde_json::json!({"requests":[
            {"id":producer,"name":"Login","url":format!("http://{addr}/login")},
            {"id":consumer,"name":"Profile","url":""}
        ],"selected":0,"preferences":{"tabs":[producer,consumer]}}),
    );
    let app = Session::open(root.path());
    unsafe { MoveWindow(app.window, 18, 22, 1200, 760, true).unwrap() };
    let ui = Controls::new(&app);
    let respond = |path: &str, body: &str| {
        let mut socket = BufReader::new(accept_request(&listener));
        let mut line = String::new();
        socket.read_line(&mut line).unwrap();
        assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
        loop {
            line.clear();
            assert_ne!(socket.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        write!(socket.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    };
    ui.invoke("Send");
    respond("/login", r#"{"items":[{"token":"local-only-483"}]}"#);
    ui.find("Preview · JSON");
    ui.invoke("Raw");
    ui.find("Response options · Filter raw response");
    let open_output_menu = || {
        let preview = ui.find("Response preview");
        let (bounds, dpi) = unsafe {
            (
                preview.CurrentBoundingRectangle().unwrap(),
                GetDpiForWindow(app.window),
            )
        };
        assert_ne!(dpi, 0);
        // The editor has a line-number gutter before the compact JSON's first line.
        let scale = |px: u32| ((px * dpi + 48) / 96) as i32;
        let mut click = POINT {
            x: bounds.left + scale(260),
            y: bounds.top + scale(19),
        };
        assert!(
            click.x < bounds.right && click.y < bounds.bottom,
            "response preview bounds: {bounds:?}"
        );
        assert!(unsafe { ScreenToClient(app.window, &mut click) }.as_bool());
        let position = LPARAM(((click.y as u16 as u32) << 16 | click.x as u16 as u32) as isize);
        for (message, keys) in [
            (WM_MOUSEMOVE, 0),
            (WM_RBUTTONDOWN, MK_RBUTTON.0),
            (WM_RBUTTONUP, 0),
        ] {
            let sent = unsafe {
                SendMessageTimeoutW(
                    app.window,
                    message,
                    WPARAM(keys as usize),
                    position,
                    SMTO_ABORTIFHUNG,
                    3000,
                    None,
                )
            };
            assert_ne!(sent.0, 0);
        }
        ui.find("Copy value");
    };
    ui.invoke_prefix("Protocol · HTTP");
    ui.invoke("Choose method · POST");
    ui.find("Protocol · HTTP · POST");
    open_output_menu();
    ui.assert_no_control_prefix("Save as variable");
    ui.invoke("Copy JSONPath");
    ui.invoke_prefix("Protocol · HTTP");
    ui.invoke("Choose method · GET");
    ui.find("Protocol · HTTP · GET");
    let open_variable_dialog = || {
        open_output_menu();
        ui.invoke("Save as variable…");
        ui.find("Variable name");
    };
    open_variable_dialog();
    ui.invoke("Save variable");
    ui.find("Response variables · Variables");
    ui.assert_no_control_prefix("Request chaining outputs");
    wait_for("producer output mapping to be saved", || {
        let saved = saved_fixture(root.path())?;
        let rule = saved["requests"][0]["outputs"].as_str()?;
        if rule.is_empty() {
            return None;
        }
        assert_eq!(rule, "token = $.items[0].token");
        Some(())
    });
    open_variable_dialog();
    ui.invoke("Save variable");
    ui.invoke("Replace variable");
    ui.enabled("Response variables · Variables");
    ui.invoke("Timeline");
    wait_for("timeline layout", || unsafe {
        let raw = ui
            .ui
            .CreatePropertyCondition(
                UIA_NamePropertyId,
                &VARIANT::from("Response options · Filter raw response"),
            )
            .unwrap();
        ui.root
            .FindFirst(TreeScope_Children, &raw)
            .is_err()
            .then_some(())
    });
    ui.find("Response preview");
    ui.invoke("Raw headers · Headers");
    ui.find("Header text · View text");
    ui.find("Copy");
    ui.assert_no_control_prefix("Response options · ");
    open_variable_dialog();
    ui.invoke("Save variable");
    wait_for("header and JSON outputs saved together", || {
        let saved = saved_fixture(root.path())?;
        let rules = saved["requests"][0]["outputs"].as_str()?;
        (rules.lines().count() == 2
            && rules.lines().next()? == "token = $.items[0].token"
            && rules.lines().last()?.contains(" = header:"))
        .then_some(())
    });
    ui.find("Changes saved");
    ui.invoke("SelectTab · Profile");
    // The previous tab still exposes the URL field while its header list is visible.
    ui.find("Response options · Filter response");
    ui.focus("Request URL");
    app.type_text(&format!("http://{addr}/users/"));
    app.type_text("{{to");
    ui.invoke("Choose tag · token · Output · GET Login");
    wait_for("autocomplete returned focus to URL", || unsafe {
        let suggestion = ui
            .ui
            .CreatePropertyCondition(
                UIA_NamePropertyId,
                &VARIANT::from("Choose tag · token · Output · GET Login"),
            )
            .unwrap();
        if ui.root.FindFirst(TreeScope_Children, &suggestion).is_ok() {
            return None;
        }
        ui.find("Request URL")
            .CurrentHasKeyboardFocus()
            .ok()?
            .as_bool()
            .then_some(())
    });
    ui.invoke("Send");
    respond("/users/local-only-483", "{}");
    ui.find("Complete · Result kept out of history");
    app.command(0, 2);
    ui.find("Saved locally");
    drop(ui);
    app.exit();
    assert_eq!(
        saved_fixture(root.path()).unwrap()["requests"][1]["url"],
        format!("http://{addr}/users/{{{{token}}}}")
    );
    for file in ["Default/request-0.yaml", "Default/request-1.yaml"] {
        assert!(
            !fs::read_to_string(root.path().join(file))
                .unwrap()
                .contains("local-only-483")
        );
    }
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn switching_tabs_keeps_a_held_reply_attached_to_its_original_request() {
    let root = fixture();
    let (app, _listener, mut socket, _) = held_send(root.path(), "HTTP");
    let ui = Controls::new(&app);
    ui.invoke("SelectTab · Other tab");
    wait_for("switch to Other tab", || unsafe {
        ui.find("SelectTab · Other tab")
            .CurrentHasKeyboardFocus()
            .ok()?
            .as_bool()
            .then_some(())
    });
    socket
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nheld")
        .unwrap();
    drop(socket);
    ui.find("Send");
    app.command(0, 2);
    let saved: Value = wait_for("save after switching tabs", || {
        let state = saved_fixture(root.path())?;
        (state["history"][0]["response"]["body"] == "held").then_some(state)
    });
    assert_eq!(saved["selected"], 1);
    assert_eq!(
        saved["history"][0]["request"]["id"],
        saved["requests"][0]["id"]
    );
    assert_ne!(saved["history"][0]["detached"], true);
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn editing_url_during_send_keeps_old_reply_only_as_detached_history() {
    let root = fixture();
    let (app, listener, mut socket, _) = held_send(root.path(), "HTTP");
    let old_url = format!("http://{}/held", listener.local_addr().unwrap());
    app.type_text("x");
    socket
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nold")
        .unwrap();
    drop(socket);
    let saved = wait_for("save after old endpoint replied", || {
        let state: Value = saved_fixture(root.path())?;
        if state["history"][0].is_null() {
            app.command(0, 2);
            return None;
        }
        Some(state)
    });
    assert_ne!(saved["requests"][0]["url"], old_url);
    assert_eq!(saved["history"][0]["request"]["url"], old_url);
    assert_eq!(saved["history"][0]["response"]["body"], "old");
    assert_eq!(saved["history"][0]["detached"], true);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn close_cancels_held_send_and_reopen_does_not_replay_it() {
    let root = fixture();
    let path = root.path().join("profile/profile.yaml");
    let (app, l, mut socket, data) = held_send(root.path(), "HTTP");
    app.close_request();
    assert_closed(&mut socket);
    let ui = Controls::new(&app);
    ui.enabled("Send");
    app.close_request();
    ui.focus("Exit:discard · Exit Without Saving");
    app.press(0x0D); // Enter
    drop(ui);
    app.wait_exit();
    assert_eq!(fs::read(&path).unwrap(), data);
    Session::open(root.path()).exit();
    assert_eq!(
        l.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(fs::read(&path).unwrap(), data);
}

fn assert_closed(socket: &mut TcpStream) {
    match socket.read(&mut [0]) {
        Ok(0) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            ) => {}
        other => panic!("held connection not drained: {other:?}"),
    }
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn double_click_renames_requests_in_tabs_and_the_sidebar() {
    use windows::Win32::{
        Foundation::POINT,
        Graphics::Gdi::ScreenToClient,
        System::SystemServices::MK_LBUTTON,
        UI::{
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{
                SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
            },
        },
    };

    let root = fixture();
    let id = uuid::Uuid::new_v4().to_string();
    seed(
        root.path(),
        serde_json::json!({"requests":[{"id":id,"name":"Old"}]}),
    );
    let app = Session::open(root.path());
    unsafe { MoveWindow(app.window, 18, 22, 1200, 760, true).unwrap() };
    let ui = Controls::new(&app);
    let edit_name = |control: &str, inset: u32, name: &str, key: usize| {
        let bounds = unsafe { ui.find(control).CurrentBoundingRectangle().unwrap() };
        let dpi = unsafe { GetDpiForWindow(app.window) };
        assert_ne!(dpi, 0);
        let mut click = POINT {
            x: bounds.left + ((inset * dpi + 48) / 96) as i32,
            y: (bounds.top + bounds.bottom) / 2,
        };
        assert!(click.x < bounds.right && bounds.top < bounds.bottom);
        assert!(unsafe { ScreenToClient(app.window, &mut click) }.as_bool());
        let position = LPARAM(((click.y as u16 as u32) << 16 | click.x as u16 as u32) as isize);
        for (message, keys) in [
            (WM_MOUSEMOVE, 0),
            (WM_LBUTTONDOWN, MK_LBUTTON.0),
            (WM_LBUTTONUP, 0),
            (WM_LBUTTONDOWN, MK_LBUTTON.0),
            (WM_LBUTTONUP, 0),
        ] {
            let sent = unsafe {
                SendMessageTimeoutW(
                    app.window,
                    message,
                    WPARAM(keys as usize),
                    position,
                    SMTO_ABORTIFHUNG,
                    3000,
                    None,
                )
            };
            assert_ne!(sent.0, 0);
        }
        let editor = ui.find("Request name");
        wait_for("inline request name focused", || {
            unsafe { editor.CurrentHasKeyboardFocus().ok()? }
                .as_bool()
                .then_some(())
        });
        app.type_text(name);
        app.press(key);
    };

    edit_name("SelectTab · Old", 14, "Tab", 0x0d);
    ui.find("SelectTab · Tab");
    ui.find("Select · GET  Tab");
    edit_name("Select · GET  Tab", 66, "Cancelled", 0x1b);
    ui.find("Select · GET  Tab");
    ui.assert_no_control_prefix("Request name");
    edit_name("Select · GET  Tab", 76, "New", 0x0d);
    ui.find("Select · GET  New");
    ui.find("SelectTab · New");
    app.command(0, 2);
    wait_for("saved request name and identity", || {
        let saved = saved_fixture(root.path())?;
        let requests = saved["requests"].as_array()?;
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["id"], id);
        (requests[0]["name"] == "New").then_some(())
    });
    drop(ui);
    app.exit();
    let reopened = Session::open(root.path());
    let ui = Controls::new(&reopened);
    ui.find("SelectTab · New");
    ui.find("Select · GET  New");
    drop(ui);
    reopened.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn sidebar_folder_actions_preserve_scoped_variables_and_confirm_deletion() {
    let root = fixture();
    let home = uuid::Uuid::new_v4();
    seed(
        root.path(),
        serde_json::json!({"requests":[{
            "id":home,"name":"Home","collection":"Shop"
        }]}),
    );
    let app = Session::open(root.path());
    let ui = Controls::new(&app);

    ui.invoke("Tree:add · Shop");
    ui.invoke("Tree:folder · New folder");
    ui.focus("New group name");
    app.type_text("Draft");
    ui.invoke("Tree:apply · Apply");

    ui.invoke("Collection:tools · Shop/Draft");
    ui.assert_no_control_prefix("SelectTab · New Request");
    ui.invoke("Tree:rename · Rename");
    ui.focus("New group name");
    app.type_text("Catalog");
    ui.invoke("SelectTab · Home");
    ui.find("Collection:tools · Shop/Catalog");
    ui.assert_no_control_prefix("New group name");
    ui.invoke("Collection:tools · Shop/Catalog");
    ui.assert_no_control_prefix("SelectTab · New Request");
    ui.invoke("Tree:variables · Variables");
    ui.assert_tool_page("Shop/Catalog");
    ui.invoke("SelectTab · Home");
    ui.find("Request URL");
    ui.invoke("Tool · Shop/Catalog");
    ui.invoke("Var:bulk · Bulk Edit");
    ui.focus("Group variables");
    app.type_text("currency=THB");
    app.command(0, 2);

    let manifest_in = |parent: &Path, name: &str, manifest: Option<&str>| {
        fs::read_dir(parent)
            .ok()?
            .filter_map(Result::ok)
            .find_map(|entry| {
                let path = match manifest {
                    Some(manifest) => entry.path().join(manifest),
                    None => entry.path(),
                };
                let data = read_yaml(&path)?;
                (data["name"] == name).then_some((path, data))
            })
    };
    let shop = root.path().join("Shop");
    let original = wait_for("save folder variable", || {
        let (path, data) = manifest_in(&shop, "Catalog", Some("folder.yaml"))?;
        (data["variables"] == "currency=THB").then_some(path)
    });

    ui.invoke("Collection:tools · Shop/Catalog");
    ui.invoke("Tree:duplicate · Duplicate");
    ui.find("New group name");
    ui.invoke("Tree:apply · Apply");
    ui.find("Collection:tools · Shop/Catalog copy");
    app.command(0, 2);
    let copy = wait_for("save copied folder and request", || {
        let state = saved_fixture(root.path())?;
        let requests = state["requests"].as_array()?;
        let ids = requests
            .iter()
            .filter_map(|r| r["id"].as_str())
            .collect::<std::collections::HashSet<_>>();
        let (path, data) = manifest_in(&shop, "Catalog copy", Some("folder.yaml"))?;
        (data["variables"] == "currency=THB" && ids.len() == 3).then_some(path)
    });
    assert_eq!(
        saved_fixture(root.path()).unwrap()["preferences"]["tabs"],
        serde_json::json!([home])
    );

    ui.invoke("Collection:tools · Shop/Catalog copy");
    ui.invoke("Tree:delete · Delete");
    ui.find("Confirm action · Delete");
    ui.invoke("Cancel");
    ui.find("Collection:tools · Shop/Catalog copy");
    assert!(copy.is_file());

    ui.invoke("Collection:tools · Shop/Catalog copy");
    ui.invoke("Tree:delete · Delete");
    ui.invoke("Confirm action · Delete");
    app.command(0, 2);
    wait_for("save confirmed folder deletion", || {
        let state = saved_fixture(root.path())?;
        (!copy.exists() && state["requests"].as_array()?.len() == 2).then_some(())
    });
    assert_eq!(read_yaml(&original).unwrap()["variables"], "currency=THB");
    drop(ui);
    app.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop"]
fn environment_and_network_settings_keep_private_values_and_request_overrides_scoped() {
    let root = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let first = uuid::Uuid::new_v4();
    let second = uuid::Uuid::new_v4();
    seed(
        root.path(),
        serde_json::json!({
            "requests":[
                {"id":first,"name":"First","url":format!("http://{addr}/first")},
                {"id":second,"name":"Second","url":format!("http://{addr}/second")}
            ],
            "preferences":{"tabs":[first,second]}
        }),
    );
    let app = Session::open(root.path());
    let ui = Controls::new(&app);

    ui.open_environment();
    ui.invoke("EnvUI:new · New environment");
    ui.focus("Named environment");
    app.type_text("QA");
    ui.invoke("EnvUI:create · Create");
    ui.find("Choose env · QA");
    ui.find("Tab · Environment · Base environment");
    ui.assert_no_control_prefix("EnvUI:bulk");
    ui.assert_no_control_prefix("EnvUI:add");
    ui.assert_no_control_prefix("Private environment");
    ui.invoke("EnvUI:private-bulk · Show private variables");
    ui.focus("Private environment");
    app.type_text("fixtureLabel=edited-example");
    ui.invoke("EnvUI:private-bulk · Hide private variables");
    ui.find("EnvUI:private-bulk · Show private variables");
    ui.assert_no_control_prefix("Private environment");
    ui.focus("Environment overrides");
    app.type_text("region=APAC");
    ui.find("Tab · Environment · Base environment");
    ui.invoke("EnvUI:use · Use");
    ui.find("Tab · Environment · QA");
    ui.invoke("Close tool · Close Environment");

    ui.invoke("Tab · Settings");
    ui.invoke("Settings section · Network");
    ui.invoke("SettingsUI:advanced · Advanced defaults");
    ui.focus("Network defaults");
    app.type_text("proxy=off");
    ui.invoke("SettingsUI:advanced · Back to form");
    ui.focus("Request timeout (s)");
    app.type_text("0");
    ui.invoke("SettingsUI:apply · Apply session defaults");
    ui.find("Request timeout (s) must be from 0.001 to 300 seconds.");
    ui.invoke("SettingsUI:discard · Discard changes");
    ui.find("Network changes discarded.");
    ui.focus("Redirect limit");
    app.type_text("3");
    ui.invoke("Settings section · Proxy");
    ui.invoke("SettingsUI:proxy · Custom");
    ui.find("Proxy URL");
    ui.invoke("SelectTab · First");
    ui.find("Request URL");
    ui.invoke("Tool · Settings");
    ui.find("Proxy URL");
    ui.invoke("SettingsUI:proxy · System");
    ui.invoke("Settings section · HTTP");
    ui.find("Redirect limit");
    ui.invoke("SettingsUI:apply · Apply session defaults");
    ui.find("Session defaults updated.");
    ui.invoke("SettingsUI:advanced · Advanced defaults");
    ui.find("Network defaults");
    ui.invoke("SettingsUI:advanced · Back to form");
    ui.find("Redirect limit");
    ui.invoke("Close tool · Close Settings");

    ui.invoke("Request options");
    ui.invoke("Tab · Request network");
    ui.invoke("ReqNet:advanced · Advanced overrides");
    ui.focus("Network");
    app.type_text("redirects=off");

    let reply = |path: &str, response: &[u8]| {
        let mut socket = accept_request(&listener);
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            socket.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
            assert!(head.len() < 65536);
        }
        assert!(head.starts_with(format!("GET {path} HTTP/1.1\r\n").as_bytes()));
        socket.write_all(response).unwrap();
    };
    let redirect =
        b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    ui.invoke("Send");
    reply("/first", redirect);
    ui.enabled("Send");
    ui.invoke("SelectTab · Second");
    ui.invoke("Send");
    reply("/second", redirect);
    reply(
        "/final",
        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    );

    ui.enabled("Send");
    app.command(0, 2);
    let saved = wait_for("save both HTTP responses", || {
        let state = saved_fixture(root.path())?;
        (state["history"].as_array()?.len() == 2).then_some(state)
    });
    let history = saved["history"].as_array().unwrap();
    for (name, status) in [("First", "302"), ("Second", "200")] {
        let entry = history
            .iter()
            .find(|e| e["request"]["name"] == name)
            .unwrap();
        assert!(
            entry["response"]["status"]
                .as_str()
                .unwrap()
                .starts_with(status)
        );
    }
    let profile = fs::read_to_string(root.path().join("profile/profile.yaml")).unwrap();
    assert!(!profile.contains("edited-example"));
    let protected = STANDARD.decode(saved["private"].as_str().unwrap()).unwrap();
    let private: Value = serde_json::from_slice(&vault::unprotect(&protected).unwrap()).unwrap();
    assert_eq!(private["variables"], "fixtureLabel=edited-example");
    let environments = root.path().join("Default/environments");
    let qa = fs::read_dir(environments)
        .unwrap()
        .filter_map(Result::ok)
        .find_map(|entry| {
            let data = read_yaml(&entry.path())?;
            (data["name"] == "QA").then_some(data)
        })
        .unwrap();
    assert_eq!(qa["variables"], "region=APAC");
    ui.open_environment();
    ui.assert_tool_page("Environment");
    ui.invoke("Base environment · Base");
    ui.find("Tab · Environment · QA");
    ui.invoke("SelectTab · Second");
    ui.find("Search requests");
    ui.invoke("Tool · Environment");
    ui.invoke("EnvUI:use · Use");
    ui.find("Tab · Environment · Base environment");
    ui.invoke("EnvUI:private-bulk · Show private variables");
    ui.focus("Private environment");
    app.press(0x23); // End
    for _ in "fixtureLabel=edited-example".chars() {
        app.press(0x08); // Backspace
    }
    app.command(0, 2);
    ui.find("Saved locally");
    let saved = saved_fixture(root.path()).unwrap();
    let protected = STANDARD.decode(saved["private"].as_str().unwrap()).unwrap();
    let private: Value = serde_json::from_slice(&vault::unprotect(&protected).unwrap()).unwrap();
    assert_eq!(private["variables"], "");
    drop(ui);
    app.exit();
}

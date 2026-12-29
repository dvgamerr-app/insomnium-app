#![cfg(windows)]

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
            CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
            TreeScope_Children, UIA_InvokePatternId, UIA_NamePropertyId,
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

    fn assert_collection_page(&self) {
        self.find("Collection:close · Close");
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
                    "{name} leaked into the collection page"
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

    fn assert_workspace_dialog(&self) {
        self.find("Collection:close · Cancel");
        unsafe {
            let all = self.ui.CreateTrueCondition().unwrap();
            let elements = self.root.FindAll(TreeScope_Children, &all).unwrap();
            for index in 0..elements.Length().unwrap() {
                let element = elements.GetElement(index).unwrap();
                let name = element.CurrentName().unwrap().to_string();
                if matches!(
                    name.as_str(),
                    "Request URL" | "Send" | "Tab · Body" | "Tab · Headers"
                ) {
                    assert!(
                        !element.CurrentIsEnabled().unwrap().as_bool(),
                        "{name} is enabled behind the dialog"
                    );
                }
            }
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
        for key in ["headers", "query", "kind", "pinned"] {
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
    write_yaml(
        &profile,
        &serde_json::json!({
            "collections":roots,
            "selected":data["selected"].as_u64().unwrap_or(0),
            "preferences":data.get("preferences").cloned().unwrap_or_else(|| serde_json::json!({})),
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
    assert!(!unsafe { ui.find("Tab · Auth").CurrentIsEnabled().unwrap().as_bool() });
    app.close_request();
    ui.find("Cancelling work. Close again when it stops.");
    unsafe { PostMessageW(Some(attachment), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap() };
    ui.find("Cancelled");
    assert!(unsafe { ui.find("Send").CurrentIsEnabled().unwrap().as_bool() });
    ui.focus("Request body");
    drop(ui);
    app.exit();
    assert!(!root.path().join("profile/profile.yaml").exists());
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
    app.type_text("unsaved");
    app.command(0, 2);
    ui.find("Restore the backup before saving");
    assert!(!profile.join("profile.yaml").exists());
    app.close_request();
    ui.find("Unsaved changes. Save or close again to discard.");
    drop(ui);
    app.exit();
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
    ui.find("Request headers");
    ui.invoke("Collection:menu · ＋");
    ui.assert_collection_page();
    ui.find("Collection:open · Open folder");
    ui.find("Collection:create · New collection");
    ui.find("Collection:reload · Reload from disk");
    ui.assert_no_control_prefix("Collection:clone");
    ui.assert_no_control_prefix("Collection:connect");
    ui.assert_no_control_prefix("Workspace:clone");
    ui.invoke("Collection:close · Close");
    ui.find("Request headers");
    ui.invoke_prefix("Workspace · ");
    ui.invoke("Workspace:clone · Open from Git");
    ui.find("Collection:github · Sign in with GitHub");
    ui.invoke("Collection:gitlab · Sign in with GitLab");
    ui.focus("GitLab account username");
    ui.assert_workspace_dialog();
    ui.find("Collection:account · Use saved account");
    ui.find("Collection:another · Sign in");
    ui.invoke("Collection:url · Git URL");
    ui.focus("Git clone URL");
    ui.invoke("Collection:close · Cancel");
    ui.find("Request headers");
    ui.invoke("Workspace · Local workspace");
    ui.find("Workspace:open · Open folder");
    ui.find("Workspace:clone · Open from Git");
    ui.find("Workspace:settings · Workspace settings");
    ui.invoke("Workspace:clone · Open from Git");
    ui.invoke("Collection:close · Cancel");
    ui.invoke("Collection:tools · Default");
    ui.focus("Group variables");
    ui.assert_collection_page();
    ui.assert_no_control_prefix("Collection:connect");
    ui.invoke("Collection:close · Close");
    ui.find("Request headers");
    for (panel, field) in [
        ("Headers", "Request headers"),
        ("Auth", "Authentication"),
        ("Import / Spec", "Import data"),
        ("Network", "Network defaults"),
        ("Runner", "Runner settings"),
        ("Script", "Test script"),
        ("Signing", "Signing settings"),
        ("Body", "Request body"),
        ("Query", "Query parameters"),
    ] {
        ui.invoke(&format!("Tab · {panel}"));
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
    ui.find("Narrower");
    ui.invoke("Tab · Environment");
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
    let output = std::process::Command::new("git")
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
    ui.invoke("Git:toggle · Saved locally");
    ui.invoke("Git:advanced · Advanced");
    ui.invoke("Git:branches · ⑂ main ▾");
    ui.invoke("Git:checkout · workspace-topic");
    wait_for("checked out workspace-topic", || {
        (git(&["branch", "--show-current"]).trim() == "workspace-topic").then_some(())
    });
    ui.find("Git:branches · ⑂ workspace-topic ▾");
    ui.invoke("Git:toggle · Close");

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
    ui.invoke("Git:toggle · Save version (2)");
    ui.find("Git:sync · Save version");
    ui.assert_no_control_prefix("Commit message");
    ui.invoke("Git:edit-message · Edit message");
    ui.focus("Commit message");
    ui.invoke("Git:edit-message · Hide message");
    ui.invoke("Git:advanced · Advanced");
    ui.find("Git:branches · ⑂ workspace-topic ▾");
    ui.invoke("Git:refresh · Refresh");
    ui.invoke("Git:changes · ▾ Your changes (2)");
    ui.invoke("Git:changes · ▸ Your changes (2)");
    ui.assert_no_control_prefix("Git:conflicts");
    ui.invoke("Git:recent · ▸ Recent commits");
    ui.invoke("Git:recent · ▾ Recent commits");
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
    ui.invoke("Git:toggle · Close");
    ui.invoke("Collection:tools · Beta");
    ui.find("Group variables");
    ui.assert_collection_page();
    ui.invoke("Collection:close · Close");
    ui.find("Request URL");
    app.command(0, 2);
    ui.find("Saved locally");
    drop(ui);
    app.exit();

    let reopened = Session::open(root.path());
    let ui = Controls::new(&reopened);
    ui.invoke("Select · GET  Alpha request");
    ui.find("Git:toggle · Saved locally");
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
    ui.invoke_prefix("Workspace · ");
    ui.invoke("Workspace:clone · Open from Git");
    ui.invoke("Collection:url · Git URL");
    ui.focus("Git clone URL");
    ui.assert_workspace_dialog();
    app.type_text(remote.to_str().unwrap());
    ui.invoke("Workspace:clone-options · Choose a different folder");
    ui.focus("Workspace folder");
    app.type_text(destination.to_str().unwrap());
    ui.invoke("Collection:submit · Clone and open");
    ui.find("Select · GET  Alpha request");
    ui.find("Select · GET  Beta request");
    ui.find("Git:quick · ✓ Synced");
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
    ui.find("Git:open-repo · workspace.git");
    ui.assert_no_control_prefix("Git:auto-message");
    ui.invoke("Git:advanced · Advanced");
    ui.find("Git:auto-message · Suggest a version message");
    ui.find("Git:auto-check · Check for team updates");
    ui.invoke("Git:toggle · Close");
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
    ui.find("Git:toggle · Details");
    let before_sync = git_at(&destination, &["rev-parse", "HEAD"]);
    ui.invoke("Git:quick · ↻ Sync (1)");
    ui.find("Git:quick · ↻ Working…");
    ui.assert_no_control_prefix("Git:commit");
    ui.assert_no_control_prefix("Commit message");
    ui.assert_no_control_prefix("Git:sync · Sync now");
    wait_for("one-click local version", || {
        (git_at(&destination, &["rev-parse", "HEAD"]) != before_sync).then_some(())
    });
    wait_for("one-click team update", || {
        (git_at(&remote, &["rev-parse", "refs/heads/workspace-topic"]) != before_sync).then_some(())
    });
    ui.find("Git:quick · ✓ Synced");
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
    ui.find("Git:quick · ✓ Synced");
    assert_eq!(
        git_at(&destination, &["branch", "--show-current"]).trim(),
        "workspace-topic"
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
    ui.invoke_prefix("Workspace · ");
    ui.invoke("Workspace:clone · Open from Git");
    ui.invoke("Collection:url · Git URL");
    ui.focus("Git clone URL");
    app.type_text(remote.to_str().unwrap());
    ui.assert_no_control_prefix("Workspace folder");
    ui.invoke("Collection:submit · Clone and open");
    ui.find("Select · GET  List users");
    ui.find("Git:quick · ✓ Synced");
    let local = |args: &[&str]| git_at(&checkout, args);
    assert_eq!(local(&["branch", "--show-current"]).trim(), "team-default");
    local(&["config", "--local", "user.name", "Teammate"]);
    local(&["config", "--local", "user.email", "user@example.test"]);
    drop(ui);
    app.exit();

    let mut request = read_yaml(&peer.join(path)).unwrap();
    request["url"] = serde_json::json!("https://example.test/v3/users");
    write_yaml(&peer.join(path), &request);
    git(&["commit", "-am", "Team URL"]);
    git(&["push", remote.to_str().unwrap(), "team-default"]);
    let team_head = git(&["rev-parse", "HEAD"]);
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.find("Git:quick · ↓ Updates (1)");
    ui.invoke("Git:toggle · Details");
    ui.invoke("Git:incoming · GET   List users");
    ui.find("Git:diff-tab · Overview");
    ui.invoke("Git:close-diff · Done");
    ui.invoke("Git:toggle · Close");
    drop(ui);
    app.exit();

    let unavailable = root.path().join("unavailable");
    fs::create_dir(&unavailable).unwrap();
    local(&["remote", "set-url", "origin", unavailable.to_str().unwrap()]);
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.find("Git:quick · Offline");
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
    ui.invoke("Git:toggle · Details");
    ui.invoke("Git:edit-message · Edit message");
    ui.focus("Commit message");
    app.type_text("custom-note");
    ui.invoke("Git:sync · Sync now");
    ui.find("Git:quick · ↻ Working…");
    wait_for("local commit", || {
        local(&["log", "-1", "--format=%s"])
            .contains("custom-note")
            .then_some(())
    });
    ui.find("Git:quick · Offline");
    let mine = local(&["rev-parse", "HEAD"]);
    local(&["remote", "set-url", "origin", remote.to_str().unwrap()]);
    ui.invoke("Git:sync · Sync now");
    wait_for("unresolved team edit", || {
        local(&["ls-files", "-u", "--", path])
            .contains(path)
            .then_some(())
    });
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
    ui.invoke("Git:resolve-sync · Resolve & sync");
    wait_for("team version written", || {
        (read_yaml(&checkout.join(path))?["url"] == request["url"]).then_some(())
    });
    wait_for("resolved merge created", || {
        (local(&["rev-parse", "HEAD"]) != mine).then_some(())
    });
    wait_for("resolved merge shared", || {
        (git_at(&remote, &["rev-parse", "HEAD"]) != team_head).then_some(())
    });
    ui.find("Git:quick · ✓ Synced");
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
    ui.invoke("Workspace:connect · Connect workspace");
    ui.focus("Workspace folder");
    app.type_text(destination.to_str().unwrap());
    ui.invoke("Collection:submit · Connect workspace");
    ui.find_prefix("Git:toggle · Save version (");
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
    ui.find_prefix("Git:toggle · Save version (");
    drop(ui);
    reopened.exit();
}

#[test]
#[ignore = "requires Windows GPUI on a private desktop and Git for Windows"]
fn workspace_creates_local_and_git_projects_and_reconnects_after_reopen() {
    let root = fixture();
    let local = root.path().join("profile/workspaces/Personal APIs");
    let repository = root.path().join("git project");
    let app = Session::open(root.path());
    let ui = Controls::new(&app);

    ui.invoke("Workspace · Local workspace");
    ui.invoke("Workspace:new · New workspace");
    ui.assert_workspace_dialog();
    ui.focus("Workspace name");
    app.type_text("Personal APIs");
    ui.assert_no_control_prefix("Workspace:new-git");
    ui.assert_no_control_prefix("Workspace folder");
    ui.invoke("Collection:submit · Create workspace");
    ui.find("Workspace · Personal APIs");
    let local_manifest = read_yaml(&local.join("workspace.yaml")).unwrap();
    assert_eq!(local_manifest["name"], "Personal APIs");
    assert_eq!(
        local_manifest["collections"],
        serde_json::json!(["Default"])
    );
    ui.assert_no_control_prefix("Git:toggle");
    ui.assert_no_control_prefix("Git:quick");

    ui.invoke("Workspace · Personal APIs");
    ui.invoke("Workspace:new · New workspace");
    ui.focus("Workspace name");
    app.type_text("Team APIs");
    ui.invoke("Workspace:new-options · Advanced options");
    ui.invoke("Workspace:new-git · Initialize Git");
    ui.focus("Workspace folder");
    app.type_text(repository.to_str().unwrap());
    ui.invoke("Collection:submit · Create workspace");
    ui.find("Workspace · Team APIs");
    ui.find_prefix("Git:toggle · Save version (");
    let git_manifest = read_yaml(&repository.join("workspace.yaml")).unwrap();
    assert_eq!(git_manifest["name"], "Team APIs");
    assert_eq!(git_manifest["collections"], serde_json::json!(["Default"]));

    ui.invoke("Workspace · Team APIs");
    ui.invoke("Workspace:recent · Personal APIs");
    ui.find("Workspace · Personal APIs");
    ui.assert_no_control_prefix("Git:toggle");
    ui.assert_no_control_prefix("Git:quick");
    ui.invoke("Workspace · Personal APIs");
    ui.invoke("Workspace:recent · Team APIs");
    ui.find("Workspace · Team APIs");
    ui.find_prefix("Git:toggle · Save version (");

    ui.invoke("Workspace · Team APIs");
    ui.invoke("Workspace:settings · Workspace settings");
    ui.find("Workspace:connect · Set up team sync");
    ui.invoke("Git:advanced · Advanced");
    ui.invoke("Git:disconnect · Disconnect Git…");
    ui.invoke("Git:disconnect-confirm · Disconnect Git");
    ui.find("Git:reconnect · Reconnect Git");
    ui.invoke("Git:toggle · Close");
    ui.enabled("Workspace · Team APIs");
    ui.assert_no_control_prefix("Git:toggle");
    ui.assert_no_control_prefix("Git:quick");
    assert_eq!(
        read_yaml(&repository.join("workspace.yaml")).unwrap(),
        git_manifest
    );
    drop(ui);
    app.exit();

    let reopened = Session::open(root.path());
    let ui = Controls::new(&reopened);
    ui.find("Workspace · Team APIs");
    ui.assert_no_control_prefix("Git:toggle");
    ui.assert_no_control_prefix("Git:quick");
    ui.invoke("Workspace · Team APIs");
    ui.find("Workspace:recent · Personal APIs");
    ui.invoke("Workspace:settings · Workspace settings");
    ui.invoke("Git:reconnect · Reconnect Git");
    ui.find("Workspace:connect · Set up team sync");
    ui.invoke("Git:advanced · Advanced");
    ui.find("Git:disconnect · Disconnect Git…");
    ui.invoke("Git:toggle · Close");
    ui.find_prefix("Git:toggle · Save version (");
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
    seed(
        root.path(),
        serde_json::json!({
            "requests":requests,"preferences":{"collapsed":["Catalog/"]}
        }),
    );
    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.find("Fold · ▸ Catalog");
    ui.invoke("Fold · ▸ Catalog");
    let last = ui.focus("Select · GET  Needle");
    wait_for("focused row scrolled into view", || unsafe {
        let row = last.CurrentBoundingRectangle().ok()?;
        let area = ui.root.CurrentBoundingRectangle().ok()?;
        (row.top >= area.top && row.bottom <= area.bottom && row.bottom > row.top).then_some(())
    });
    drop(last);
    ui.invoke("Fold · ▾ Catalog");
    ui.find("Fold · ▸ Catalog");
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
    ui.invoke("Select · GET  Needle");
    ui.find("SelectTab · Needle");
    ui.invoke("Pin");
    ui.find("Select · ★ GET  Needle");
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
    first.command(0, 0); // New request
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
    second.exit();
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
    app.command(1, 3);
    app.command(1, 3);
    app.command(0, 2);
    let after = wait_for("confirmed delete", || {
        let current = saved()?;
        (current["requests"].as_array()?.len() == 1
            && current["selected_id"] == current["requests"][0]["id"])
            .then_some(current)
    });
    assert_eq!(after["requests"][0]["id"], before["requests"][0]["id"]);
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
fn blank_app_creates_linked_collection_and_restores_autosaved_test_script() {
    let root = fixture();
    let folder = root.path().join("linked collection");
    fs::create_dir(&folder).unwrap();
    let folder = folder.canonicalize().unwrap();
    let name = "Linked requests";
    let script = "throw new Error('unexpected_test_execution');";
    let profile = root.path().join("profile/profile.yaml");
    assert!(!profile.exists());

    let app = Session::open(root.path());
    let ui = Controls::new(&app);
    ui.invoke("Collection:menu · ＋");
    ui.invoke("Collection:create · New collection");
    ui.assert_collection_page();
    ui.focus("Collection name");
    app.type_text(name);
    ui.focus("Collection folder");
    app.type_text(folder.to_str().unwrap());
    ui.invoke("Collection:submit · Create");
    ui.find("Collection opened");

    let manifest = read_yaml(&folder.join("collection.yaml")).unwrap();
    assert_eq!(manifest["name"], name);
    let order = manifest["order"].as_array().unwrap();
    assert_eq!(order.len(), 1);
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

    ui.invoke("Tab · Script");
    ui.focus("Test script");
    app.type_text(script);
    wait_for("test script in request YAML", || {
        (read_yaml(&request_path)?["tests"] == script).then_some(())
    });
    ui.find("Changes saved");
    drop(ui);
    app.exit();

    let reopened = Session::open(root.path());
    let ui = Controls::new(&reopened);
    ui.invoke("Collection:menu · ＋");
    ui.find("Collection:select · Linked requests");
    ui.invoke("Collection:menu · ＋");
    assert_linked();
    ui.invoke("Tab · Script");
    ui.focus("Test script");
    reopened.type_text(" /* restored */");
    wait_for("restored and edited test script in request YAML", || {
        let saved = read_yaml(&request_path)?;
        let source = saved["tests"].as_str()?;
        (source.contains(script) && source.contains("/* restored */")).then_some(())
    });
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
    ui.find("Unsaved changes. Save or close again to discard.");
    drop(ui);
    app.exit();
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
    ui.invoke("Collection:menu · ＋");
    ui.invoke("Collection:reload · Reload from disk");
    ui.find_prefix("Click Reload from disk again");
    ui.find("Cancel");
    ui.find("Select · GET  Competing external edit");
    ui.invoke("Collection:reload · Reload from disk");
    ui.find("SelectTab · Reviewed version");
    ui.find("Changes saved");
    assert_eq!(read_yaml(&path).unwrap(), external);
    drop(ui);
    reopened.exit();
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
    ui.invoke("Tab · Network");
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
    app.command(0, 2);
    ui.find("Saved locally");
    let state = saved_fixture(root.path()).unwrap();
    let history = &state["history"][0];
    assert_eq!(history["response"]["status"], "Error");
    assert_eq!(history["response"]["body"], "Request timed out");
    assert!(!history.to_string().contains("code=fixture"));
    assert!(!history.to_string().contains("partial-result"));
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
    for panel in ["Auth", "Environment", "Network", "Signing"] {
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
    assert!(unsafe { ui.find("Tab · Auth").CurrentIsEnabled().unwrap().as_bool() });
    assert!(unsafe { field.CurrentHasKeyboardFocus().unwrap().as_bool() });
    app.command(0, 2);
    ui.find("Saved locally");
    let saved = saved_fixture(root.path()).unwrap();
    assert_ne!(saved["requests"][0]["url"], url);
    assert_eq!(saved["requests"][0]["body"], "query Lookup { lookup }");
    assert!(saved["history"].as_array().unwrap().is_empty());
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
    ui.invoke("Tab · Environment");
    ui.invoke("Pick tag · URL tags");
    ui.invoke("Choose tag · region · Global");
    ui.focus("Private environment");
    app.type_text("region=temporary_fixture");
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
    wait_for("shutdown after cancellation", || unsafe {
        if WaitForSingleObject(app.process.hProcess, 200) == WAIT_OBJECT_0 {
            return Some(());
        }
        // The first close can destroy the HWND while the process is still shutting down.
        if let Err(error) = PostMessageW(Some(app.window), WM_CLOSE, WPARAM(0), LPARAM(0)) {
            assert_eq!(
                error.code(),
                windows::Win32::Foundation::ERROR_INVALID_WINDOW_HANDLE.to_hresult()
            );
            assert_eq!(
                WaitForSingleObject(app.process.hProcess, 15000),
                WAIT_OBJECT_0
            );
            return Some(());
        }
        None
    });
    let mut code = 1;
    unsafe { GetExitCodeProcess(app.process.hProcess, &mut code).unwrap() }
    assert_eq!(code, 0);
    drop(app);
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

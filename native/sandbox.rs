#[cfg(windows)]
pub(crate) use windows_container::Sandbox;

#[cfg(windows)]
mod windows_container {
    use std::{
        fs,
        path::{Path, PathBuf},
    };
    use windows::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, HANDLE, HLOCAL, LocalFree},
            Security::{
                ACE_FLAGS, ACL,
                Authorization::{
                    BuildTrusteeWithSidW, ConvertSidToStringSidW,
                    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
                    EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, GetSecurityInfo,
                    SE_FILE_OBJECT, SE_REGISTRY_KEY, SET_ACCESS, SetEntriesInAclW,
                    SetNamedSecurityInfoW, SetSecurityInfo,
                },
                CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, FreeSid,
                GetSecurityDescriptorSacl, ImpersonateLoggedOnUser,
                Isolation::{
                    CreateAppContainerProfile, DeleteAppContainerProfile,
                    GetAppContainerFolderPath, GetAppContainerRegistryLocation,
                },
                LABEL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE, PSECURITY_DESCRIPTOR, PSID,
                RevertToSelf, SECURITY_CAPABILITIES,
            },
            Storage::FileSystem::{
                FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, READ_CONTROL, WRITE_DAC,
            },
            System::{
                Com::CoTaskMemFree,
                Registry::{
                    HKEY, KEY_READ, REG_LINK, REG_OPTION_OPEN_LINK, REG_SAM_FLAGS, REG_VALUE_TYPE,
                    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
                },
            },
        },
        core::{PCWSTR, PWSTR, w},
    };

    pub(crate) struct Sandbox {
        name: Vec<u16>,
        pub(crate) capabilities: SECURITY_CAPABILITIES,
        pub(crate) directory: PathBuf,
        pub(crate) executable: PathBuf,
    }
    struct RegistryKey(HKEY);
    impl Drop for RegistryKey {
        fn drop(&mut self) {
            unsafe {
                if let Err(error) = RegCloseKey(self.0).ok() {
                    eprintln!("sandbox_registry_close: {error}");
                }
            }
        }
    }

    impl Sandbox {
        pub(crate) fn new(source: &Path, begin_cleanup: &dyn Fn()) -> Result<Self, String> {
            super::reject_link(source).map_err(|_| "sandbox_executable")?;
            if !fs::metadata(source).is_ok_and(|info| info.is_file()) {
                return Err("sandbox_executable".into());
            }
            let name: Vec<u16> = format!("Insomnium.Runner.{}", uuid::Uuid::new_v4())
                .encode_utf16()
                .chain(Some(0))
                .collect();
            unsafe {
                let sid = CreateAppContainerProfile(
                    PCWSTR(name.as_ptr()),
                    PCWSTR(name.as_ptr()),
                    PCWSTR(name.as_ptr()),
                    None,
                )
                .map_err(|error| format!("sandbox_profile: {error}"))?;
                let mut container = Self {
                    name,
                    capabilities: SECURITY_CAPABILITIES {
                        AppContainerSid: sid,
                        ..Default::default()
                    },
                    directory: PathBuf::new(),
                    executable: PathBuf::new(),
                };
                let setup: Result<(), String> = (|| {
                    let mut text = PWSTR::null();
                    ConvertSidToStringSidW(sid, &mut text)
                        .map_err(|error| format!("sandbox_sid: {error}"))?;
                    let directory = GetAppContainerFolderPath(PCWSTR(text.0));
                    let _ = LocalFree(Some(HLOCAL(text.0.cast())));
                    let directory =
                        directory.map_err(|error| format!("sandbox_directory: {error}"))?;
                    let path = directory.to_string();
                    CoTaskMemFree(Some(directory.0.cast()));
                    container.directory = PathBuf::from(path.map_err(|_| "sandbox_directory")?);
                    super::reject_link(&container.directory).map_err(|_| "sandbox_directory")?;
                    container.executable = container.directory.join("runtime.exe");
                    fs::copy(source, &container.executable)
                        .map_err(|error| format!("sandbox_copy: {error}"))?;
                    Ok(())
                })();
                setup.inspect_err(|_| begin_cleanup())?;
                Ok(container)
            }
        }

        pub(crate) fn seal(&self, check: &dyn Fn() -> Result<(), String>) -> Result<(), String> {
            use std::os::windows::ffi::OsStrExt;
            use windows::{Win32::Security::ACL, core::BOOL};
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            let mut owner_rights = PSID::default();
            unsafe {
                ConvertStringSidToSidW(w!("S-1-3-4"), &mut owner_rights)
                    .map_err(|error| error.to_string())?;
                let converted = ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    w!("S:(ML;OICI;NW;;;LW)"),
                    1,
                    &mut descriptor,
                    None,
                );
                if let Err(error) = converted {
                    let _ = LocalFree(Some(HLOCAL(owner_rights.0)));
                    return Err(format!("sandbox_label: {error}"));
                }
                let result: Result<(), String> = (|| {
                    let (mut present, mut defaulted) = (BOOL(0), BOOL(0));
                    let mut acl = std::ptr::null_mut::<ACL>();
                    GetSecurityDescriptorSacl(descriptor, &mut present, &mut acl, &mut defaulted)
                        .map_err(|error| error.to_string())?;
                    if !present.as_bool() || acl.is_null() {
                        return Err("sandbox_label_missing".into());
                    }
                    let root = self.directory.parent().ok_or("sandbox_profile_root")?;
                    let name = String::from_utf16(&self.name[..self.name.len() - 1])
                        .map_err(|_| "sandbox_profile_name")?;
                    if self.directory.file_name().and_then(|v| v.to_str()) != Some("AC")
                        || !root
                            .file_name()
                            .and_then(|v| v.to_str())
                            .is_some_and(|v| v.eq_ignore_ascii_case(&name))
                    {
                        return Err("sandbox_profile_root_identity".into());
                    }
                    let mut pending = vec![root.to_path_buf()];
                    let mut count = 0;
                    while let Some(path) = pending.pop() {
                        check()?;
                        count += 1;
                        if count > 4096 {
                            return Err("sandbox_storage_limit".into());
                        }
                        super::reject_link(&path)?;
                        let metadata =
                            fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
                        if metadata.is_dir() {
                            for item in fs::read_dir(&path).map_err(|error| error.to_string())? {
                                pending.push(item.map_err(|error| error.to_string())?.path());
                            }
                        } else if !metadata.is_file() {
                            return Err("sandbox_storage_type".into());
                        }
                        let name: Vec<u16> =
                            path.as_os_str().encode_wide().chain(Some(0)).collect();
                        SetNamedSecurityInfoW(
                            PCWSTR(name.as_ptr()),
                            SE_FILE_OBJECT,
                            LABEL_SECURITY_INFORMATION,
                            None,
                            None,
                            None,
                            Some(acl),
                        )
                        .ok()
                        .map_err(|error| format!("sandbox_storage_label: {error}"))?;
                        let mut old_descriptor = PSECURITY_DESCRIPTOR::default();
                        let mut old_acl = std::ptr::null_mut::<ACL>();
                        GetNamedSecurityInfoW(
                            PCWSTR(name.as_ptr()),
                            SE_FILE_OBJECT,
                            DACL_SECURITY_INFORMATION,
                            None,
                            None,
                            Some(&mut old_acl),
                            None,
                            &mut old_descriptor,
                        )
                        .ok()
                        .map_err(|error| error.to_string())?;
                        let mut new_acl = std::ptr::null_mut::<ACL>();
                        let protected: Result<(), String> = (|| {
                            new_acl = self.read_only_acl(
                                old_acl,
                                owner_rights,
                                (FILE_GENERIC_READ | FILE_GENERIC_EXECUTE).0,
                                CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE,
                            )?;
                            SetNamedSecurityInfoW(
                                PCWSTR(name.as_ptr()),
                                SE_FILE_OBJECT,
                                DACL_SECURITY_INFORMATION,
                                None,
                                None,
                                Some(new_acl),
                                None,
                            )
                            .ok()
                            .map_err(|error| format!("sandbox_storage_dacl: {error}"))
                        })();
                        if !new_acl.is_null() {
                            let _ = LocalFree(Some(HLOCAL(new_acl.cast())));
                        }
                        let _ = LocalFree(Some(HLOCAL(old_descriptor.0)));
                        protected?;
                    }
                    Ok(())
                })();
                let _ = LocalFree(Some(HLOCAL(descriptor.0)));
                let _ = LocalFree(Some(HLOCAL(owner_rights.0)));
                result?;
            }
            Ok(())
        }

        unsafe fn read_only_acl(
            &self,
            old: *const ACL,
            owner: PSID,
            access: u32,
            inherit: ACE_FLAGS,
        ) -> Result<*mut ACL, String> {
            if old.is_null() {
                return Err("sandbox_storage_dacl_missing".into());
            }
            let mut entries = [EXPLICIT_ACCESS_W::default(); 2];
            entries[0].grfAccessPermissions = access;
            entries[0].grfAccessMode = SET_ACCESS;
            entries[1].grfAccessPermissions = READ_CONTROL.0;
            entries[1].grfAccessMode = GRANT_ACCESS;
            for entry in &mut entries {
                entry.grfInheritance = inherit;
            }
            let mut acl = std::ptr::null_mut();
            unsafe {
                BuildTrusteeWithSidW(
                    &mut entries[0].Trustee,
                    Some(self.capabilities.AppContainerSid),
                );
                // OWNER RIGHTS suppresses implicit owner WRITE_DAC without removing broker grants.
                BuildTrusteeWithSidW(&mut entries[1].Trustee, Some(owner));
                SetEntriesInAclW(Some(&entries), Some(old), &mut acl)
                    .ok()
                    .map_err(|error| error.to_string())?;
            }
            Ok(acl)
        }

        pub(crate) fn seal_registry(&self, token: HANDLE) -> Result<(), String> {
            let raw = token.0 as usize;
            // Thread exit contains impersonation even if RevertToSelf fails.
            let key = std::thread::Builder::new()
                .name("plugin-registry".into())
                .spawn(move || unsafe {
                    ImpersonateLoggedOnUser(HANDLE(raw as *mut _))
                        .map_err(|error| format!("sandbox_registry_impersonation: {error}"))?;
                    let opened = GetAppContainerRegistryLocation(KEY_READ.0 | WRITE_DAC.0);
                    let reverted = RevertToSelf();
                    if let Err(error) = reverted {
                        if let Ok(key) = opened {
                            let _ = RegCloseKey(key);
                        }
                        return Err(format!("sandbox_registry_revert: {error}"));
                    }
                    opened
                        .map(|key| key.0 as usize)
                        .map_err(|error| format!("sandbox_registry_open: {error}"))
                })
                .map_err(|error| error.to_string())?
                .join()
                .map_err(|_| "Sandbox registry worker failed")??;
            let mut pending = vec![RegistryKey(HKEY(key as *mut _))];
            let mut count = 0;
            unsafe {
                let mut owner = PSID::default();
                let result: Result<(), String> = (|| {
                    ConvertStringSidToSidW(w!("S-1-3-4"), &mut owner)
                        .map_err(|error| error.to_string())?;
                    while let Some(key) = pending.pop() {
                        count += 1;
                        if count > 4096 {
                            return Err("sandbox_registry_limit".into());
                        }
                        let mut kind = REG_VALUE_TYPE(0);
                        let mut bytes = 0;
                        let queried = RegQueryValueExW(
                            key.0,
                            w!("SymbolicLinkValue"),
                            None,
                            Some(&mut kind),
                            None,
                            Some(&mut bytes),
                        );
                        if queried != ERROR_FILE_NOT_FOUND {
                            queried.ok().map_err(|error| error.to_string())?;
                            if kind == REG_LINK {
                                return Err("sandbox_registry_link".into());
                            }
                        }
                        let mut index = 0;
                        loop {
                            let mut name = [0u16; 256];
                            let mut length = name.len() as u32;
                            let enumerated = RegEnumKeyExW(
                                key.0,
                                index,
                                Some(PWSTR(name.as_mut_ptr())),
                                &mut length,
                                None,
                                None,
                                None,
                                None,
                            );
                            if enumerated == ERROR_NO_MORE_ITEMS {
                                break;
                            }
                            enumerated.ok().map_err(|error| error.to_string())?;
                            if length == 0
                                || length >= name.len() as u32
                                || pending.len() + count >= 4096
                            {
                                return Err("sandbox_registry_name_or_limit".into());
                            }
                            let mut child = HKEY::default();
                            RegOpenKeyExW(
                                key.0,
                                PCWSTR(name.as_ptr()),
                                Some(REG_OPTION_OPEN_LINK.0),
                                REG_SAM_FLAGS(KEY_READ.0 | WRITE_DAC.0),
                                &mut child,
                            )
                            .ok()
                            .map_err(|error| error.to_string())?;
                            pending.push(RegistryKey(child));
                            index += 1;
                        }
                        let mut descriptor = PSECURITY_DESCRIPTOR::default();
                        let mut old = std::ptr::null_mut::<ACL>();
                        let mut acl = std::ptr::null_mut::<ACL>();
                        let protected: Result<(), String> = (|| {
                            GetSecurityInfo(
                                HANDLE(key.0.0),
                                SE_REGISTRY_KEY,
                                DACL_SECURITY_INFORMATION,
                                None,
                                None,
                                Some(&mut old),
                                None,
                                Some(&mut descriptor),
                            )
                            .ok()
                            .map_err(|error| error.to_string())?;
                            acl =
                                self.read_only_acl(old, owner, KEY_READ.0, CONTAINER_INHERIT_ACE)?;
                            SetSecurityInfo(
                                HANDLE(key.0.0),
                                SE_REGISTRY_KEY,
                                DACL_SECURITY_INFORMATION,
                                None,
                                None,
                                Some(acl),
                                None,
                            )
                            .ok()
                            .map_err(|error| format!("sandbox_registry_dacl: {error}"))
                        })();
                        if !descriptor.0.is_null() {
                            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
                        }
                        if !acl.is_null() {
                            let _ = LocalFree(Some(HLOCAL(acl.cast())));
                        }
                        protected?;
                    }
                    Ok(())
                })();
                if !owner.0.is_null() {
                    let _ = LocalFree(Some(HLOCAL(owner.0)));
                }
                result
            }
        }

        pub(crate) fn remove(&mut self) -> Result<(), String> {
            if self.name.is_empty() {
                return Ok(());
            }
            unsafe {
                DeleteAppContainerProfile(PCWSTR(self.name.as_ptr()))
                    .map_err(|error| format!("sandbox_cleanup: {error}"))?;
            }
            self.name.clear();
            Ok(())
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            if let Err(error) = self.remove() {
                eprintln!("{error}");
            }
            unsafe {
                FreeSid(self.capabilities.AppContainerSid);
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::{
        fs::File,
        mem::{size_of, zeroed},
        os::windows::{ffi::OsStrExt, io::FromRawHandle},
        path::Path,
    };
    use windows::{
        Win32::{
            Foundation::*,
            Security::SECURITY_ATTRIBUTES,
            System::{JobObjects::*, Pipes::CreatePipe, Threading::*},
        },
        core::{PCWSTR, PWSTR},
    };
    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    struct Attributes<'a> {
        _storage: Vec<usize>,
        // Windows retains attribute pointers until DeleteProcThreadAttributeList.
        _handles: &'a [HANDLE],
        _sandbox: &'a super::Sandbox,
        list: LPPROC_THREAD_ATTRIBUTE_LIST,
    }
    impl<'a> Attributes<'a> {
        fn new(handles: &'a [HANDLE], sandbox: &'a super::Sandbox) -> Result<Self, String> {
            unsafe {
                let mut bytes = 0;
                let _ = InitializeProcThreadAttributeList(None, 2, None, &mut bytes);
                if bytes == 0 {
                    return Err("process".into());
                }
                let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
                let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
                InitializeProcThreadAttributeList(Some(list), 2, None, &mut bytes)
                    .map_err(|_| "process")?;
                let result = Self {
                    _storage: storage,
                    _handles: handles,
                    _sandbox: sandbox,
                    list,
                };
                UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    Some(handles.as_ptr().cast()),
                    std::mem::size_of_val(handles),
                    None,
                    None,
                )
                .map_err(|_| "process")?;
                UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                    Some(
                        (&sandbox.capabilities
                            as *const windows::Win32::Security::SECURITY_CAPABILITIES)
                            .cast(),
                    ),
                    size_of::<windows::Win32::Security::SECURITY_CAPABILITIES>(),
                    None,
                    None,
                )
                .map_err(|_| "sandbox_attributes")?;
                Ok(result)
            }
        }
    }
    impl Drop for Attributes<'_> {
        fn drop(&mut self) {
            unsafe {
                DeleteProcThreadAttributeList(self.list);
            }
        }
    }
    fn pipe() -> Result<(Handle, Handle), String> {
        unsafe {
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: std::ptr::null_mut(),
                bInheritHandle: true.into(),
            };
            let mut read = HANDLE::default();
            let mut write = HANDLE::default();
            CreatePipe(&mut read, &mut write, Some(&attributes), 0).map_err(|_| "process")?;
            Ok((Handle(read), Handle(write)))
        }
    }
    fn file(handle: Handle) -> File {
        let raw = handle.0.0;
        std::mem::forget(handle);
        unsafe { File::from_raw_handle(raw) }
    }
    pub(crate) struct Process {
        root: Handle,
        job: Handle,
        pipes: Option<(File, File, File)>,
        reaped: bool,
        terminating: bool,
        members: Vec<Member>,
    }
    struct Member {
        handle: Handle,
        pid: u32,
        created: u64,
    }
    #[repr(C)]
    struct ProcessIds {
        assigned: u32,
        listed: u32,
        // Limit-rejected associations can temporarily exceed the active limit.
        ids: [usize; 16],
    }
    impl Process {
        pub(crate) fn spawn_runner(
            path: &Path,
            check: &dyn Fn() -> Result<(), String>,
            sandbox: &super::Sandbox,
            begin_cleanup: &dyn Fn(),
        ) -> Result<Self, String> {
            unsafe {
                let job = Handle(CreateJobObjectW(None, PCWSTR::null()).map_err(|_| "process")?);
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                    | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                    | JOB_OBJECT_LIMIT_PROCESS_MEMORY
                    | JOB_OBJECT_LIMIT_JOB_MEMORY
                    | JOB_OBJECT_LIMIT_JOB_TIME;
                limits.BasicLimitInformation.PerJobUserTimeLimit = 50_000_000;
                limits.BasicLimitInformation.ActiveProcessLimit = 1;
                limits.JobMemoryLimit = 128 * 1024 * 1024;
                // Reserve room for job charges outside the worker's private commit.
                limits.ProcessMemoryLimit = limits.JobMemoryLimit - 2 * 1024 * 1024;
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
                .map_err(|_| "process")?;
                let (child_in, parent_in) = pipe()?;
                let (parent_out, child_out) = pipe()?;
                let (parent_err, child_err) = pipe()?;
                for handle in [&parent_in, &parent_out, &parent_err] {
                    SetHandleInformation(handle.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
                        .map_err(|_| "process")?;
                }
                let inherited = [child_in.0, child_out.0, child_err.0];
                let attributes = Attributes::new(&inherited, sandbox)?;
                let mut startup: STARTUPINFOEXW = zeroed();
                startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
                startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                startup.StartupInfo.hStdInput = child_in.0;
                startup.StartupInfo.hStdOutput = child_out.0;
                startup.StartupInfo.hStdError = child_err.0;
                startup.lpAttributeList = attributes.list;
                let application: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
                let mut command: Vec<u16> =
                    format!("\"{}\" run --no-env-file runner.js", path.display())
                        .encode_utf16()
                        .chain(Some(0))
                        .collect();
                let cwd: Vec<u16> = path
                    .parent()
                    .ok_or("process")?
                    .as_os_str()
                    .encode_wide()
                    .chain(Some(0))
                    .collect();
                // Keep Windows runtime paths while excluding user runtime options and secrets.
                let mut environment = Vec::<u16>::new();
                let mut variables = std::env::vars_os()
                    .filter(|(key, _)| {
                        [
                            "SystemRoot",
                            "WINDIR",
                            "USERPROFILE",
                            "LOCALAPPDATA",
                            "APPDATA",
                            "ALLUSERSPROFILE",
                            "PROGRAMDATA",
                            "TEMP",
                            "TMP",
                        ]
                        .iter()
                        .any(|allowed| key.to_string_lossy().eq_ignore_ascii_case(allowed))
                    })
                    .collect::<Vec<_>>();
                // Keep Bun's I/O pool and allocator within the job's memory budget.
                variables.push(("UV_THREADPOOL_SIZE".into(), "2".into()));
                variables.push(("MIMALLOC_PAGE_COMMIT_ON_DEMAND".into(), "1".into()));
                variables.push(("MIMALLOC_PURGE_DELAY".into(), "0".into()));
                variables.sort_by_key(|a| a.0.to_ascii_lowercase());
                for (key, value) in variables {
                    environment.extend(key.encode_wide());
                    environment.push(b'=' as u16);
                    environment.extend(value.encode_wide());
                    environment.push(0);
                }
                environment.push(0);
                check()?;
                let mut info: PROCESS_INFORMATION = zeroed();
                CreateProcessW(
                    PCWSTR(application.as_ptr()),
                    Some(PWSTR(command.as_mut_ptr())),
                    None,
                    None,
                    true,
                    CREATE_SUSPENDED
                        | CREATE_NO_WINDOW
                        | EXTENDED_STARTUPINFO_PRESENT
                        | CREATE_UNICODE_ENVIRONMENT,
                    Some(environment.as_ptr().cast()),
                    PCWSTR(cwd.as_ptr()),
                    &startup.StartupInfo,
                    &mut info,
                )
                .map_err(|error| format!("sandbox_create_process: {error}"))?;
                let root = Handle(info.hProcess);
                let thread = Handle(info.hThread);
                if AssignProcessToJobObject(job.0, root.0).is_err() {
                    begin_cleanup();
                    // The unassigned child is still suspended and must never be resumed.
                    while WaitForSingleObject(root.0, 0) != WAIT_OBJECT_0 {
                        let _ = TerminateProcess(root.0, 1);
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    return Err("process".into());
                }
                let process = Self {
                    root,
                    job,
                    pipes: Some((file(parent_in), file(parent_out), file(parent_err))),
                    reaped: false,
                    terminating: false,
                    members: Vec::new(),
                };
                let setup: Result<(), String> = (|| {
                    // No child code can execute before successful job assignment.
                    if !process.is_app_container()? {
                        return Err("Runner did not start in an AppContainer".into());
                    }
                    process.restrict_writes(sandbox)?;
                    sandbox.seal(check)?;
                    check()?;
                    if ResumeThread(thread.0) == u32::MAX {
                        return Err("Could not resume the sandboxed runner".into());
                    }
                    Ok(())
                })();
                setup.inspect_err(|_| begin_cleanup())?;
                drop((child_in, child_out, child_err));
                Ok(process)
            }
        }
        fn restrict_writes(&self, sandbox: &super::Sandbox) -> Result<(), String> {
            use windows::Win32::Security::{
                CreateWellKnownSid, EqualSid, GetTokenInformation, PSID, SetTokenInformation,
                TOKEN_ADJUST_DEFAULT, TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL,
                TOKEN_MANDATORY_POLICY, TOKEN_MANDATORY_POLICY_NO_WRITE_UP, TOKEN_QUERY,
                TokenIntegrityLevel, TokenMandatoryPolicy, WinUntrustedLabelSid,
            };
            #[repr(C)]
            struct Integrity {
                label: TOKEN_MANDATORY_LABEL,
                sid: [u32; 17],
            }
            unsafe {
                let mut token = HANDLE::default();
                OpenProcessToken(
                    self.root.0,
                    TOKEN_QUERY | TOKEN_ADJUST_DEFAULT | TOKEN_DUPLICATE,
                    &mut token,
                )
                .map_err(|error| format!("sandbox_token: {error}"))?;
                let token = Handle(token);
                sandbox.seal_registry(token.0)?;
                let mut expected: Integrity = zeroed();
                let mut sid_bytes = std::mem::size_of_val(&expected.sid) as u32;
                let sid = PSID(expected.sid.as_mut_ptr().cast());
                CreateWellKnownSid(WinUntrustedLabelSid, None, Some(sid), &mut sid_bytes)
                    .map_err(|error| format!("sandbox_integrity_sid: {error}"))?;
                expected.label.Label.Sid = sid;
                const SE_GROUP_INTEGRITY: u32 = 0x20;
                expected.label.Label.Attributes = SE_GROUP_INTEGRITY;
                SetTokenInformation(
                    token.0,
                    TokenIntegrityLevel,
                    (&expected as *const Integrity).cast(),
                    size_of::<TOKEN_MANDATORY_LABEL>() as u32 + sid_bytes,
                )
                .map_err(|error| format!("sandbox_integrity: {error}"))?;
                let mut actual: Integrity = zeroed();
                let mut returned = 0;
                GetTokenInformation(
                    token.0,
                    TokenIntegrityLevel,
                    Some((&mut actual as *mut Integrity).cast()),
                    size_of::<Integrity>() as u32,
                    &mut returned,
                )
                .map_err(|error| format!("sandbox_integrity_query: {error}"))?;
                if returned < size_of::<TOKEN_MANDATORY_LABEL>() as u32
                    || returned > size_of::<Integrity>() as u32
                    || actual.label.Label.Sid.0.is_null()
                    || EqualSid(actual.label.Label.Sid, sid).is_err()
                {
                    return Err("sandbox_integrity_mismatch".into());
                }
                let mut policy = TOKEN_MANDATORY_POLICY::default();
                GetTokenInformation(
                    token.0,
                    TokenMandatoryPolicy,
                    Some((&mut policy as *mut TOKEN_MANDATORY_POLICY).cast()),
                    size_of::<TOKEN_MANDATORY_POLICY>() as u32,
                    &mut returned,
                )
                .map_err(|error| format!("sandbox_integrity_policy: {error}"))?;
                if returned != size_of::<TOKEN_MANDATORY_POLICY>() as u32
                    || policy.Policy.0 & TOKEN_MANDATORY_POLICY_NO_WRITE_UP.0 == 0
                {
                    return Err("sandbox_write_up_policy_missing".into());
                }
                Ok(())
            }
        }
        fn is_app_container(&self) -> Result<bool, String> {
            use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenIsAppContainer};
            unsafe {
                let mut token = HANDLE::default();
                OpenProcessToken(self.root.0, TOKEN_QUERY, &mut token)
                    .map_err(|error| error.to_string())?;
                let token = Handle(token);
                let mut value = 0u32;
                let mut returned = 0;
                GetTokenInformation(
                    token.0,
                    TokenIsAppContainer,
                    Some((&mut value as *mut u32).cast()),
                    size_of::<u32>() as u32,
                    &mut returned,
                )
                .map_err(|error| error.to_string())?;
                if returned != size_of::<u32>() as u32 {
                    return Err("sandbox_token".into());
                }
                Ok(value == 1)
            }
        }
        pub(crate) fn take_pipes(&mut self) -> (File, File, File) {
            self.pipes.take().expect("owned pipe transfer")
        }
        pub(crate) fn cpu_time(&self) -> Result<std::time::Duration, String> {
            unsafe {
                let (mut created, mut exited, mut kernel, mut user) = (
                    FILETIME::default(),
                    FILETIME::default(),
                    FILETIME::default(),
                    FILETIME::default(),
                );
                GetProcessTimes(
                    self.root.0,
                    &mut created,
                    &mut exited,
                    &mut kernel,
                    &mut user,
                )
                .map_err(|error| error.to_string())?;
                let ticks = |value: FILETIME| {
                    ((value.dwHighDateTime as u64) << 32) | value.dwLowDateTime as u64
                };
                Ok(std::time::Duration::from_nanos(
                    ticks(kernel)
                        .saturating_add(ticks(user))
                        .saturating_mul(100),
                ))
            }
        }
        pub(crate) fn exited(&mut self) -> Result<Option<u32>, String> {
            self.capture_members()?;
            unsafe {
                match WaitForSingleObject(self.root.0, 0) {
                    WAIT_TIMEOUT => Ok(None),
                    WAIT_OBJECT_0 => {
                        let mut code = 0;
                        GetExitCodeProcess(self.root.0, &mut code).map_err(|_| "process")?;
                        Ok(Some(code))
                    }
                    _ => Err("process".into()),
                }
            }
        }
        pub(crate) fn kill_and_reap(&mut self) -> Result<(), String> {
            let mut first_error = None;
            while !self.reaped {
                if let Err(error) = self.poll_reap() {
                    first_error.get_or_insert(error);
                }
                if !self.reaped {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            first_error.map_or(Ok(()), Err)
        }

        fn poll_reap(&mut self) -> Result<(), String> {
            fn signaled(handle: &Handle) -> Result<bool, String> {
                match unsafe { WaitForSingleObject(handle.0, 0) } {
                    WAIT_OBJECT_0 => Ok(true),
                    WAIT_TIMEOUT => Ok(false),
                    _ => Err("Could not wait for a sandboxed process".into()),
                }
            }

            unsafe {
                // Accounting can reach zero before a descendant process object
                // is signaled. Keep verified objects, never reopen a PID later.
                let captured = self.capture_members();
                let termination = if self.terminating {
                    Ok(())
                } else {
                    TerminateJobObject(self.job.0, 1)
                        .map(|()| self.terminating = true)
                        .map_err(|error| format!("Could not terminate the runner job: {error}"))
                };
                let attempted = termination.and(captured);
                if !signaled(&self.root)? {
                    return attempted;
                }
                let mut accounting: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = zeroed();
                QueryInformationJobObject(
                    Some(self.job.0),
                    JobObjectBasicAccountingInformation,
                    (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    None,
                )
                .map_err(|error| format!("Could not read runner job accounting: {error}"))?;
                if accounting.ActiveProcesses != 0 {
                    return attempted;
                }
                for member in &self.members {
                    if !signaled(&member.handle)? {
                        return attempted;
                    }
                }
                self.members.clear();
                self.reaped = true;
                #[cfg(test)]
                {
                    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
                    QueryInformationJobObject(
                        Some(self.job.0),
                        JobObjectExtendedLimitInformation,
                        (&mut limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                        size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                        None,
                    )
                    .map_err(|error| format!("Could not measure runner memory: {error}"))?;
                    assert!(
                        limits
                            .BasicLimitInformation
                            .LimitFlags
                            .contains(JOB_OBJECT_LIMIT_JOB_MEMORY)
                    );
                    assert_eq!(limits.JobMemoryLimit, 128 * 1024 * 1024);
                    assert!(
                        limits
                            .BasicLimitInformation
                            .LimitFlags
                            .contains(JOB_OBJECT_LIMIT_PROCESS_MEMORY)
                    );
                    assert!(limits.PeakProcessMemoryUsed <= limits.ProcessMemoryLimit);
                    super::PEAK_JOB_MEMORY.fetch_max(
                        limits.PeakJobMemoryUsed,
                        std::sync::atomic::Ordering::Relaxed,
                    );
                }
                attempted
            }
        }
        fn capture_members(&mut self) -> Result<(), String> {
            unsafe {
                self.members
                    .retain(|member| WaitForSingleObject(member.handle.0, 0) != WAIT_OBJECT_0);
                let mut ids = ProcessIds {
                    assigned: 0,
                    listed: 0,
                    ids: [0; 16],
                };
                QueryInformationJobObject(
                    Some(self.job.0),
                    JobObjectBasicProcessIdList,
                    (&mut ids as *mut ProcessIds).cast(),
                    size_of::<ProcessIds>() as u32,
                    None,
                )
                .map_err(|_| "process")?;
                if ids.assigned > 16 || ids.listed > 16 {
                    return Err("process".into());
                }
                for pid in &ids.ids[..ids.listed as usize] {
                    let pid = u32::try_from(*pid).map_err(|_| "process")?;
                    if pid == GetProcessId(self.root.0) {
                        continue;
                    }
                    let opened = OpenProcess(
                        PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                        false,
                        pid,
                    );
                    let handle = match opened {
                        Ok(handle) => Handle(handle),
                        Err(error)
                            if error.code()
                                == windows::core::HRESULT::from_win32(
                                    ERROR_INVALID_PARAMETER.0,
                                ) =>
                        {
                            continue;
                        }
                        Err(_) => return Err("process".into()),
                    };
                    let mut member = windows::core::BOOL(0);
                    IsProcessInJob(handle.0, Some(self.job.0), &mut member)
                        .map_err(|_| "process")?;
                    if !member.as_bool() {
                        continue;
                    }
                    let (mut created, mut exited, mut kernel, mut user) = (
                        FILETIME::default(),
                        FILETIME::default(),
                        FILETIME::default(),
                        FILETIME::default(),
                    );
                    GetProcessTimes(handle.0, &mut created, &mut exited, &mut kernel, &mut user)
                        .map_err(|_| "process")?;
                    let created = (u64::from(created.dwHighDateTime) << 32)
                        | u64::from(created.dwLowDateTime);
                    if self
                        .members
                        .iter()
                        .any(|entry| entry.pid == pid && entry.created == created)
                    {
                        continue;
                    }
                    if WaitForSingleObject(handle.0, 0) == WAIT_OBJECT_0 {
                        continue;
                    }
                    // Retain up to sixteen observed objects (including briefly
                    // terminating/refused associations), without changing the
                    // one-active-process limit. On overflow fail this run;
                    // unobserved fleeting births remain an explicit open gate.
                    if self.members.len() >= 16 {
                        return Err("process".into());
                    }
                    self.members.push(Member {
                        handle,
                        pid,
                        created,
                    });
                }
                Ok(())
            }
        }
    }
    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.kill_and_reap();
        }
    }
}

#[cfg(windows)]
use platform::Process;

#[cfg(test)]
pub(crate) static PEAK_JOB_MEMORY: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(windows)]
fn reject_link(path: &std::path::Path) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    for component in path.ancestors() {
        let metadata = std::fs::symlink_metadata(component)
            .map_err(|error| format!("Could not inspect sandbox path: {error}"))?;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err("Sandbox paths cannot contain Windows reparse points".into());
        }
    }
    Ok(())
}

#[cfg(windows)]
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(windows)]
const MAX_ACTIVE_RUNNERS: usize = 4;

#[cfg(windows)]
static ACTIVE_RUNNERS: Mutex<Vec<Option<String>>> = Mutex::new(Vec::new());

#[cfg(windows)]
pub(crate) fn busy() -> bool {
    ACTIVE_RUNNERS
        .lock()
        .map_or(true, |owners| !owners.is_empty())
}

#[cfg(windows)]
struct RunnerAdmission {
    owner: Option<String>,
}

#[cfg(windows)]
impl RunnerAdmission {
    fn acquire(input: &serde_json::Value) -> Result<Self, String> {
        let owner = match input.get("activeRequestId") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(id))
                if !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_whitespace) =>
            {
                if id.chars().any(char::is_control) {
                    return Err("Invalid sandboxed runner owner".into());
                }
                Some(uuid::Uuid::parse_str(id).map_or_else(|_| id.clone(), |uuid| uuid.to_string()))
            }
            Some(_) => return Err("Invalid sandboxed runner owner".into()),
        };
        let mut owners = ACTIVE_RUNNERS
            .lock()
            .map_err(|_| "Runner admission is unavailable")?;
        if owners.contains(&owner) {
            return Err(
                "A sandboxed runner for this request is already active or still cleaning up".into(),
            );
        }
        if owners.len() >= MAX_ACTIVE_RUNNERS {
            return Err("Four sandboxed runners are active or still cleaning up".into());
        }
        owners.push(owner.clone());
        Ok(Self { owner })
    }
}

#[cfg(windows)]
impl Drop for RunnerAdmission {
    fn drop(&mut self) {
        let mut owners = ACTIVE_RUNNERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = owners.iter().position(|owner| *owner == self.owner) {
            owners.swap_remove(index);
        }
    }
}

#[cfg(windows)]
struct StopRunnerOnDrop(Arc<AtomicBool>);

#[cfg(windows)]
impl Drop for StopRunnerOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[cfg(windows)]
enum RunnerEvent {
    Broker(
        serde_json::Value,
        mpsc::SyncSender<Result<serde_json::Value, String>>,
    ),
    Cleaning(Instant),
    Finished(Instant, Result<serde_json::Value, String>),
}

#[cfg(windows)]
const RUNNER_POLL: Duration = Duration::from_millis(10);

#[cfg(windows)]
const CLEANUP_LIMIT: Duration = Duration::from_secs(5);

#[cfg(windows)]
pub(crate) fn execute(
    input: serde_json::Value,
    check: &dyn Fn() -> Result<(), String>,
    receive: &mut dyn FnMut(serde_json::Value) -> Result<serde_json::Value, String>,
) -> Result<serde_json::Value, String> {
    check()?;
    let admission = RunnerAdmission::acquire(&input)?;
    let stop = StopRunnerOnDrop(Arc::new(AtomicBool::new(false)));
    let stopped = stop.0.clone();
    let (events, incoming) = mpsc::channel();
    thread::Builder::new()
        .name("Insomnium AppContainer".into())
        .spawn(move || {
            // The worker owns the native handles and keeps admission until cleanup finishes.
            let cleaning = std::cell::Cell::new(false);
            let begin_cleanup = || {
                if !cleaning.replace(true) {
                    let _ = events.send(RunnerEvent::Cleaning(Instant::now()));
                }
            };
            let started = Instant::now();
            let check = || {
                if stopped.load(Ordering::Acquire) {
                    return Err("Sandboxed runner stopped".into());
                }
                if started.elapsed() >= Duration::from_secs(20) {
                    return Err("Script exceeded the 20 second wall limit".into());
                }
                Ok(())
            };
            let result = execute_owned(
                input,
                &check,
                &mut |frame| {
                    let (reply, response) = mpsc::sync_channel(1);
                    events
                        .send(RunnerEvent::Broker(frame, reply))
                        .map_err(|_| "Runner host stopped accepting requests")?;
                    loop {
                        check()?;
                        match response.recv_timeout(RUNNER_POLL) {
                            Ok(reply) => return reply,
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                            Err(mpsc::RecvTimeoutError::Disconnected) => {
                                return Err("Runner host disconnected".into());
                            }
                        }
                    }
                },
                &begin_cleanup,
            );
            drop(admission);
            let _ = events.send(RunnerEvent::Finished(Instant::now(), result));
        })
        .map_err(|error| format!("Could not start the AppContainer owner: {error}"))?;
    await_runner(incoming, &stop.0, check, receive)
}

#[cfg(windows)]
fn await_runner(
    incoming: mpsc::Receiver<RunnerEvent>,
    stop: &AtomicBool,
    check: &dyn Fn() -> Result<(), String>,
    receive: &mut dyn FnMut(serde_json::Value) -> Result<serde_json::Value, String>,
) -> Result<serde_json::Value, String> {
    let mut deadline = None::<Instant>;
    let mut host_error = None;
    loop {
        if host_error.is_none() {
            if let Err(error) = check() {
                host_error = Some(error);
                stop.store(true, Ordering::Release);
                deadline.get_or_insert_with(|| Instant::now() + CLEANUP_LIMIT);
            }
        }
        let wait = deadline.map_or(RUNNER_POLL, |deadline| {
            RUNNER_POLL.min(deadline.saturating_duration_since(Instant::now()))
        });
        match incoming.recv_timeout(wait) {
            Ok(RunnerEvent::Broker(frame, reply)) if deadline.is_none() => {
                let response = receive(frame);
                let result = check().and(response);
                if let Err(error) = &result {
                    host_error = Some(error.clone());
                    deadline = Some(Instant::now() + CLEANUP_LIMIT);
                    stop.store(true, Ordering::Release);
                }
                let _ = reply.send(result);
            }
            Ok(RunnerEvent::Broker(_, _)) => {}
            Ok(RunnerEvent::Cleaning(started)) => {
                let end = started + CLEANUP_LIMIT;
                deadline = Some(deadline.map_or(end, |current| current.min(end)));
            }
            Ok(RunnerEvent::Finished(finished, _))
                if deadline.is_some_and(|deadline| finished > deadline) =>
            {
                return Err("Runner cleanup exceeded five seconds.".into());
            }
            Ok(RunnerEvent::Finished(_, result)) => {
                check()?;
                return host_error.map_or(result, Err);
            }
            Err(mpsc::RecvTimeoutError::Timeout)
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) =>
            {
                stop.store(true, Ordering::Release);
                return Err("Runner cleanup exceeded five seconds. Its sandbox remains in place while cleanup continues.".into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                stop.store(true, Ordering::Release);
                return Err("AppContainer worker ended without confirming runner cleanup".into());
            }
        }
    }
}

#[cfg(windows)]
fn execute_owned(
    input: serde_json::Value,
    check: &dyn Fn() -> Result<(), String>,
    receive: &mut dyn FnMut(serde_json::Value) -> Result<serde_json::Value, String>,
    begin_cleanup: &dyn Fn(),
) -> Result<serde_json::Value, String> {
    use serde_json::Value;
    use std::{
        fs,
        io::{BufRead, BufReader, Read, Write},
    };

    const PIPE_LIMIT: usize = 2 * 1024 * 1024;
    check()?;
    let runtime = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .filter(|path| path.is_absolute())
        .map(|path| path.join("bun.exe"))
        .find(|path| path.is_file())
        .ok_or("Bun 1.4.4 must be installed on PATH")?;
    let mut sandbox = Sandbox::new(&runtime, begin_cleanup)?;
    fs::write(
        sandbox.directory.join("runner.js"),
        include_str!("runner_script.js"),
    )
    .map_err(|error| {
        begin_cleanup();
        format!("Could not stage Bun runner: {error}")
    })?;
    let mut process = Process::spawn_runner(&sandbox.executable, check, &sandbox, begin_cleanup)
        .inspect_err(|_| begin_cleanup())?;
    let (mut stdin, stdout, stderr) = process.take_pipes();
    let (outgoing, messages) = mpsc::sync_channel::<Value>(1);
    let (events, incoming) = mpsc::sync_channel::<Result<Value, String>>(4);
    let result = thread::scope(|scope| {
        let input_writer = scope.spawn(move || -> Result<(), String> {
            for value in messages {
                serde_json::to_writer(&mut stdin, &value)
                    .map_err(|_| "Could not write runner input")?;
                stdin
                    .write_all(b"\n")
                    .and_then(|()| stdin.flush())
                    .map_err(|_| "Could not write runner input")?;
            }
            Ok(())
        });
        let output_reader = scope.spawn(move || {
            let mut reader = BufReader::new(stdout).take(PIPE_LIMIT as u64 + 1);
            let mut total = 0;
            loop {
                let mut line = Vec::new();
                let event = match reader.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(count) => {
                        total += count;
                        if total > PIPE_LIMIT {
                            let _ = events.send(Err("Runner IPC output exceeded 2 MiB".into()));
                            break;
                        }
                        serde_json::from_slice(&line)
                            .map_err(|_| "Invalid runner IPC output".into())
                    }
                    Err(_) => Err("Could not read runner IPC output".into()),
                };
                let failed = event.is_err();
                if events.send(event).is_err() || failed {
                    break;
                }
            }
        });
        let errors = scope.spawn(move || {
            let mut errors = stderr.take(64 * 1024 + 1);
            std::io::copy(&mut errors, &mut std::io::sink())
        });
        let result = (|| {
            outgoing
                .try_send(input)
                .map_err(|_| "Could not initialize runner IPC")?;
            loop {
                check()?;
                if process.cpu_time()? >= Duration::from_secs(5) {
                    return Err("Script exceeded the 5 second CPU limit".into());
                }
                match incoming.recv_timeout(RUNNER_POLL) {
                    Ok(event) => {
                        let event = event?;
                        if event["type"] == "done" || event["type"] == "failure" {
                            return Ok(event);
                        }
                        let reply = receive(event)?;
                        check()?;
                        outgoing
                            .try_send(reply)
                            .map_err(|_| "Runner IPC input is busy or closed")?;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        process.exited()?;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err("Sandboxed Bun exited without a script result".into());
                    }
                }
            }
        })();
        begin_cleanup();
        drop(outgoing);
        drop(incoming);
        let cleanup = process.kill_and_reap();
        input_writer
            .join()
            .map_err(|_| "Runner input worker failed")?
            .or(result.as_ref().map(|_| ()).map_err(Clone::clone))?;
        output_reader
            .join()
            .map_err(|_| "Runner output worker failed")?;
        let error_bytes = errors
            .join()
            .map_err(|_| "Runner error worker failed")?
            .map_err(|_| "Could not drain runner errors")?;
        if error_bytes > 64 * 1024 {
            return Err("Runner error output exceeded 64 KiB".into());
        }
        cleanup
            .map_err(|error| format!("Could not cleanly release the runner process: {error}"))?;
        result
    });
    drop(process);
    sandbox.remove()?;
    result
}

#[cfg(not(windows))]
pub(crate) fn execute(
    _: serde_json::Value,
    _: &dyn Fn() -> Result<(), String>,
    _: &mut dyn FnMut(serde_json::Value) -> Result<serde_json::Value, String>,
) -> Result<serde_json::Value, String> {
    Err("Sandboxed Bun scripts require Windows AppContainer".into())
}

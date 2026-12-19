//! Windows execution for a user-enabled schema 1 extension.
use std::path::Path;

use crate::{settings::NetworkProxy, Unavailability};

/// Run an enabled extension and return its bounded stdout.
pub async fn run(program: &Path, folder: &Path, id: &str, timeout_seconds: u64, proxy: &NetworkProxy) -> Result<Vec<u8>, Unavailability> {
    #[cfg(windows)]
    return windows_runner::run(program, folder, id, timeout_seconds, proxy).await;

    #[cfg(not(windows))]
    {
        let _ = (program, folder, id, timeout_seconds, proxy);
        Err(Unavailability::ExtensionMissing)
    }
}

/// Whether an absolute path names a local Windows drive. This does not resolve links.
pub fn local_disk(path: &Path) -> bool {
    #[cfg(windows)]
    return windows_runner::local_disk(path);
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

#[cfg(windows)]
mod windows_runner {
    use std::collections::BTreeMap;
    use std::ffi::{c_void, OsStr};
    use std::fs::{File, OpenOptions};
    use std::io::Read;
    use std::mem::size_of;
    use std::net::IpAddr;
    use std::os::windows::{ffi::OsStrExt, io::{AsRawHandle, FromRawHandle, OwnedHandle}};
    use std::path::{Component, PathBuf, Prefix};
    use std::time::Duration;

    use tokio::process::Command;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{
        DuplicateHandle, SetHandleInformation, DUPLICATE_SAME_ACCESS, ERROR_BROKEN_PIPE,
        ERROR_PIPE_NOT_CONNECTED, HANDLE, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};
    use windows::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess, GetExitCodeProcess,
        InitializeProcThreadAttributeList, UpdateProcThreadAttribute, WaitForSingleObject,
        CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        PROC_THREAD_ATTRIBUTE_JOB_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    };

    use super::*;
    use crate::service::ProxyMode;

    const OUTPUT_LIMIT: usize = 256 * 1024;
    const PROXY_ENDPOINTS: [&str; 3] = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"];

    pub(super) async fn run(program: &Path, folder: &Path, id: &str, timeout_seconds: u64, proxy: &NetworkProxy) -> Result<Vec<u8>, Unavailability> {
        let (program, folder) = resolve(program, folder)?;
        let environment = environment(id, proxy)?;
        let (job, process, stdout) = launch(&program, &folder, &environment)?;
        tokio::time::timeout(Duration::from_secs(timeout_seconds.clamp(1, 60)), collect(job, process, stdout))
            .await.map_err(|_| Unavailability::ExtensionTimeout)?
    }

    pub(super) fn local_disk(path: &Path) -> bool {
        if !path.is_absolute() {
            return false;
        }
        let Some(Component::Prefix(prefix)) = path.components().next() else { return false };
        let drive = match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive,
            _ => return false,
        };
        let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
        // SAFETY: root is the nul-terminated drive root. Win32 returns 2/3/5/6 for local drives.
        matches!(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }, 2 | 3 | 5 | 6)
    }

    fn resolve(program: &Path, folder: &Path) -> Result<(PathBuf, PathBuf), Unavailability> {
        let missing = Unavailability::ExtensionMissing;
        if !local_disk(program) || !local_disk(folder) {
            return Err(missing);
        }
        let folder = folder.canonicalize().map_err(|_| missing)?;
        let program = program.canonicalize().map_err(|_| missing)?;
        if !local_disk(&folder) || !local_disk(&program) || !program.starts_with(&folder) || !folder.is_dir()
            || !program.is_file() || !program.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return Err(missing);
        }
        Ok((program, folder))
    }

    fn environment(id: &str, proxy: &NetworkProxy) -> Result<Vec<u16>, Unavailability> {
        if id.is_empty() || id.len() > 64 || !id.as_bytes()[0].is_ascii_alphanumeric()
            || !id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".-_".contains(&byte))
        {
            return Err(Unavailability::ExtensionMissing);
        }
        let mut command = Command::new("unused");
        command.env_clear();
        let allowed = [
            "SystemRoot", "WINDIR", "USERPROFILE", "USERNAME", "HOME", "USER", "LOGNAME",
            "TEMP", "TMP", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE", "SHELL",
        ];
        command.envs(allowed.into_iter().filter_map(|key| std::env::var_os(key).map(|value| (key, value))));
        let mode = crate::service::proxy_mode(proxy);
        if mode == ProxyMode::System {
            command.envs(PROXY_ENDPOINTS.into_iter().chain(["NO_PROXY"])
                .filter_map(|key| std::env::var_os(key).map(|value| (key, value))));
        }
        let system_path = std::env::var_os("SystemRoot").map(PathBuf::from).filter(|p| p.is_absolute())
            .and_then(|root| std::env::join_paths([root.join("System32"), root]).ok()).unwrap_or_default();
        command.env("PATH", system_path).env("PULSE_EXTENSION_ID", id).env("PULSE_EXTENSION_SCHEMA", "1");
        crate::service::configure_proxy_environment(&mut command, proxy).map_err(|_| Unavailability::Unreachable)?;
        if mode == ProxyMode::Direct {
            command.env_remove("NO_PROXY");
        }

        // CreateProcessW takes a sorted, double-nul-terminated UTF-16 environment block.
        let mut entries: BTreeMap<_, _> = command.as_std().get_envs().filter_map(|(key, value)| {
            Some((key.to_str()?.to_ascii_uppercase(), value?))
        }).collect();
        filter_proxies(mode, &mut entries)?;
        let mut block = Vec::new();
        for (key, value) in entries {
            block.extend(key.encode_utf16());
            block.push(u16::from(b'='));
            block.extend(value.encode_wide());
            block.push(0);
        }
        block.push(0);
        Ok(block)
    }

    fn filter_proxies(mode: ProxyMode, entries: &mut BTreeMap<String, &OsStr>) -> Result<(), Unavailability> {
        let mut rejected = false;
        for key in PROXY_ENDPOINTS {
            if entries.get(key).is_some_and(|value| !value.to_str().is_some_and(safe_proxy_endpoint)) {
                entries.remove(key);
                rejected = true;
            }
        }
        if entries.get("NO_PROXY").is_some_and(|value| !value.to_str().is_some_and(safe_bypass)) {
            entries.remove("NO_PROXY");
        }
        // A mandatory proxy that cannot be passed safely must still prevent launch.
        if matches!(mode, ProxyMode::Manual | ProxyMode::RequireSystem)
            && (rejected || !PROXY_ENDPOINTS.iter().any(|key| entries.contains_key(*key)))
        {
            return Err(Unavailability::Unreachable);
        }
        Ok(())
    }

    fn safe_proxy_endpoint(value: &str) -> bool {
        if value.is_empty() || value.contains(['@', '\\', '%'])
            || value.chars().any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return false;
        }
        // Inspect the original authority as well: URL parsing can normalize
        // away a path segment that would still be present in the child environment.
        let authority = value.split_once("://").map_or(value, |(_, authority)| authority);
        if authority.strip_suffix('/').unwrap_or(authority).contains(['/', '?', '#']) {
            return false;
        }
        let url = if value.contains("://") {
            reqwest::Url::parse(value)
        } else {
            reqwest::Url::parse(&format!("http://{value}"))
        };
        url.is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h")
                && url.host().is_some() && url.port() != Some(0)
                && url.username().is_empty() && url.password().is_none()
                && matches!(url.path(), "" | "/") && url.query().is_none() && url.fragment().is_none()
        })
    }

    fn safe_bypass(value: &str) -> bool {
        value.split([',', ';']).map(str::trim).all(|entry| {
            if let Some((address, prefix)) = entry.split_once('/') {
                let Ok(address) = address.parse::<IpAddr>() else { return false };
                return prefix.parse::<u8>().is_ok_and(|bits| bits <= if address.is_ipv4() { 32 } else { 128 });
            }
            entry.is_empty() || entry == "*" || entry.parse::<IpAddr>().is_ok()
                || safe_proxy_endpoint(entry.strip_prefix("*.").or_else(|| entry.strip_prefix('.')).unwrap_or(entry))
        })
    }

    fn native(handle: &impl AsRawHandle) -> HANDLE {
        HANDLE(handle.as_raw_handle())
    }

    /// The caller transfers a newly opened native handle.
    unsafe fn owned(handle: HANDLE) -> OwnedHandle {
        // SAFETY: callers pass a distinct handle from a successful Win32 call.
        unsafe { OwnedHandle::from_raw_handle(handle.0) }
    }

    struct Attributes {
        list: LPPROC_THREAD_ATTRIBUTE_LIST,
        _storage: Vec<usize>,
    }

    impl Attributes {
        fn new() -> windows::core::Result<Self> {
            let mut size = 0;
            // SAFETY: a null list asks Win32 for the storage required by two attributes.
            let _ = unsafe { InitializeProcThreadAttributeList(LPPROC_THREAD_ATTRIBUTE_LIST::default(), 2, 0, &mut size) };
            let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list = if size == 0 { LPPROC_THREAD_ATTRIBUTE_LIST::default() } else {
                LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast())
            };
            // SAFETY: storage is aligned, large enough, and retained until after deletion.
            unsafe { InitializeProcThreadAttributeList(list, 2, 0, &mut size)? };
            Ok(Self { list, _storage: storage })
        }
    }

    impl Drop for Attributes {
        fn drop(&mut self) {
            // SAFETY: the list was initialized successfully and its storage is still alive.
            unsafe { DeleteProcThreadAttributeList(self.list) };
        }
    }

    fn launch(program: &Path, folder: &Path, environment: &[u16]) -> Result<(OwnedHandle, OwnedHandle, File), Unavailability> {
        let missing = Unavailability::ExtensionMissing;
        let executable: Vec<u16> = program.as_os_str().encode_wide().chain([0]).collect();
        let quote = u16::from(b'"');
        let mut command_line: Vec<u16> = [quote].into_iter().chain(program.as_os_str().encode_wide()).chain([quote, 0]).collect();
        let cwd: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
        let nul = OpenOptions::new().read(true).write(true).open(r"\\.\NUL").map_err(|_| missing)?;

        // SAFETY: every handle is owned immediately, and all buffers referenced by the
        // startup attributes stay alive through CreateProcessW.
        unsafe {
            let job = owned(CreateJobObjectW(None, PCWSTR::null()).map_err(|_| missing)?);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(native(&job), JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(), size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ).map_err(|_| missing)?;

            let mut read = HANDLE::default();
            let mut write = HANDLE::default();
            CreatePipe(&mut read, &mut write, None, 0).map_err(|_| missing)?;
            let stdout = File::from(owned(read));
            let writer = owned(write);
            SetHandleInformation(native(&writer), HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT).map_err(|_| missing)?;

            let current = GetCurrentProcess();
            let mut inheritable_nul = HANDLE::default();
            DuplicateHandle(current, native(&nul), current, &mut inheritable_nul, 0, true, DUPLICATE_SAME_ACCESS).map_err(|_| missing)?;
            let inheritable_nul = owned(inheritable_nul);
            let handles = [native(&writer), native(&inheritable_nul)];
            let job_handles = [native(&job)];
            let attributes = Attributes::new().map_err(|_| missing)?;
            UpdateProcThreadAttribute(attributes.list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(handles.as_ptr().cast::<c_void>()), size_of::<[HANDLE; 2]>(), None, None,
            ).map_err(|_| missing)?;
            // Assign at creation so no child can start before being contained.
            UpdateProcThreadAttribute(attributes.list, 0, PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                Some(job_handles.as_ptr().cast::<c_void>()), size_of::<[HANDLE; 1]>(), None, None,
            ).map_err(|_| missing)?;

            let mut startup = STARTUPINFOEXW::default();
            startup.lpAttributeList = attributes.list;
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = native(&inheritable_nul);
            startup.StartupInfo.hStdOutput = native(&writer);
            startup.StartupInfo.hStdError = native(&inheritable_nul);
            let mut process = PROCESS_INFORMATION::default();
            CreateProcessW(PCWSTR(executable.as_ptr()), PWSTR(command_line.as_mut_ptr()), None, None, true,
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                Some(environment.as_ptr().cast()), PCWSTR(cwd.as_ptr()), &startup.StartupInfo, &mut process,
            ).map_err(|_| missing)?;
            drop(owned(process.hThread));
            Ok((job, owned(process.hProcess), stdout))
        }
    }

    async fn collect(job: OwnedHandle, process: OwnedHandle, mut stdout: File) -> Result<Vec<u8>, Unavailability> {
        let mut bytes = Vec::new();
        loop {
            // SAFETY: the process handle is owned here. Zero milliseconds never waits.
            match unsafe { WaitForSingleObject(native(&process), 0) } {
                WAIT_OBJECT_0 => break,
                WAIT_TIMEOUT => drain_available(&mut stdout, &mut bytes)?,
                _ => return Err(Unavailability::ExtensionFailed),
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The root exited. Close the job before draining its buffered output so
        // descendants cannot hold the runner open by retaining the pipe.
        drop(job);
        drain_available(&mut stdout, &mut bytes)?;

        let mut exit = 0;
        // SAFETY: process owns a live process handle until this function returns.
        if unsafe { GetExitCodeProcess(native(&process), &mut exit) }.is_err() || exit != 0 {
            return Err(Unavailability::ExtensionFailed);
        }
        Ok(bytes)
    }

    fn drain_available(stdout: &mut File, bytes: &mut Vec<u8>) -> Result<(), Unavailability> {
        let mut buffer = [0; 8192];
        loop {
            let mut available = 0;
            // SAFETY: stdout is the only reader; read only bytes reported as waiting.
            if let Err(error) = unsafe { PeekNamedPipe(native(stdout), None, 0, None, Some(&mut available), None) } {
                return if [ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED].iter().any(|code| code.to_hresult() == error.code()) {
                    Ok(())
                } else {
                    Err(Unavailability::UnreadableReply)
                };
            }
            if available == 0 {
                return Ok(());
            }
            if available as usize > OUTPUT_LIMIT - bytes.len() {
                return Err(Unavailability::UnreadableReply);
            }
            let size = (available as usize).min(buffer.len());
            let read = stdout.read(&mut buffer[..size]).map_err(|_| Unavailability::UnreadableReply)?;
            if read == 0 {
                return Ok(());
            }
            bytes.extend_from_slice(&buffer[..read]);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};

        const FIXTURE: &str = r#"
use std::{env, fs, io::{self, Read, Write}, process, thread, time::Duration};

fn main() {
    if env::var_os("PULSE_FIXTURE_CHILD").is_some() {
        thread::sleep(Duration::from_secs(30));
        return;
    }
    match env::var("PULSE_EXTENSION_ID").unwrap().as_str() {
        "reads" => {
            assert_eq!(env::args_os().count(), 1);
            assert_eq!(env::var("PULSE_EXTENSION_SCHEMA").unwrap(), "1");
            assert!(env::var_os("CARGO_MANIFEST_DIR").is_none());
            assert!(env::var_os("HTTP_PROXY").is_none());
            assert!(env::var_os("NO_PROXY").is_none());
            assert_eq!(io::stdin().read(&mut [0]).unwrap(), 0);
            assert_eq!(fs::read("marker").unwrap(), b"fixture");
            eprintln!("stderr fixture");
            println!("{{\"schemaVersion\":1}}");
        }
        "maximum" => io::stdout().write_all(&vec![b'x'; 256 * 1024]).unwrap(),
        "oversized" => io::stdout().write_all(&vec![b'x'; 256 * 1024 + 1]).unwrap(),
        "error" => process::exit(7),
        id => {
            let mut child = process::Command::new(env::current_exe().unwrap())
                .env("PULSE_FIXTURE_CHILD", "1").spawn().unwrap();
            fs::write("new-pids", format!("{} {}", process::id(), child.id())).unwrap();
            fs::rename("new-pids", id).unwrap();
            if id == "parent-exits" {
                while !std::path::Path::new("exit").is_file() {
                    thread::sleep(Duration::from_millis(5));
                }
                println!("{{\"schemaVersion\":1}}");
            } else {
                child.wait().unwrap();
            }
        }
    }
}
"#;

        fn direct() -> NetworkProxy {
            NetworkProxy { mode: "direct".into(), ..NetworkProxy::default() }
        }

        async fn fixture_tree_is_stopped(program: &Path, directory: &Path, id: &'static str) {
            let task = {
                let program = program.to_owned();
                let directory = directory.to_owned();
                tokio::spawn(async move {
                    run(&program, &directory, id, if id == "timeout" { 2 } else { 20 }, &direct()).await
                })
            };
            let handles = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Ok(pids) = std::fs::read_to_string(directory.join(id)) {
                        break pids.split_whitespace().map(|pid| {
                            // SAFETY: query only the pids published by the synthetic fixture.
                            unsafe { owned(OpenProcess(PROCESS_SYNCHRONIZE, false, pid.parse().unwrap()).unwrap()) }
                        }).collect::<Vec<_>>();
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
            assert_eq!(handles.len(), 2);
            match id {
                "parent-exits" => {
                    std::fs::write(directory.join("exit"), b"").unwrap();
                    assert_eq!(task.await.unwrap().unwrap(), b"{\"schemaVersion\":1}\n");
                }
                "timeout" => assert_eq!(task.await.unwrap(), Err(Unavailability::ExtensionTimeout)),
                _ => {
                    task.abort();
                    assert!(task.await.unwrap_err().is_cancelled());
                }
            }
            for handle in handles {
                // SAFETY: the handle still refers to the fixture process.
                assert_eq!(unsafe { WaitForSingleObject(native(&handle), 3_000) }, WAIT_OBJECT_0);
            }
        }

        #[test]
        fn extension_runner_filters_proxy_credentials_without_weakening_required_modes() {
            use std::os::windows::ffi::OsStringExt;

            for value in [
                "http://fixture-user:fixture-password@127.0.0.1:8000",
                "fixture-user%40mail:fixture-password@127.0.0.1:8000",
                "http://127.0.0.1:8000/fixture-token",
                "http://127.0.0.1:8000/fixture-token/..",
                "http://127.0.0.1:8000?token=fixture",
                "http://127.0.0.1:8000#fixture-token",
                "http://127.0.0.1:8000\nfixture-token",
            ] {
                let mut entries = BTreeMap::from([
                    ("HTTP_PROXY".into(), OsStr::new(value)),
                    ("HTTPS_PROXY".into(), OsStr::new("https://127.0.0.1:8000")),
                    ("ALL_PROXY".into(), OsStr::new("socks5h://[::1]:8001")),
                    ("NO_PROXY".into(), OsStr::new("localhost,fixture-user:fixture-password@127.0.0.1")),
                ]);
                for mode in [ProxyMode::Manual, ProxyMode::RequireSystem] {
                    assert_eq!(filter_proxies(mode, &mut entries.clone()), Err(Unavailability::Unreachable));
                }
                assert_eq!(filter_proxies(ProxyMode::System, &mut entries), Ok(()));
                assert_eq!(entries.keys().map(String::as_str).collect::<Vec<_>>(), ["ALL_PROXY", "HTTPS_PROXY"]);
            }

            let invalid_unicode = std::ffi::OsString::from_wide(&[0xd800]);
            let mut entries = BTreeMap::from([("HTTPS_PROXY".into(), invalid_unicode.as_os_str())]);
            assert_eq!(filter_proxies(ProxyMode::RequireSystem, &mut entries), Err(Unavailability::Unreachable));
            assert!(entries.is_empty());
            let mut entries = BTreeMap::from([("NO_PROXY".into(), OsStr::new("fixture-user:fixture-password"))]);
            assert_eq!(filter_proxies(ProxyMode::System, &mut entries), Ok(()));
            assert!(entries.is_empty());

            let mut entries = BTreeMap::from([
                ("HTTP_PROXY".into(), OsStr::new("127.0.0.1:8000")),
                ("HTTPS_PROXY".into(), OsStr::new("http://127.0.0.1:8000")),
                ("NO_PROXY".into(), OsStr::new("localhost,127.0.0.0/8,::1,fe80::/10,.localhost")),
            ]);
            assert_eq!(filter_proxies(ProxyMode::RequireSystem, &mut entries), Ok(()));
            assert_eq!(entries.len(), 3);
        }

        #[tokio::test]
        async fn extension_runner_bounds_a_synthetic_windows_executable() {
            let root = tempfile::tempdir().unwrap();
            assert!(super::super::local_disk(&root.path().canonicalize().unwrap()));
            assert!(!super::super::local_disk(Path::new("relative")));
            assert!(!super::super::local_disk(Path::new(r"\\fixture\share")));
            let folder = root.path().join("extension with spaces");
            std::fs::create_dir(&folder).unwrap();
            let source = root.path().join("fixture.rs");
            std::fs::write(&source, FIXTURE).unwrap();
            let program = folder.join("fixture.EXE");
            let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
            let compile = std::process::Command::new(compiler).arg(&source).arg("-o").arg(&program).output().unwrap();
            assert!(compile.status.success(), "{}", String::from_utf8_lossy(&compile.stderr));
            std::fs::write(folder.join("marker"), b"fixture").unwrap();

            let proxy = direct();
            assert_eq!(run(&program, &folder, "reads", 5, &proxy).await.unwrap(), b"{\"schemaVersion\":1}\n");
            assert_eq!(run(&program, &folder, "maximum", 5, &proxy).await.unwrap().len(), OUTPUT_LIMIT);
            assert_eq!(run(&program, &folder, "oversized", 5, &proxy).await, Err(Unavailability::UnreadableReply));
            assert_eq!(run(&program, &folder, "error", 5, &proxy).await, Err(Unavailability::ExtensionFailed));
            let sibling = root.path().join("other");
            std::fs::create_dir(&sibling).unwrap();
            assert_eq!(run(&program, &sibling, "reads", 5, &proxy).await, Err(Unavailability::ExtensionMissing));
            assert_eq!(run(&folder.join("marker"), &folder, "reads", 5, &proxy).await, Err(Unavailability::ExtensionMissing));
            let blocked = NetworkProxy { mode: "manual".into(), ..NetworkProxy::default() };
            assert_eq!(run(&program, &folder, "reads", 5, &blocked).await, Err(Unavailability::Unreachable));

            for id in ["parent-exits", "timeout", "cancelled"] {
                fixture_tree_is_stopped(&program, &folder, id).await;
            }
        }
    }
}

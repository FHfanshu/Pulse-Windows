// Ported from upstream Providers/AntigravityCLIUsage.swift.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::model::Unavailability;
use crate::service::{configure_proxy_environment, FetchContext};

const READER: &str = "agy.exe";
const MINIMUM_VERSION: [u64; 3] = [1, 1, 11];
const NULL_LOG: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };
const USAGE_ARGS: [&str; 6] = ["--log-file", NULL_LOG, "-p", "/usage", "--output-format", "json"];

pub(super) fn locate(ctx: &FetchContext) -> Option<PathBuf> {
    locate_in(
        &ctx.home,
        &ctx.local_app_data,
        std::env::var_os("PATH").as_deref(),
        ["ProgramFiles", "ProgramFiles(x86)"].into_iter().filter_map(std::env::var_os).map(PathBuf::from),
    )
}

fn locate_in(home: &Path, local: &Path, path: Option<&OsStr>, program_files: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    let installed = std::iter::once(local.join("agy").join("bin").join(READER));
    let on_path = path.into_iter().flat_map(std::env::split_paths).map(|dir| dir.join(READER));
    let updated = std::iter::once(home.join(".gemini").join("bin").join(READER));
    // shortcut: conventional Windows install roots, add launcher/registry discovery when a distribution needs it.
    let bundled = std::iter::once(local.join("Programs")).chain(program_files).flat_map(|root| {
        ["Gemini", "Google Gemini", "Google/Gemini"].map(|name| root.join(name))
    }).flat_map(|app| {
        ["resources/app/bin", "resources/bin", "resources/helpers", "bin"].map(|sub| app.join(sub).join(READER))
    });
    installed.chain(on_path).chain(updated).chain(bundled).find(|path| path.is_absolute() && path.is_file())
}

pub(super) async fn quota(ctx: &FetchContext, path: &Path) -> Result<Vec<u8>, Unavailability> {
    quota_with(route_available, |args, timeout, max_output| run(ctx, path, args, timeout, max_output)).await
}

async fn quota_with<F>(
    route: impl Fn() -> bool,
    run: impl Fn(&'static [&'static str], Duration, usize) -> F,
) -> Result<Vec<u8>, Unavailability>
where
    F: std::future::Future<Output = Result<Vec<u8>, Unavailability>>,
{
    if !route() {
        return Err(Unavailability::Unreachable);
    }
    let version = run(&["--version"], Duration::from_secs(5), 4 * 1024).await?;
    if !supports_usage(&version) {
        return Err(Unavailability::AntigravityCliFailed);
    }
    // The route may have disappeared while the version command ran.
    if !route() {
        return Err(Unavailability::Unreachable);
    }
    run(&USAGE_ARGS, Duration::from_secs(25), 512 * 1024).await
}

fn supports_usage(version: &[u8]) -> bool {
    let Ok(version) = std::str::from_utf8(version) else { return false };
    let mut parts = version.trim().split('.');
    let number = |part: &str| {
        part.split_once('-').map_or(part, |(digits, _)| digits).parse::<u64>().ok()
    };
    let (Some(major), Some(minor)) = (parts.next().and_then(number), parts.next().and_then(number)) else { return false };
    let patch = match parts.next() {
        Some(part) => match number(part) {
            Some(patch) => patch,
            None => return false,
        },
        None => 0,
    };
    [major, minor, patch] >= MINIMUM_VERSION
}

async fn run(ctx: &FetchContext, path: &Path, args: &[&str], timeout: Duration, max_output: usize) -> Result<Vec<u8>, Unavailability> {
    let mut command = Command::new(path);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    configure_proxy_environment(&mut command, &ctx.settings.network_proxy).map_err(|_| Unavailability::Unreachable)?;
    if let Some(directory) = path.parent() {
        let inherited = std::env::var_os("PATH");
        let path = std::iter::once(directory.to_path_buf())
            .chain(inherited.iter().flat_map(std::env::split_paths));
        if let Ok(path) = std::env::join_paths(path) {
            command.env("PATH", path);
        }
    }
    command.args(args).current_dir(std::env::temp_dir()).kill_on_drop(true)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    tokio::time::timeout(timeout, async {
        let mut child = command.spawn().map_err(|_| Unavailability::AntigravityCliFailed)?;
        let mut bytes = Vec::new();
        let mut stdout = child.stdout.take().ok_or(Unavailability::UnreadableReply)?.take(max_output as u64 + 1);
        stdout.read_to_end(&mut bytes).await.map_err(|_| Unavailability::UnreadableReply)?;
        if bytes.len() > max_output {
            return Err(Unavailability::UnreadableReply);
        }
        if !child.wait().await.is_ok_and(|status| status.success()) {
            return Err(Unavailability::AntigravityCliFailed);
        }
        Ok(bytes)
    }).await.map_err(|_| Unavailability::Unreachable)?
}

#[cfg(windows)]
fn route_available() -> bool {
    use std::ffi::c_void;

    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetBestInterfaceEx(destination: *const c_void, index: *mut u32) -> u32;
    }
    #[repr(C)]
    struct AddressV4 { family: u16, port: u16, address: [u8; 4], padding: [u8; 8] }
    #[repr(C)]
    struct AddressV6 { family: u16, port: u16, flow: u32, address: [u8; 16], scope: u32 }

    // A routing-table lookup only. Neither address is contacted.
    let ipv4 = AddressV4 { family: 2, port: 0, address: [1, 1, 1, 1], padding: [0; 8] };
    let ipv6 = AddressV6 {
        family: 23, port: 0, flow: 0, address: "2606:4700:4700::1111".parse::<std::net::Ipv6Addr>().unwrap().octets(), scope: 0,
    };
    let mut index = 0;
    // SAFETY: each pointer addresses the matching Winsock sockaddr layout for its address family.
    unsafe {
        GetBestInterfaceEx((&ipv4 as *const AddressV4).cast(), &mut index) == 0
            || GetBestInterfaceEx((&ipv6 as *const AddressV6).cast(), &mut index) == 0
    }
}

#[cfg(not(windows))]
fn route_available() -> bool {
    // There is no Windows agy.exe installation on this target.
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::future::ready;

    #[test]
    fn antigravity_prefers_standalone_agy_then_geminis_update_then_bundle() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let local = root.path().join("local");
        let path_bin = root.path().join("path bin");
        let program_files = root.path().join("Program Files");
        let bundled = program_files.join("Google/Gemini/resources/helpers").join(READER);
        let updated = home.join(".gemini/bin").join(READER);
        let on_path = path_bin.join(READER);
        let standalone = local.join("agy/bin").join(READER);
        let path = std::env::join_paths([&path_bin]).unwrap();
        let find = || locate_in(&home, &local, Some(&path), [program_files.clone()]);
        assert_eq!(find(), None);
        for candidate in [bundled, updated, on_path, standalone] {
            std::fs::create_dir_all(candidate.parent().unwrap()).unwrap();
            std::fs::write(&candidate, b"fixture executable").unwrap();
            assert_eq!(find(), Some(candidate));
        }
    }

    #[tokio::test]
    async fn antigravity_cli_launches_only_for_a_supported_version_with_a_route() {
        let calls = Cell::new(0);
        let no_launch = |_: &[&str], _, _| {
            calls.set(calls.get() + 1);
            ready(Err(Unavailability::AntigravityCliFailed))
        };
        assert_eq!(quota_with(|| false, no_launch).await, Err(Unavailability::Unreachable));
        assert_eq!(calls.get(), 0);

        for (version, connected, expected_calls) in [("1.1.10", true, 1), ("1.1.11", false, 1), ("1.5.20-beta", true, 2)] {
            calls.set(0);
            let route = || calls.get() == 0 || connected;
            let run = |args: &[&str], _, _| {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    assert_eq!(args, ["--version"]);
                    ready(Ok(version.as_bytes().to_vec()))
                } else {
                    assert_eq!(args, ["--log-file", NULL_LOG, "-p", "/usage", "--output-format", "json"]);
                    ready(Ok(b"usage".to_vec()))
                }
            };
            let result = quota_with(route, run).await;
            assert_eq!(calls.get(), expected_calls);
            match (version, connected) {
                ("1.1.10", _) => assert_eq!(result, Err(Unavailability::AntigravityCliFailed)),
                (_, false) => assert_eq!(result, Err(Unavailability::Unreachable)),
                _ => assert_eq!(result.unwrap(), b"usage"),
            }
        }
        assert!(!supports_usage(b"unreadable"));
        assert!(!supports_usage(b"1.1"));
    }

    #[tokio::test]
    async fn antigravity_cli_does_not_start_if_pulses_proxy_policy_blocks_it() {
        let mut ctx = crate::providers::profile::test_support::context();
        let proxy = &mut std::sync::Arc::make_mut(&mut ctx.settings).network_proxy;
        proxy.mode = "manual".into();
        proxy.host.clear();
        let result = run(&ctx, Path::new("nonexistent-agy.exe"), &["--version"], Duration::from_secs(1), 4096).await;
        assert_eq!(result, Err(Unavailability::Unreachable));
    }
}

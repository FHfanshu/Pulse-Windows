// Ported from upstream App/AppUpdate.swift.
//! Pulse's own updates: the checks (at launch and every two hours, and when About opens or asks;
//! a scheduled check that finds a release posts a toast once per version),
//! and the install the user starts with the "Update to X" button.
//!
//! Windows difference: upstream's Sparkle puts up its own windows; here the About pane draws the
//! state (`pulse_core::update::UpdateState`, kept in [`UpdateHandle`] and pushed on
//! `update-changed`) and the install is `tauri-plugin-updater`: it downloads the signed NSIS
//! installer from the GitHub release, verifies the signature against the public key in
//! `tauri.conf.json`, and starts the installer in passive mode (a progress bar, no pages, no UAC
//! as the install is per user). Pulse exits as the installer starts and the installer starts it
//! again when it is done. **Nothing is installed without the user's click**, as upstream.
//!
//! All of it lives here, in one process, so two windows asking at once get one check.

use std::sync::Mutex;
use std::time::Duration;

use pulse_core::service::{is_loopback, proxy_mode, proxy_route, ProxyMode, ProxyRoute};
use pulse_core::settings::NetworkProxy;
use pulse_core::update::{self, UpdateState, CHECK_INTERVAL};
use tauri::{AppHandle, Emitter, Manager, State, Url};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::state::AppState;

/// A check that has not answered by now has not reached the feed.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the exit before an install waits for the UI thread to take the tray icon away. Bounded:
/// if the UI thread is the caller or busy, the install goes ahead and the icon lingers.
const TRAY_REMOVAL_WAIT: Duration = Duration::from_secs(2);
/// After launch, once the app has settled (upstream waits for its first network probe).
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(20);
/// Windows difference: a scheduled check that could not reach the feed (Pulse often starts with
/// Windows, before the network is up) tries again this soon instead of two hours later.
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(10 * 60);
/// The toast's identifier; clicking it opens Settings on About.
pub const NOTICE_IDENTIFIER: &str = "pulse-update";
/// Development builds read this feed instead, so the About pane can be tried against a local file.
const FEED_OVERRIDE_VARIABLE: &str = "PULSE_UPDATE_FEED";

pub struct UpdateHandle {
    state: Mutex<UpdateState>,
    /// What the last check found, kept for the install.
    pending: tokio::sync::Mutex<Option<Update>>,
    /// The version a toast has already announced this run, so the two-hourly checks say it once.
    announced: Mutex<Option<String>>,
}

impl UpdateHandle {
    pub fn new(version: &str) -> Self {
        let can_check = update::can_check(cfg!(debug_assertions), feed_override().as_deref());
        Self { state: Mutex::new(UpdateState::new(version, can_check)), pending: tokio::sync::Mutex::new(None), announced: Mutex::new(None) }
    }

    fn snapshot(&self) -> UpdateState {
        self.state.lock().unwrap().clone()
    }
}

/// Only a development build reads the override: an installed one must never be pointed elsewhere.
fn feed_override() -> Option<String> {
    cfg!(debug_assertions).then(|| std::env::var(FEED_OVERRIDE_VARIABLE).ok()).flatten().filter(|f| !f.trim().is_empty())
}

/// The version of the update on offer, for the tray menu.
pub fn newer_version(app: &AppHandle) -> Option<String> {
    app.try_state::<UpdateHandle>()?.snapshot().newer
}

fn changed(app: &AppHandle) {
    let _ = app.emit("update-changed", app.state::<UpdateHandle>().snapshot());
}

/// Edit the state, then tell the windows and the tray menu.
fn with_state<T>(app: &AppHandle, edit: impl FnOnce(&mut UpdateState) -> T) -> T {
    let out = edit(&mut app.state::<UpdateHandle>().state.lock().unwrap());
    changed(app);
    out
}

#[tauri::command]
pub fn update_state(handle: State<UpdateHandle>) -> UpdateState {
    handle.snapshot()
}

/// Ask now. "Check now" and the probe when About opens are the same call: the answer goes to the
/// subtitle either way, and a check already under way answers for both.
#[tauri::command]
pub async fn update_check(app: AppHandle) {
    check(&app, false).await;
}

/// `scheduled`: the launch and two-hourly checks. Only those post a toast; a check asked for from
/// About answers on the pane the user is looking at.
async fn check(app: &AppHandle, scheduled: bool) {
    if !with_state(app, |s| s.begin_check()) {
        return;
    }
    let result = tokio::time::timeout(CHECK_TIMEOUT, find(app)).await;
    let found = match result {
        Ok(Ok(found)) => found,
        _ => {
            with_state(app, |s| s.finish_check(Err(())));
            return;
        }
    };
    let version = found.as_ref().map(|u| u.version.clone());
    *app.state::<UpdateHandle>().pending.lock().await = found;
    with_state(app, |s| s.finish_check(Ok(version.clone())));
    crate::shell::rebuild_menu(app);
    if let Some(version) = version {
        let handle = app.state::<UpdateHandle>();
        let mut announced = handle.announced.lock().unwrap();
        // A version the user already saw in About is not announced again.
        let fresh = announced.as_deref() != Some(version.as_str());
        *announced = Some(version.clone());
        if scheduled && fresh {
            announce(app, &version);
        }
    }
}

/// Windows difference: upstream's Sparkle puts up its own window when a scheduled check finds a
/// release. Here a toast says so; clicking it opens Settings on About, where the install starts.
fn announce(app: &AppHandle, version: &str) {
    use pulse_core::alerts::{Notification, Text};
    let note = Notification {
        identifier: NOTICE_IDENTIFIER.to_string(),
        account: String::new(),
        title: Text::key_with("Pulse %@ is available", vec![Text::Plain(version.to_string())]),
        subtitle: None,
        body: Text::key("Click to open Settings › About and update."),
    };
    crate::notify::post(app, &app.state::<AppState>().settings(), &note);
}

async fn find(app: &AppHandle) -> tauri_plugin_updater::Result<Option<Update>> {
    let endpoints = update_endpoints(app)?;
    let mut builder = app.updater_builder().endpoints(endpoints.clone())?;
    let settings = app.state::<AppState>().settings();
    builder = match updater_route(&settings.network_proxy, &endpoints)? {
        Some(proxy) => builder.proxy(proxy),
        None => builder.no_proxy(),
    };
    // The process exits as the installer starts; take the tray icon away first so it does not
    // linger in the notification area until the pointer passes over it. The updater calls this on
    // its own thread, and the tray must only be touched on the UI thread (`tray_icon::with_tray`),
    // so the removal is posted there and waited for, briefly, before the process goes.
    let handle = app.clone();
    builder = builder.on_before_exit(move || {
        let (done, removed) = std::sync::mpsc::channel();
        let remover = handle.clone();
        let queued = handle.run_on_main_thread(move || {
            let _ = remover.remove_tray_by_id("main");
            let _ = done.send(());
        });
        if queued.is_ok() {
            let _ = removed.recv_timeout(TRAY_REMOVAL_WAIT);
        }
    });
    builder.build()?.check().await
}

fn update_endpoints(app: &AppHandle) -> tauri_plugin_updater::Result<Vec<Url>> {
    let parse = |value: &str| value.parse::<Url>().map_err(|_| update_network_error("Invalid update feed URL"));
    if let Some(feed) = feed_override() {
        return parse(&feed).map(|url| vec![url]);
    }
    let endpoints = app.config().plugins.0.get("updater")
        .and_then(|plugin| plugin.get("endpoints")).and_then(serde_json::Value::as_array)
        .ok_or_else(|| update_network_error("Missing update feed URL"))?;
    endpoints.iter().map(|value| value.as_str().ok_or_else(|| update_network_error("Invalid update feed URL")).and_then(parse)).collect()
}

fn update_network_error(message: &str) -> tauri_plugin_updater::Error {
    tauri_plugin_updater::Error::Network(message.into())
}

fn updater_route(settings: &NetworkProxy, endpoints: &[Url]) -> tauri_plugin_updater::Result<Option<Url>> {
    let Some((first, rest)) = endpoints.split_first() else { return Err(update_network_error("Missing update feed URL")) };
    let route = |target: &Url| {
        // The plugin retains one proxy policy across redirects. A loopback development feed can
        // redirect externally, so it cannot start directly under System Proxy Only.
        if proxy_mode(settings) == ProxyMode::RequireSystem && is_loopback(target) {
            ProxyRoute::Blocked
        } else {
            proxy_route(settings, target)
        }
    };
    let chosen = route(first);
    if rest.iter().any(|target| route(target) != chosen) {
        return Err(update_network_error("Update feeds have different proxy routes"));
    }
    match chosen {
        ProxyRoute::Direct => Ok(None),
        ProxyRoute::Blocked => Err(update_network_error("Update blocked by network proxy settings")),
        // The updater's reqwest dependency is built without SOCKS support.
        ProxyRoute::Proxy(proxy) if matches!(proxy.scheme(), "http" | "https") => Ok(Some(proxy)),
        ProxyRoute::Proxy(_) => Err(update_network_error("The Windows updater requires an HTTP or HTTPS proxy")),
    }
}

/// "Update to X": download, verify, and hand over to the installer. Pulse exits when the
/// installer starts, so this returns only when something went wrong.
#[tauri::command]
pub async fn update_install(app: AppHandle) {
    if !with_state(&app, |s| s.begin_install()) {
        return;
    }
    let Some(mut found) = app.state::<UpdateHandle>().pending.lock().await.clone() else {
        with_state(&app, |s| s.install_failed());
        return;
    };
    let settings = app.state::<AppState>().settings();
    let Ok(proxy) = updater_route(&settings.network_proxy, std::slice::from_ref(&found.download_url)) else {
        with_state(&app, |s| s.install_failed());
        return;
    };
    found.no_proxy = proxy.is_none();
    found.proxy = proxy;
    let progress = app.clone();
    let mut last_step = u64::MAX;
    let finished = app.clone();
    let result = found
        .download_and_install(
            move |chunk, total| {
                let step = with_state_quiet(&progress, |s| {
                    s.downloaded_chunk(chunk as u64, total);
                    // One event per percent, not one per network read.
                    (s.fraction().unwrap_or(0.0) * 100.0) as u64
                });
                if step != last_step {
                    last_step = step;
                    changed(&progress);
                }
            },
            move || {
                with_state(&finished, |s| s.installing());
            },
        )
        .await;
    // Windows exits inside a successful install; coming back means it did not start.
    if result.is_err() {
        with_state(&app, |s| s.install_failed());
    }
}

fn with_state_quiet<T>(app: &AppHandle, edit: impl FnOnce(&mut UpdateState) -> T) -> T {
    edit(&mut app.state::<UpdateHandle>().state.lock().unwrap())
}

/// The two-hourly schedule (upstream `SUScheduledCheckInterval`), when "Check automatically" is on.
pub fn start(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_DELAY).await;
        loop {
            let mut wait = CHECK_INTERVAL;
            if app.state::<AppState>().settings().checks_updates_automatically {
                check(&app, true).await;
                if app.state::<UpdateHandle>().snapshot().failed {
                    wait = RETRY_AFTER_FAILURE;
                }
            }
            tokio::time::sleep(wait).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updater_routes_explicit_proxy_and_keeps_local_feeds_direct() {
        let remote = Url::parse("https://updates.example.test/latest.json").unwrap();
        let loopback = Url::parse("http://127.0.0.1:8080/latest.json").unwrap();
        let proxy = NetworkProxy { mode: "manual".into(), scheme: "http".into(), host: "127.0.0.1".into(), port: 7897,
            ..NetworkProxy::default() };
        assert_eq!(updater_route(&proxy, std::slice::from_ref(&remote)).unwrap().unwrap().as_str(), "http://127.0.0.1:7897/");
        assert_eq!(updater_route(&proxy, std::slice::from_ref(&loopback)).unwrap(), None);
        assert!(updater_route(&proxy, &[loopback.clone(), remote.clone()]).is_err());
        let socks = NetworkProxy { scheme: "socks5".into(), ..proxy.clone() };
        assert!(updater_route(&socks, std::slice::from_ref(&remote)).is_err());
        let direct = NetworkProxy { mode: "direct".into(), ..proxy.clone() };
        assert_eq!(updater_route(&direct, &[remote, loopback.clone()]).unwrap(), None);
        let required = NetworkProxy { mode: "requireSystem".into(), ..proxy };
        assert!(updater_route(&required, &[loopback]).is_err());
    }
}

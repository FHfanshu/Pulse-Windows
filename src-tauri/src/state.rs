//! App-wide state shared by commands and background tasks.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use pulse_core::secrets::{FileSecrets, SecretStore};
use pulse_core::settings::AppSettings;
use pulse_core::store::UsageStore;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Notify;

pub struct AppState {
    pub settings: RwLock<Arc<AppSettings>>,
    pub store: Arc<UsageStore>,
    pub extensions: Arc<crate::extensions::Extensions>,
    pub secrets: Arc<dyn SecretStore>,
    /// Wakes the refresh loop early (settings changed, manual refresh, panel looked at).
    pub wake: Notify,
    pub dir: PathBuf,
    /// Usage notification engine and its memory (`alerts.json`).
    pub alerts: crate::notify::Alerts,
    /// Development aid: `PULSE_MOCK=1` shows fixed sample readings.
    pub mock: bool,
}

impl AppState {
    pub fn load() -> Self {
        pulse_core::paths::seed_dev_data();
        let dir = pulse_core::paths::data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let mut settings: AppSettings = std::fs::read(dir.join("settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let secrets: Arc<dyn SecretStore> = Arc::new(FileSecrets::new(dir.join("keys.dat")));
        let extensions = Arc::new(crate::extensions::Extensions::load(&dir, &mut settings));
        let mut registry = pulse_core::providers::registry();
        registry.insert(pulse_core::Provider::Extension, extensions.clone());
        let store = Arc::new(
            UsageStore::new(registry, secrets.clone(), Some(dir.join("cache.json")))
                .with_elsewhere_file(dir.join("used-elsewhere.json")),
        );
        Self {
            settings: RwLock::new(Arc::new(settings.normalized())),
            store,
            extensions,
            secrets,
            wake: Notify::new(),
            alerts: crate::notify::Alerts::load(&dir),
            dir,
            mock: std::env::var("PULSE_MOCK").is_ok_and(|v| v == "1"),
        }
    }

    pub fn settings(&self) -> Arc<AppSettings> {
        self.settings.read().unwrap().clone()
    }

    pub fn save_settings(&self, settings: AppSettings) {
        let mut settings = settings.normalized();
        let mut current = self.settings.write().unwrap();
        // Background changes must never restore an extension approval from a stale settings snapshot.
        settings.extension_approvals.clone_from(&current.extension_approvals);
        settings.enabled_accounts.retain(|id| !id.starts_with("extension#"));
        settings.enabled_accounts.extend(current.extension_approvals.keys().cloned());
        if self.persist_settings(&settings).is_err() { return; }
        *current = Arc::new(settings);
    }

    fn persist_settings(&self, settings: &AppSettings) -> std::io::Result<()> {
        let path = self.dir.join("settings.json");
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(settings)?)?;
        std::fs::rename(tmp, path)
    }

    /// A gateway and its key change together. Reject an outdated edit before replacing the settings.
    pub fn try_save_settings(&self, previous: &AppSettings, settings: AppSettings) -> Result<(), &'static str> {
        let mut current = self.settings.write().unwrap();
        if current.as_ref() != previous {
            return Err("saveFailed");
        }
        let settings = settings.normalized();
        self.persist_settings(&settings).map_err(|_| "saveFailed")?;
        self.extensions.apply(&settings);
        *current = Arc::new(settings);
        Ok(())
    }

    pub fn snapshot(&self) -> Vec<pulse_core::ProviderUsage> {
        if self.mock {
            return pulse_core::mock::sample_usages();
        }
        self.store.snapshot(&self.settings().ordered_enabled_accounts())
    }
}

pub fn forget_account(app: &AppHandle, id: &str) {
    app.state::<AppState>().store.forget(id);
    app.state::<AppState>().alerts.forget(id);
    let _ = app.emit("account-forgotten", id);
    emit_usage(app);
}

pub fn emit_usage(app: &AppHandle) {
    let state = app.state::<AppState>();
    let payload = UsagePayload { usages: state.snapshot(), refreshing: state.store.refreshing() };
    crate::tray_icon::update(app, &payload.usages, &state.settings());
    let _ = app.emit("usage-changed", payload);
}

#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UsagePayload {
    pub usages: Vec<pulse_core::ProviderUsage>,
    pub refreshing: Vec<String>,
}

/// One-shot adaptive refresh loop (upstream `UsageStore.scheduleNext`).
///
/// Between passes it wakes every few seconds to feed the adaptive interval its signals (panel
/// visible, when an agent last wrote a transcript), and to re-read Claude Code at once when one of
/// its local sources changed: the status-line capture or the desktop app's usage record. Those are
/// files on this PC, so reading them costs nothing and the ring follows them as they land.
pub fn start_refresh_loop(app: AppHandle) {
    const TICK: std::time::Duration = std::time::Duration::from_secs(5);
    start_activity_loop(app.clone());
    tauri::async_runtime::spawn(async move {
        let appdata: std::path::PathBuf = std::env::var_os("APPDATA").map(Into::into).unwrap_or_default();
        let local_sources = [
            pulse_core::paths::claude_status_line_capture(),
            appdata.join("Claude").join("plan-usage-history.json"),
        ];
        let stamp = || local_sources.iter().map(|p| pulse_core::activity::modified(p)).collect::<Vec<_>>();
        let mut seen = stamp();
        loop {
            let state = app.state::<AppState>();
            let settings = state.settings();
            if !settings.needs_provider_selection() && !state.mock {
                state.store.refresh_all(settings.clone()).await;
                emit_usage(&app);
                crate::notify::after_refresh(&app);
            }
            let started = std::time::Instant::now();
            loop {
                let settings = state.settings();
                state.store.set_panel_visible(crate::shell::panel_should_show(&settings));
                crate::notify::check_deadlines(&app);
                let wait = std::time::Duration::from_secs(state.store.next_interval(&settings).max(30) as u64);
                if started.elapsed() >= wait {
                    break;
                }
                let now = stamp();
                if now != seen {
                    seen = now;
                    let id = pulse_core::Provider::ClaudeCode.account_id();
                    if settings.enabled_accounts.contains(&id) && !state.mock {
                        state.store.refresh(settings.clone(), &id).await;
                        emit_usage(&app);
                        crate::notify::after_refresh(&app);
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(TICK.min(wait.saturating_sub(started.elapsed()).max(std::time::Duration::from_millis(100)))) => {}
                    _ = state.wake.notified() => break,
                }
            }
        }
    });
}

// Sample local activity independently of requests that may be waiting on a provider.
fn start_activity_loop(app: AppHandle) {
    use pulse_core::activity::{ActivityReader, ActivitySnapshot};
    use std::time::{Duration, Instant};

    const EVENT: &str = "agent-activity";
    tauri::async_runtime::spawn(async move {
        let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from).filter(|path| path.is_absolute()) else { return };
        let mut reader = ActivityReader::new(home.clone());
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut was_visible = false;
        let mut was_live = false;
        let mut checked: Option<Instant> = None;
        loop {
            tick.tick().await;
            let state = app.state::<AppState>();
            let settings = state.settings();
            if !crate::shell::panel_should_show(&settings) || state.mock {
                if was_visible {
                    let _ = app.emit_to(crate::panel::LABEL, EVENT, ActivitySnapshot::default());
                }
                was_visible = false;
                continue;
            }

            let live = settings.animates_ring_activity || settings.reads_token_spend;
            let should_sample = live || was_live || !was_visible || checked.is_none_or(|at| at.elapsed() >= Duration::from_secs(30));
            was_visible = true;
            was_live = live;
            if !should_sample {
                continue;
            }

            let input = settings.clone();
            let result = tauri::async_runtime::spawn_blocking(move || {
                let sample = reader.sample(chrono::Utc::now(), &input.enabled_accounts, input.animates_ring_activity, input.reads_token_spend);
                (reader, sample)
            }).await;
            let Ok((active, sample)) = result else {
                reader = ActivityReader::new(home.clone());
                checked = None;
                let _ = app.emit_to(crate::panel::LABEL, EVENT, ActivitySnapshot::default());
                continue;
            };
            reader = active;
            if !Arc::ptr_eq(&settings, &state.settings()) || !crate::shell::panel_should_show(&settings) {
                checked = None;
                let _ = app.emit_to(crate::panel::LABEL, EVENT, ActivitySnapshot::default());
                continue;
            }
            checked = Some(Instant::now());
            state.store.set_agent_activity(sample.last_write);
            let _ = app.emit_to(crate::panel::LABEL, EVENT, sample.snapshot);
        }
    });
}

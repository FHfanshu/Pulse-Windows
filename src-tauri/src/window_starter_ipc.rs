// Ported from upstream Usage/WindowPrimer.swift (the timer half).
//! The window starter's clock, preflight refresh, and opt-in dispatch through the provider's CLI.
//!
//! Everything is **off or empty by default**; it acts only for the providers in
//! `primedProviders` (switched on through the pane's risk confirmation), only for their first
//! account, and only while that account is on the panel.
//!
//! Windows: a monotonic timer does not run while the PC sleeps, so the loop never sleeps longer than
//! a minute and re-reads the wall clock each time; a reset that passed during sleep is started when
//! the PC wakes, if still inside the allowed hours.

use std::collections::{BTreeSet, HashSet};
use std::future::{poll_fn, Future};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::task::Poll;
use std::time::Duration;

use chrono::{DateTime, Utc};
use pulse_core::model::{UsageRoute, UsageState};
use pulse_core::settings::{AppSettings, PrimerHours};
use pulse_core::spend::Calendar;
use pulse_core::window_starter::primer::{IDLE_FRESHNESS_SECONDS, MINIMUM_DELAY_SECONDS};
use pulse_core::window_starter::{starter, Action, Outcome, Primer, Run, PROVIDERS};
use pulse_core::{Provider, ProviderUsage};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Notify;

use crate::state::{self, AppState};

/// The longest the loop sleeps (see the module note), and how long it waits with nothing to do.
const TICK: Duration = Duration::from_secs(60);
const IDLE: Duration = Duration::from_secs(300);
static SETTINGS_EPOCH: AtomicU64 = AtomicU64::new(0);

fn primer() -> &'static Mutex<Primer> {
    static PRIMER: OnceLock<Mutex<Primer>> = OnceLock::new();
    PRIMER.get_or_init(Mutex::default)
}

fn in_flight() -> &'static Mutex<HashSet<Provider>> {
    static FLIGHT: OnceLock<Mutex<HashSet<Provider>>> = OnceLock::new();
    FLIGHT.get_or_init(Mutex::default)
}

fn wake() -> &'static Notify {
    static WAKE: OnceLock<Notify> = OnceLock::new();
    WAKE.get_or_init(Notify::new)
}

/// Settings changed: look again now rather than at the next tick.
pub fn poke() {
    SETTINGS_EPOCH.fetch_add(1, Ordering::SeqCst);
    wake().notify_one();
}

pub fn start(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let delay = tick(&app);
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = wake().notified() => {}
            }
        }
    });
}

/// One look: note the coming resets, start whatever is due, and say how long until the next look.
fn tick(app: &AppHandle) -> Duration {
    let state = app.state::<AppState>();
    if state.mock {
        return IDLE;
    }
    let epoch = SETTINGS_EPOCH.load(Ordering::SeqCst);
    let settings = state.settings();
    let now = Utc::now();
    let calendar = Calendar::local();
    let hours = settings.primer_hours;

    let starting = starting(&settings);
    let live = state.store.live_readings();
    let refreshing = state.store.refreshing();
    let mut due = Vec::new();
    let mut delay = if starting.is_empty() { IDLE } else { TICK };
    {
        let mut primer = primer().lock().unwrap();
        let mut busy = in_flight().lock().unwrap();
        primer.sync(&starting, now);
        for &provider in &starting {
            let last = last_run(&settings, provider);
            primer.record(provider, reading(&live, provider), last, now);
            if busy.contains(&provider) || refreshing.contains(&provider.account_id()) {
                continue;
            }
            if let Some((at, _)) = primer.next_action(provider, last, now, &hours, &calendar) {
                if at <= now {
                    busy.insert(provider);
                    due.push(provider);
                }
                let wait = (at - now).to_std().unwrap_or_default().max(Duration::from_secs(MINIMUM_DELAY_SECONDS as u64));
                delay = delay.min(wait);
            }
        }
    }

    for provider in due {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            act(&app, provider, hours, epoch).await;
            in_flight().lock().unwrap().remove(&provider);
            wake().notify_one();
        });
    }
    delay
}

fn opted_in(settings: &AppSettings, provider: Provider) -> bool {
    settings.primed_providers.contains(provider.raw()) && settings.enabled_accounts.contains(&provider.account_id())
}

fn starting(settings: &AppSettings) -> BTreeSet<Provider> {
    PROVIDERS.into_iter().filter(|&provider| opted_in(settings, provider)).collect()
}

fn reading(readings: &[ProviderUsage], provider: Provider) -> Option<&ProviderUsage> {
    readings.iter().find(|usage| usage.account.provider == provider && usage.account.is_primary())
}

fn last_run(settings: &AppSettings, provider: Provider) -> Option<Run> {
    let time = *settings.primer_run_times.get(provider.raw())?;
    let started_at = time.is_finite().then(|| DateTime::from_timestamp_millis((time * 1000.0).round() as i64))??;
    let outcome = settings.primer_run_outcomes.get(provider.raw()).and_then(|value| Outcome::from_raw(value)).unwrap_or(Outcome::Sent);
    Some(Run { started_at, outcome })
}

async fn act(app: &AppHandle, provider: Provider, hours: PrimerHours, epoch: u64) {
    let state = app.state::<AppState>();
    let calendar = Calendar::local();
    let id = provider.account_id();
    let settings = state.settings();
    let now = Utc::now();
    let (action, initial) = {
        let mut primer = primer().lock().unwrap();
        primer.sync(&starting(&settings), now);
        if state.mock || settings.primer_hours != hours || SETTINGS_EPOCH.load(Ordering::SeqCst) != epoch
            || state.store.refreshing().contains(&id)
        {
            return;
        }
        let live = state.store.live_readings();
        let last = last_run(&settings, provider);
        let initial = reading(&live, provider);
        primer.record(provider, initial, last, now);
        (primer.claim(provider, last, now, &hours, &calendar), initial.cloned())
    };
    match action {
        None => return,
        Some(Action::Refresh) => {}
        Some(Action::Send) => {
            let environment = starter::Environment::from_env();
            let mut attempt = std::pin::pin!(starter::start(provider, &environment, Some(&settings.network_proxy)));
            let outcome = poll_fn(|cx| {
                // Codex can yield while looking up its model, before it launches the sending CLI.
                let current = state.settings.read().unwrap();
                let at = Utc::now();
                let live = state.store.live_readings();
                if SETTINGS_EPOCH.load(Ordering::SeqCst) != epoch
                    || !opted_in(&current, provider) || current.primer_hours != hours || !hours.contains(at, &calendar)
                    || current.sources.get(&id) != settings.sources.get(&id) || current.network_proxy != settings.network_proxy
                    || reading(&live, provider) != initial.as_ref()
                    || !reading(&live, provider).is_some_and(|u| {
                        u.state == UsageState::Live && !u.is_cached && u.origin != Some(UsageRoute::LocalStore)
                            && u.observed_at.is_some_and(|seen| seen <= at && at - seen <= chrono::Duration::seconds(IDLE_FRESHNESS_SECONDS))
                    })
                {
                    return Poll::Ready(Outcome::Failed);
                }
                attempt.as_mut().poll(cx)
            }).await;
            let run = Run { started_at: now, outcome };
            primer().lock().unwrap().finish(provider, run);
            record_run(app, provider, run);
        }
    }
    let current = state.settings();
    if opted_in(&current, provider) && current.primer_hours == hours && (action == Some(Action::Send) || SETTINGS_EPOCH.load(Ordering::SeqCst) == epoch) {
        state.store.refresh(current, &id).await;
        state::emit_usage(app);
    }
}

/// `primerRunTimes` / `primerRunOutcomes`: what the pane's "Last started" row shows.
fn record_run(app: &AppHandle, provider: Provider, run: Run) {
    let state = app.state::<AppState>();
    loop {
        let previous = state.settings();
        let mut settings = (*previous).clone();
        settings.primer_run_outcomes.insert(provider.raw().to_string(), run.outcome.raw().to_string());
        settings.primer_run_times.insert(provider.raw().to_string(), run.started_at.timestamp_millis() as f64 / 1000.0);
        if state.try_save_settings(&previous, settings.clone()).is_ok() {
            let _ = app.emit("settings-changed", &settings);
            break;
        }
        if std::sync::Arc::ptr_eq(&previous, &state.settings()) {
            eprintln!("Pulse could not save the {} window starter attempt", provider.raw());
            break;
        }
    }
}

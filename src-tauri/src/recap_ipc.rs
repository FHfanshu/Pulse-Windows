//! The recap report and window over IPC.
//!
//! Like the rest of Token spend, nothing is read while reading is switched off. The ledgers are
//! kept for half an hour (or until the next day, or until the window is shown again) so moving
//! between periods does not scan the transcripts each time; they are dropped when the recap
//! window closes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use pulse_core::recap::periods::{self, Offer};
use pulse_core::recap::{self, Period, Report};
use pulse_core::spend::prices::PriceTable;
use pulse_core::spend::transcripts::Sources;
use pulse_core::spend::{self, Calendar, Ledger, ModelPrices, SpendAgent};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

use crate::state::AppState;

pub const LABEL: &str = "recap";

/// How long a read of the ledgers is trusted: a running month's "to date" must not stop where the
/// first read did.
const FRESH_FOR: Duration = Duration::from_secs(30 * 60);

struct Kept {
    read_at: Instant,
    day: NaiveDate,
    snapshot: Arc<PricedLedgers>,
}

struct PricedLedgers {
    prices: PriceTable,
    ledgers: HashMap<SpendAgent, Ledger>,
}

impl PricedLedgers {
    fn report(&self, period: Period, now: DateTime<Utc>, calendar: &Calendar) -> Option<Report> {
        recap::build(period, &self.ledgers, &self.prices, now, calendar).map(Report::of)
    }
}

impl Kept {
    fn matches(&self, day: NaiveDate, prices: &PriceTable) -> bool {
        self.read_at.elapsed() < FRESH_FOR && self.day == day && self.snapshot.prices == *prices
    }
}

struct Cache {
    generation: u64,
    kept: Option<Kept>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache { generation: 0, kept: None });

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

fn forget() {
    if let Ok(mut cache) = CACHE.lock() {
        cache.generation = cache.generation.wrapping_add(1);
        cache.kept = None;
    }
}

/// Every ledger and the report's price-derived insights use the same table.
fn ledgers(now: DateTime<Utc>, calendar: &Calendar, can_read: impl Fn() -> bool) -> Option<Arc<PricedLedgers>> {
    static SCAN: Mutex<()> = Mutex::new(());
    let _scan = SCAN.lock().ok()?;
    if !can_read() {
        return None;
    }
    let dir = pulse_core::paths::data_dir();
    let prices = ModelPrices::cached(&dir);
    let today = calendar.date(now);
    let generation = {
        let cache = CACHE.lock().ok()?;
        if let Some(kept) = cache.kept.as_ref().filter(|kept| kept.matches(today, &prices)) {
            return Some(kept.snapshot.clone());
        }
        cache.generation
    };
    let sources = Sources::from_env(&home());
    let mut read = HashMap::new();
    for agent in SpendAgent::ALL.iter().copied().filter(|agent| agent.is_present(&sources)) {
        if !can_read() {
            return None;
        }
        read.insert(agent, spend::sources::read_agent(agent, &sources, &dir, calendar, &prices));
    }
    if !can_read() {
        return None;
    }
    let snapshot = Arc::new(PricedLedgers { prices, ledgers: read });
    if let Ok(mut cache) = CACHE.lock() {
        if cache.generation == generation {
            cache.kept = Some(Kept { read_at: Instant::now(), day: today, snapshot: snapshot.clone() });
        }
    }
    Some(snapshot)
}

const SPEND_OFF: &str = "Token spend reading is off. Turn it on in Settings, then run this again.";
const COMMAND_USAGE: &str = "usage: pulse --recap [YYYY-MM-DD | week-YYYY-MM-DD | YYYY-MM | YYYY]";

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CommandSettings {
    reads_token_spend: bool,
    recap_hides_projects: bool,
}

fn read_command_settings(path: &Path) -> Result<CommandSettings, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "Could not parse local recap settings.".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(CommandSettings::default()),
        Err(error) => Err(format!("Could not read local recap settings: {error}")),
    }
}

/// Headless `--recap`. An omitted key selects the current local month.
/// The caller owns argument dispatch and writes the returned JSON or error.
pub fn command(key: Option<&str>) -> Result<serde_json::Value, String> {
    let path = pulse_core::paths::data_dir().join("settings.json");
    let settings = || read_command_settings(&path);
    let now = Utc::now();
    let calendar = Calendar::local();
    command_report(key, now, &calendar, settings, || {
        ledgers(now, &calendar, || settings().is_ok_and(|settings| settings.reads_token_spend))
    })
}

fn command_report(
    key: Option<&str>,
    now: DateTime<Utc>,
    calendar: &Calendar,
    settings: impl Fn() -> Result<CommandSettings, String>,
    read_ledgers: impl FnOnce() -> Option<Arc<PricedLedgers>>,
) -> Result<serde_json::Value, String> {
    let project_privacy = || {
        let settings = settings()?;
        if !settings.reads_token_spend {
            return Err(SPEND_OFF.to_string());
        }
        Ok(settings.recap_hides_projects)
    };
    let hide_before_read = project_privacy()?;
    let period = match key {
        Some(key) => Period::from_key(key).ok_or_else(|| COMMAND_USAGE.to_string())?,
        None => {
            let today = calendar.date(now);
            Period::Month { year: today.year(), month: today.month() }
        }
    };
    let snapshot = read_ledgers();
    let hide_after_read = project_privacy()?;
    let mut report = snapshot.ok_or_else(|| "Could not read the recap ledgers.".to_string())?
        .report(period, now, calendar)
        .ok_or_else(|| "Could not build the recap.".to_string())?;
    if hide_before_read || hide_after_read {
        for (index, project) in report.recap.projects.iter_mut().enumerate() {
            project.name = format!("Project {}", index + 1);
        }
    }
    serde_json::to_value(report).map_err(|error| error.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecapPayload {
    /// Which periods to offer, and the ones to open on.
    pub offer: Offer,
    /// The report for the asked-for period (or the default month).
    pub report: Report,
}

/// One period's recap with the cards' facts. `None` while Token spend reading is off. `period` is
/// a period key or a kind alias; absent, the default month.
#[tauri::command]
pub async fn recap_report(app: AppHandle, state: State<'_, AppState>, period: Option<String>) -> Result<Option<RecapPayload>, String> {
    if !state.settings().reads_token_spend {
        return Ok(None);
    }
    let asked = match period.as_deref() {
        None | Some("day" | "week" | "month" | "year") => None,
        Some(key) => Some(Period::from_key(key).ok_or_else(|| format!("not a recap period: {key}"))?),
    };
    tauri::async_runtime::spawn_blocking(move || {
        let calendar = Calendar::local();
        let now = Utc::now();
        let Some(snapshot) = ledgers(now, &calendar, || app.state::<AppState>().settings().reads_token_spend) else { return Ok(None) };
        let earliest = periods::earliest(&snapshot.ledgers, &calendar);
        let offer = Offer::for_calendar(earliest, now, &calendar);
        let period = asked.or_else(|| {
            let key = match period.as_deref() {
                Some("day") => &offer.default_day,
                Some("week") => &offer.default_week,
                Some("year") => &offer.default_year,
                _ => &offer.default_month,
            };
            Period::from_key(key)
        }).ok_or_else(|| "not a recap period".to_string())?;
        let report = snapshot.report(period, now, &calendar)
            .ok_or_else(|| "not a recap period".to_string())?;
        Ok(Some(RecapPayload { offer, report }))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Open the recap window on a period key or kind alias when given, else on the default
/// month. A window already open is brought forward and told to move.
///
/// Async on purpose: building a webview window inside a synchronous command blocks the main thread
/// WebView2 needs on Windows, and the new window stays white.
#[tauri::command]
pub async fn open_recap(app: AppHandle, period: Option<String>) {
    show_recap(&app, period);
}

pub fn show_recap(app: &AppHandle, period: Option<String>) {
    let app = app.clone();
    // Shown again means read again.
    forget();
    let period = period.filter(|key| matches!(key.as_str(), "day" | "week" | "month" | "year") || Period::from_key(key).is_some());
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        let _ = app.emit_to(LABEL, "recap-open", period);
        return;
    }
    let path = match &period {
        Some(key) => format!("recap.html?period={key}"),
        None => "recap.html".to_string(),
    };
    let built = WebviewWindowBuilder::new(&app, LABEL, WebviewUrl::App(path.into()))
        .title("Pulse Recap")
        .inner_size(1040.0, 720.0)
        .min_inner_size(860.0, 560.0)
        .center()
        .build();
    if let Err(e) = &built {
        eprintln!("recap window: {e}");
    }
    if let Ok(window) = built {
        window.on_window_event(|event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                forget();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use pulse_core::spend::ledger::{price_buckets, slot_key, Buckets, Origin};
    use pulse_core::spend::record::{build_ledger, AgentUsageRecord};
    use pulse_core::spend::{ModelPrice, TokenTally};

    use super::*;

    #[test]
    fn command_requires_opt_in_and_validates_the_key_before_opening_ledgers() {
        let calendar = Calendar::utc(2);
        let now = Utc.with_ymd_and_hms(2026, 10, 3, 12, 0, 0).unwrap();
        let never_read = || panic!("refused commands must leave ledgers alone");
        assert_eq!(
            command_report(Some("bad key"), now, &calendar, || serde_json::from_str("{}").map_err(|e| e.to_string()), never_read),
            Err(SPEND_OFF.to_string()),
        );
        for key in ["week", "2026-02-30", "week-2026-10"] {
            let enabled = || Ok(CommandSettings { reads_token_spend: true, recap_hides_projects: false });
            assert_eq!(command_report(Some(key), now, &calendar, enabled, never_read), Err(COMMAND_USAGE.to_string()));
        }
    }

    #[test]
    fn command_serializes_calendar_periods_and_redacts_projects_on_request() {
        let calendar = Calendar::utc(2);
        let now = Utc.with_ymd_and_hms(2026, 10, 3, 12, 0, 0).unwrap();
        let at = Utc.with_ymd_and_hms(2026, 9, 30, 12, 0, 0).unwrap();
        let record = AgentUsageRecord::new(at, "test-model", TokenTally::new(150, 0, 0, 0))
            .session("session-1").project("private-project");
        let prices = PriceTable::new();
        let ledger = build_ledger(&[record], &prices, "claudeCode", None, &calendar, Origin::LocalTranscripts);
        let snapshot = Arc::new(PricedLedgers { prices, ledgers: HashMap::from([(SpendAgent::ClaudeCode, ledger)]) });
        let hidden = || serde_json::from_str(r#"{"readsTokenSpend":true,"recapHidesProjects":true}"#).map_err(|e| e.to_string());
        let visible = || Ok(CommandSettings { reads_token_spend: true, recap_hides_projects: false });

        for (key, period, start, end, tokens) in [
            (Some("2026-09-30"), "2026-09-30", "2026-09-30", "2026-10-01", 150),
            (Some("week-2026-09-29"), "week-2026-09-29", "2026-09-29", "2026-10-04", 150),
            (Some("2026-09"), "2026-09", "2026-09-01", "2026-10-01", 150),
            (Some("2026"), "2026", "2026-01-01", "2026-10-04", 150),
            (None, "2026-10", "2026-10-01", "2026-10-04", 0),
        ] {
            let report = command_report(key, now, &calendar, hidden, || Some(snapshot.clone())).unwrap();
            assert_eq!(report["period"], period);
            assert_eq!(report["start"], start);
            assert_eq!(report["end"], end);
            assert_eq!(report["tokens"], tokens);
            assert!(report.get("cost").is_none());
            if tokens > 0 {
                assert_eq!(report["projects"][0]["name"], "Project 1");
                assert_eq!(report["projects"][0]["tokens"], tokens);
                assert!(!report.to_string().contains("private-project"));
            }
        }
        let report = command_report(Some("2026-09"), now, &calendar, visible, || Some(snapshot)).unwrap();
        assert_eq!(report["projects"][0]["name"], "private-project");
    }

    #[test]
    fn an_override_invalidates_a_fresh_snapshot_and_keeps_cost_and_savings_in_one_revision() {
        let calendar = Calendar::utc(2);
        let now = DateTime::from_timestamp(1_789_372_800, 0).unwrap();
        let day = calendar.date(now);
        let period = Period::Day(day);
        let buckets: Buckets = HashMap::from([(
            slot_key(now, &calendar),
            HashMap::from([("test-model".to_string(), TokenTally::new(1_000_000, 0, 1_000_000, 1_000_000))]),
        )]);
        let snapshot = |rate| {
            let prices = PriceTable::from([("test-model".into(), ModelPrice::new(rate, rate, Some(rate / 4.0), None, None))]);
            let ledger = price_buckets(&buckets, &prices, &calendar, None, &HashMap::new());
            Arc::new(PricedLedgers { prices, ledgers: HashMap::from([(SpendAgent::ClaudeCode, ledger)]) })
        };
        let kept = Kept { read_at: Instant::now(), day, snapshot: snapshot(1.0) };
        let revised = snapshot(2.0);
        assert!(kept.matches(day, &kept.snapshot.prices));
        assert!(!kept.matches(day, &revised.prices));
        let original = kept.snapshot.report(period, now, &calendar).unwrap().recap;
        let updated = revised.report(period, now, &calendar).unwrap().recap;
        assert_eq!((original.cost, original.cache_savings), (Some(2.25), Some(0.75)));
        assert_eq!((updated.cost, updated.cache_savings), (Some(4.5), Some(1.5)));
    }
}

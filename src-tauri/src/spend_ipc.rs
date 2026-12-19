//! Token spend over IPC: the Token spend pane, the detailed card's activity
//! section and prompt-cache countdowns. Reading transcripts is blocking work and
//! runs on the blocking pool. Nothing here reads anything while Token spend is
//! switched off (upstream: local records are read only with Token spend on).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use pulse_core::recap::periods;
use pulse_core::spend::{
    self, activity::{ActivityDay, TokenActivity, Week}, model_summary::ModelSpendSummary, summary::SpendSummary, Calendar, Ledger,
    LedgerDay, PromptCacheReading, SpendAgent,
};
use pulse_core::Provider;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::state::AppState;

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

/// The last finished scan (upstream `AgentLedgers.kept`): ledgers, not transcripts. One snapshot,
/// replaced and never copied; dropped when Token spend is switched off or the Settings window goes
/// (`spend_release`).
struct Snapshot {
    ledgers: HashMap<SpendAgent, Ledger>,
    /// Sources that are present: installed, or used at least once.
    present: Vec<SpendAgent>,
    at: DateTime<Utc>,
}

struct KeptScan {
    generation: u64,
    snapshot: Option<Arc<Snapshot>>,
}

impl KeptScan {
    fn release(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.snapshot = None;
    }
}

struct OverviewCache {
    scan: Mutex<()>,
    kept: Mutex<KeptScan>,
}

impl OverviewCache {
    const fn new() -> Self {
        Self { scan: Mutex::new(()), kept: Mutex::new(KeptScan { generation: 0, snapshot: None }) }
    }

    fn generation(&self) -> u64 {
        self.kept.lock().unwrap().generation
    }

    fn snapshot(
        &self, generation: u64, now: DateTime<Utc>, rescan: bool,
        enabled: impl Fn() -> bool, read: impl FnOnce(bool, &dyn Fn() -> bool) -> Option<Snapshot>,
    ) -> Option<Arc<Snapshot>> {
        let _scan = self.scan.lock().unwrap();
        let show_progress = {
            let kept = self.kept.lock().unwrap();
            if kept.generation != generation || !enabled() {
                return None;
            }
            if let Some(snapshot) = &kept.snapshot {
                if !rescan && (now - snapshot.at).num_seconds() < PANE_FRESHNESS_SECONDS {
                    return Some(snapshot.clone());
                }
            }
            rescan || kept.snapshot.is_none()
        };

        let current = || self.generation() == generation && enabled();
        let snapshot = read(show_progress, &current);
        let mut kept = self.kept.lock().unwrap();
        if kept.generation != generation || !enabled() {
            // A reader already running during release may have put its message index back.
            spend::sources::release_message_revisions();
            return None;
        }
        let snapshot = Arc::new(snapshot?);
        kept.snapshot = Some(snapshot.clone());
        Some(snapshot)
    }
}

static OVERVIEW: OverviewCache = OverviewCache::new();

/// A kept scan younger than this is shown and not reread when the pane opens
/// (upstream `SpendWarmer.paneFreshness`).
const PANE_FRESHNESS_SECONDS: i64 = 2 * 60;

/// "Reading Codex…", 1/2: which agent the scan is on.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Progress {
    agent: SpendAgent,
    /// The product name, so the row can be drawn before the first overview has arrived.
    name: &'static str,
    index: usize,
    total: usize,
}

/// Reads every present agent's ledger and keeps the result. `app` is given for a visible scan,
/// which reports its progress; a quiet one (rereading behind figures already on screen) is not.
fn scan(app: Option<&AppHandle>, refresh: bool, current: &dyn Fn() -> bool) -> Option<Snapshot> {
    if !current() {
        return None;
    }
    let now = Utc::now();
    let present = spend::present_agents(&home());
    let mut ledgers = HashMap::new();
    for (index, agent) in present.iter().enumerate() {
        if !current() {
            return None;
        }
        if let Some(app) = app {
            let _ = app.emit("spend-progress", Progress { agent: *agent, name: agent.display_name(), index, total: present.len() });
        }
        ledgers.insert(*agent, spend::sources::read_agent_now_with_refresh(*agent, &home(), now, refresh));
    }
    Some(Snapshot { ledgers, present, at: now })
}

/// Lets the kept scan go: Token spend was switched off, or the Settings window closed.
#[tauri::command]
pub fn spend_release() {
    let mut kept = OVERVIEW.kept.lock().unwrap();
    kept.release();
    spend::sources::release_message_revisions();
}

/// One transcript's row in the session list. The session's own quarter-hours stay behind: the
/// pane draws none of them, and they are most of a session's size.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOut {
    pub agent: SpendAgent,
    pub title: Option<String>,
    pub is_review: bool,
    /// The project as the list shows it (it can carry a parent folder where names collide).
    pub project: Option<String>,
    pub end: DateTime<Utc>,
    pub tokens: i64,
    pub cost: f64,
    pub unpriced_tokens: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectOut {
    pub name: String,
    pub tokens: i64,
    pub cost: f64,
    pub unpriced_tokens: i64,
    pub sessions: usize,
    pub last_used: DateTime<Utc>,
}

/// The project and session lists of the summary on screen: newest sessions first, heaviest
/// projects first.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Lists {
    pub projects: Vec<ProjectOut>,
    pub sessions: Vec<SessionOut>,
}

impl Lists {
    fn of(summary: &SpendSummary) -> Self {
        Self {
            projects: summary
                .projects
                .iter()
                .map(|p| ProjectOut {
                    name: p.name.clone(),
                    tokens: p.tokens,
                    cost: p.cost,
                    unpriced_tokens: p.unpriced_tokens,
                    sessions: p.sessions,
                    last_used: p.last_used,
                })
                .collect(),
            sessions: summary
                .sessions
                .iter()
                .map(|row| SessionOut {
                    agent: row.agent,
                    title: row.session.title.clone(),
                    is_review: row.session.is_review,
                    project: summary.project_name(row),
                    end: row.session.end,
                    tokens: row.session.tokens,
                    cost: row.session.cost,
                    unpriced_tokens: row.session.unpriced_tokens,
                })
                .collect(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpendOverview {
    /// Every agent added up.
    pub summary: SpendSummary,
    /// The selected span, over the focused agent when there is one, else over all of them.
    pub activity: TokenActivity,
    /// The same span for the focused agent alone; present only when `agent` was asked for.
    pub agent: Option<SpendSummary>,
    /// One model's figures, narrowed to the focused agent first; present only when `model` was asked for.
    pub model: Option<ModelSpendSummary>,
    /// The project and session lists of the summary on screen (the agent's when one is focused);
    /// absent while a model is, which draws neither.
    pub lists: Option<Lists>,
    /// Present sources that produced no records at all, named together at the foot of the combined
    /// page so a silent source is not mistaken for a zero reading.
    pub no_records: Vec<SpendAgent>,
    /// Whether any present source held compressed history a reader could not decode.
    pub has_read_limitations: bool,
    /// Every agent the pane can name (id, product name, mark), so a new source needs no change in
    /// the UI to be listed, named and drawn.
    pub agents: Vec<AgentInfo>,
    /// The periods the two recap buttons open, as keys ("2026-09", "2026"): the ones the recap
    /// window would open on by itself (`RecapPeriods.defaultMonth` / `defaultYear`).
    pub recap: RecapKeys,
}

/// One agent as the UI names and draws it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub id: SpendAgent,
    pub name: &'static str,
    /// The file stem of its mark in `assets/icons`, where the set has one.
    pub icon: Option<&'static str>,
}

impl AgentInfo {
    fn all() -> Vec<AgentInfo> {
        SpendAgent::ALL.iter().map(|a| AgentInfo { id: *a, name: a.display_name(), icon: a.icon_resource() }).collect()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecapKeys {
    pub month: String,
    pub year: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SpendPeriod {
    Today,
    Week,
    Month,
    Quarter,
    ThisMonth,
    LastMonth,
    ThisYear,
    All,
    Custom { first: String, last: String },
}

type SpendBounds = Option<(DateTime<Utc>, DateTime<Utc>)>;

impl SpendPeriod {
    /// Local midnights, with an exclusive end. None includes the full recorded history.
    fn bounds(&self, now: DateTime<Utc>, calendar: &Calendar) -> Result<SpendBounds, String> {
        let today = calendar.date(now);
        let month = today.with_day(1).unwrap();
        let tomorrow = today.succ_opt().unwrap();
        let (first, end) = match self {
            Self::Today => (today, tomorrow),
            Self::Week => (today - chrono::Days::new(6), tomorrow),
            Self::Month => (today - chrono::Days::new(29), tomorrow),
            Self::Quarter => (today - chrono::Days::new(89), tomorrow),
            Self::ThisMonth => (month, tomorrow),
            Self::LastMonth => (month.pred_opt().unwrap().with_day(1).unwrap(), month),
            Self::ThisYear => (today.with_ordinal(1).unwrap(), tomorrow),
            Self::All => return Ok(None),
            Self::Custom { first, last } => {
                let parse = |value: &str| {
                    NaiveDate::parse_from_str(value, "%Y-%m-%d").ok().filter(|date| {
                        value.len() == 10 && date.year() >= 1 && date.format("%Y-%m-%d").to_string() == value
                    })
                };
                let (first, last) = parse(first).zip(parse(last))
                    .filter(|(first, last)| first <= last && *last <= today)
                    .ok_or_else(|| "Invalid custom spend dates".to_string())?;
                (first, last.succ_opt().unwrap())
            }
        };
        Ok(Some((calendar.midnight(first), calendar.midnight(end))))
    }
}

fn summarize(ledgers: &HashMap<SpendAgent, Ledger>, bounds: SpendBounds, now: DateTime<Utc>, calendar: &Calendar) -> SpendSummary {
    match bounds {
        Some((start, end)) => SpendSummary::of_range(ledgers, start, end, now, calendar),
        None => SpendSummary::of(ledgers, None, now, calendar),
    }
}

fn summarize_model(ledgers: &HashMap<SpendAgent, Ledger>, name: &str, bounds: SpendBounds, now: DateTime<Utc>, calendar: &Calendar) -> ModelSpendSummary {
    match bounds {
        Some((start, end)) => ModelSpendSummary::of_range(ledgers, name, start, end, now, calendar),
        None => ModelSpendSummary::of(ledgers, name, None, now, calendar),
    }
}

fn summarize_activity(summary: &SpendSummary, ledgers: &HashMap<SpendAgent, Ledger>, calendar: &Calendar) -> TokenActivity {
    let first = ledgers.values().filter(|ledger| ledger.origin.supports_token_spend())
        .filter_map(|ledger| ledger.days.iter().find(|day| day.tokens > 0).map(|day| day.date)).min();
    let Some(first) = first else { return TokenActivity::default() };
    let mut activity = TokenActivity { has_partial_counts: summary.has_partial_counts, ..TokenActivity::default() };
    let mut busy = Vec::new();
    for day in &summary.days {
        let start = calendar.week_start(day.date);
        if activity.weeks.last().is_none_or(|week| week.start != start) {
            activity.weeks.push(Week { start, days: vec![None; 7], unrecorded: vec![false; 7] });
        }
        let row = ((calendar.weekday(day.date) + 7 - calendar.first_weekday) % 7) as usize;
        let week = activity.weeks.last_mut().unwrap();
        if day.date < first {
            week.unrecorded[row] = true;
        } else {
            week.days[row] = Some(ActivityDay { date: day.date, tokens: day.tokens });
        }
        if day.tokens > 0 {
            busy.push(day.tokens);
        }
    }
    busy.sort_unstable();
    activity.total = busy.iter().sum();
    activity.active_days = busy.len();
    if !busy.is_empty() {
        activity.cuts = (1..=3).map(|quarter| busy[(busy.len() * quarter).div_ceil(4) - 1]).collect();
    }
    activity
}

/// The Token spend pane: combined and per-agent figures for the selected period.
/// `agent` and `model` ask for the drill-downs. Everything is counted from the same ledgers with
/// one `now` and one calendar, so a detail always adds up to the row it was opened from.
///
/// The scan is kept between calls: a sidebar visit or a new span reuses it, and only `rescan` (or
/// a scan older than two minutes, which is read again without the progress row) reads again.
#[tauri::command]
pub async fn spend_overview(
    app: AppHandle,
    state: State<'_, AppState>,
    period: SpendPeriod,
    agent: Option<SpendAgent>,
    model: Option<String>,
    rescan: bool,
) -> Result<Option<SpendOverview>, String> {
    let generation = {
        let mut kept = OVERVIEW.kept.lock().unwrap();
        if !state.settings().reads_token_spend {
            kept.release();
            spend::sources::release_message_revisions();
            return Ok(None);
        }
        kept.generation
    };
    let now = Utc::now();
    let calendar = Calendar::local();
    let bounds = period.bounds(now, &calendar)?;
    tauri::async_runtime::spawn_blocking(move || {
        let enabled = || app.state::<AppState>().settings().reads_token_spend;
        let snapshot = OVERVIEW.snapshot(generation, now, rescan, enabled, |show_progress, current| {
            scan(show_progress.then_some(&app), rescan, current)
        })?;
        let mut summary = summarize(&snapshot.ledgers, bounds, now, &calendar);
        let narrowed: HashMap<SpendAgent, Ledger> = match agent {
            Some(a) => snapshot.ledgers.iter().filter(|(k, _)| **k == a).map(|(k, v)| (*k, v.clone())).collect(),
            None => HashMap::new(),
        };
        let scope = if agent.is_some() { &narrowed } else { &snapshot.ledgers };
        let mut focused = agent.map(|_| summarize(scope, bounds, now, &calendar));
        let activity = summarize_activity(focused.as_ref().unwrap_or(&summary), scope, &calendar);

        // The lists of the summary on screen only, and none under a model.
        let lists = match (&model, &focused) {
            (Some(_), _) => None,
            (None, Some(f)) => Some(Lists::of(f)),
            (None, None) => Some(Lists::of(&summary)),
        };
        // Every session carries its quarter-hours, and the pane draws them nowhere.
        for s in std::iter::once(&mut summary).chain(focused.as_mut()) {
            s.sessions = Vec::new();
            s.projects = Vec::new();
        }
        let no_records = snapshot
            .present
            .iter()
            .copied()
            .filter(|a| snapshot.ledgers.get(a).is_none_or(|l| l.all_time().tokens == 0))
            .collect();
        if OVERVIEW.generation() != generation || !enabled() {
            return None;
        }
        Some(SpendOverview {
            summary,
            activity,
            agent: focused,
            model: model.map(|name| summarize_model(scope, &name, bounds, now, &calendar)),
            lists,
            no_records,
            has_read_limitations: snapshot.ledgers.values().any(|l| l.has_read_limitations),
            agents: AgentInfo::all(),
            recap: {
                let earliest = periods::earliest(&snapshot.ledgers, &calendar);
                let offer = periods::Offer::of(earliest, calendar.date(now));
                RecapKeys { month: offer.default_month, year: offer.default_year }
            },
        })
    })
    .await
    .map_err(|e| e.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Figure {
    pub tokens: i64,
    pub cost: f64,
}

/// What the detailed card's activity section draws for one provider.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CardSpend {
    pub today: Figure,
    pub week: Figure,
    pub month: Figure,
    /// 31 days, oldest first, today last.
    pub days: Vec<LedgerDay>,
    pub top_model: Option<(String, f64)>,
    pub cache_hit_rate: Option<f64>,
    pub currency: Option<String>,
}

const SPAN: usize = 31;
const TOP_MODEL_SPAN: usize = 7;

#[tauri::command]
pub async fn card_spend(state: State<'_, AppState>, provider: String) -> Result<Option<CardSpend>, String> {
    let Some(provider) = Provider::from_raw(&provider) else { return Ok(None) };
    if !state.settings().reads_token_spend || !spend::supports_card(provider) {
        return Ok(None);
    }
    tauri::async_runtime::spawn_blocking(move || {
        let now = Utc::now();
        let ledger = spend::read_card_ledger(provider, &home(), now)?;
        let figure = |t: spend::ledger::SpanTotal| Figure { tokens: t.tokens, cost: t.cost };
        Some(CardSpend {
            today: ledger.today(now).map(|d| Figure { tokens: d.tokens, cost: d.cost }).unwrap_or(Figure { tokens: 0, cost: 0.0 }),
            week: figure(ledger.total(7, now)),
            month: figure(ledger.total(SPAN, now)),
            days: ledger.recent(SPAN, now),
            top_model: ledger.top_model(TOP_MODEL_SPAN, now),
            cache_hit_rate: ledger.cache_hit_rate(SPAN, now),
            currency: ledger.currency.clone(),
        })
    })
    .await
    .map_err(|e| e.to_string())
}

/// The providers whose detailed card has spend to show: the two with transcripts and every one
/// an agent borrows the name of. No IO.
#[tauri::command]
pub fn spend_card_providers() -> Vec<String> {
    Provider::ALL.iter().copied().filter(|p| spend::supports_card(*p)).map(|p| p.raw().to_string()).collect()
}

#[tauri::command]
pub async fn prompt_cache(state: State<'_, AppState>, provider: String) -> Result<Option<PromptCacheReading>, String> {
    let Some(provider) = Provider::from_raw(&provider) else { return Ok(None) };
    if !state.settings().reads_token_spend {
        return Ok(None);
    }
    tauri::async_runtime::spawn_blocking(move || Some(spend::prompt_cache(provider, &home(), Utc::now())))
        .await
        .map_err(|e| e.to_string())
}

/// Keep the price table current (models.dev, refetched when older than a day).
pub fn start_price_refresh(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let settings = app.state::<AppState>().settings();
            let _ = spend::refresh_prices(settings).await;
            tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, LocalResult, NaiveDateTime, TimeZone};
    use pulse_core::spend::{ledger::{Session, Slot}, TokenTally};
    use std::sync::atomic::{AtomicBool, Ordering};

    fn utc(day: &str) -> DateTime<Utc> {
        format!("{day}T00:00:00Z").parse().unwrap()
    }

    fn custom(first: &str, last: &str) -> SpendPeriod {
        serde_json::from_value(serde_json::json!({"kind": "custom", "first": first, "last": last})).unwrap()
    }

    #[test]
    fn a_queued_scan_rechecks_permission_after_acquiring_the_scan_lock() {
        let cache = OverviewCache::new();
        let enabled = AtomicBool::new(true);
        let now = utc("2026-01-02");
        let queued = cache.generation();
        let lock = cache.scan.lock().unwrap();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| cache.snapshot(queued, now, false, || enabled.load(Ordering::SeqCst), |_, _| {
                panic!("disabled scan must not read local records")
            }));
            enabled.store(false, Ordering::SeqCst);
            drop(lock);
            assert!(worker.join().unwrap().is_none());
        });
        assert!(cache.kept.lock().unwrap().snapshot.is_none());
    }

    #[test]
    fn release_discards_inflight_and_queued_scans_and_the_next_read_uses_new_prices() {
        use pulse_core::spend::{ledger::Origin, prices::{ModelPrice, PriceTable}, record::{build_ledger, AgentUsageRecord}};

        let cache = OverviewCache::new();
        let now = utc("2026-01-02");
        let price = |rate| {
            let calendar = Calendar::utc(2);
            let record = AgentUsageRecord::new(now, "model", TokenTally::new(1_000_000, 0, 0, 0));
            let rates = PriceTable::from([("model".to_string(), ModelPrice::new(rate, 0.0, None, None, None))]);
            let ledger = build_ledger(&[record], &rates, "test", None, &calendar, Origin::LocalTranscripts);
            Snapshot { ledgers: HashMap::from([(SpendAgent::OpenCode, ledger)]), present: vec![SpendAgent::OpenCode], at: now }
        };
        let queued = cache.generation();
        let before = cache.snapshot(queued, now, false, || true, |_, _| Some(price(1.0))).unwrap();
        assert_eq!(before.ledgers[&SpendAgent::OpenCode].all_time().cost, 1.0);

        let stale = cache.snapshot(queued, now, true, || true, |_, current| {
            assert!(current());
            cache.kept.lock().unwrap().release();
            assert!(!current());
            Some(price(1.0))
        });
        assert!(stale.is_none());
        assert!(cache.kept.lock().unwrap().snapshot.is_none());
        assert!(cache.snapshot(queued, now, false, || true, |_, _| panic!("released scan must not read")).is_none());

        let next = cache.generation();
        let after = cache.snapshot(next, now, false, || true, |_, _| Some(price(2.0))).unwrap();
        assert_eq!(after.ledgers[&SpendAgent::OpenCode].all_time().cost, 2.0);
        let reused = cache.snapshot(next, now, false, || true, |_, _| panic!("fresh scan should be reused")).unwrap();
        assert!(Arc::ptr_eq(&after, &reused));
    }

    #[test]
    fn presets_use_local_calendar_days_including_a_previous_december() {
        let calendar = Calendar::with_zone(FixedOffset::west_opt(5 * 3600).unwrap(), 2);
        let now = utc("2026-01-02"); // Still January 1 locally.
        for (period, first, end) in [
            (SpendPeriod::Today, "2026-01-01", "2026-01-02"),
            (SpendPeriod::Week, "2025-12-26", "2026-01-02"),
            (SpendPeriod::Month, "2025-12-03", "2026-01-02"),
            (SpendPeriod::Quarter, "2025-10-04", "2026-01-02"),
            (SpendPeriod::ThisMonth, "2026-01-01", "2026-01-02"),
            (SpendPeriod::LastMonth, "2025-12-01", "2026-01-01"),
            (SpendPeriod::ThisYear, "2026-01-01", "2026-01-02"),
        ] {
            let midnight = |day| utc(day) + chrono::TimeDelta::hours(5);
            assert_eq!(period.bounds(now, &calendar).unwrap(), Some((midnight(first), midnight(end))));
        }
        assert!(SpendPeriod::All.bounds(now, &calendar).unwrap().is_none());
        let period: SpendPeriod = serde_json::from_str(r#"{"kind":"thisMonth"}"#).unwrap();
        assert!(matches!(period, SpendPeriod::ThisMonth));
    }

    #[test]
    fn custom_rejects_invalid_reversed_and_future_dates() {
        let calendar = Calendar::utc(2);
        let now = utc("2026-03-10");
        for (first, last) in [("2026-02-29", "2026-03-01"), ("2026-3-01", "2026-03-01"),
            ("2026-03-03", "2026-03-02"), ("2026-03-10", "2026-03-11"), ("", "2026-03-01")] {
            assert!(custom(first, last).bounds(now, &calendar).is_err());
        }
        assert_eq!(custom("2024-02-29", "2024-02-29").bounds(now, &calendar).unwrap(),
            Some((utc("2024-02-29"), utc("2024-03-01"))));
    }

    // A fixed rule skipping 00:00–00:59 on March 8, independent of the host zone.
    #[derive(Clone)]
    struct MidnightSpringForward;

    impl TimeZone for MidnightSpringForward {
        type Offset = FixedOffset;

        fn from_offset(_: &Self::Offset) -> Self { Self }

        #[allow(deprecated)]
        fn offset_from_local_date(&self, date: &NaiveDate) -> LocalResult<Self::Offset> {
            self.offset_from_local_datetime(&date.and_hms_opt(12, 0, 0).unwrap())
        }

        fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<Self::Offset> {
            let start = utc("2026-03-08").naive_utc();
            if *local < start {
                LocalResult::Single(FixedOffset::east_opt(0).unwrap())
            } else if *local < start + chrono::TimeDelta::hours(1) {
                LocalResult::None
            } else {
                LocalResult::Single(FixedOffset::east_opt(3600).unwrap())
            }
        }

        #[allow(deprecated)]
        fn offset_from_utc_date(&self, date: &NaiveDate) -> Self::Offset {
            self.offset_from_utc_datetime(&date.and_hms_opt(0, 0, 0).unwrap())
        }

        fn offset_from_utc_datetime(&self, at: &NaiveDateTime) -> Self::Offset {
            FixedOffset::east_opt(if *at < utc("2026-03-08").naive_utc() { 0 } else { 3600 }).unwrap()
        }
    }

    #[test]
    fn custom_bounds_filter_summary_model_activity_and_session_buckets_across_dst() {
        let calendar = Calendar::with_zone(MidnightSpringForward, 2);
        let now = utc("2026-03-12");
        let bounds = custom("2026-03-08", "2026-03-09").bounds(now, &calendar).unwrap();
        let (first, end) = bounds.unwrap();
        assert_eq!(first, utc("2026-03-08"));
        assert_eq!(end, utc("2026-03-10") - chrono::TimeDelta::hours(1));
        assert_eq!((end - first).num_hours(), 47);
        let second = utc("2026-03-09") - chrono::TimeDelta::hours(1);
        let ledger = |scale: i64| {
            let points = [(utc("2026-03-07"), 1), (first, 10), (second, 100), (end, 1000)];
            let days = points.iter().map(|&(day, tokens)| {
                LedgerDay::new(day, tokens * scale, 0.0, tokens * scale, HashMap::from([("model".into(), tokens * scale)]))
            }).collect();
            let slots: Vec<_> = points.iter().map(|&(day, tokens)| {
                let mut slot = Slot::new(day, tokens * scale, 0.0);
                slot.models.insert("model".into(), TokenTally { input: tokens * scale, ..TokenTally::default() });
                slot
            }).collect();
            let session = Session {
                id: "session".into(), name: "session".into(), title: None, is_review: false, project: None,
                start: points[0].0, end, tokens: 1111 * scale, cost: 0.0, unpriced_tokens: 0,
                slots: slots.clone(), days: Vec::new(),
            };
            Ledger { days, slots, sessions: vec![session], ..Ledger::empty() }
        };
        let all = HashMap::from([(SpendAgent::Codex, ledger(1)), (SpendAgent::ClaudeCode, ledger(2))]);
        let focused = HashMap::from([(SpendAgent::Codex, all[&SpendAgent::Codex].clone())]);
        assert_eq!(summarize(&all, bounds, now, &calendar).tokens, 330);

        let summary = summarize(&focused, bounds, now, &calendar);
        let model = summarize_model(&focused, "model", bounds, now, &calendar);
        let activity = summarize_activity(&summary, &focused, &calendar);
        assert_eq!(summary.tokens, 110);
        assert_eq!(Lists::of(&summary).sessions[0].tokens, 110);
        assert_eq!(summary.days.iter().map(|day| day.date).collect::<Vec<_>>(), [first, second]);
        assert_eq!(model.tokens, summary.tokens);
        assert_eq!(model.days.iter().map(|day| day.date).collect::<Vec<_>>(), [first, second]);
        assert_eq!(model.hours.unwrap(), HashMap::from([(1, 10), (0, 100)]));
        assert_eq!(activity.total, summary.tokens);
        assert_eq!(activity.active_days, 2);
        assert_eq!(activity.weeks.len(), 2); // Sunday and Monday occupy different weeks.
        assert_eq!(activity.weeks[0].days[6].unwrap().date, first);
        assert_eq!(activity.weeks[1].days[0].unwrap().date, second);
    }
}

// Ported from upstream Sources/Pulse/Usage/WindowPrimer.swift (the decisions; the timer lives in
// src-tauri/src/window_starter_ipc.rs).
//! A live idle window or a countdown seen coming can make an account due. Dispatch also needs
//! a recent live reading, so a clock that rang during sleep cannot start it on an old snapshot.
//!
//! Off by default, per provider, and only after the reader has read what it does (the pane's
//! confirmation). Only the first account of each: the tools send as whoever they are signed in as,
//! which is that account.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};

use crate::model::{AccountKey, ProviderUsage, UsageRoute, UsageState, UsageWindow, WindowKind};
use crate::provider::Provider;
use crate::settings::PrimerHours;
use crate::spend::Calendar;

use super::starter::Outcome;

/// A reading can arrive a little after the reset it stated; the window is given this long to be
/// over before it is started again.
pub const GRACE_SECONDS: i64 = 60;

/// The soonest the scheduler comes back for a reset that is already due.
pub const MINIMUM_DELAY_SECONDS: i64 = 5;
pub const IDLE_FRESHNESS_SECONDS: i64 = 300;
pub const REFRESH_RETRY_SECONDS: i64 = 60;

/// The providers the starter acts for.
pub const PROVIDERS: [Provider; 2] = [Provider::ClaudeCode, Provider::Codex];

impl PrimerHours {
    /// Whether `at` is inside the hours, by `calendar`'s clock.
    ///
    /// A window started at 3 a.m. resets at 8, while somebody is asleep, and again five hours
    /// later. Limiting it to waking hours costs nothing that matters and keeps the account from
    /// looking like a machine that never sleeps.
    pub fn contains(&self, at: DateTime<Utc>, calendar: &Calendar) -> bool {
        let hour = calendar.hour(at) as u8;
        if self.start == self.end {
            return true;
        }
        if self.start < self.end {
            (self.start..self.end).contains(&hour)
        } else {
            hour >= self.start || hour < self.end
        }
    }

    /// The next moment at or after `at` inside these hours.
    pub fn next(&self, at: DateTime<Utc>, calendar: &Calendar) -> DateTime<Utc> {
        if self.contains(at, calendar) {
            return at;
        }
        let day = calendar.date(at);
        let today = day
            .and_hms_opt(u32::from(self.start), 0, 0)
            .map(|local| calendar.from_local(local))
            .unwrap_or(at);
        if today > at {
            today
        } else {
            calendar.add_days(today, 1)
        }
    }
}

/// The windows starting helps. Claude Code's week resets at a fixed hour whatever anybody does, so
/// only its five hours; Codex's five hours and week both wait for a first message. Account-wide
/// limits only.
pub fn eligible(window: &UsageWindow, provider: Provider) -> bool {
    if window.scope.is_some() || window.estimate.is_some() {
        return false;
    }
    match provider {
        Provider::ClaudeCode => window.kind == WindowKind::FiveHour,
        Provider::Codex => matches!(window.kind, WindowKind::FiveHour | WindowKind::Weekly),
        _ => false,
    }
}

/// Whether a window whose last known reset was `reset` should be started now. `current` is the
/// window as the latest reading has it.
pub fn is_due(
    reset: Option<DateTime<Utc>>,
    current: Option<&UsageWindow>,
    now: DateTime<Utc>,
    hours: &PrimerHours,
    calendar: &Calendar,
) -> bool {
    let Some(reset) = reset else { return false };
    let grace = Duration::seconds(GRACE_SECONDS);
    let Some(due) = reset.checked_add_signed(grace) else { return false };
    if now < due || !hours.contains(now, calendar) {
        return false;
    }
    // A later reset than the one that passed: somebody has used it since.
    if let Some(next) = current.and_then(|w| w.resets_at) {
        if next > due {
            return false;
        }
    }
    true
}

/// The noted resets of the providers that will still be started.
pub fn kept(resets: &BTreeMap<String, DateTime<Utc>>, starting: &BTreeSet<Provider>) -> BTreeMap<String, DateTime<Utc>> {
    let prefixes: Vec<String> = starting.iter().map(|p| format!("{}|", AccountKey::primary(*p).id())).collect();
    resets.iter().filter(|(key, _)| prefixes.iter().any(|p| key.starts_with(p))).map(|(k, v)| (k.clone(), *v)).collect()
}

#[derive(Debug, Clone, Copy)]
pub struct Run {
    pub started_at: DateTime<Utc>,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Refresh,
    Send,
}

#[derive(Debug, Default)]
struct Window {
    reset: Option<(DateTime<Utc>, DateTime<Utc>)>,
    current: Option<UsageWindow>,
    nil_since: Option<DateTime<Utc>>,
}

impl Window {
    fn record(&mut self, window: Option<&UsageWindow>, observed: Option<DateTime<Utc>>, now: DateTime<Utc>, last: Option<Run>) {
        self.current = window.cloned();
        let Some(window) = window else {
            self.nil_since = None;
            return;
        };
        let Some(reset) = window.resets_at else {
            // A window reporting use without a reset does not establish idle on Windows.
            self.nil_since = (window.used_fraction == 0.0).then(|| self.nil_since.unwrap_or(now));
            return;
        };
        self.nil_since = None;
        let Some(seen) = observed.filter(|seen| now - *seen <= Duration::seconds(IDLE_FRESHNESS_SECONDS)) else { return };
        if reset > now && self.reset.is_none_or(|(old, first)| {
            old != reset || last.is_some_and(|last| first <= last.started_at && seen > last.started_at)
        }) {
            self.reset = Some((reset, seen));
        }
    }

    fn next_start(&self, now: DateTime<Utc>, hours: &PrimerHours, calendar: &Calendar, last: Option<Run>) -> Option<DateTime<Utc>> {
        let grace = Duration::seconds(GRACE_SECONDS);
        let allowed = |date: DateTime<Utc>| hours.next(now.max(date), calendar);
        if self.current.as_ref().is_some_and(|w| w.resets_at.is_none() && w.used_fraction != 0.0) {
            return None;
        }
        let remembered = self.reset.filter(|(reset, _)| last.is_none_or(|last| *reset > last.started_at));
        let clock = remembered.and_then(|(reset, _)| Some((reset, allowed(reset.checked_add_signed(grace)?)))).and_then(|(reset, at)| {
            is_due(Some(reset), self.current.as_ref(), at, hours, calendar).then_some(at)
        });
        let idle = self.current.as_ref().and_then(|w| w.resets_at.or(self.nil_since))
            .filter(|since| *since <= now)
            .and_then(|since| {
                let idle = since.checked_add_signed(grace)?;
                match last {
                    None => Some(allowed(idle.max(remembered.and_then(|(reset, _)| reset.checked_add_signed(grace)).unwrap_or(idle)))),
                    Some(last) => remembered.filter(|(_, seen)| last.outcome != Outcome::Sent || *seen > last.started_at)
                        .and_then(|(reset, _)| Some(allowed(idle.max(reset.checked_add_signed(grace)?)))),
                }
            });
        [clock, idle].into_iter().flatten().min()
    }
}

#[derive(Debug, Default)]
struct Account {
    windows: BTreeMap<String, Window>,
    observed_at: Option<DateTime<Utc>>,
    refresh_at: Option<DateTime<Utc>>,
    rearmed_at: Option<DateTime<Utc>>,
    attempt: Option<Run>,
}

impl Account {
    fn governing(&self, last: Option<Run>) -> Option<Run> {
        [last, self.attempt].into_iter().flatten()
            .filter(|last| self.rearmed_at.is_none_or(|armed| last.started_at >= armed))
            .max_by_key(|run| run.started_at)
    }
}

/// Evidence and preflight state for enabled primary accounts.
#[derive(Debug, Default)]
pub struct Primer {
    accounts: BTreeMap<Provider, Account>,
    initialized: bool,
}

impl Primer {
    pub fn sync(&mut self, starting: &BTreeSet<Provider>, now: DateTime<Utc>) {
        self.accounts.retain(|provider, _| starting.contains(provider));
        for &provider in starting {
            self.accounts.entry(provider).or_insert_with(|| Account {
                rearmed_at: self.initialized.then_some(now),
                ..Account::default()
            });
        }
        self.initialized = true;
    }

    /// Keep the original observation timestamp, including when a refresh rereads a local capture.
    pub fn record(&mut self, provider: Provider, usage: Option<&ProviderUsage>, last: Option<Run>, now: DateTime<Utc>) {
        let Some(account) = self.accounts.get_mut(&provider) else { return };
        let last = account.governing(last);
        let live = usage.filter(|u| {
            u.account.is_primary() && u.account.provider == provider && u.state == UsageState::Live && !u.is_cached
                // Desktop usage history has percentages but never the countdown.
                && u.origin != Some(UsageRoute::LocalStore)
                && u.observed_at.is_some_and(|seen| seen <= now)
        });
        account.observed_at = live.and_then(|u| u.observed_at);
        let windows = live.map_or(&[][..], |u| u.windows.as_slice());
        for window in windows {
            if eligible(window, provider) {
                account.windows.entry(window.id.clone()).or_default();
            } else {
                account.windows.remove(&window.id);
            }
        }
        for (id, state) in &mut account.windows {
            let seen = account.observed_at.filter(|seen| account.rearmed_at.is_none_or(|armed| *seen >= armed));
            state.record(windows.iter().find(|w| &w.id == id && eligible(w, provider)), seen, now, last);
        }
        account.windows.retain(|_, window| window.current.is_some() || window.reset.is_some());
    }

    pub fn next_action(&self, provider: Provider, last: Option<Run>, now: DateTime<Utc>, hours: &PrimerHours, calendar: &Calendar)
        -> Option<(DateTime<Utc>, Action)>
    {
        let account = self.accounts.get(&provider)?;
        let last = account.governing(last);
        let at = account.windows.values().filter_map(|w| w.next_start(now, hours, calendar, last)).min()?;
        let fresh = account.observed_at.is_some_and(|seen| {
            at - seen <= Duration::seconds(IDLE_FRESHNESS_SECONDS)
                && account.refresh_at.is_none_or(|asked| seen >= asked)
                && account.rearmed_at.is_none_or(|armed| seen >= armed)
        });
        if fresh {
            Some((at, Action::Send))
        } else {
            let retry = account.refresh_at.map_or(at, |asked| at.max(asked + Duration::seconds(REFRESH_RETRY_SECONDS)));
            Some((hours.next(retry, calendar), Action::Refresh))
        }
    }

    /// Claim the action only after the caller has re-recorded the latest reading at dispatch.
    /// A send consumes the due windows together while keeping later sibling deadlines.
    pub fn claim(&mut self, provider: Provider, last: Option<Run>, now: DateTime<Utc>, hours: &PrimerHours, calendar: &Calendar)
        -> Option<Action>
    {
        let (at, action) = self.next_action(provider, last, now, hours, calendar)?;
        if at > now || !hours.contains(now, calendar) {
            return None;
        }
        let account = self.accounts.get_mut(&provider)?;
        if action == Action::Refresh {
            account.refresh_at = Some(now);
        } else {
            account.refresh_at = None;
            let last = account.governing(last);
            account.windows.retain(|_, w| w.next_start(now, hours, calendar, last).is_none_or(|at| at > now));
            account.attempt = Some(Run { started_at: now, outcome: Outcome::Sent });
        }
        Some(action)
    }

    pub fn finish(&mut self, provider: Provider, run: Run) {
        if let Some(account) = self.accounts.get_mut(&provider) {
            if account.attempt.is_some_and(|active| active.started_at == run.started_at) {
                account.attempt = Some(run);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn calendar() -> Calendar {
        Calendar::utc(2)
    }

    fn at(hour: u32, minute: u32, day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, day, hour, minute, 0).unwrap()
    }

    fn window(kind: WindowKind, resets: Option<DateTime<Utc>>, scope: Option<&str>) -> UsageWindow {
        let mut w = UsageWindow::new("w", kind, 0.0, 18_000).with_reset(resets);
        w.scope = scope.map(str::to_string);
        w
    }

    const DAY: PrimerHours = PrimerHours { start: 7, end: 23 };

    #[test]
    fn daytime_hours_overnight_hours_and_all_day() {
        let c = calendar();
        assert!(DAY.contains(at(7, 0, 1), &c));
        assert!(!DAY.contains(at(23, 0, 1), &c));
        assert!(!DAY.contains(at(3, 0, 1), &c));
        let night = PrimerHours { start: 22, end: 6 };
        assert!(night.contains(at(23, 0, 1), &c));
        assert!(night.contains(at(2, 0, 1), &c));
        assert!(!night.contains(at(12, 0, 1), &c));
        assert!(PrimerHours { start: 9, end: 9 }.contains(at(3, 0, 1), &c));
    }

    #[test]
    fn outside_the_hours_the_next_start_is_when_they_open_today_or_tomorrow() {
        let c = calendar();
        assert_eq!(DAY.next(at(3, 0, 1), &c), at(7, 0, 1));
        assert_eq!(DAY.next(at(23, 30, 1), &c), at(7, 0, 2));
        assert_eq!(DAY.next(at(12, 0, 1), &c), at(12, 0, 1));
    }

    #[test]
    fn due_once_the_reset_and_its_grace_have_passed_inside_the_hours() {
        let c = calendar();
        let reset = Some(at(10, 0, 1));
        assert!(!is_due(reset, None, at(10, 0, 1), &DAY, &c));
        assert!(is_due(reset, None, at(10, 2, 1), &DAY, &c));
        assert!(!is_due(None, None, at(10, 2, 1), &DAY, &c));
    }

    #[test]
    fn not_due_outside_the_hours() {
        assert!(!is_due(Some(at(1, 0, 1)), None, at(2, 0, 1), &DAY, &calendar()));
    }

    #[test]
    fn not_due_when_a_reading_since_shows_a_later_reset_it_has_been_used() {
        let c = calendar();
        let reset = Some(at(10, 0, 1));
        let restarted = window(WindowKind::FiveHour, Some(at(15, 30, 1)), None);
        assert!(!is_due(reset, Some(&restarted), at(11, 0, 1), &DAY, &c));
        // The same reset, still reported, is not a restart.
        let stale = window(WindowKind::FiveHour, reset, None);
        assert!(is_due(reset, Some(&stale), at(11, 0, 1), &DAY, &c));
    }

    #[test]
    fn claude_codes_five_hours_only_codexs_five_hours_and_week_nothing_scoped_or_inferred() {
        assert!(eligible(&window(WindowKind::FiveHour, None, None), Provider::ClaudeCode));
        assert!(!eligible(&window(WindowKind::Weekly, None, None), Provider::ClaudeCode));
        assert!(eligible(&window(WindowKind::FiveHour, None, None), Provider::Codex));
        assert!(eligible(&window(WindowKind::Weekly, None, None), Provider::Codex));
        assert!(!eligible(&window(WindowKind::Weekly, None, Some("Spark")), Provider::Codex));
        assert!(!eligible(&window(WindowKind::FiveHour, None, None), Provider::Cursor));
        let mut estimated = window(WindowKind::FiveHour, None, None);
        estimated.estimate = Some(crate::model::Estimate::PlanPrice);
        assert!(!eligible(&estimated, Provider::ClaudeCode));
    }

    #[test]
    fn a_provider_no_longer_started_keeps_no_noted_reset_to_wake_for() {
        let reset = at(10, 0, 1);
        let claude = AccountKey::primary(Provider::ClaudeCode).id();
        let codex = AccountKey::primary(Provider::Codex).id();
        let noted: BTreeMap<String, DateTime<Utc>> = [
            (format!("{claude}|five_hour"), reset),
            (format!("{codex}|primary"), reset),
            (format!("{codex}|secondary"), reset),
        ]
        .into();
        let only_codex: BTreeSet<Provider> = [Provider::Codex].into();
        let kept_keys: Vec<String> = kept(&noted, &only_codex).into_keys().collect();
        assert_eq!(kept_keys, vec![format!("{codex}|primary"), format!("{codex}|secondary")]);
        assert!(kept(&noted, &BTreeSet::new()).is_empty());
    }

    #[test]
    fn a_clock_seen_coming_requires_fresh_live_evidence_before_dispatch() {
        let c = calendar();
        let provider = Provider::ClaudeCode;
        let now = at(9, 0, 1);
        let mut primer = enabled(provider, now);
        let five = window(WindowKind::FiveHour, Some(at(10, 0, 1)), None);
        observe(&mut primer, provider, vec![five.clone()], now);
        let due = at(10, 1, 1);
        assert_eq!(primer.next_action(provider, None, now, &DAY, &c), Some((due, Action::Refresh)));
        assert_eq!(primer.claim(provider, None, at(10, 0, 1), &DAY, &c), None);
        assert_eq!(primer.claim(provider, None, due, &DAY, &c), Some(Action::Refresh));
        assert_eq!(primer.claim(provider, None, due + Duration::seconds(30), &DAY, &c), None);
        observe(&mut primer, provider, vec![five], due);
        assert_eq!(primer.claim(provider, None, due, &DAY, &c), Some(Action::Send));
        assert_eq!(primer.claim(provider, None, due, &DAY, &c), None);
    }

    #[test]
    fn an_idle_start_held_overnight_waits_for_a_new_reading_and_checks_hours_again() {
        let c = calendar();
        let provider = Provider::Codex;
        let night = at(1, 0, 1);
        let opens = at(7, 0, 1);
        let mut primer = enabled(provider, night);
        let idle = window(WindowKind::FiveHour, None, None);
        observe(&mut primer, provider, vec![idle.clone()], night);
        assert_eq!(primer.next_action(provider, None, night, &DAY, &c), Some((opens, Action::Refresh)));
        assert_eq!(primer.claim(provider, None, opens, &DAY, &c), Some(Action::Refresh));
        let old = ProviderUsage::live(AccountKey::primary(provider), vec![idle.clone()], opens - Duration::seconds(1));
        primer.record(provider, Some(&old), None, opens + Duration::seconds(1));
        assert_eq!(primer.claim(provider, None, opens + Duration::seconds(1), &DAY, &c), None);
        observe(&mut primer, provider, vec![idle], opens + Duration::seconds(2));
        let changed = PrimerHours { start: 8, end: 16 };
        assert_eq!(primer.claim(provider, None, opens + Duration::seconds(2), &changed, &c), None);
        assert_eq!(primer.claim(provider, None, opens + Duration::seconds(2), &DAY, &c), Some(Action::Send));
    }

    #[test]
    fn a_later_countdown_during_preflight_replaces_the_due_time() {
        let c = calendar();
        let provider = Provider::Codex;
        let mut primer = enabled(provider, at(9, 0, 1));
        observe(&mut primer, provider, vec![window(WindowKind::FiveHour, Some(at(10, 0, 1)), None)], at(9, 0, 1));
        let due = at(10, 1, 1);
        assert_eq!(primer.claim(provider, None, due, &DAY, &c), Some(Action::Refresh));
        observe(&mut primer, provider, vec![window(WindowKind::FiveHour, Some(at(15, 10, 1)), None)], due);
        assert_eq!(primer.claim(provider, None, due, &DAY, &c), None);
        assert_eq!(primer.next_action(provider, None, due, &DAY, &c), Some((at(15, 11, 1), Action::Refresh)));
    }

    #[test]
    fn a_missing_or_non_live_row_breaks_idle_grace_and_cache_cannot_start_it() {
        let c = calendar();
        let provider = Provider::Codex;
        let start = at(10, 0, 1);
        let idle = window(WindowKind::FiveHour, None, None);
        let mut primer = enabled(provider, start);
        observe(&mut primer, provider, vec![idle.clone()], start);
        assert_eq!(primer.claim(provider, None, start + Duration::seconds(59), &DAY, &c), None);
        for stale in [false, true] {
            let mut reading = ProviderUsage::live(AccountKey::primary(provider), vec![idle.clone()], start);
            if stale { reading.state = UsageState::Stale; } else { reading.is_cached = true; }
            primer.record(provider, Some(&reading), None, at(10, 1, 1));
            assert_eq!(primer.next_action(provider, None, at(10, 1, 1), &DAY, &c), None);
        }
        observe(&mut primer, provider, vec![idle], at(10, 2, 1));
        assert_eq!(primer.next_action(provider, None, at(10, 2, 1), &DAY, &c), Some((at(10, 3, 1), Action::Send)));
    }

    #[test]
    fn a_fresh_epoch_reset_can_start_once_and_a_later_sibling_survives_the_attempt() {
        let c = calendar();
        let provider = Provider::Codex;
        let start = at(10, 0, 1);
        let mut primer = enabled(provider, start);
        let idle = window(WindowKind::FiveHour, DateTime::from_timestamp(0, 0), None);
        let sibling_reset = start + Duration::seconds(30);
        let mut week = window(WindowKind::Weekly, Some(sibling_reset), None);
        week.id = "week".into();
        observe(&mut primer, provider, vec![idle.clone(), week.clone()], start);
        assert_eq!(primer.claim(provider, None, start, &DAY, &c), Some(Action::Send));
        let finished = at(10, 2, 1);
        primer.finish(provider, Run { started_at: start, outcome: Outcome::Sent });
        observe(&mut primer, provider, vec![idle.clone()], finished);
        assert_eq!(primer.claim(provider, None, finished, &DAY, &c), Some(Action::Send), "the later sibling is still due");
        observe(&mut primer, provider, vec![idle, week], at(10, 3, 1));
        assert_eq!(primer.claim(provider, None, at(10, 3, 1), &DAY, &c), None);
    }

    #[test]
    fn turning_off_discards_preflight_and_explicit_rearming_ignores_the_old_run() {
        let provider = Provider::Codex;
        let start = at(10, 0, 1);
        let idle = window(WindowKind::FiveHour, Some(at(9, 0, 1)), None);
        let last = Some(Run { started_at: at(9, 5, 1), outcome: Outcome::Failed });
        let mut primer = enabled(provider, start);
        observe(&mut primer, provider, vec![idle.clone()], start);
        assert_eq!(primer.claim(provider, last, start, &DAY, &calendar()), None);
        primer.sync(&BTreeSet::new(), start);
        assert_eq!(primer.claim(provider, last, start, &DAY, &calendar()), None);
        let rearmed = at(10, 1, 1);
        primer.sync(&[provider].into(), rearmed);
        let old = ProviderUsage::live(AccountKey::primary(provider), vec![idle.clone()], start);
        primer.record(provider, Some(&old), last, rearmed);
        assert_eq!(primer.claim(provider, last, rearmed, &DAY, &calendar()), Some(Action::Refresh));
        observe(&mut primer, provider, vec![idle], rearmed);
        assert_eq!(primer.claim(provider, last, rearmed, &DAY, &calendar()), Some(Action::Send));
    }

    fn enabled(provider: Provider, now: DateTime<Utc>) -> Primer {
        let mut primer = Primer::default();
        primer.sync(&[provider].into(), now);
        primer
    }

    fn observe(primer: &mut Primer, provider: Provider, windows: Vec<UsageWindow>, at: DateTime<Utc>) {
        let usage = ProviderUsage::live(AccountKey::primary(provider), windows, at);
        primer.record(provider, Some(&usage), None, at);
    }
}

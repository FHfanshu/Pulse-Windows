//! Observed quota samples, grouped by account, limit and reset cycle (upstream QuotaHistory).
use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{Estimate, ProviderUsage, UsageState, UsageWindow, WindowKind};

const DAY: i64 = 86_400_000;
const RETENTION: i64 = 8 * DAY;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Point {
    at: i64,
    used: f64,
    cycle: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cycle_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reset: Option<i64>,
}

#[derive(Default, Serialize, Deserialize)]
struct Series {
    estimate: Option<Estimate>,
    denominator: Option<f64>,
    points: Vec<Point>,
}

#[derive(Default, Serialize, Deserialize)]
struct Account {
    identity: Option<String>,
    windows: BTreeMap<String, Series>,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct QuotaHistory(BTreeMap<String, Account>);

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Span {
    CurrentWindow,
    Day,
    Week,
}

impl Point {
    fn rolled(&self, window: &UsageWindow, at: i64) -> bool {
        if window.cycle_id.as_ref().zip(self.cycle_id.as_ref()).is_some_and(|(a, b)| a != b) { return true; }
        if matches!(window.kind, WindowKind::Balance | WindowKind::TopUp) {
            return false;
        }
        self.reset.is_some_and(|reset| at > reset + 60_000)
            || window.has_turned_over(self.used, self.reset.and_then(DateTime::from_timestamp_millis))
    }
}

impl QuotaHistory {
    pub fn forget(&mut self, id: &str) -> bool {
        self.0.remove(id).is_some()
    }

    pub fn prune(&mut self, now: DateTime<Utc>) {
        let cutoff = now.timestamp_millis() - RETENTION;
        self.0.retain(|_, account| {
            account.windows.retain(|_, series| {
                let points = &mut series.points;
                points.drain(..points.partition_point(|p| p.at < cutoff));
                !points.is_empty()
            });
            !account.windows.is_empty()
        });
    }

    pub fn observe(&mut self, usage: &ProviderUsage, now: DateTime<Utc>) -> bool {
        let Some(at) = usage.observed_at else { return false };
        if usage.is_cached || usage.state != UsageState::Live || at > now + chrono::Duration::minutes(1)
            || (now - at).num_seconds() > crate::CACHE_MAXIMUM_AGE_SECONDS {
            return false;
        }
        let id = usage.account.id();
        let account = self.0.entry(id).or_default();
        let identity = usage.spend_identity.as_ref().map(|i| i.digest());
        let mut changed = account.identity != identity;
        if changed {
            account.windows.clear();
            account.identity = identity;
        }
        for window in &usage.windows {
            if !window.used_fraction.is_finite() || window.expired_at(at) {
                continue;
            }
            let series = account.windows.entry(window.id.clone()).or_default();
            let points = &mut series.points;
            let at = at.timestamp_millis();
            if points.last().is_some_and(|p| p.at > at) { continue; }
            if series.estimate != window.estimate || series.denominator != window.balance_denominator {
                points.clear();
                series.estimate = window.estimate;
                series.denominator = window.balance_denominator;
            }
            let mut sample = Point {
                at, used: window.used_fraction.clamp(0.0, 1.0), cycle: 0,
                cycle_id: window.cycle_id.clone(),
                reset: window.resets_at.map(|d| d.timestamp_millis()),
            };
            if let Some(last) = points.last() {
                sample.cycle = last.cycle.saturating_add(last.rolled(window, at) as u32);
                if *last == sample { continue; }
                let flat = points.len() >= 2 && {
                    let first = &points[points.len() - 2];
                    first.cycle == sample.cycle && last.reset == sample.reset && last.cycle_id == sample.cycle_id && at - first.at <= 60_000
                        && (first.used - last.used).abs() < 0.0001 && (last.used - sample.used).abs() < 0.0001
                };
                if last.at == at || flat { points.pop(); }
            }
            points.push(sample);
            if points.len() > 4096 { compact(points); }
            changed = true;
        }
        changed
    }

    pub fn series(&self, id: &str, window: &UsageWindow, span: Span, now: DateTime<Utc>) -> Vec<Point> {
        let Some(series) = self.0.get(id).and_then(|a| a.windows.get(&window.id)) else { return vec![] };
        if series.estimate != window.estimate || series.denominator != window.balance_denominator { return vec![]; }
        let points = &series.points;
        let Some(last) = points.last() else { return vec![] };
        let end = now.timestamp_millis().max(last.at);
        let start = match span {
            Span::CurrentWindow => {
                if last.rolled(window, end) { return vec![]; }
                points.partition_point(|p| p.cycle != last.cycle || p.at < end - RETENTION)
            }
            Span::Day => points.partition_point(|p| p.at < end - DAY),
            Span::Week => points.partition_point(|p| p.at < end - 7 * DAY),
        };
        points[start..].to_vec()
    }
}

// Preserve the ends and both extrema per quarter-hour without interpolating across resets.
fn compact(points: &mut Vec<Point>) {
    let mut kept = Vec::new();
    for block in points.chunk_by(|a, b| a.cycle == b.cycle && a.at / 900_000 == b.at / 900_000) {
        let (mut low, mut high) = (0, 0);
        for (i, p) in block.iter().enumerate() {
            if p.used < block[low].used { low = i; }
            if p.used > block[high].used { high = i; }
        }
        let mut indices = [0, low, high, block.len() - 1];
        indices.sort_unstable();
        for (n, &i) in indices.iter().enumerate() {
            if n == 0 || indices[n - 1] != i { kept.push(block[i].clone()); }
        }
    }
    *points = kept;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountKey, Provider};
    use chrono::Duration;

    fn reading(second: i64, used: f64) -> ProviderUsage {
        let now = DateTime::from_timestamp(1_800_000_000 + second, 0).unwrap();
        ProviderUsage::live(AccountKey::primary(Provider::Codex),
            vec![UsageWindow::new("weekly", WindowKind::Weekly, used, 604800)], now)
    }

    #[test]
    fn quota_history_ignores_cached_old_and_stale_answers_and_breaks_on_reset() {
        let mut h = QuotaHistory::default();
        let now = reading(50, 0.0).observed_at.unwrap();
        let mut bad = reading(0, 0.1);
        bad.is_cached = true;
        assert!(!h.observe(&bad, now));
        bad.is_cached = false;
        bad.state = UsageState::Stale;
        assert!(!h.observe(&bad, now));
        assert!(!h.observe(&reading(-800000, 0.1), now));
        for s in [0, 2, 5, 8] { h.observe(&reading(s, 0.8), now); }
        assert!(!h.observe(&reading(3, 0.91), now));
        let current = reading(12, 0.12);
        h.observe(&current, now);
        let window = &current.windows[0];
        let all = h.series("codex", window, Span::Day, now);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].cycle, 0);
        assert_eq!(all[2].cycle, 1);
        assert_eq!(h.series("codex", window, Span::CurrentWindow, now).len(), 1);
        assert!(h.series("codex#other", window, Span::Day, now).is_empty());
        assert!(h.series("codex", window, Span::Day, now + Duration::days(2)).is_empty());
        assert_eq!(h.series("codex", window, Span::Week, now + Duration::days(2)).len(), 3);
        h.prune(now + Duration::days(9));
        assert!(h.0.is_empty());
    }

    #[test]
    fn quota_history_never_joins_different_identities_or_budget_bases() {
        let mut h = QuotaHistory::default();
        let mut item = reading(0, 0.15);
        let now = item.observed_at.unwrap() + Duration::seconds(30);
        for (n, user) in ["first-user", "second-user"].iter().enumerate() {
            item.spend_identity = crate::spend::account::AccountIdentity::claude_profile(
                &serde_json::json!({"account":{"uuid":user},"organization":{"uuid":"private"}}));
            item.observed_at = Some(now - Duration::seconds(20 - n as i64));
            h.observe(&item, now);
        }
        assert!(!serde_json::to_string(&h).unwrap().contains("second-user"));
        assert_eq!(h.series("codex", &item.windows[0], Span::Week, now).len(), 1);
        item.spend_identity = None;
        item.observed_at = Some(now);
        assert!(h.observe(&item, now));
        assert_eq!(h.series("codex", &item.windows[0], Span::Week, now).len(), 1);
        item.windows[0].balance_denominator = Some(100.0);
        assert!(h.series("codex", &item.windows[0], Span::Week, now).is_empty());
        h.observe(&item, now);
        assert_eq!(h.series("codex", &item.windows[0], Span::Week, now).len(), 1);
        h.forget("codex");
        assert!(h.0.is_empty());
    }

    #[test]
    fn a_new_grant_breaks_the_curve_even_without_a_reset_time() {
        let mut history = QuotaHistory::default();
        let now = reading(50, 0.0).observed_at.unwrap();
        let mut usage = reading(1, 0.3);
        usage.windows[0].cycle_id = Some("bucket:1".into());
        history.observe(&usage, now);
        usage.observed_at = Some(now);
        usage.windows[0].cycle_id = Some("bucket:2".into());
        history.observe(&usage, now);
        assert_eq!(history.series("codex", &usage.windows[0], Span::CurrentWindow, now).len(), 1);
        assert_eq!(history.series("codex", &usage.windows[0], Span::Day, now).len(), 2);
    }

    #[test]
    fn quota_compaction_keeps_extrema_and_cycle_endpoints() {
        let mut points = [0.2, 0.4, 0.9, 0.1, 0.3, 0.5, 0.6, 0.2].into_iter().enumerate()
            .map(|(n, used)| Point { at: n as i64, used, cycle: (n / 6) as u32, cycle_id: None, reset: None }).collect();
        compact(&mut points);
        assert_eq!(points.iter().map(|p| p.at).collect::<Vec<_>>(), [0, 2, 3, 5, 6, 7]);
    }
}

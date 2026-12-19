//! Schema 1 reply parser, ported from upstream Providers/PulseExtension.swift.

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{CreditAmount, UsageRoute, UsageWindow, WindowKind};
use crate::providers::profile::{date, decode};
use crate::{AccountKey, ProviderUsage, Unavailability};

pub const MAX_REPLY_BYTES: usize = 256 * 1024;
const METRIC_LIMIT: usize = 4;
const HISTORY_LIMIT: usize = 120;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Metric {
    pub id: String,
    pub label: String,
    pub value: f64,
    pub unit: Option<String>,
    #[serde(default)]
    pub history: Vec<MetricPoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricPoint {
    pub t: DateTime<Utc>,
    pub v: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    schema_version: u32,
    status: Option<String>,
    plan: Option<String>,
    limits: Option<Vec<Limit>>,
    balance: Option<Balance>,
    metrics: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Limit {
    id: Option<String>,
    label: String,
    used_percent: Option<f64>,
    used: Option<f64>,
    limit: Option<f64>,
    resets_at: Option<String>,
    window_seconds: Option<i64>,
}

#[derive(Deserialize)]
struct Balance {
    amount: Option<f64>,
    currency: Option<String>,
}

/// Parse one successful invocation's JSON output. Process failures belong to the caller.
pub fn parse(bytes: &[u8], account: &AccountKey, now: DateTime<Utc>) -> Result<ProviderUsage, Unavailability> {
    use Unavailability::{ExtensionSignedOut, NoLimitsReported, RateLimited, ServerError, Unreachable, UnreadableReply};

    if bytes.len() > MAX_REPLY_BYTES {
        return Err(UnreadableReply);
    }
    let root: Value = decode(bytes)?;
    // Serde structs also accept positional sequences. The published schema uses objects.
    if !root.is_object()
        || root.get("balance").is_some_and(|value| !value.is_object() && !value.is_null())
        || root["limits"].as_array().is_some_and(|limits| limits.iter().any(|limit| !limit.is_object()))
    {
        return Err(UnreadableReply);
    }
    let report: Report = serde_json::from_value(root).map_err(|_| UnreadableReply)?;
    if report.schema_version != 1 {
        return Err(UnreadableReply);
    }
    match report.status.as_deref().unwrap_or("ok") {
        "ok" => {}
        "signedOut" => return Err(ExtensionSignedOut),
        "unreachable" => return Err(Unreachable),
        "rateLimited" => return Err(RateLimited),
        "serverError" => return Err(ServerError),
        "noLimits" => return Err(NoLimitsReported),
        _ => return Err(UnreadableReply),
    }

    let mut seen = HashSet::new();
    let windows: Vec<_> = report.limits.unwrap_or_default().into_iter().enumerate().filter_map(|(index, limit)| {
        let fraction = match limit.used_percent {
            Some(percent) if percent >= 0.0 => percent / 100.0,
            Some(_) => return None,
            None => {
                let used = limit.used.filter(|used| *used >= 0.0)?;
                let total = limit.limit.filter(|total| *total > 0.0)?;
                used / total
            }
        };
        if !fraction.is_finite() || fraction < 0.0 {
            return None;
        }
        let label = cleaned(&limit.label, 60)?;
        let id = format!("extension.{}", row_id(limit.id.as_deref(), index));
        if !seen.insert(id.clone()) {
            return None;
        }
        let length = limit.window_seconds.and_then(|seconds| UsageWindow::length(seconds, 1));
        let seconds = length.unwrap_or(0);
        let mut window = UsageWindow::new(id, WindowKind::Other(seconds), fraction, seconds)
            .with_reset(date(limit.resets_at.as_deref()))
            .exhausted(fraction >= 1.0);
        window.reports_length = length.is_some();
        window.label = Some(label);
        Some(window)
    }).collect();

    let balance = report.balance.and_then(|balance| {
        let amount = balance.amount.filter(|amount| amount.is_finite())?;
        let currency = balance.currency?.trim().to_ascii_uppercase();
        (currency.len() == 3 && currency.bytes().all(|byte| byte.is_ascii_uppercase()))
            .then_some(CreditAmount { amount, currency })
    });
    if windows.is_empty() && balance.is_none() {
        return Err(NoLimitsReported);
    }

    let mut usage = ProviderUsage::live(account.clone(), windows, now)
        .with_plan(report.plan.as_deref().and_then(|plan| cleaned(plan, 60)))
        .with_origin(UsageRoute::Extension);
    usage.credit_balance = balance.as_ref().map(|money| format!("{} {:.2}", money.currency, money.amount));
    usage.credit_remaining = balance;
    usage.metrics = read_metrics(report.metrics.as_ref());
    Ok(usage)
}

fn cleaned(text: &str, max: usize) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.chars().take(max).collect())
}

fn row_id(id: Option<&str>, index: usize) -> String {
    id.map_or_else(|| index.to_string(), |text| text.chars().take(64).collect())
}

fn read_metrics(metrics: Option<&Value>) -> Vec<Metric> {
    let Some(rows) = metrics.and_then(Value::as_array) else { return Vec::new() };
    let mut seen = HashSet::new();
    rows.iter().filter(|row| row.is_object()).enumerate().filter_map(|(index, row)| {
        let label = cleaned(row["label"].as_str()?, 60)?;
        let value = row["value"].as_f64().filter(|value| value.is_finite())?;
        let id = row_id(row["id"].as_str(), index);
        if !seen.insert(id.clone()) {
            return None;
        }
        let unit = row["unit"].as_str().and_then(|unit| cleaned(unit, 16));
        Some(Metric { id, label, value, unit, history: read_history(&row["history"]) })
    }).take(METRIC_LIMIT).collect()
}

fn read_history(history: &Value) -> Vec<MetricPoint> {
    let mut points = BTreeMap::new();
    if let Some(history) = history.as_array() {
        for point in history {
            let Some(t) = date(point["t"].as_str()) else { continue };
            let Some(v) = point["v"].as_f64().filter(|value| value.is_finite()) else { continue };
            points.entry(t).or_insert(v);
        }
    }
    let mut newest: Vec<_> = points.into_iter().rev().take(HISTORY_LIMIT).map(|(t, v)| MetricPoint { t, v }).collect();
    newest.reverse();
    newest
}

#[cfg(test)]
mod tests {
    use chrono::Duration;
    use serde_json::json;

    use super::*;
    use crate::model::UsageState;
    use crate::Provider;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_000, 0).unwrap()
    }

    fn account() -> AccountKey {
        AccountKey { provider: Provider::Extension, slot: "acme".into() }
    }

    fn report(text: &str) -> Result<ProviderUsage, Unavailability> {
        parse(text.as_bytes(), &account(), now())
    }

    #[test]
    fn limits_preserve_identity_time_length_and_reported_fraction() {
        let usage = report(r#"{
            "schemaVersion": 1, "plan": " Team ", "limits": [
                {"id":"month", "label":" Monthly requests ", "usedPercent":42.5,
                 "used":9, "limit":10, "resetsAt":"2026-10-01T00:00:00Z", "windowSeconds":2592000},
                {"label":"Tokens", "used":30, "limit":120, "resetsAt":"2026-10-01T08:00:00.250+08:00"},
                {"id":"month", "label":"Duplicate", "usedPercent":80}
            ]
        }"#).unwrap();
        assert_eq!(usage.account, account());
        assert_eq!(usage.observed_at, Some(now()));
        assert_eq!(usage.state, UsageState::Live);
        assert_eq!(usage.origin, Some(UsageRoute::Extension));
        assert_eq!(usage.plan.as_deref(), Some("Team"));
        assert_eq!(usage.windows.len(), 2);
        let monthly = &usage.windows[0];
        assert_eq!(monthly.id, "extension.month");
        assert_eq!(monthly.label.as_deref(), Some("Monthly requests"));
        assert_eq!(monthly.used_fraction, 0.425);
        assert_eq!(monthly.kind, WindowKind::Other(2_592_000));
        assert_eq!(monthly.window_seconds, 2_592_000);
        assert!(monthly.reports_length);
        let tokens = &usage.windows[1];
        assert_eq!(tokens.id, "extension.1");
        assert_eq!(tokens.used_fraction, 0.25);
        assert_eq!(tokens.resets_at, monthly.resets_at.map(|t| t + Duration::milliseconds(250)));
        assert!(!tokens.reports_length);
    }

    #[test]
    fn unusable_limits_never_create_zeroes_and_overages_are_spent() {
        let usage = report(r#"{
            "schemaVersion":1, "limits":[
                {"label":"Missing"}, {"label":"Only used","used":10},
                {"label":"Zero limit","used":1,"limit":0},
                {"label":"Negative percent","usedPercent":-5,"used":1,"limit":2},
                {"label":"Negative used","used":-1e-300,"limit":1e300},
                {"label":"Overflow","used":1e300,"limit":1e-300},
                {"label":"  ","usedPercent":10},
                {"label":"Spent","usedPercent":110,"windowSeconds":9223372036854775807,"resetsAt":"bad date"},
                {"label":"Zero","used":0,"limit":1}
            ]
        }"#).unwrap();
        assert_eq!(usage.windows.len(), 2);
        let spent = &usage.windows[0];
        assert_eq!(spent.id, "extension.7");
        assert_eq!(spent.used_fraction, 1.1);
        assert!(spent.is_exhausted);
        assert!(!spent.reports_length);
        assert_eq!(spent.resets_at, None);
        assert_eq!(usage.windows[1].used_fraction, 0.0);
    }

    #[test]
    fn balance_alone_keeps_precise_amount_and_currency_without_a_window() {
        let usage = report(r#"{"schemaVersion":1,"balance":{"amount":-16.33538288,"currency":" cny "}}"#).unwrap();
        assert!(usage.windows.is_empty());
        assert_eq!(usage.credit_remaining, Some(CreditAmount { amount: -16.33538288, currency: "CNY".into() }));
        assert_eq!(usage.credit_balance.as_deref(), Some("CNY -16.34"));
        let zero = report(r#"{"schemaVersion":1,"balance":{"amount":0,"currency":"usd"}}"#).unwrap();
        assert_eq!(zero.credit_remaining.unwrap().amount, 0.0);
    }

    #[test]
    fn incomplete_or_invalid_balance_keeps_any_usable_limits() {
        for balance in [r#"{"amount":5}"#, r#"{"currency":"USD"}"#, r#"{"amount":5,"currency":"U1D"}"#] {
            let empty = format!(r#"{{"schemaVersion":1,"balance":{balance}}}"#);
            assert_eq!(report(&empty), Err(Unavailability::NoLimitsReported));
            let with_limit = format!(r#"{{"schemaVersion":1,"balance":{balance},"limits":[{{"label":"Seats","usedPercent":5}}]}}"#);
            let usage = report(&with_limit).unwrap();
            assert!(usage.credit_remaining.is_none());
            assert_eq!(usage.windows.len(), 1);
        }
    }

    #[test]
    fn named_failures_override_readings_and_malformed_replies_are_refused() {
        for (status, reason) in [
            ("signedOut", Unavailability::ExtensionSignedOut),
            ("unreachable", Unavailability::Unreachable),
            ("rateLimited", Unavailability::RateLimited),
            ("serverError", Unavailability::ServerError),
            ("noLimits", Unavailability::NoLimitsReported),
            ("free text", Unavailability::UnreadableReply),
        ] {
            let text = format!(r#"{{"schemaVersion":1,"status":"{status}","limits":[{{"label":"Used","usedPercent":1}}]}}"#);
            assert_eq!(report(&text), Err(reason));
        }
        for invalid in [
            "", "not JSON", "[1,null,null,null,null,null]", r#"{"schemaVersion":2}"#, r#"{"limits":[]}"#,
            r#"{"schemaVersion":1,"balance":{"amount":"5","currency":"USD"}}"#,
            r#"{"schemaVersion":1,"balance":[5,"USD"]}"#,
            r#"{"schemaVersion":1,"limits":[{"usedPercent":1}]}"#,
            r#"{"schemaVersion":1} {"schemaVersion":1}"#,
        ] {
            assert_eq!(report(invalid), Err(Unavailability::UnreadableReply), "{invalid}");
        }
        assert_eq!(parse(&vec![b' '; MAX_REPLY_BYTES + 1], &account(), now()), Err(Unavailability::UnreadableReply));
    }

    #[test]
    fn metrics_are_lossy_and_never_a_reading_on_their_own() {
        let usage = report(r#"{
            "schemaVersion":1,"limits":[{"label":"Daily","usedPercent":30}],
            "metrics":[
                "garbage", {"label":"wrong", "value":"320"}, {"label":"", "value":5},
                {"id":"a","label":" 首字时间 ","value":-0.5,"unit":" ms ","history":[
                    {"t":"2026-10-12T15:00:00.500+08:00","v":355},null,{"t":"bad","v":3},
                    {"t":"2026-10-12T14:00:00+08:00","v":410},{"t":"2026-10-12T06:00:00Z","v":99},
                    {"t":"2026-10-12T16:00:00+08:00","v":"320"}]},
                {"id":"a","label":"Duplicate","value":8}, {"label":"Rate","value":0,"unit":7,"history":true}
            ]
        }"#).unwrap();
        assert_eq!(usage.windows.len(), 1);
        let [latency, rate] = usage.metrics.as_slice() else { panic!("expected two usable metrics") };
        assert_eq!(latency.id, "a");
        assert_eq!(latency.value, -0.5);
        assert_eq!(latency.label, "首字时间");
        assert_eq!(latency.unit.as_deref(), Some("ms"));
        assert_eq!(latency.history.iter().map(|point| point.v).collect::<Vec<_>>(), [410.0, 355.0]);
        assert_eq!(rate.id, "4");
        assert_eq!(rate.unit, None);
        assert!(rate.history.is_empty());
        assert_eq!(report(r#"{"schemaVersion":1,"metrics":[{"label":"Rate","value":1}]}"#), Err(Unavailability::NoLimitsReported));
        let non_array = report(r#"{"schemaVersion":1,"limits":[{"label":"X","usedPercent":5}],"metrics":{"wrong":1}}"#).unwrap();
        assert!(non_array.metrics.is_empty());
    }

    #[test]
    fn series_and_text_bounds_apply_before_serializing_the_reading() {
        let mut rows = vec![json!({
            "id": "i".repeat(65), "label": "中".repeat(62), "value": 7.0, "unit": "u".repeat(17),
            "history": (0..200).rev().map(|minute| json!({
                "t": now() + Duration::minutes(minute), "v": minute,
            })).collect::<Vec<_>>()
        })];
        rows.extend((0..5).map(|i| json!({"label": format!("M{i}"), "value": i})));
        let reply = json!({
            "schemaVersion":1, "plan":"P".repeat(63), "balance":{"amount":1,"currency":"USD"}, "metrics":rows
        });
        let usage = report(&reply.to_string()).unwrap();
        assert_eq!(usage.plan.as_ref().unwrap().chars().count(), 60);
        assert_eq!(usage.metrics.len(), 4);
        assert_eq!(usage.metrics[3].label, "M2");
        let metric = &usage.metrics[0];
        assert_eq!(metric.id.len(), 64);
        assert_eq!(metric.label.chars().count(), 60);
        assert_eq!(metric.unit.as_ref().unwrap().len(), 16);
        assert_eq!(metric.history.len(), 120);
        assert_eq!(metric.history.first().unwrap().v, 80.0);
        assert_eq!(metric.history.last().unwrap().v, 199.0);
        let value = serde_json::to_value(metric).unwrap();
        assert_eq!(value["history"][0]["v"], 80.0);
        assert_eq!(value["history"][0]["t"], json!(now() + Duration::minutes(80)));
        assert_eq!(&serde_json::from_value::<Metric>(value).unwrap(), metric);
    }
}

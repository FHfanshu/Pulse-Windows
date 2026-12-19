//! The cache-only `pulse --json` contract, ported from upstream UsageReport.swift.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::extension_report::Metric;
use crate::model::{AccountKey, ProviderUsage, UsageRoute, UsageWindow, WindowKind, CACHE_MAXIMUM_AGE_SECONDS};
use crate::settings::ExtraAccount;
use crate::Provider;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct StoredRail {
    enabled_accounts: BTreeSet<String>,
    provider_order: Vec<String>,
    account_names: HashMap<String, String>,
    extra_accounts: Vec<ExtraAccount>,
    pinned_windows: HashMap<String, String>,
}

/// Encodes a report from the two saved files in an absolute Pulse data directory.
/// Missing or unreadable files contribute no data, and nothing is fetched or saved.
pub fn encode(dir: &Path, now: DateTime<Utc>) -> Value {
    let accounts = if dir.is_absolute() { read_accounts(dir, now) } else { Vec::new() };
    json!({ "generatedAt": date(now), "accounts": accounts })
}

fn read_accounts(dir: &Path, now: DateTime<Utc>) -> Vec<Value> {
    let Some(mut rail) = std::fs::read(dir.join("settings.json")).ok()
        .and_then(|bytes| serde_json::from_slice::<StoredRail>(&bytes).ok()) else { return Vec::new() };
    // Same order as the Windows rail, with duplicate and unknown ids removed.
    let mut order: Vec<_> = rail.provider_order.iter().filter(|id| rail.enabled_accounts.remove(*id)).cloned().collect();
    order.extend(rail.enabled_accounts);
    if order.is_empty() {
        return Vec::new();
    }
    let stored: Vec<ProviderUsage> = std::fs::read(dir.join("cache.json")).ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    let readings: HashMap<_, _> = stored.into_iter().filter_map(|reading| current(reading, now))
        .map(|reading| (reading.account.id(), reading)).collect();

    order.into_iter().filter_map(|id| {
        let account = AccountKey::from_id(&id)?;
        if account.id() != id || (account.is_primary() && account.provider == Provider::Extension) {
            return None;
        }
        let extra = rail.extra_accounts.iter().find(|extra| extra.id == id && extra.provider == account.provider.raw());
        if !account.is_primary() && extra.is_none() {
            return None;
        }
        let label = rail.account_names.get(&id).filter(|name| !name.trim().is_empty()).map(String::as_str)
            .or_else(|| extra.map(|extra| extra.name.as_str()).filter(|name| !name.trim().is_empty()))
            .unwrap_or_else(|| account.provider.display_name());
        let pinned = rail.pinned_windows.get(&id).map(String::as_str);
        Some(account_json(&account, &id, label, pinned, readings.get(&id), now))
    }).collect()
}

fn current(mut reading: ProviderUsage, now: DateTime<Utc>) -> Option<ProviderUsage> {
    if reading.observed_at.is_some_and(|at| (now - at).num_seconds() > CACHE_MAXIMUM_AGE_SECONDS) {
        return None;
    }
    reading.windows.retain(|window| !window.expired_at(now));
    (reading.reports_something() || !reading.metrics.is_empty()).then_some(reading)
}

fn account_json(
    account: &AccountKey, id: &str, label: &str, pinned: Option<&str>, reading: Option<&ProviderUsage>, now: DateTime<Utc>,
) -> Value {
    let mut link = reqwest::Url::parse("pulse://account").expect("static account URL");
    link.path_segments_mut().expect("hierarchical account URL").push(id);
    let name = account.provider.display_name();
    let windows: Vec<_> = reading.into_iter().flat_map(|reading| reading.windows.iter()).map(window_json).collect();
    let required = json!({ "id": id, "provider": account.provider.raw(), "name": name, "label": label,
                          "settingsURL": link.as_str(), "windows": windows });
    let Some(reading) = reading else { return required };
    with_optional(required, [
        ("plan", reading.plan.as_ref().map(|plan| json!(plan))),
        ("creditBalance", reading.credit_balance.as_ref().map(|balance| json!(balance))),
        ("observedAt", reading.observed_at.map(|at| json!(date(at)))),
        ("ageSeconds", reading.observed_at.map(|at| json!((now - at).as_seconds_f64().round() as i64))),
        ("source", reading.origin.map(|origin| json!(route_token(account.provider, origin)))),
        ("headline", reading.headline_window(pinned).map(headline_json)),
        ("metrics", (!reading.metrics.is_empty()).then(|| Value::Array(reading.metrics.iter().map(metric_json).collect()))),
    ])
}

fn headline_json(window: &UsageWindow) -> Value {
    with_optional(json!({ "windowId": window.id, "usedPercent": window.percent_value(false), "exhausted": window.is_exhausted }), [
        ("resetsAt", window.resets_at.map(|at| json!(date(at)))),
    ])
}

fn window_json(window: &UsageWindow) -> Value {
    let kind = match window.kind {
        WindowKind::Other(seconds) => json!(format!("other:{seconds}")),
        kind => json!(kind)["type"].clone(),
    };
    with_optional(json!({ "id": window.id, "kind": kind, "usedPercent": window.percent_value(false),
                          "usedFraction": window.used_fraction, "exhausted": window.is_exhausted,
                          "windowSeconds": window.window_seconds, "reportsLength": window.reports_length,
                          "estimated": window.estimate.is_some() }), [
        ("scope", window.scope.as_ref().map(|scope| json!(scope))),
        ("label", window.label.as_ref().map(|label| json!(label))),
        ("estimatedFrom", window.estimate.map(|estimate| json!(estimate))),
        ("resetsAt", window.resets_at.map(|at| json!(date(at)))),
        ("expiresAt", window.next_expiry.as_ref().map(|expiry| json!(date(expiry.at)))),
        ("expiringAmount", window.next_expiry.as_ref().map(|expiry| json!(expiry.amount))),
    ])
}

fn metric_json(metric: &Metric) -> Value {
    with_optional(json!({ "id": metric.id, "label": metric.label, "value": metric.value }), [
        ("unit", metric.unit.as_ref().map(|unit| json!(unit))),
        ("history", (!metric.history.is_empty()).then(|| {
            let mut points: Vec<_> = metric.history.iter().collect();
            points.sort_by_key(|point| point.t);
            Value::Array(points.into_iter().map(|point| json!({ "t": date(point.t), "v": point.v })).collect())
        })),
    ])
}

fn route_token(provider: Provider, origin: UsageRoute) -> &'static str {
    match origin {
        UsageRoute::Endpoint | UsageRoute::ApiKey => "endpoint",
        UsageRoute::StatusLine => "statusLine",
        UsageRoute::LocalLogin => "desktopSession",
        UsageRoute::BrowserSession => "webSession",
        UsageRoute::Helper => match provider {
            Provider::Codex => "appServer",
            Provider::Kiro => "kiroACP",
            Provider::Antigravity => "languageServer",
            _ => "helper",
        },
        UsageRoute::AntigravityCli => "antigravityCLI",
        UsageRoute::MagpieGateway => "magpieGateway",
        UsageRoute::MagpieRemote => "magpieRemote",
        UsageRoute::LocalStore => "appCache",
        UsageRoute::Extension => "extension",
    }
}

fn date(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn with_optional<const N: usize>(mut json: Value, fields: [(&str, Option<Value>); N]) -> Value {
    let object = json.as_object_mut().expect("report fields belong to an object");
    object.extend(fields.into_iter().filter_map(|(key, value)| value.map(|value| (key.to_owned(), value))));
    json
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;
    use crate::extension_report::MetricPoint;
    use crate::model::{Estimate, Expiry};

    fn now() -> DateTime<Utc> {
        "2027-01-15T08:00:00.123Z".parse().unwrap()
    }

    fn write(dir: &Path, rail: Value, readings: &[ProviderUsage]) {
        std::fs::write(dir.join("settings.json"), rail.to_string()).unwrap();
        std::fs::write(dir.join("cache.json"), serde_json::to_vec(readings).unwrap()).unwrap();
    }

    #[test]
    fn reads_the_stored_rail_in_order_and_omits_missing_readings() {
        let dir = tempfile::tempdir().unwrap();
        let at = now();
        let rail = json!({
            "enabledAccounts": ["claudeCode", "claudeCode#team%2Fwest", "claudeCode#removed", "codex", "unknown"],
            "providerOrder": ["unknown", "codex", "grok", "claudeCode#team%2Fwest", "codex"],
            "accountNames": { "codex": "My Codex", "claudeCode#team%2Fwest": "Team" },
            "extraAccounts": [{"id": "claudeCode#team%2Fwest", "provider": "claudeCode", "name": "Stored team"}],
            "ignored": "synthetic-settings-secret"
        });
        let reading = |provider| ProviderUsage::live(AccountKey::primary(provider),
            vec![UsageWindow::new("week", WindowKind::Weekly, 0.3, 7 * 86_400)], at - TimeDelta::milliseconds(900_500));
        write(dir.path(), rail, &[reading(Provider::Codex).with_origin(UsageRoute::Helper), reading(Provider::Grok)]);
        let settings = std::fs::read(dir.path().join("settings.json")).unwrap();
        let cache = std::fs::read(dir.path().join("cache.json")).unwrap();
        let output = encode(dir.path(), at);
        assert_eq!(output, json!({ "generatedAt": "2027-01-15T08:00:00Z", "accounts": [
            {"id":"codex", "provider":"codex", "name":"Codex", "label":"My Codex",
             "settingsURL":"pulse://account/codex", "source":"appServer", "observedAt":"2027-01-15T07:44:59Z", "ageSeconds":901,
             "headline":{"windowId":"week", "usedPercent":30, "exhausted":false},
             "windows":[{"id":"week", "kind":"weekly", "usedPercent":30, "usedFraction":0.3,
                          "exhausted":false, "windowSeconds":604800, "reportsLength":true, "estimated":false}]},
            {"id":"claudeCode#team%2Fwest", "provider":"claudeCode", "name":"Claude Code", "label":"Team",
             "settingsURL":"pulse://account/claudeCode%23team%252Fwest", "windows":[]},
            {"id":"claudeCode", "provider":"claudeCode", "name":"Claude Code", "label":"Claude Code",
             "settingsURL":"pulse://account/claudeCode", "windows":[]}
        ] }));
        assert_eq!(std::fs::read(dir.path().join("settings.json")).unwrap(), settings);
        assert_eq!(std::fs::read(dir.path().join("cache.json")).unwrap(), cache);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn headline_respects_the_pin_then_the_windows_five_hour_priority() {
        let dir = tempfile::tempdir().unwrap();
        let at = now();
        let week = UsageWindow::new("week", WindowKind::Weekly, 0.996, 7 * 86_400);
        let five = UsageWindow::new("five", WindowKind::FiveHour, 0.0003, 5 * 3600);
        let scoped = UsageWindow::new("scoped", WindowKind::FiveHour, 0.8, 5 * 3600).with_scope("Premium");
        let expired = UsageWindow::new("expired", WindowKind::Daily, 1.0, 86_400).with_reset(Some(at));
        let mut estimated = UsageWindow::new("estimate", WindowKind::Balance, 1.0, 0);
        estimated.reports_length = false;
        estimated.estimate = Some(Estimate::YourBudget);
        estimated.next_expiry = Some(Expiry { at: at + TimeDelta::hours(1), amount: 17.25,
            covers_remainder: false, lots: None, total_amount: None });
        let reading = ProviderUsage::live(AccountKey::primary(Provider::Codex), vec![week, five, scoped, expired, estimated], at);
        let rail = |pin| json!({"enabledAccounts": ["codex"], "pinnedWindows": {"codex": pin}});

        write(dir.path(), rail("expired"), std::slice::from_ref(&reading));
        let report = encode(dir.path(), at);
        let entry = &report["accounts"][0];
        assert_eq!(entry["headline"]["windowId"], "five");
        assert_eq!(entry["headline"]["usedPercent"], 1);
        assert_eq!(entry["windows"][0]["usedPercent"], 99);
        assert_eq!(entry["windows"][0]["usedFraction"], 0.996);
        assert_eq!(entry["windows"][2]["scope"], "Premium");
        let balance = &entry["windows"][3];
        assert_eq!(balance, &json!({ "id":"estimate", "kind":"balance", "usedPercent":100, "usedFraction":1.0,
            "exhausted":false, "windowSeconds":0, "reportsLength":false, "estimated":true, "estimatedFrom":"yourBudget",
            "expiresAt":"2027-01-15T09:00:00Z", "expiringAmount":17.25 }));

        write(dir.path(), rail("week"), &[reading]);
        assert_eq!(encode(dir.path(), at)["accounts"][0]["headline"]["windowId"], "week");
    }

    #[test]
    fn extension_labels_and_metrics_are_untranslated_and_history_is_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let at = now();
        let rail = json!({ "enabledAccounts": ["extension#relay"],
            "extraAccounts": [{"id":"extension#relay", "provider":"extension", "name":"Relay Quota"}] });
        let account = AccountKey::from_id("extension#relay").unwrap();
        let mut window = UsageWindow::new("extension.month", WindowKind::Other(0), 0.4, 0);
        window.reports_length = false;
        window.label = Some("Monthly requests".into());
        let mut reading = ProviderUsage::live(account, vec![window], at).with_origin(UsageRoute::Extension);
        reading.metrics = vec![
            Metric { id: "ttft".into(), label: "首字时间".into(), unit: Some("ms".into()), value: 320.25,
                history: vec![MetricPoint { t: at, v: 320.25 }, MetricPoint { t: at - TimeDelta::hours(1), v: 410.0 }] },
            Metric { id: "rate".into(), label: "Output rate".into(), unit: None, value: 87.4, history: Vec::new() },
        ];
        write(dir.path(), rail.clone(), std::slice::from_ref(&reading));
        let report = encode(dir.path(), at);
        let entry = &report["accounts"][0];
        assert_eq!(entry["label"], "Relay Quota");
        assert_eq!(entry["provider"], "extension");
        assert_eq!(entry["source"], "extension");
        assert_eq!(entry["settingsURL"], "pulse://account/extension%23relay");
        assert_eq!(entry["windows"][0]["kind"], "other:0");
        assert_eq!(entry["windows"][0]["label"], "Monthly requests");
        assert_eq!(entry["metrics"], json!([
            {"id":"ttft", "label":"首字时间", "unit":"ms", "value":320.25, "history":[
                {"t":"2027-01-15T07:00:00Z", "v":410.0}, {"t":"2027-01-15T08:00:00Z", "v":320.25}]},
            {"id":"rate", "label":"Output rate", "value":87.4}
        ]));
        reading.windows.clear();
        write(dir.path(), rail, &[reading]);
        assert_eq!(encode(dir.path(), at)["accounts"][0]["metrics"], entry["metrics"]);
    }

    #[test]
    fn empty_or_unreadable_files_and_expired_cache_entries_do_not_create_figures() {
        let dir = tempfile::tempdir().unwrap();
        let at = now();
        assert_eq!(encode(dir.path(), at)["accounts"], json!([]));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        let rail = json!({"enabledAccounts":["codex"]});
        let account = AccountKey::primary(Provider::Codex);
        let week = UsageWindow::new("week", WindowKind::Weekly, 0.2, 604_800);
        let expired = ProviderUsage::live(account, vec![week], at - TimeDelta::seconds(CACHE_MAXIMUM_AGE_SECONDS + 1));
        write(dir.path(), rail, &[expired]);
        let empty = encode(dir.path(), at);
        assert_eq!(empty["accounts"][0]["windows"], json!([]));
        assert!(empty["accounts"][0].get("observedAt").is_none());
        std::fs::write(dir.path().join("cache.json"), "broken cache").unwrap();
        assert_eq!(encode(dir.path(), at), empty);
        std::fs::write(dir.path().join("settings.json"), "broken settings").unwrap();
        assert_eq!(encode(dir.path(), at)["accounts"], json!([]));
    }
}

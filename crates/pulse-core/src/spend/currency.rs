//! Display preferences and ExchangeRate-API's USD rates for API price estimates.

use std::collections::BTreeMap;
use std::future::Future;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use chrono::Utc;
use serde::{de::IntoDeserializer, Deserialize, Serialize};
use serde_json::Value;

use crate::service::http_client_with_timeout;
use crate::settings::AppSettings;

const SETTINGS_FILE: &str = "display-currency.json";
const RATES_FILE: &str = "exchange-rates.json";
const SOURCE: &str = "https://open.er-api.com/v6/latest/USD";
const MIN_INTERVAL: i64 = 3600;
const MAX_MANUAL_RATE: f64 = 100_000.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum DisplayCurrency {
    #[default]
    Usd,
    Cny,
    Hkd,
    Twd,
    Jpy,
    Krw,
    Rub,
}

type Rates = BTreeMap<DisplayCurrency, f64>;

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    currency: DisplayCurrency,
    manual_rates: Rates,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum CurrencyChange {
    Select { currency: DisplayCurrency },
    SetRate { currency: DisplayCurrency, rate: f64 },
    ClearRate { currency: DisplayCurrency },
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RatesSnapshot {
    updated_at: i64,
    next_update_at: i64,
    fetched_at: i64,
    rates: Rates,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RateCache {
    last_attempt_at: Option<i64>,
    snapshot: Option<RatesSnapshot>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrencyState {
    currency: DisplayCurrency,
    manual_rate: Option<f64>,
    fetched_rate: Option<f64>,
    /// Unix seconds, supplied by the exchange-rate source.
    updated_at: Option<i64>,
}

fn valid_rate(rate: f64) -> bool {
    rate.is_finite() && rate > 0.0
}

fn valid_manual_rate(rate: f64) -> bool {
    valid_rate(rate) && rate <= MAX_MANUAL_RATE
}

fn read_settings(dir: &Path) -> io::Result<Settings> {
    let settings: Settings = match std::fs::read(dir.join(SETTINGS_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(error) => return Err(error),
    };
    if settings.manual_rates.iter().any(|(code, rate)| *code == DisplayCurrency::Usd || !valid_manual_rate(*rate)) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid stored manual exchange rate"));
    }
    Ok(settings)
}

fn valid_times(updated: i64, next: i64) -> bool {
    updated > 0 && next >= updated && chrono::DateTime::from_timestamp(next, 0).is_some()
}

fn read_rates(dir: &Path) -> RateCache {
    let mut cache: RateCache = std::fs::read(dir.join(RATES_FILE)).ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    if let Some(snapshot) = &mut cache.snapshot {
        snapshot.rates.retain(|code, rate| *code != DisplayCurrency::Usd && valid_rate(*rate));
        if snapshot.rates.is_empty() || !valid_times(snapshot.updated_at, snapshot.next_update_at) {
            cache.snapshot = None;
        }
    }
    cache
}

fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    std::fs::create_dir_all(path.parent().expect("currency data directory"))?;
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

pub fn currency_state(dir: &Path) -> io::Result<CurrencyState> {
    let settings = read_settings(dir)?;
    let cache = read_rates(dir);
    let snapshot = cache.snapshot.as_ref();
    let fetched_rate = snapshot.and_then(|snapshot| snapshot.rates.get(&settings.currency).copied());
    Ok(CurrencyState {
        currency: settings.currency,
        manual_rate: settings.manual_rates.get(&settings.currency).copied(),
        fetched_rate,
        updated_at: fetched_rate.and_then(|_| snapshot.map(|snapshot| snapshot.updated_at)),
    })
}

pub fn save_currency(dir: &Path, change: CurrencyChange) -> io::Result<()> {
    static WRITES: Mutex<()> = Mutex::new(());
    let _guard = WRITES.lock().expect("currency settings writes");
    let mut settings = read_settings(dir)?;
    match change {
        CurrencyChange::Select { currency } => settings.currency = currency,
        CurrencyChange::SetRate { currency, rate } if currency != DisplayCurrency::Usd && valid_manual_rate(rate) => {
            settings.manual_rates.insert(currency, rate);
        }
        CurrencyChange::ClearRate { currency } if currency != DisplayCurrency::Usd => {
            settings.manual_rates.remove(&currency);
        }
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid manual exchange rate or currency")),
    }
    write_json(&dir.join(SETTINGS_FILE), &settings)
}

fn parse_rates(body: &Value, fetched_at: i64) -> Option<RatesSnapshot> {
    if body.get("result")?.as_str()? != "success" || body.get("base_code")?.as_str()? != "USD" {
        return None;
    }
    let updated_at = body.get("time_last_update_unix")?.as_i64()?;
    let next_update_at = body.get("time_next_update_unix")?.as_i64()?;
    if !valid_times(updated_at, next_update_at) {
        return None;
    }
    let rates: Rates = body.get("rates")?.as_object()?.iter().filter_map(|(key, value)| {
        let currency: Result<DisplayCurrency, serde::de::value::Error> = DisplayCurrency::deserialize(key.as_str().into_deserializer());
        let currency = currency.ok()?;
        let rate = value.as_f64()?;
        (currency != DisplayCurrency::Usd && valid_rate(rate)).then_some((currency, rate))
    }).collect();
    (!rates.is_empty()).then_some(RatesSnapshot { updated_at, next_update_at, fetched_at, rates })
}

fn due(cache: &RateCache, previous_attempt: Option<i64>, now: i64) -> bool {
    let last_request = [previous_attempt, cache.last_attempt_at, cache.snapshot.as_ref().map(|rates| rates.fetched_at)]
        .into_iter().flatten().max();
    cache.snapshot.as_ref().is_none_or(|rates| now >= rates.next_update_at)
        && last_request.is_none_or(|attempt| now.saturating_sub(attempt) >= MIN_INTERVAL)
}

async fn download(settings: &AppSettings) -> Option<Value> {
    let client = http_client_with_timeout(settings, Duration::from_secs(20)).ok()?;
    let response = client.get(SOURCE).send().await.ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    response.json().await.ok()
}

/// Attempts are shared across webviews and saved before the request so restarts respect the cooldown.
pub async fn refresh_rates(dir: &Path, settings: &AppSettings) -> io::Result<bool> {
    static ATTEMPT: tokio::sync::Mutex<Option<i64>> = tokio::sync::Mutex::const_new(None);
    refresh_with(dir, &ATTEMPT, Utc::now().timestamp(), download(settings)).await
}

async fn refresh_with(
    dir: &Path,
    attempt: &tokio::sync::Mutex<Option<i64>>,
    now: i64,
    fetch: impl Future<Output = Option<Value>>,
) -> io::Result<bool> {
    let Ok(mut last_attempt) = attempt.try_lock() else { return Ok(false) };
    let mut cache = read_rates(dir);
    if read_settings(dir)?.currency == DisplayCurrency::Usd || !due(&cache, *last_attempt, now) {
        return Ok(false);
    }
    *last_attempt = Some(now);
    cache.last_attempt_at = Some(now);
    let path = dir.join(RATES_FILE);
    write_json(&path, &cache)?;
    let Some(snapshot) = fetch.await.and_then(|body| parse_rates(&body, now)) else { return Ok(false) };
    if cache.snapshot.as_ref().is_some_and(|old| snapshot.updated_at < old.updated_at) {
        return Ok(false);
    }
    cache.snapshot = Some(snapshot);
    write_json(&path, &cache)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const UPDATED: i64 = 1_792_022_551;
    const NEXT: i64 = 1_792_109_501;

    fn fixture() -> Value {
        json!({
            "result": "success", "base_code": "USD", "time_last_update_unix": UPDATED,
            "time_next_update_unix": NEXT, "rates": { "USD": 1, "AED": 3.67, "CNY": 6.7,
                "HKD": 7.8, "TWD": 32, "JPY": 158.3, "KRW": 1339.81, "RUB": 83.9 },
        })
    }

    #[test]
    fn requires_success_from_usd_with_ordered_dates_and_valid_offered_rates() {
        let valid = parse_rates(&fixture(), UPDATED).unwrap();
        assert_eq!(valid.rates.len(), 6);
        assert_eq!(valid.rates[&DisplayCurrency::Krw], 1339.81);
        assert_eq!(valid.next_update_at, NEXT);
        for (key, value) in [
            ("result", json!("error")), ("base_code", json!("EUR")), ("time_next_update_unix", json!(10)),
            ("rates", json!({ "AED": 3.67, "CNY": true, "HKD": "7.8", "JPY": 0, "RUB": -1 })),
        ] {
            let mut invalid = fixture();
            invalid[key] = value;
            assert!(parse_rates(&invalid, UPDATED).is_none(), "{key}");
        }
    }

    #[tokio::test]
    async fn refresh_keeps_last_good_rates_after_failure_and_throttles_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let attempt = tokio::sync::Mutex::new(None);
        assert!(!refresh_with(dir, &attempt, UPDATED, async { panic!("USD never fetches") }).await.unwrap());
        save_currency(dir, CurrencyChange::Select { currency: DisplayCurrency::Cny }).unwrap();
        assert!(refresh_with(dir, &attempt, UPDATED, async { Some(fixture()) }).await.unwrap());
        assert!(!refresh_with(dir, &attempt, NEXT - 1, async { panic!("source isn't due") }).await.unwrap());
        assert!(!refresh_with(dir, &attempt, NEXT, async { None }).await.unwrap());
        assert_eq!(currency_state(dir).unwrap().fetched_rate, Some(6.7));
        let restarted = tokio::sync::Mutex::new(None);
        assert!(!refresh_with(dir, &restarted, NEXT + 3599, async { panic!("still cooling down") }).await.unwrap());
        let mut next = fixture();
        next["time_last_update_unix"] = json!(NEXT);
        next["time_next_update_unix"] = json!(NEXT + 86_400);
        next["rates"]["CNY"] = json!(7.2);
        assert!(refresh_with(dir, &restarted, NEXT + 3600, async { Some(next) }).await.unwrap());
        assert_eq!(currency_state(dir).unwrap().fetched_rate, Some(7.2));
    }

    #[test]
    fn preferences_preserve_each_currency_and_refuse_invalid_changes() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        use DisplayCurrency::{Cny, Jpy, Usd};
        save_currency(dir, CurrencyChange::Select { currency: Cny }).unwrap();
        save_currency(dir, CurrencyChange::SetRate { currency: Cny, rate: 7.12 }).unwrap();
        save_currency(dir, CurrencyChange::Select { currency: Jpy }).unwrap();
        save_currency(dir, CurrencyChange::SetRate { currency: Jpy, rate: 149.0 }).unwrap();
        for (currency, rate) in [(Jpy, 0.0), (Jpy, -1.0), (Jpy, 100_001.0), (Jpy, f64::INFINITY), (Usd, 1.0)] {
            assert!(save_currency(dir, CurrencyChange::SetRate { currency, rate }).is_err());
        }
        assert_eq!(currency_state(dir).unwrap().manual_rate, Some(149.0));
        save_currency(dir, CurrencyChange::Select { currency: Cny }).unwrap();
        assert_eq!(currency_state(dir).unwrap().manual_rate, Some(7.12));
        save_currency(dir, CurrencyChange::ClearRate { currency: Cny }).unwrap();
        assert_eq!(currency_state(dir).unwrap().manual_rate, None);
    }
}

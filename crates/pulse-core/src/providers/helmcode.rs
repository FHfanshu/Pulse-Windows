// Ported from upstream Providers/Profiled/HelmcodeUsageService.swift.
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{HeaderValue, ACCEPT, COOKIE, ORIGIN, REFERER};
use serde::Deserialize;
use serde_json::Value;

use super::{pasted_cookie, profile, REQUEST_TIMEOUT};
use crate::model::{AccountKey, Amounts, ProviderUsage, Unavailability as Fail, UsageRoute, UsageWindow, WindowKind};
use crate::provider::Provider;
use crate::service::{FetchContext, UsageService};

pub struct Helmcode;

#[async_trait]
impl UsageService for Helmcode {
    fn provider(&self) -> Provider { Provider::Helmcode }

    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage {
        match fetch_windows(ctx, account).await {
            Ok(windows) => profile::reading(account, windows, ctx).with_origin(UsageRoute::BrowserSession),
            Err(reason) => ProviderUsage::unavailable(account.clone(), reason),
        }
    }
}

fn credential(saved: &str) -> Option<(&'static str, HeaderValue)> {
    // The prefix binds the manually supplied session to its tenant in the same secret slot.
    if let Some(cookie) = saved.trim().strip_prefix("https://cloud-api.nan.builders ") {
        return Some(("nan.builders", pasted_cookie(cookie, &[])?));
    }
    let saved = saved.trim();
    let cookie = match saved.strip_prefix("https://cloud-api.helmcode.com ") {
        Some(cookie) => cookie,
        None if saved.split_ascii_whitespace().next().is_some_and(|word|
            word.split_once("://").is_some_and(|(scheme, _)| !scheme.contains('='))) => return None,
        None => saved,
    };
    Some(("helmcode.com", pasted_cookie(cookie, &["__Host-session"])?))
}

async fn fetch_windows(ctx: &FetchContext, account: &AccountKey) -> Result<Vec<UsageWindow>, Fail> {
    let (domain, cookie) = ctx.api_key(account).as_deref().and_then(credential).ok_or(Fail::SessionMissing)?;
    let request = |path| ctx.http.get(format!("https://cloud-api.{domain}{path}"))
        .timeout(REQUEST_TIMEOUT)
        .header(COOKIE, cookie.clone()).header(ACCEPT, "application/json")
        .header(ORIGIN, format!("https://cloud.{domain}"))
        .header(REFERER, format!("https://cloud.{domain}/dashboard"));
    let (status, bytes) = crate::response_log::read(request("/api/usage/credits")).await.map_err(|_| Fail::Unreachable)?;
    match status {
        404 => {}
        200..=299 => {
            if let Some(window) = metered(&bytes)? { return Ok(vec![window]); }
        }
        300..=399 | 401 | 403 => return Err(Fail::SessionExpired),
        429 => return Err(Fail::RateLimited),
        _ => return Err(Fail::ServerError),
    }
    let quota = profile::send(ctx, request("/api/usage/quota"), Fail::SessionExpired).await?;
    let premium = profile::send(ctx, request("/api/billing").timeout(Duration::from_secs(5)), Fail::SessionExpired)
        .await.is_ok_and(|body| is_premium(&body));
    token_caps(&quota, premium)
}

fn metered(body: &[u8]) -> Result<Option<UsageWindow>, Fail> {
    let object: Value = profile::decode(body)?;
    if !object["enabled"].as_bool().ok_or(Fail::UnreadableReply)? { return Ok(None); }
    let figure = |key: &str| object[key].as_f64().filter(|v| v.is_finite() && *v >= 0.0);
    let allowance = figure("allowanceCredits").ok_or(Fail::UnreadableReply)?;
    let used = figure("usedCredits").ok_or(Fail::UnreadableReply)?;
    if allowance == 0.0 { return Err(Fail::NoLimitsReported); }
    if !(used / allowance).is_finite() { return Err(Fail::UnreadableReply); }
    let start = profile::date(object["periodStart"].as_str());
    let end = profile::date(object["periodEnd"].as_str());
    let length = start.zip(end).and_then(|(start, end)| UsageWindow::length((end - start).num_seconds(), 1));
    let remaining = figure("remainingCredits");
    let pack = figure("packCredits").unwrap_or(0.0);
    let mut window = UsageWindow::new("helmcode.credits", WindowKind::Credits, used / allowance, length.unwrap_or(30 * 86_400))
        .with_reset(end).exhausted(remaining == Some(0.0) && pack == 0.0);
    window.reports_length = length.is_some();
    window.reports_exhaustion = remaining.is_some() || pack > 0.0;
    window.amounts = Some(Amounts { used, remaining, limit: allowance, currency: None });
    Ok(Some(window))
}

#[derive(Deserialize)]
struct Quota { models: Vec<Model> }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Model {
    model: String,
    cap: Option<f64>,
    tokens_used: Option<f64>,
    remaining: Option<f64>,
    period_end: Option<String>,
    window_hours: Option<i64>,
}

fn is_premium(body: &[u8]) -> bool {
    profile::decode::<Value>(body).is_ok_and(|object| object["subscription"]["premium"] == true)
}

fn token_caps(body: &[u8], premium: bool) -> Result<Vec<UsageWindow>, Fail> {
    let quota: Quota = profile::decode(body)?;
    let windows: Vec<_> = quota.models.into_iter().filter_map(|model| {
        let cap = model.cap.filter(|v| v.is_finite() && *v > 0.0)?;
        let used = model.tokens_used.filter(|v| v.is_finite() && *v >= 0.0)?;
        if !(used / cap).is_finite() { return None; }
        let (kind, seconds, stated) = match model.window_hours {
            Some(hours) if premium => {
                let length = UsageWindow::length(hours, 3600)?;
                (if length == 18_000 { WindowKind::FiveHour } else { WindowKind::Other(length) }, length, true)
            }
            Some(_) => return None,
            None => (WindowKind::Monthly, 30 * 86_400, false),
        };
        let mut window = UsageWindow::new(format!("helmcode.model.{}", model.model), kind, used / cap, seconds)
            .with_scope(model.model).with_reset(profile::date(model.period_end.as_deref()))
            .exhausted(model.remaining.is_some_and(|v| v <= 0.0));
        window.reports_length = stated;
        Some(window)
    }).collect();
    if windows.is_empty() { return Err(Fail::NoLimitsReported); }
    Ok(windows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::profile::test_support::fixture;

    #[test]
    fn prefers_metered_credits_and_only_includes_premium_rolling_caps() {
        let metered_window = metered(&fixture("helmcode-credits.json")).unwrap().unwrap();
        assert_eq!(metered_window.used_fraction, 1750.5 / 7000.0);
        assert_eq!(metered_window.window_seconds, 30 * 86_400);
        assert_eq!(metered(br#"{"enabled":false}"#), Ok(None));
        assert_eq!(metered(br#"{"enabled":true}"#), Err(Fail::UnreadableReply));
        let quota = fixture("helmcode-quota.json");
        assert_eq!(token_caps(&quota, false).unwrap().len(), 2);
        let caps = token_caps(&quota, is_premium(&fixture("helmcode-billing-premium.json"))).unwrap();
        assert_eq!(caps[1].kind, WindowKind::Other(14_400));
        assert!(caps[2].is_exhausted);
    }

    #[test]
    fn a_manual_session_is_bound_to_one_tenant() {
        let (domain, cookie) = credential("Cookie: __Host-session=fixture; analytics=test").unwrap();
        assert_eq!((domain, cookie.to_str().unwrap()), ("helmcode.com", "__Host-session=fixture"));
        let (domain, cookie) = credential("https://cloud-api.nan.builders Cookie: token=fixture; _ga=test").unwrap();
        assert_eq!((domain, cookie.to_str().unwrap()), ("nan.builders", "token=fixture"));
        assert!(credential("https://example.test Cookie: __Host-session=fixture").is_none());
        assert!(credential("HTTPS://example.test ignored=fixture; __Host-session=fixture").is_none());
    }
}

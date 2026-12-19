// Ported from upstream Providers/Profiled/WorkBuddyUsageService.swift.
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, FixedOffset, Local, NaiveDateTime, Utc};
use reqwest::header::{HeaderValue, ACCEPT, COOKIE, ORIGIN, REFERER, USER_AGENT};
use serde_json::{json, Value};
use tokio::time::Instant;

use super::{pasted_cookie, profile, REQUEST_TIMEOUT};
use crate::model::{AccountKey, Amounts, Expiry, ProviderUsage, Unavailability as Fail, UsageRoute, UsageWindow, WindowKind};
use crate::provider::Provider;
use crate::service::{FetchContext, UsageService};
use crate::store::FETCH_TIMEOUT;

const ORIGIN_URL: &str = "https://www.workbuddy.cn";
pub(super) const SUMMARY: &str = "/billing/meter/get-user-resource-summary";
pub(super) const PAID: &str = "/billing/meter/get-user-resource-paid-packages";
pub(super) const FREE: &str = "/billing/meter/get-user-resource-free-packages";
pub(super) const ENTERPRISE: &str = "/v2/billing/meter/get-enterprise-user-usage";
const REWARD: &str = "TCACA_code_007_nzdH5h4Nl0";
const SUMMARY_RETURN_MARGIN: Duration = Duration::from_secs(5);
const PAID_CODES: &[&str] = &[
    "TCACA_code_002_AkiJS3ZHF5", "TCACA_code_005_maRGyrHhw1", "TCACA_code_003_FAnt7lcmRT",
    "TCACA_code_023_4xbGhMrE6q", "TCACA_code_026_BaESVICNoi", "TCACA_code_027_0FCGVA6vSa",
    "TCACA_code_043_6oIkxT7Z0S", "TCACA_code_009_0XmEQc2xOf", "TCACA_code_038_OhvqZtiPKr", "TCACA_code_036_lupO5WgNdG",
];
const FREE_CODES: &[&str] = &[
    "TCACA_code_001_PqouKr6QWV", "TCACA_code_008_cfWoLwvjU4", "TCACA_code_035_ArVxJcGDsm",
    "TCACA_code_006_DbXS0lrypC", "TCACA_code_039_KRcQj7wUat", "TCACA_code_040_mi9rCYg46x",
    REWARD, "TCACA_code_028_NtpWi0jzXs", "TCACA_code_037_WxOD3MpI2o", "TCACA_code_029_6wCGEWquYy", "TCACA_code_030_BjSt89qTvr",
];

pub struct WorkBuddy;

#[async_trait]
impl UsageService for WorkBuddy {
    fn provider(&self) -> Provider { Provider::WorkBuddy }

    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage {
        fetch(ctx, account).await.unwrap_or_else(|reason| ProviderUsage::unavailable(account.clone(), reason))
    }
}

enum Route {
    Browser { cookie: HeaderValue, user_agent: HeaderValue, listing_deadline: Instant },
    #[cfg(windows)]
    Desktop(super::workbuddy_desktop::Connection),
}

impl Route {
    async fn post(&mut self, ctx: &FetchContext, path: &str, body: Value) -> Result<Value, Fail> {
        let bytes = match self {
            Self::Browser { cookie, user_agent, listing_deadline } => {
                if !matches!(path, SUMMARY | PAID | FREE) { return Err(Fail::UnreadableReply); }
                let timeout = if path == SUMMARY {
                    REQUEST_TIMEOUT
                } else {
                    let remaining = listing_deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() { return Err(Fail::Unreachable); }
                    REQUEST_TIMEOUT.min(remaining)
                };
                let request = ctx.http.post(format!("{ORIGIN_URL}{path}"))
                    .timeout(timeout)
                    .header(COOKIE, cookie.clone()).header(USER_AGENT, user_agent.clone())
                    .header(ACCEPT, "application/json").header(ORIGIN, ORIGIN_URL)
                    .header(REFERER, "https://www.workbuddy.cn/profile/plans-usage").json(&body);
                profile::send(ctx, request, Fail::SessionExpired).await?
            }
            #[cfg(windows)]
            Self::Desktop(connection) => connection.post(path, body).await?,
        };
        answer(&bytes)
    }
}

fn browser_credential(saved: &str) -> Option<(HeaderValue, HeaderValue)> {
    let marker = "user-agent:";
    let offset = saved.to_ascii_lowercase().rfind(marker)?;
    let (cookie, agent) = saved.split_at(offset);
    if !cookie.ends_with(char::is_whitespace) { return None; }
    let agent = agent[marker.len()..].trim();
    if agent.is_empty() || !agent.bytes().all(|byte| (32..=126).contains(&byte)) { return None; }
    Some((pasted_cookie(cookie, &[])?, HeaderValue::from_str(agent).ok()?))
}

async fn fetch(ctx: &FetchContext, account: &AccountKey) -> Result<ProviderUsage, Fail> {
    // Optional listings share the account's budget, including any desktop attempt.
    let listing_deadline = Instant::now() + FETCH_TIMEOUT.saturating_sub(SUMMARY_RETURN_MARGIN);
    let source = ctx.source(Provider::WorkBuddy);
    let mut reason = Fail::SessionMissing;
    #[cfg(windows)]
    if source != Some("browserSession") {
        let desktop = async {
            let connection = super::workbuddy_desktop::Connection::open(&ctx.home).await?;
            let mut route = Route::Desktop(connection);
            if super::workbuddy_desktop::is_enterprise(ctx) {
                return enterprise(&route.post(ctx, ENTERPRISE, json!({})).await?, ctx, account);
            }
            let summary = summary(&route.post(ctx, SUMMARY, json!({})).await?)?;
            if summary.total == 0.0 && summary.rewards.is_none() {
                if let Ok(value) = route.post(ctx, ENTERPRISE, json!({})).await {
                    if let Ok(usage) = enterprise(&value, ctx, account) { return Ok(usage); }
                }
                return Err(Fail::NoLimitsReported);
            }
            personal(&mut route, summary, ctx, account).await
        };
        match desktop.await {
            Ok(usage) => return Ok(usage.with_origin(UsageRoute::LocalLogin)),
            Err(fail) if source == Some("desktopApp") => return Err(fail),
            Err(Fail::LocalAppMissing) => {}
            Err(fail) => reason = fail,
        }
    }
    let (cookie, user_agent) = ctx.api_key(account).as_deref().and_then(browser_credential).ok_or(reason)?;
    let mut route = Route::Browser { cookie, user_agent, listing_deadline };
    let summary = summary(&route.post(ctx, SUMMARY, json!({})).await?)?;
    personal(&mut route, summary, ctx, account).await.map(|usage| usage.with_origin(UsageRoute::BrowserSession))
}

fn answer(bytes: &[u8]) -> Result<Value, Fail> {
    let mut reply: Value = profile::decode(bytes)?;
    if !reply.is_object() { return Err(Fail::UnreadableReply); }
    if reply["code"].as_i64() != Some(0) { return Err(Fail::ServerError); }
    let payload = reply["data"].take();
    if !payload.is_object() { return Err(Fail::UnreadableReply); }
    Ok(payload)
}

#[derive(Clone, Copy, Default)]
struct Credits { total: f64, remaining: f64 }

struct Summary { total: f64, remaining: f64, rewards: Option<Credits>, plan: Option<String> }

fn add(group: &mut Credits, row: &Value) -> Option<()> {
    let size = amount(&row["CycleTotalCapacity"])?;
    let left = amount(&row["CycleRemainCapacity"])?;
    group.total += size;
    group.remaining += left;
    Some(())
}

fn summary(value: &Value) -> Result<Summary, Fail> {
    let mut credits = Credits::default();
    let mut rewards = Credits::default();
    for package in value["Packages"].as_array().ok_or(Fail::UnreadableReply)?.iter().filter(|p| p["CapacityUnit"] == "credits") {
        add(&mut credits, package).ok_or(Fail::UnreadableReply)?;
    }
    for group in value["CreditGroups"].as_array().into_iter().flatten()
        .filter(|p| p["CapacityUnit"] == "credits" && p["Kind"] == "benefit") {
        add(&mut rewards, group);
    }
    if ![credits.total, credits.remaining, rewards.total, rewards.remaining].into_iter().all(f64::is_finite) {
        return Err(Fail::UnreadableReply);
    }
    Ok(Summary { total: credits.total, remaining: credits.remaining,
        rewards: (rewards.total > 0.0).then_some(rewards), plan: value["SubscriptionPackageName"].as_str().map(str::to_owned) })
}

struct Grant { code: Option<String>, end: Option<DateTime<Utc>>, remaining: Option<f64> }

fn cycle_end(value: &Value) -> Option<DateTime<Utc>> {
    let local = NaiveDateTime::parse_from_str(value.as_str()?.trim(), "%Y-%m-%d %H:%M:%S").ok()?;
    Some(local.and_local_timezone(FixedOffset::east_opt(8 * 3600)?).single()?.to_utc() + chrono::TimeDelta::seconds(1))
}

fn page(value: &Value) -> Option<(Vec<Grant>, usize, Option<u64>)> {
    let rows = value["Accounts"].as_array()?;
    let grants = rows.iter().filter(|row| row["CapacityUnit"] == "credits").map(|row| Grant {
        code: row["PackageCode"].as_str().map(str::to_owned), end: cycle_end(&row["CycleEndTime"]),
        remaining: amount(&row["CycleCapacityRemain"]),
    }).collect();
    Some((grants, rows.len(), value["TotalCount"].as_u64()))
}

async fn listing(route: &mut Route, ctx: &FetchContext, path: &str, codes: &[&str]) -> Option<Vec<Grant>> {
    let mut result = Vec::new();
    let mut listed = 0;
    for n in 1..=10 {
        let reply = route.post(ctx, path, json!({"PageNumber":n,"PageSize":100,"PackageCodes":codes,"Status":[0,3]})).await.ok()?;
        let (grants, count, total) = page(&reply)?;
        result.extend(grants);
        listed += count as u64;
        if total.map_or(count < 100, |total| listed >= total) { return Some(result); }
        if count == 0 { return None; }
    }
    None
}

async fn personal(route: &mut Route, summary: Summary, ctx: &FetchContext, account: &AccountKey) -> Result<ProviderUsage, Fail> {
    if summary.total == 0.0 && summary.rewards.is_none() { return Err(Fail::NoLimitsReported); }
    let paid = listing(route, ctx, PAID, PAID_CODES).await;
    let paid = paid.filter(|grants| grants.iter().all(|grant| grant.end.is_some()));
    let paid_reset = paid.as_ref().and_then(|grants| next_reset(grants.iter(), ctx.now));
    let free_can_supply_reset = paid.is_some() && paid_reset.is_none();
    let free = if free_can_supply_reset || summary.rewards.is_some() {
        listing(route, ctx, FREE, FREE_CODES).await.unwrap_or_default()
    } else { Vec::new() };
    let reset = if free_can_supply_reset {
        next_reset(free.iter().filter(|grant| grant.code.as_deref() != Some(REWARD)), ctx.now)
    } else { paid_reset };
    Ok(personal_reading(summary, reset, &free, ctx, account))
}

fn next_reset<'a>(grants: impl Iterator<Item = &'a Grant>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    grants.filter_map(|grant| grant.end).filter(|at| *at > now).min()
}

fn personal_reading(summary: Summary, reset: Option<DateTime<Utc>>, grants: &[Grant], ctx: &FetchContext, account: &AccountKey) -> ProviderUsage {
    let mut windows = Vec::new();
    if summary.total > 0.0 {
        windows.push(window("workbuddy.credits", summary.total, summary.remaining, reset).exhausted(summary.remaining == 0.0));
    }
    if let Some(rewards) = summary.rewards {
        let mut rewards_window = window("workbuddy.rewards", rewards.total, rewards.remaining, None);
        rewards_window.kind = WindowKind::RewardCredits;
        rewards_window.next_expiry = reward_expiry(grants, ctx.now);
        windows.push(rewards_window);
    }
    profile::reading(account, windows, ctx).with_plan(summary.plan)
}

fn reward_expiry(grants: &[Grant], now: DateTime<Utc>) -> Option<Expiry> {
    let upcoming = grants.iter().filter(|g| g.code.as_deref() == Some(REWARD))
        .filter_map(|g| Some((g.end?, g.remaining?)))
        .filter(|(at, amount)| *at > now && *amount > 0.0);
    let at = upcoming.clone().map(|(at, _)| at).min()?;
    let date = at.with_timezone(&Local).date_naive();
    let amount: f64 = upcoming.filter(|(at, _)| at.with_timezone(&Local).date_naive() == date)
        .map(|(_, amount)| amount).sum();
    amount.is_finite().then_some(Expiry { at, amount, covers_remainder: false, lots: None, total_amount: None })
}

fn window(id: &str, total: f64, remaining: f64, reset: Option<DateTime<Utc>>) -> UsageWindow {
    let used = (total - remaining).max(0.0);
    let mut window = UsageWindow::new(id, WindowKind::Credits, used / total, 30 * 86_400).with_reset(reset);
    window.reports_length = false;
    window.reports_exhaustion = true;
    window.amounts = Some(Amounts { used, remaining: Some(remaining.max(0.0)), limit: total, currency: None });
    window
}

#[cfg(any(windows, test))]
fn enterprise(value: &Value, ctx: &FetchContext, account: &AccountKey) -> Result<ProviderUsage, Fail> {
    let limit = value.get("limitNum").or_else(|| value.get("limit_num")).ok_or(Fail::UnreadableReply)?;
    if limit.as_f64() == Some(-1.0) || limit.as_str() == Some("-1") { return Err(Fail::NoLimitsReported); }
    let limit = amount(limit).ok_or(Fail::UnreadableReply)?;
    let used = match value.get("credit").or_else(|| value.get("used_num")).filter(|value| !value.is_null()) {
        Some(value) => amount(value).ok_or(Fail::UnreadableReply)?,
        None => 0.0,
    };
    if limit == 0.0 { return Err(Fail::NoLimitsReported); }
    if !(used / limit).is_finite() { return Err(Fail::UnreadableReply); }
    let reset = value.get("cycleEndTime").or_else(|| value.get("cycle_end_time"))
        .and_then(cycle_end).filter(|at| *at > ctx.now);
    let mut window = window("workbuddy.enterprise", limit, (limit - used).max(0.0), reset);
    window.amounts = Some(Amounts { used, remaining: Some((limit - used).max(0.0)), limit, currency: None });
    window.is_exhausted = used >= limit;
    Ok(profile::reading(account, vec![window], ctx))
}

fn amount(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| {
        let text = value.as_str()?.trim();
        let (whole, fraction) = text.split_once('.').map_or((text, None), |(a, b)| (a, Some(b)));
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        (digits(whole) && fraction.is_none_or(digits)).then(|| text.parse::<f64>().ok()).flatten()
    }).filter(|v| v.is_finite() && *v >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::profile::test_support::{context, fixture};

    #[test]
    fn parses_personal_and_enterprise_with_distinct_credit_meanings() {
        let ctx = context();
        let account = AccountKey::primary(Provider::WorkBuddy);
        let value = |name| answer(&fixture(name)).unwrap();
        let summary = summary(&value("workbuddy-summary.json")).unwrap();
        let (paid, _, _) = page(&value("workbuddy-paid-packages.json")).unwrap();
        let (free, _, _) = page(&value("workbuddy-free-packages.json")).unwrap();
        let reset = next_reset(paid.iter(), ctx.now);
        assert!(reset.is_some());
        let usage = personal_reading(summary, reset, &free, &ctx, &account);
        assert_eq!(usage.windows[0].id, "workbuddy.credits");
        assert_eq!(usage.windows[0].resets_at, reset);
        assert_eq!(usage.windows[1].id, "workbuddy.rewards");
        let usage = enterprise(&value("workbuddy-enterprise-usage.json"), &ctx, &account).unwrap();
        assert_eq!(usage.windows[0].used_fraction, 325.35 / 1000.0);
        assert_eq!(usage.windows[0].resets_at, profile::date(Some("2026-11-30T16:00:00Z")));
        assert_eq!(answer(&fixture("workbuddy-refused.json")), Err(Fail::ServerError));
    }

    #[test]
    fn accepts_only_manual_cookies_with_the_matching_user_agent() {
        let (cookie, agent) = browser_credential("Cookie: sid=fixture; _ga=test User-Agent: Mozilla/5.0").unwrap();
        assert_eq!(cookie.to_str().unwrap(), "sid=fixture");
        assert_eq!(agent.to_str().unwrap(), "Mozilla/5.0");
        assert!(browser_credential("Cookie: sid=fixture").is_none());
    }

    #[test]
    fn empty_personal_summary_has_no_enterprise_figures() {
        let value = answer(&fixture("workbuddy-summary-empty.json")).unwrap();
        let summary = summary(&value).unwrap();
        assert_eq!(summary.total, 0.0);
        assert!(summary.rewards.is_none());
    }

    #[tokio::test]
    async fn expired_browser_listing_budget_keeps_the_summary() {
        let mut ctx = context();
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        ctx.http = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(format!("http://{}", proxy.local_addr().unwrap())).unwrap())
            .build().unwrap();
        let account = AccountKey::primary(Provider::WorkBuddy);
        let (cookie, user_agent) = browser_credential("Cookie: sid=fixture User-Agent: Mozilla/5.0").unwrap();
        let mut route = Route::Browser { cookie, user_agent, listing_deadline: Instant::now() };
        let payload = answer(&fixture("workbuddy-summary.json")).unwrap();
        let figures = summary(&payload).unwrap();
        let expected = personal_reading(summary(&payload).unwrap(), None, &[], &ctx, &account);
        let usage = tokio::time::timeout(Duration::from_secs(1), personal(&mut route, figures, &ctx, &account))
            .await.expect("expired listings must return immediately").unwrap();
        assert_eq!(usage, expected);
    }

    #[test]
    fn combines_reward_grants_that_expire_on_the_same_day() {
        let at = profile::date(Some("2026-11-30T16:00:00Z")).unwrap();
        let grant = |amount| Grant { code: Some(REWARD.into()), end: Some(at), remaining: Some(amount) };
        let expiry = reward_expiry(&[grant(2.0), grant(3.0)], context().now).unwrap();
        assert_eq!(expiry.amount, 5.0);
        assert_eq!(expiry.at, at);
    }
}

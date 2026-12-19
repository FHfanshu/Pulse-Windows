// Ported from upstream Providers/QoderUsageService.swift.
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::{header::{HeaderValue, ACCEPT, COOKIE, ORIGIN, REFERER, USER_AGENT}, RequestBuilder};
use serde::Serialize;
use serde_json::Value;

use super::{profile, ANALYTICS_COOKIE_PREFIXES, REQUEST_TIMEOUT};
use crate::model::{AccountKey, Amounts, Expiry, ProviderUsage, Unavailability as Fail, UsageRoute, UsageWindow, WindowKind};
use crate::provider::Provider;
use crate::service::{FetchContext, UsageService};
use crate::spend::Calendar;

pub const TOTAL_CREDIT_ID: &str = "qoder.credits";
const USAGE: &str = "/api/v2/me/usages/big_model_credits";
const HISTORY: &str = "/api/v1/me/usages/big_model_credits/histories";
const HISTORY_DAYS: usize = 31;
const HISTORY_PAGE_SIZE: usize = 500;
const HISTORY_PAGE_LIMIT: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QoderSite {
    International,
    China,
}

impl QoderSite {
    pub fn from_source(source: Option<&str>) -> Self {
        if source == Some("china") { Self::China } else { Self::International }
    }

    fn origin(self) -> &'static str {
        match self {
            Self::International => "https://qoder.com",
            Self::China => "https://qoder.com.cn",
        }
    }

    fn request(self, ctx: &FetchContext, path: &'static str, cookie: HeaderValue) -> RequestBuilder {
        let origin = self.origin();
        ctx.http.get(format!("{origin}{path}"))
            .timeout(REQUEST_TIMEOUT)
            .header(COOKIE, cookie)
            .header(ACCEPT, "application/json, text/plain, */*")
            .header(ORIGIN, origin)
            .header(REFERER, format!("{origin}/account/usage"))
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Bx-V", "2.5.35")
            .header(USER_AGENT, "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36")
    }
}

fn session(ctx: &FetchContext, account: &AccountKey) -> Result<(QoderSite, HeaderValue), Fail> {
    if account.provider != Provider::Qoder || !account.is_primary() { return Err(Fail::SessionMissing); }
    let site = QoderSite::from_source(ctx.source(Provider::Qoder));
    let cookie = ctx.api_key(account).as_deref().and_then(cookie_header).ok_or(Fail::SessionMissing)?;
    Ok((site, cookie))
}

fn cookie_header(saved: &str) -> Option<HeaderValue> {
    if saved.len() > 32_768 || !saved.bytes().all(|b| (32..=126).contains(&b)) {
        return None;
    }
    let saved = saved.trim();
    let value = match saved.split_once(':') {
        Some((name, value)) if name.eq_ignore_ascii_case("cookie") => value,
        _ => saved,
    };
    let mut seen = BTreeSet::new();
    let kept = value.split(';').filter_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        let (name, value) = (name.trim(), value.trim());
        let lower = name.to_ascii_lowercase();
        if name.is_empty() || value.is_empty() || name.contains(' ') || value.contains([' ', '\\'])
            || ANALYTICS_COOKIE_PREFIXES.iter().any(|prefix| lower.starts_with(prefix)) || !seen.insert(name)
        {
            return None;
        }
        Some(format!("{name}={value}"))
    }).collect::<Vec<_>>().join("; ");
    if kept.is_empty() { return None; }
    let mut header = HeaderValue::from_str(&kept).ok()?;
    header.set_sensitive(true);
    Some(header)
}

async fn response(request: RequestBuilder) -> Result<Vec<u8>, Fail> {
    let (status, body) = crate::response_log::read(request).await.map_err(|_| Fail::Unreachable)?;
    match status {
        200 => Ok(body),
        300..=399 | 401 | 403 => Err(Fail::SessionExpired),
        429 => Err(Fail::RateLimited),
        500..=599 => Err(Fail::ServerError),
        _ => Err(Fail::UnreadableReply),
    }
}

pub struct Qoder;

#[async_trait]
impl UsageService for Qoder {
    fn provider(&self) -> Provider { Provider::Qoder }

    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage {
        let result = async {
            let (site, cookie) = session(ctx, account)?;
            let body = response(site.request(ctx, USAGE, cookie)).await?;
            windows(&body, ctx.now, ctx.settings.split_accounts.contains("qoder"), &Calendar::local())
        }.await;
        match result {
            Ok(windows) => profile::reading(account, windows, ctx).with_origin(UsageRoute::BrowserSession),
            Err(reason) => ProviderUsage::unavailable(account.clone(), reason),
        }
    }
}

fn field<'a>(object: &'a Value, camel: &str, snake: &str) -> &'a Value {
    let value = &object[camel];
    if value.is_null() { &object[snake] } else { value }
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|value| value.is_finite() && *value >= 0.0)
}

fn date(value: &Value) -> Option<DateTime<Utc>> {
    if let Some(text) = value.as_str() {
        return profile::date(Some(text));
    }
    let stamp = number(value).filter(|stamp| *stamp > 0.0)?;
    let seconds = if stamp > 10_000_000_000.0 { stamp / 1000.0 } else { stamp };
    DateTime::from_timestamp_millis((seconds * 1000.0).round() as i64)
}

fn dated_field(object: &Value, camel: &str, snake: &str) -> Option<DateTime<Utc>> {
    date(&object[camel]).or_else(|| date(&object[snake]))
}

fn pool(container: &Value) -> Option<Amounts> {
    let summary = field(container, "quotaSummary", "quota_summary");
    let remaining = field(summary, "remainingValue", "remaining_value");
    if !remaining.is_null() && !remaining.is_number() { return None; }
    Some(Amounts {
        used: number(field(summary, "usedValue", "used_value"))?,
        limit: number(field(summary, "limitValue", "limit_value"))?,
        remaining: number(remaining),
        currency: None,
    })
}

fn expiry(container: &Value, remaining: Option<f64>, now: DateTime<Utc>, calendar: &Calendar) -> Option<Expiry> {
    let mut days = BTreeMap::new();
    for detail in field(container, "quotaDetail", "quota_detail").as_array()? {
        if field(detail, "isActive", "is_active") == false { continue; }
        let Some(amount) = number(field(detail, "remainingValue", "remaining_value")).filter(|n| *n > 0.0) else { continue };
        let Some(at) = dated_field(detail, "expiresAt", "expires_at").filter(|at| *at > now) else { continue };
        let day = days.entry(calendar.date(at)).or_insert((at, 0.0));
        day.0 = day.0.min(at);
        day.1 += amount;
    }
    let &(at, amount) = days.values().next()?;
    let total: f64 = days.values().map(|(_, amount)| amount).sum();
    if !total.is_finite() { return None; }
    let lots = u32::try_from(days.len()).ok().filter(|count| *count > 1);
    Some(Expiry {
        amount,
        at,
        covers_remainder: remaining.is_some_and(|left| total >= left),
        lots,
        total_amount: lots.map(|_| total),
    })
}

fn window(id: &str, kind: WindowKind, amounts: Amounts, reset: Option<DateTime<Utc>>) -> Option<UsageWindow> {
    if amounts.limit == 0.0 { return None; }
    let mut window = UsageWindow::new(id, kind, (amounts.used / amounts.limit).min(1.0), 30 * 86_400)
        .with_reset(reset)
        .exhausted(amounts.remaining.map_or(amounts.used >= amounts.limit, |left| left == 0.0));
    window.reports_length = false;
    window.reports_exhaustion = amounts.remaining.is_some();
    window.amounts = Some(amounts);
    Some(window)
}

fn windows(body: &[u8], now: DateTime<Utc>, split: bool, calendar: &Calendar) -> Result<Vec<UsageWindow>, Fail> {
    let reply: Value = profile::decode(body)?;
    let personal = field(&reply, "totalQuota", "total_quota");
    let amounts = pool(personal).ok_or(Fail::UnreadableReply)?;
    let remaining = amounts.remaining;
    let reset = dated_field(&reply, "nextResetAt", "next_reset_at").filter(|at| *at > now);
    let shared = field(&reply, "sharedQuota", "shared_quota");
    let shared = if shared.is_null() { None } else { Some(pool(shared).ok_or(Fail::UnreadableReply)?) };
    let mut windows = Vec::new();
    if let Some(mut total) = window(TOTAL_CREDIT_ID, WindowKind::Credits, amounts, reset) {
        let parts: Vec<_> = if split {
            [
                ("planQuota", "plan_quota", "qoder.plan", WindowKind::PlanCredits, reset),
                ("resourcePackageQuota", "resource_package_quota", "qoder.pack", WindowKind::TopUp, None),
                ("dedicatedResourcePackageQuota", "dedicated_resource_package_quota", "qoder.dedicated", WindowKind::DedicatedCredits, None),
            ].into_iter().filter_map(|(camel, snake, id, kind, reset)| {
                let container = field(&reply, camel, snake);
                let amounts = pool(container)?;
                let expiry = expiry(container, amounts.remaining, now, calendar);
                let mut window = window(id, kind, amounts, reset)?;
                window.next_expiry = expiry;
                Some(window)
            }).collect()
        } else { Vec::new() };
        if parts.len() > 1 {
            windows.push(total);
            windows.extend(parts);
        } else {
            total.next_expiry = expiry(personal, remaining, now, calendar);
            windows.push(total);
        }
    }
    if let Some(shared) = shared.and_then(|amounts| window("qoder.shared", WindowKind::SharedCredits, amounts, None)) {
        windows.push(shared);
    }
    if windows.is_empty() { return Err(Fail::NoPlan); }
    Ok(windows)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QoderCreditDay {
    /// Local midnight represented in UTC.
    pub date: DateTime<Utc>,
    /// Credits before discounts and free allowances.
    pub used: f64,
    /// Credits deducted by Qoder.
    pub charged: f64,
}

/// Fetch 31 local days in ascending order, with zeroes for quiet days.
/// A failed or incomplete page invalidates the entire read.
pub async fn fetch_credit_days(ctx: &FetchContext) -> Result<Vec<QoderCreditDay>, Fail> {
    let (site, cookie) = session(ctx, &AccountKey::primary(Provider::Qoder))?;
    let calendar = Calendar::local();
    let from = calendar.add_days(calendar.start_of_day(ctx.now), -(HISTORY_DAYS as i64 - 1));
    let mut days = credit_days(&calendar, from);
    let mut page = 1;
    for _ in 0..HISTORY_PAGE_LIMIT {
        let request = history_request(ctx, site, cookie.clone(), page, from);
        let bytes = response(request).await?;
        let reply: Value = profile::decode(&bytes)?;
        read_records(&reply, &mut days, &calendar, from, ctx.now)?;
        match next_page(&reply, page)? {
            Some(next) => page = next,
            None => return Ok(days),
        }
    }
    Err(Fail::UnreadableReply)
}

fn history_request(ctx: &FetchContext, site: QoderSite, cookie: HeaderValue, page: u64, from: DateTime<Utc>) -> RequestBuilder {
    site.request(ctx, HISTORY, cookie)
        .query(&[("page", page), ("page_size", HISTORY_PAGE_SIZE as u64)])
        .query(&[("start_time", from.timestamp_millis()), ("end_time", ctx.now.timestamp_millis())])
        .query(&[("order_by", "begin_at"), ("order", "-1")])
}

fn credit_days(calendar: &Calendar, from: DateTime<Utc>) -> Vec<QoderCreditDay> {
    (0..HISTORY_DAYS).map(|offset| QoderCreditDay {
        date: calendar.start_of_day(calendar.add_days(from, offset as i64)),
        used: 0.0,
        charged: 0.0,
    }).collect()
}

fn read_records(reply: &Value, days: &mut [QoderCreditDay], calendar: &Calendar, from: DateTime<Utc>, now: DateTime<Utc>) -> Result<(), Fail> {
    let records = reply["data"].as_array().filter(|rows| rows.len() <= HISTORY_PAGE_SIZE).ok_or(Fail::UnreadableReply)?;
    for row in records {
        let begin = dated_field(row, "beginAt", "begin_at").ok_or(Fail::UnreadableReply)?;
        let used = number(field(row, "originalCredits", "original_credits")).ok_or(Fail::UnreadableReply)?;
        let charged = number(&row["credits"]).ok_or(Fail::UnreadableReply)?;
        if begin < from || begin > now { continue; }
        let offset = (calendar.date(begin) - calendar.date(from)).num_days() as usize;
        let day = days.get_mut(offset).ok_or(Fail::UnreadableReply)?;
        day.used += used;
        day.charged += charged;
        if !day.used.is_finite() || !day.charged.is_finite() { return Err(Fail::UnreadableReply); }
    }
    Ok(())
}

fn next_page(reply: &Value, page: u64) -> Result<Option<u64>, Fail> {
    let paging = field(reply, "pageResult", "page_result");
    if !paging.is_object() { return Err(Fail::UnreadableReply); }
    let last = field(paging, "lastPage", "last_page");
    let next = field(paging, "nextPage", "next_page");
    let last = if last.is_null() { None } else { Some(last.as_u64().ok_or(Fail::UnreadableReply)?) };
    let next = if next.is_null() {
        None
    } else {
        let value = next.as_i64().ok_or(Fail::UnreadableReply)?;
        (value > 0).then_some(value as u64)
    };
    if last.is_some_and(|last| page >= last) { return Ok(None); }
    match next {
        Some(next) if next == page + 1 && last.is_none_or(|last| next <= last) => Ok(Some(next)),
        None if last.is_none() => Ok(None),
        _ => Err(Fail::UnreadableReply),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::profile::test_support::{context, fixture};

    fn at(text: &str) -> DateTime<Utc> { profile::date(Some(text)).unwrap() }

    #[test]
    fn storefronts_use_distinct_sessions_and_fixed_hosts() {
        let ctx = context();
        let mut china = ctx.clone();
        std::sync::Arc::make_mut(&mut china.settings).sources.insert("qoder".into(), "china".into());
        let account = AccountKey::primary(Provider::Qoder);
        assert_eq!(QoderSite::from_source(None), QoderSite::International);
        assert_eq!(QoderSite::from_source(Some("china")), QoderSite::China);
        assert_eq!(session(&ctx, &account), Err(Fail::SessionMissing));
        ctx.secrets.set("qoder", Some("Cookie: sid=intl; sid=discard; _Ga=discard; cna=fixture"));
        assert_eq!(session(&china, &account), Err(Fail::SessionMissing));
        ctx.secrets.set("qoder:china", Some("sid=mainland"));

        for (context, host, expected) in [
            (&ctx, "qoder.com", "sid=intl; cna=fixture"),
            (&china, "qoder.com.cn", "sid=mainland"),
        ] {
            let (site, cookie) = session(context, &account).unwrap();
            let request = site.request(context, USAGE, cookie).build().unwrap();
            assert_eq!(request.url().host_str(), Some(host));
            assert_eq!(request.url().scheme(), "https");
            assert_eq!(request.url().path(), USAGE);
            assert_eq!(request.headers()[COOKIE], expected);
            assert!(request.headers()[COOKIE].is_sensitive());
            assert_eq!(request.headers()[REFERER], format!("https://{host}/account/usage"));
        }
        assert!(cookie_header("sid=a\r\nInjected: x").is_none());
        assert!(cookie_header("_ga=analytics-only").is_none());
    }

    #[test]
    fn keeps_team_separate_and_only_a_later_reset_rearms_credit_warnings() {
        let now = at("2024-08-31T00:00:00Z");
        let calendar = Calendar::utc(2);
        let read = |name| windows(&fixture(name), now, false, &calendar).unwrap();
        for name in ["qoder-credits.json", "qoder-credits-snake.json"] {
            let rows = read(name);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].id, TOTAL_CREDIT_ID);
            assert_eq!(rows[0].used_fraction, 0.25);
            assert_eq!(rows[0].resets_at, Some(at("2024-09-01T00:00:00Z")));
            assert!(!rows[0].reports_length);
            assert!(!rows[0].has_turned_over(0.9, rows[0].resets_at));
            assert!(rows[0].has_turned_over(0.9, Some(at("2024-08-30T00:00:00Z"))));
        }
        let team = read("qoder-credits-team.json");
        assert_eq!(team.len(), 2);
        assert!(team[0].is_exhausted);
        assert_eq!(team[1].kind, WindowKind::SharedCredits);
        assert_eq!(team[1].used_fraction, 0.2);
        assert!(team[1].resets_at.is_none());

        assert_eq!(windows(&fixture("qoder-credits-none.json"), now, false, &calendar), Err(Fail::NoPlan));
        assert_eq!(windows(br#"{"totalQuota":{"quotaSummary":{"limitValue":0,"usedValue":0}},"sharedQuota":{}}"#, now, false, &calendar), Err(Fail::UnreadableReply));
        let mixed = br#"{"total_quota":{"quotaSummary":{"limit_value":10,"usedValue":10,"remaining_value":1}}}"#;
        assert!(!windows(mixed, now, false, &calendar).unwrap()[0].is_spent());
    }

    #[test]
    fn stale_trial_reset_is_dropped_while_lapsing_packs_still_count() {
        let now = at("2026-10-01T12:00:00Z");
        let calendar = Calendar::utc(2);
        let rows = windows(&fixture("qoder-credits-trial-stale-reset.json"), now, true, &calendar).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].amounts.as_ref().unwrap().remaining, Some(586.0));
        assert!(rows[0].resets_at.is_none());
        let expiry = rows[0].next_expiry.as_ref().unwrap();
        assert_eq!(expiry.amount, 86.0);
        assert_eq!(expiry.lots, Some(6));
        assert_eq!(expiry.total_amount, Some(586.0));
        assert!(expiry.covers_remainder);
    }

    #[test]
    fn partial_multi_day_expiry_preserves_both_the_first_lot_and_the_sum() {
        let quota = serde_json::json!({"quotaDetail":[
            {"remainingValue":10,"expiresAt":"2026-10-02T05:00:00Z"},
            {"remainingValue":5,"expiresAt":"2026-10-02T10:00:00Z"},
            {"remainingValue":20,"expiresAt":"2026-10-03T05:00:00Z"}
        ]});
        let expiry = expiry(&quota, Some(50.0), at("2026-10-01T12:00:00Z"), &Calendar::utc(2)).unwrap();
        assert_eq!((expiry.amount, expiry.total_amount, expiry.lots), (15.0, Some(35.0), Some(2)));
        assert!(!expiry.covers_remainder);
    }

    #[test]
    fn split_parts_have_their_own_expiries_without_repeating_the_total() {
        let now = at("2026-10-10T00:00:00Z");
        let calendar = Calendar::utc(2);
        let bytes = fixture("qoder-credits-parts.json");
        let combined = windows(&bytes, now, false, &calendar).unwrap();
        assert_eq!(combined.len(), 1);
        assert!(!combined[0].next_expiry.as_ref().unwrap().covers_remainder);
        let split = windows(&bytes, now, true, &calendar).unwrap();
        assert_eq!(split[1].kind, WindowKind::PlanCredits);
        assert_eq!(split[3].kind, WindowKind::DedicatedCredits);
        assert_eq!(split.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(), [TOTAL_CREDIT_ID, "qoder.plan", "qoder.pack", "qoder.dedicated"]);
        assert!(split[0].next_expiry.is_none());
        assert_eq!(split[0].resets_at, split[1].resets_at);
        assert!(split[0].resets_at.is_some() && split[2].resets_at.is_none() && split[3].resets_at.is_none());
        assert_eq!(split[2].used_fraction, 0.95);
        let expiry = split[3].next_expiry.as_ref().unwrap();
        assert_eq!(expiry.amount, 1989.0);
        assert!(expiry.covers_remainder && expiry.lots.is_none());
        assert_eq!(expiry.total_amount, None);
    }

    #[test]
    fn history_request_and_pages_keep_used_and_charged_distinct() {
        let ctx = context();
        let calendar = Calendar::utc(2);
        let from = calendar.add_days(calendar.start_of_day(ctx.now), -30);
        let mut days = credit_days(&calendar, from);
        let site = QoderSite::China;
        let request = history_request(&ctx, site, cookie_header("sid=fixture").unwrap(), 2, from).build().unwrap();
        assert_eq!(request.url().host_str(), Some("qoder.com.cn"));
        assert_eq!(request.url().path(), HISTORY);
        let query: BTreeMap<_, _> = request.url().query_pairs().collect();
        assert_eq!(query["page"], "2");
        assert_eq!(query["page_size"], "500");
        assert_eq!(query["start_time"], from.timestamp_millis().to_string());
        assert_eq!(query["end_time"], ctx.now.timestamp_millis().to_string());
        assert_eq!(query["order_by"], "begin_at");
        assert_eq!(query["order"], "-1");

        let first = serde_json::json!({"data":[
            {"begin_at":ctx.now.timestamp_millis(),"original_credits":10,"credits":2},
            {"begin_at":from.timestamp_millis()-1,"original_credits":100,"credits":100}
        ],"page_result":{"next_page":2,"last_page":2}});
        let last = serde_json::json!({"data":[
            {"beginAt":ctx.now.to_rfc3339(),"originalCredits":4,"credits":0}
        ],"pageResult":{"nextPage":null,"lastPage":2}});
        assert_eq!(next_page(&first, 1), Ok(Some(2)));
        assert_eq!(next_page(&last, 2), Ok(None));
        read_records(&first, &mut days, &calendar, from, ctx.now).unwrap();
        read_records(&last, &mut days, &calendar, from, ctx.now).unwrap();
        assert_eq!(days.len(), 31);
        assert!(days[..30].iter().all(|day| day.used == 0.0 && day.charged == 0.0));
        assert_eq!((days[30].used, days[30].charged), (14.0, 2.0));
        assert_eq!(next_page(&serde_json::json!({"page_result":{"last_page":2}}), 1), Err(Fail::UnreadableReply));
        assert_eq!(next_page(&serde_json::json!({"page_result":{"next_page":3}}), 1), Err(Fail::UnreadableReply));
        assert_eq!(next_page(&serde_json::json!({"page_result":{"next_page":-1}}), 1), Ok(None));
        assert_eq!(read_records(&serde_json::json!({"data":[{"begin_at":ctx.now.to_rfc3339(),"credits":0}]}), &mut days, &calendar, from, ctx.now), Err(Fail::UnreadableReply));
    }
}

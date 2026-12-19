// Ported from upstream Providers/Profiled/SiliconFlowChinaUsageService.swift.
//! Reads a personal CNY wallet using a pasted console session.

use async_trait::async_trait;
use reqwest::header::{ACCEPT, COOKIE, REFERER};
use serde_json::Value;

use super::{pasted_cookie, profile, REQUEST_TIMEOUT};
use crate::model::{AccountKey, ProviderUsage, Unavailability, UsageRoute};
use crate::provider::Provider;
use crate::service::{FetchContext, UsageService};

const BILLING_PAGE: &str = "https://cloud.siliconflow.cn/me/expensebill";
const WALLET: &str = "https://cloud.siliconflow.cn/walletd-server/api/v1/subject/profile/peek";
const SUBJECT: &str = "x-subject-id";
const COOKIES: &[&str] = &["__SF_auth.session-token|__SF_auth.session-token.*"];

pub struct SiliconFlowChina;

#[async_trait]
impl UsageService for SiliconFlowChina {
    fn provider(&self) -> Provider {
        Provider::SiliconFlowChina
    }

    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage {
        match fetch_balance(ctx, account).await {
            Ok(total) => {
                let mut usage = profile::balance_reading(account, total, "CNY", ctx);
                usage.origin = Some(UsageRoute::BrowserSession);
                usage
            }
            Err(reason) => ProviderUsage::unavailable(account.clone(), reason),
        }
    }
}

async fn fetch_balance(ctx: &FetchContext, account: &AccountKey) -> Result<f64, Unavailability> {
    let cookie = ctx.api_key(account)
        .as_deref()
        .and_then(|saved| pasted_cookie(saved, COOKIES))
        .ok_or(Unavailability::SessionMissing)?;
    let page = ctx.http
        .get(BILLING_PAGE)
        .timeout(REQUEST_TIMEOUT)
        .header(COOKIE, cookie.clone())
        .header(ACCEPT, "text/html")
        .send()
        .await
        .map_err(|_| Unavailability::Unreachable)?;
    match page.status().as_u16() {
        200..=299 => {}
        300..=399 | 401 | 403 => return Err(Unavailability::SessionExpired),
        429 => return Err(Unavailability::RateLimited),
        _ => return Err(Unavailability::ServerError),
    }
    let subject = page.headers()
        .get(SUBJECT)
        .and_then(|value| value.to_str().ok())
        .and_then(subject_id)
        .ok_or(Unavailability::UnreadableReply)?;
    let request = ctx.http
        .get(WALLET)
        .timeout(REQUEST_TIMEOUT)
        .header(COOKIE, cookie)
        .header(ACCEPT, "application/json")
        .header(REFERER, BILLING_PAGE)
        .header(SUBJECT, subject);
    let body = profile::send(ctx, request, Unavailability::SessionExpired).await?;
    balance(&body)
}

fn subject_id(value: &str) -> Option<&str> {
    let value = value.trim();
    ((1..=128).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
        .then_some(value)
}

fn balance(body: &[u8]) -> Result<f64, Unavailability> {
    let reply: Value = profile::decode(body)?;
    if reply["code"].as_i64().ok_or(Unavailability::UnreadableReply)? != 20000 {
        return Err(Unavailability::ServerError);
    }
    let units = reply["data"]["financialInfo"]["balance"].as_str().ok_or(Unavailability::UnreadableReply)?;
    let digits = units.strip_prefix('-').unwrap_or(units);
    if !(1..=30).contains(&digits.len()) || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Unavailability::UnreadableReply);
    }
    // Scale in decimal text before converting once to a floating-point amount.
    format!("{units}e-12").parse().map_err(|_| Unavailability::UnreadableReply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::profile::test_support::fixture;

    #[test]
    fn wallet_uses_integer_strings_in_trillionths_of_a_yuan() {
        assert_eq!(balance(&fixture("siliconflow-china-wallet.json")), Ok(88.88));
        assert_eq!(balance(br#"{"code":20000,"data":{"financialInfo":{"balance":"-1250000000000"}}}"#), Ok(-1.25));
        assert_eq!(balance(br#"{"code":20000,"data":{"financialInfo":{"balance":1250000000000}}}"#), Err(Unavailability::UnreadableReply));
        assert_eq!(balance(&fixture("siliconflow-china-error.json")), Err(Unavailability::ServerError));
    }

    #[test]
    fn validates_both_parts_of_the_wallet_credential() {
        let cookie_header = |saved| pasted_cookie(saved, COOKIES);
        let header = cookie_header("cOoKiE: tracking=1; __SF_auth.session-token.0=a; __SF_auth.session-token.1=b").unwrap();
        assert_eq!(header.to_str().unwrap(), "__SF_auth.session-token.0=a; __SF_auth.session-token.1=b");
        assert!(header.is_sensitive());
        assert!(cookie_header("tracking=1").is_none());
        assert!(cookie_header("__SF_auth.session-token=a\nb").is_none());
        assert_eq!(subject_id(" subject-EX_1 "), Some("subject-EX_1"));
        assert_eq!(subject_id("subject/other"), None);
        assert_eq!(subject_id(&"a".repeat(129)), None);
    }
}

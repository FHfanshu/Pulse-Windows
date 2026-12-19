// Ported from upstream Providers/Profiled/TrustedRouterUsageService.swift.
//! Spending limits of the pasted inference key.

use async_trait::async_trait;
use serde::Deserialize;

use super::{profile, profile_api_key};
use crate::model::{AccountKey, ProviderUsage, Unavailability, UsageRoute, UsageWindow, WindowKind};
use crate::provider::Provider;
use crate::service::{FetchContext, UsageService};

const DAY: i64 = 86_400;

pub struct TrustedRouter;

#[async_trait]
impl UsageService for TrustedRouter {
    fn provider(&self) -> Provider {
        Provider::TrustedRouter
    }

    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage {
        match profile_api_key(ctx, account, "https://api.trustedrouter.com/v1/key")
            .await
            .and_then(|body| windows(&body))
        {
            Ok(windows) => {
                let mut usage = profile::reading(account, windows, ctx);
                usage.origin = Some(UsageRoute::ApiKey);
                usage
            }
            Err(reason) => ProviderUsage::unavailable(account.clone(), reason),
        }
    }
}

#[derive(Deserialize)]
struct Reply {
    data: Key,
}

#[derive(Deserialize)]
struct Key {
    limit_microdollars: Option<i64>,
    limit_remaining_microdollars: Option<i64>,
    limit_daily_microdollars: Option<i64>,
    limit_daily_remaining_microdollars: Option<i64>,
    limit_daily_resets_at: Option<String>,
    limit_weekly_microdollars: Option<i64>,
    limit_weekly_remaining_microdollars: Option<i64>,
    limit_weekly_resets_at: Option<String>,
    limit_monthly_microdollars: Option<i64>,
    limit_monthly_remaining_microdollars: Option<i64>,
    limit_monthly_resets_at: Option<String>,
    budget_alert_only: Option<bool>,
}

fn windows(body: &[u8]) -> Result<Vec<UsageWindow>, Unavailability> {
    let Reply { data: key } = profile::decode(body)?;
    if key.limit_microdollars.is_some() != key.limit_remaining_microdollars.is_some() {
        return Err(Unavailability::UnreadableReply);
    }
    let limits = [
        (
            "limit", WindowKind::Spend, 30 * DAY, None,
            key.limit_microdollars, key.limit_remaining_microdollars,
        ),
        (
            "daily", WindowKind::Daily, DAY, key.limit_daily_resets_at,
            key.limit_daily_microdollars, key.limit_daily_remaining_microdollars,
        ),
        (
            "weekly", WindowKind::Weekly, 7 * DAY, key.limit_weekly_resets_at,
            key.limit_weekly_microdollars, key.limit_weekly_remaining_microdollars,
        ),
        (
            "monthly", WindowKind::Monthly, 30 * DAY, key.limit_monthly_resets_at,
            key.limit_monthly_microdollars, key.limit_monthly_remaining_microdollars,
        ),
    ];
    let mut windows = Vec::new();
    for (id, kind, seconds, reset, limit, remaining) in limits {
        if limit.unwrap_or(0) < 0 || remaining.unwrap_or(0) < 0 {
            return Err(Unavailability::UnreadableReply);
        }
        let (Some(limit), Some(remaining)) = (limit.filter(|limit| *limit > 0), remaining) else {
            continue;
        };
        let left = remaining.min(limit);
        let used = limit - left;
        let mut window = UsageWindow::new(format!("trustedRouter.{id}"), kind, used as f64 / limit as f64, seconds)
            .with_reset(profile::date(reset.as_deref()))
            .exhausted(left == 0 && key.budget_alert_only != Some(true));
        window.reports_length = matches!(kind, WindowKind::Daily | WindowKind::Weekly);
        window.reports_exhaustion = true;
        window.amounts = Some(crate::Amounts {
            used: used as f64 / 1e6, remaining: Some(left as f64 / 1e6), limit: limit as f64 / 1e6, currency: Some("USD".into()),
        });
        windows.push(window);
    }
    if windows.is_empty() {
        return Err(Unavailability::NoLimitsReported);
    }
    Ok(windows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::profile::test_support::fixture;

    #[test]
    fn works_from_each_reported_limit_and_its_remainder() {
        let windows = windows(&fixture("trustedrouter-key.json")).unwrap();
        assert_eq!(windows.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(), ["trustedRouter.limit", "trustedRouter.daily", "trustedRouter.monthly"]);
        assert_eq!(windows[0].used_fraction, 0.25);
        assert!(!windows[0].reports_length && windows[0].resets_at.is_none());
        assert_eq!(windows[1].used_fraction, 0.75);
        assert!(windows[1].reports_length);
        assert_eq!(windows[1].resets_at, profile::date(Some("2026-12-01T00:00:00Z")));
        assert!(!windows[2].reports_length);
    }

    #[test]
    fn preserves_alert_only_and_rejects_invalid_or_absent_limits() {
        let reading = |alert_only| {
            windows(format!(r#"{{"data":{{"limit_weekly_microdollars":10,"limit_weekly_remaining_microdollars":0,"budget_alert_only":{alert_only}}}}}"#).as_bytes()).unwrap()
        };
        let alert = reading(true);
        assert_eq!(alert[0].kind, WindowKind::Weekly);
        assert_eq!(alert[0].used_fraction, 1.0);
        assert!(!alert[0].is_exhausted);
        assert!(!alert[0].is_spent());
        assert_eq!(alert[0].amounts.as_ref().unwrap().limit, 0.00001);
        assert!(reading(false)[0].is_exhausted);
        assert_eq!(windows(&fixture("trustedrouter-key-unlimited.json")), Err(Unavailability::NoLimitsReported));
        assert_eq!(windows(br#"{"data":{"limit_microdollars":1}}"#), Err(Unavailability::UnreadableReply));
        assert_eq!(windows(br#"{"data":{"limit_weekly_microdollars":-1}}"#), Err(Unavailability::UnreadableReply));
        assert_eq!(windows(br#"{"data":{"limit_daily_microdollars":1.25}}"#), Err(Unavailability::UnreadableReply));
    }
}

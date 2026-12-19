// Ported from upstream Providers/Profiled/{Meshy,Tripo}UsageService.swift.
//! Spendable generation credits, with no allowance or currency conversion.

use async_trait::async_trait;
use serde::Deserialize;

use super::{profile, profile_api_key};
use crate::model::{AccountKey, ProviderUsage, Unavailability, UsageRoute};
use crate::provider::Provider;
use crate::service::{FetchContext, UsageService};

pub struct Meshy;

#[async_trait]
impl UsageService for Meshy {
    fn provider(&self) -> Provider {
        Provider::Meshy
    }

    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage {
        let result = profile_api_key(ctx, account, "https://api.meshy.ai/openapi/v2/balance")
            .await
            .and_then(|body| meshy_balance(&body));
        reading(result, ctx, account)
    }
}

pub struct Tripo;

#[async_trait]
impl UsageService for Tripo {
    fn provider(&self) -> Provider {
        Provider::Tripo
    }

    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage {
        let result = profile_api_key(ctx, account, "https://openapi.tripo3d.ai/v3/account/balance")
            .await
            .and_then(|body| tripo_balance(&body));
        reading(result, ctx, account)
    }
}

#[derive(Deserialize)]
struct MeshyBalance {
    balance: f64,
}

fn meshy_balance(body: &[u8]) -> Result<String, Unavailability> {
    let reply: MeshyBalance = profile::decode(body)?;
    Ok(format!("{} credits", credit_number(reply.balance, 0)?))
}

#[derive(Deserialize)]
struct TripoReply {
    code: i64,
    data: Option<TripoBalance>,
}

#[derive(Deserialize)]
struct TripoBalance {
    balance: Option<f64>,
    frozen: Option<f64>,
}

fn tripo_balance(body: &[u8]) -> Result<String, Unavailability> {
    let reply: TripoReply = profile::decode(body)?;
    if reply.code != 0 {
        return Err(Unavailability::ServerError);
    }
    let data = reply.data.ok_or(Unavailability::UnreadableReply)?;
    let balance = credit_number(data.balance.ok_or(Unavailability::UnreadableReply)?, 2)?;
    match data.frozen.filter(|frozen| frozen.is_finite() && *frozen > 0.0) {
        Some(frozen) => Ok(format!(
            "{balance} credits, {} reserved",
            credit_number(frozen, 2)?
        )),
        None => Ok(format!("{balance} credits")),
    }
}

fn credit_number(value: f64, places: usize) -> Result<String, Unavailability> {
    if !value.is_finite() || value < 0.0 {
        return Err(Unavailability::UnreadableReply);
    }
    let number = format!("{:.*}", places, value.abs());
    let (whole, fraction) = number.split_once('.').unwrap_or((&number, ""));
    let mut grouped = String::new();
    for (i, digit) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let fraction = fraction.trim_end_matches('0');
    if !fraction.is_empty() {
        grouped.push('.');
        grouped.push_str(fraction);
    }
    Ok(grouped)
}

fn reading(
    result: Result<String, Unavailability>,
    ctx: &FetchContext,
    account: &AccountKey,
) -> ProviderUsage {
    match result {
        Ok(balance) => {
            let mut usage = profile::reading(account, Vec::new(), ctx);
            usage.credit_balance = Some(balance);
            usage.origin = Some(UsageRoute::ApiKey);
            usage
        }
        Err(reason) => ProviderUsage::unavailable(account.clone(), reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::profile::test_support::{context, fixture};

    #[test]
    fn meshy_uses_spendable_credits_even_when_the_pool_is_larger() {
        assert_eq!(meshy_balance(&fixture("meshy-balance.json")).unwrap(), "9,800 credits");
        assert_eq!(meshy_balance(br#"{"balance":50,"monthly_credits":600}"#).unwrap(), "50 credits");
        assert_eq!(meshy_balance(br#"{"balance":-1}"#), Err(Unavailability::UnreadableReply));
    }

    #[test]
    fn tripo_reports_held_credits_separately_and_handles_failure() {
        let usage = reading(
            tripo_balance(&fixture("tripo-balance.json")),
            &context(),
            &AccountKey::primary(Provider::Tripo),
        );
        assert_eq!(usage.credit_balance.as_deref(), Some("10,000 credits, 200 reserved"));
        assert!(usage.windows.is_empty() && usage.credit_remaining.is_none());
        assert_eq!(tripo_balance(br#"{"code":0,"data":{"balance":0.5,"frozen":0}}"#).unwrap(), "0.5 credits");
        assert_eq!(tripo_balance(br#"{"code":1}"#), Err(Unavailability::ServerError));
    }
}

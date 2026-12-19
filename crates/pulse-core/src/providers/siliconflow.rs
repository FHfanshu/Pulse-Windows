// Ported from upstream Providers/Profiled/SiliconFlowUsageService.swift.
//! The international platform's prepaid USD balance.

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use super::{profile, profile_api_key};
use crate::model::{AccountKey, ProviderUsage, Unavailability};
use crate::provider::Provider;
use crate::service::{FetchContext, UsageService};

pub struct SiliconFlow;

#[async_trait]
impl UsageService for SiliconFlow {
    fn provider(&self) -> Provider {
        Provider::SiliconFlow
    }

    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage {
        match profile_api_key(ctx, account, "https://api.siliconflow.com/v1/user/info")
            .await
            .and_then(|body| balance(&body))
        {
            Ok(total) => profile::balance_reading(account, total, "USD", ctx),
            Err(reason) => ProviderUsage::unavailable(account.clone(), reason),
        }
    }
}

#[derive(Deserialize)]
struct Reply {
    code: i64,
    status: Option<bool>,
    data: Option<User>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    total_balance: Option<Value>,
}

fn balance(body: &[u8]) -> Result<f64, Unavailability> {
    let reply: Reply = profile::decode(body)?;
    match (reply.code, reply.status) {
        (30014, _) => Err(Unavailability::ApiKeyRefused),
        (20000, Some(true)) => reply
            .data
            .and_then(|user| user.total_balance)
            .and_then(|total| total.as_f64().or_else(|| total.as_str()?.trim().parse().ok()))
            .filter(|total| total.is_finite())
            .ok_or(Unavailability::UnreadableReply),
        _ => Err(Unavailability::ServerError),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::profile::test_support::fixture;

    #[test]
    fn reads_total_and_keeps_overdue_balances() {
        assert_eq!(balance(&fixture("siliconflow-user-info.json")), Ok(88.88));
        assert_eq!(balance(br#"{"code":20000,"status":true,"data":{"totalBalance":-1.25}}"#), Ok(-1.25));
        assert_eq!(balance(br#"{"code":20000,"status":true,"data":{"totalBalance":"NaN"}}"#), Err(Unavailability::UnreadableReply));
        assert_eq!(balance(&fixture("siliconflow-invalid-token.json")), Err(Unavailability::ApiKeyRefused));
    }
}

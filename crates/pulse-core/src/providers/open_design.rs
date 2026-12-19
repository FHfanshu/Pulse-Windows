// Ported from upstream Providers/Profiled/OpenDesignUsageService.swift.
use std::{fs::File, io::Read, path::Path};

use async_trait::async_trait;
use reqwest::{header::{HeaderValue, ACCEPT, COOKIE, ORIGIN, REFERER}, Client, RequestBuilder, Url};
use serde_json::Value;

use super::{pasted_cookie, profile, REQUEST_TIMEOUT};
use crate::model::{AccountKey, ProviderUsage, Unavailability as Fail, UsageRoute, UsageWindow, WindowKind};
use crate::provider::Provider;
use crate::service::{FetchContext, UsageService};

const API: &str = "https://amr-api.open-design.ai";
const COOKIES: &[&str] = &["__Secure-better-auth.session_token", "__Secure-better-auth.*"];

pub struct OpenDesign;

#[async_trait]
impl UsageService for OpenDesign {
    fn provider(&self) -> Provider { Provider::OpenDesign }

    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage {
        fetch(ctx, account).await.unwrap_or_else(|reason| ProviderUsage::unavailable(account.clone(), reason))
    }
}

enum Login {
    Cookie(HeaderValue),
    Desktop { api: Url, key: String },
}

impl Login {
    fn request(&self, client: &Client, path: &[&str]) -> Result<RequestBuilder, Fail> {
        let mut url = match self {
            Self::Cookie(_) => Url::parse(API).map_err(|_| Fail::UnreadableReply)?,
            Self::Desktop { api, .. } => api.clone(),
        };
        url.path_segments_mut().map_err(|_| Fail::UnreadableReply)?.pop_if_empty().extend(path);
        let request = client.get(url).timeout(REQUEST_TIMEOUT).header(ACCEPT, "application/json");
        Ok(match self {
            Self::Cookie(cookie) => request.header(COOKIE, cookie.clone())
                .header(ORIGIN, "https://open-design.ai").header(REFERER, "https://open-design.ai/cloud/dashboard"),
            Self::Desktop { key, .. } => request.bearer_auth(key),
        })
    }
}

async fn fetch(ctx: &FetchContext, account: &AccountKey) -> Result<ProviderUsage, Fail> {
    let source = ctx.source(Provider::OpenDesign);
    if source != Some("desktopApp") {
        let cookie = ctx.api_key(account).as_deref().and_then(|saved| pasted_cookie(saved, COOKIES));
        if let Some(cookie) = cookie {
            let web = read(ctx, account, Login::Cookie(cookie)).await;
            if source == Some("browserSession") || web != Err(Fail::SessionExpired) { return web; }
            if let Some(app) = saved_login(&ctx.home) { return read(ctx, account, app).await; }
            return web;
        }
        if source == Some("browserSession") { return Err(Fail::SessionMissing); }
    }
    let app = saved_login(&ctx.home).ok_or(if source == Some("desktopApp") { Fail::LocalLoginMissing } else { Fail::SessionMissing })?;
    read(ctx, account, app).await
}

fn saved_login(home: &Path) -> Option<Login> {
    let mut bytes = Vec::new();
    File::open(home.join(".amr/config.json")).ok()?.take(256 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 256 * 1024 { return None; }
    decode_login(&bytes)
}

fn decode_login(bytes: &[u8]) -> Option<Login> {
    let root: Value = serde_json::from_slice(bytes).ok()?;
    let profile = &root["profiles"]["prod"];
    if !profile["pendingLogin"].is_null() { return None; }
    let key = profile["controlKey"].as_str()?.trim();
    if key.is_empty() || !key.bytes().all(|byte| (33..=126).contains(&byte)) { return None; }
    let api = Url::parse(profile["apiUrl"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(API)).ok()?;
    if api.scheme() != "https" || !api.username().is_empty() || api.password().is_some()
        || api.port().is_some() || api.query().is_some() || api.fragment().is_some()
        || !api.host_str().is_some_and(|host| host == "open-design.ai" || host.ends_with(".open-design.ai")) {
        return None;
    }
    Some(Login::Desktop { api, key: key.into() })
}

async fn read(ctx: &FetchContext, account: &AccountKey, login: Login) -> Result<ProviderUsage, Fail> {
    let client = &ctx.http;
    let (refused, origin, endpoints): (_, _, &[_]) = match login {
        Login::Cookie(_) => (Fail::SessionExpired, UsageRoute::BrowserSession, &["coding-plan-usage", "snapshot"]),
        Login::Desktop { .. } => (Fail::LocalLoginExpired, UsageRoute::LocalLogin, &["funding-check", "coding-plan-usage", "snapshot"]),
    };
    let workspaces = profile::send(ctx, login.request(client, &["api", "v1", "workspaces"])?, refused).await?;
    let root: Value = profile::decode(&workspaces)?;
    let workspace = personal_workspace(&root)?;
    let mut fallback = None;
    let mut last_reason = Fail::NoLimitsReported;
    let mut refusals = 0;
    for endpoint in endpoints {
        let request = login.request(client, &["api", "v1", "workspaces", workspace, "billing", endpoint])?
            .header("x-vela-workspace-id", workspace);
        let result = profile::send(ctx, request, refused).await
            .and_then(|data| parse(&data, *endpoint == "snapshot", ctx, account));
        match result {
            Err(reason) if reason == refused => refusals += 1,
            Err(reason) => last_reason = reason,
            Ok(usage) if !usage.windows.is_empty() => return Ok(usage.with_origin(origin)),
            Ok(usage) => { fallback.get_or_insert(usage.with_origin(origin)); }
        }
    }
    fallback.ok_or(if refusals == endpoints.len() { Fail::NoPlan } else { last_reason })
}

fn personal_workspace(root: &Value) -> Result<&str, Fail> {
    let items = root["items"].as_array().ok_or(Fail::UnreadableReply)?;
    let mut personal = items.iter().filter(|item| item["workspaceType"] == "personal");
    let workspace = personal.clone().find(|item| item["isDefault"] == true)
        .or_else(|| personal.next()).ok_or(Fail::NoPlan)?;
    workspace["workspaceId"].as_str().filter(|id| !id.is_empty() && id.len() <= 256
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))).ok_or(Fail::UnreadableReply)
}

fn credits(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.trim().parse().ok()).filter(|value| value.is_finite() && *value >= 0.0)
}

fn parse(body: &[u8], snapshot: bool, ctx: &FetchContext, account: &AccountKey) -> Result<ProviderUsage, Fail> {
    let root: Value = profile::decode(body)?;
    if !root.is_object() { return Err(Fail::UnreadableReply); }
    let plan = root.get("codingPlan").filter(|p| p.is_object()).unwrap_or(&root);
    let (rows, tier, money) = if snapshot {
        (&root["designPlanWindows"], &root["billing"]["planId"], &root["wallet"]["balanceUsd"])
    } else {
        (&plan["windows"], &plan["tier"], &root["balanceUsd"])
    };
    let mut windows = Vec::new();
    for row in rows.as_array().into_iter().flatten() {
        let Some(limit) = credits(&row["limitCredits"]).filter(|limit| *limit > 0.0) else { continue };
        let remaining = credits(&row["remainingCredits"]);
        let (id, kind, seconds, used) = if snapshot {
            let Some(remaining) = remaining else { continue };
            let (id, kind, seconds) = match row["kind"].as_str() {
                Some("5h") => ("openDesign.fiveHour", WindowKind::FiveHour, 18_000),
                Some("7d") => ("openDesign.weekly", WindowKind::Weekly, 604_800),
                _ => continue,
            };
            (id.to_string(), kind, seconds, (limit - remaining).max(0.0))
        } else {
            let Some(seconds) = row["durationSeconds"].as_i64() else { continue };
            let kind = match seconds {
                18_000 => WindowKind::FiveHour, 86_400 => WindowKind::Daily, 604_800 => WindowKind::Weekly,
                2_419_200..=2_678_400 => WindowKind::Monthly, _ => continue,
            };
            let Some(used) = credits(&row["usedCredits"]).or_else(|| remaining.map(|left| (limit - left).max(0.0))) else { continue };
            let policy = row["policyId"].as_str().filter(|s| !s.is_empty()).map_or_else(|| format!("{seconds}s"), str::to_owned);
            (format!("openDesign.codingPlan.{policy}"), kind, seconds, used)
        };
        windows.push(UsageWindow::new(id, kind, (used / limit).min(1.0), seconds)
            .with_reset(profile::date(row["resetsAt"].as_str())).exhausted(remaining.map_or(used >= limit, |left| left == 0.0)));
    }
    windows.sort_by_key(|window| window.window_seconds);
    let balance = money.as_f64().or_else(|| money.as_str().and_then(|s| s.trim().parse::<f64>().ok())).filter(|value| value.is_finite());
    if windows.is_empty() && balance.is_none() { return Err(Fail::NoLimitsReported); }
    let tier = tier.as_str().map(str::trim).and_then(|tier| {
        let mut chars = tier.chars();
        Some(chars.next()?.to_uppercase().collect::<String>() + chars.as_str())
    });
    let mut usage = profile::reading(account, windows, ctx).with_plan(tier);
    usage.credit_remaining = balance.map(|amount| crate::CreditAmount { amount, currency: "USD".into() });
    usage.credit_balance = balance.map(|value| format!("USD {value:.2}"));
    Ok(usage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::profile::test_support::{context, fixture};

    #[test]
    fn chooses_personal_workspace_and_preserves_large_coding_plan_credits() {
        let workspaces: Value = profile::decode(&fixture("opendesign-workspaces.json")).unwrap();
        assert_eq!(personal_workspace(&workspaces), Ok("ws-personal-1"));
        let ctx = context();
        let account = AccountKey::primary(Provider::OpenDesign);
        let go = parse(&fixture("opendesign-funding-check-go.json"), false, &ctx, &account).unwrap();
        assert_eq!(go.plan.as_deref(), Some("Go"));
        assert_eq!(go.windows[0].id, "openDesign.codingPlan.go-5h");
        assert!((go.windows[1].used_fraction - 0.55).abs() < 1e-10);
        let snapshot = parse(&fixture("opendesign-billing-snapshot.json"), true, &ctx, &account).unwrap();
        assert_eq!(snapshot.windows[0].id, "openDesign.fiveHour");
    }

    #[test]
    fn only_complete_logins_on_the_open_design_domain_can_supply_a_control_key() {
        let ctx = context();
        let default = decode_login(br#"{"profiles":{"prod":{"controlKey":"synthetic"}}}"#).unwrap();
        let request = default.request(&ctx.http, &["api", "v1", "workspaces"]).unwrap().build().unwrap();
        assert_eq!(request.url().as_str(), "https://amr-api.open-design.ai/api/v1/workspaces");
        assert!(request.headers()[reqwest::header::AUTHORIZATION].is_sensitive());
        assert!(decode_login(br#"{"profiles":{"prod":{"controlKey":"synthetic","pendingLogin":{}}}}"#).is_none());
        for url in [
            "https://open-design.ai.example.test", "http://amr-api.open-design.ai",
            "https://open-design.ai@example.test", "https://user@open-design.ai",
            "https://open-design.ai:444", "https://open-design.ai/?destination=example.test",
        ] {
            let config = serde_json::json!({"profiles":{"prod":{"controlKey":"synthetic","apiUrl":url}}});
            assert!(decode_login(&serde_json::to_vec(&config).unwrap()).is_none(), "{url}");
        }
    }
}

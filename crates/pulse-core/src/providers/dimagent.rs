// Ported from upstream Providers/Profiled/DimAgentUsageService.swift.
use std::{collections::BTreeMap, path::PathBuf, process::Stdio, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt};

use super::profile;
use crate::model::{AccountKey, Amounts, Expiry, ProviderUsage, Unavailability as Fail, UsageRoute, UsageWindow, WindowKind};
use crate::provider::Provider;
use crate::service::{configure_proxy_environment, FetchContext, UsageService};

pub struct DimAgent;

#[async_trait]
impl UsageService for DimAgent {
    fn provider(&self) -> Provider { Provider::DimAgent }

    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage {
        let result = async {
            let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
            dirs.extend([ctx.app_data.join("npm"), ctx.home.join(".local/bin"), ctx.home.join(".local/share/mise/shims")]);
            let binary = dirs.iter().filter(|d| d.is_absolute()).flat_map(|dir| {
                ["dim.exe", "dim.cmd", "dim"].map(|name| dir.join(name))
            }).find(|path| path.is_file()).ok_or(Fail::LocalAppMissing)?;
            let mut command = tokio::process::Command::new(&binary);
            command.env_clear();
            for name in ["HOME", "USERPROFILE", "USERNAME", "APPDATA", "LOCALAPPDATA", "SYSTEMROOT", "COMSPEC", "PATHEXT",
                "USER", "LOGNAME", "LANG", "LC_ALL", "LC_CTYPE", "TEMP", "TMP", "TMPDIR", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY",
                "http_proxy", "https_proxy", "all_proxy", "no_proxy"] {
                if let Some(value) = std::env::var_os(name) { command.env(name, value); }
            }
            configure_proxy_environment(&mut command, &ctx.settings.network_proxy).map_err(|_| Fail::Unreachable)?;
            let path = std::env::join_paths(binary.parent().into_iter().chain(dirs.iter().map(PathBuf::as_path).filter(|d| d.is_absolute())))
                .map_err(|_| Fail::LocalAppMissing)?;
            command.env("PATH", path).args(["usage", "--json"]).current_dir(std::env::temp_dir())
                .kill_on_drop(true).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
            #[cfg(windows)]
            command.creation_flags(0x0800_0000);
            let mut child = command.spawn().map_err(|_| Fail::LocalAppMissing)?;
            let stdout = child.stdout.take().ok_or(Fail::UnreadableReply)?;
            let stderr = child.stderr.take().ok_or(Fail::UnreadableReply)?;
            let (stdout, stderr) = tokio::try_join!(collect(stdout), collect(stderr))?;
            if !child.wait().await.map_err(|_| Fail::Unreachable)?.success() {
                return Err(exit_reason(&String::from_utf8_lossy(&stderr)));
            }
            parse(&stdout, ctx, account)
        };
        tokio::time::timeout(Duration::from_secs(20), result).await.unwrap_or(Err(Fail::Unreachable))
            .unwrap_or_else(|reason| ProviderUsage::unavailable(account.clone(), reason))
    }
}

async fn collect(output: impl AsyncRead + Unpin) -> Result<Vec<u8>, Fail> {
    const LIMIT: usize = 256 * 1024;
    let mut bytes = Vec::new();
    output.take((LIMIT + 1) as u64).read_to_end(&mut bytes).await.map_err(|_| Fail::Unreachable)?;
    if bytes.len() > LIMIT { return Err(Fail::UnreadableReply); }
    Ok(bytes)
}

fn exit_reason(error: &str) -> Fail {
    let error = error.to_ascii_lowercase();
    if error.contains("not logged in") || error.contains("not signed in") { return Fail::LocalLoginMissing; }
    if ["dim auth login", "unauthorized", "token expired"].iter().any(|text| error.contains(text)) { return Fail::LocalLoginExpired; }
    if error.contains("429") || error.contains("rate limit") { return Fail::RateLimited; }
    Fail::Unreachable
}

#[derive(Deserialize)]
struct Reply {
    subscription: Option<Subscription>,
    credits: Option<Credits>,
    #[serde(default)]
    feature_meters: Option<Vec<Meter>>,
}

#[derive(Deserialize)]
struct Subscription { product: Option<Product> }
#[derive(Deserialize)]
struct Product { name: Option<String> }
#[derive(Deserialize)]
struct Credits { subscription_bucket: Option<Bucket>, addon_buckets: Option<Vec<Bucket>> }

#[derive(Deserialize)]
struct Bucket {
    id: Option<i64>,
    total_units: Option<f64>,
    used_units: Option<f64>,
    remaining_units: Option<f64>,
    expires_at: Option<String>,
    status: Option<String>,
    window_states: Option<Vec<TokenWindow>>,
}

#[derive(Deserialize)]
struct TokenWindow {
    id: Option<i64>,
    window_duration_hours: Option<f64>,
    window_token_cap: Option<f64>,
    window_token_used: Option<f64>,
    window_expires_at: Option<String>,
}

#[derive(Deserialize)]
struct Meter {
    feature_key: Option<String>,
    total_allowance: Option<f64>,
    total_used: Option<f64>,
    total_remaining: Option<f64>,
    unlimited: Option<bool>,
    period_end: Option<String>,
}

fn amount_pair(used: Option<f64>, total: Option<f64>, remaining: Option<f64>) -> Option<(f64, f64)> {
    let (used, total) = (used?, total?);
    (used >= 0.0 && total > 0.0 && (used / total).is_finite() && remaining.is_none_or(|v| v.is_finite() && v >= 0.0))
        .then_some((used, total))
}

fn parse(body: &[u8], ctx: &FetchContext, account: &AccountKey) -> Result<ProviderUsage, Fail> {
    let reply: Reply = profile::decode(body)?;
    let mut windows = Vec::new();
    if let Some(credits) = reply.credits {
        if let Some(bucket) = credits.subscription_bucket {
            append_bucket(&mut windows, bucket, "dimagent.subscription".into(), WindowKind::PlanCredits, ctx.now);
        }
        for bucket in credits.addon_buckets.unwrap_or_default() {
            if let Some(id) = bucket.id {
                append_bucket(&mut windows, bucket, format!("dimagent.addon.{id}"), WindowKind::TopUp, ctx.now);
            }
        }
    }
    for meter in reply.feature_meters.unwrap_or_default() {
        if meter.feature_key.as_deref() != Some("web_search") || meter.unlimited == Some(true) { continue; }
        let Some((used, limit)) = amount_pair(meter.total_used, meter.total_allowance, meter.total_remaining) else { continue };
        let mut window = UsageWindow::new("dimagent.web_search", WindowKind::Credits, used / limit, 0)
            .with_scope("Web Search").with_reset(profile::date(meter.period_end.as_deref()));
        window.reports_length = false;
        window.amounts = Some(Amounts { used, remaining: meter.total_remaining, limit, currency: None });
        windows.push(window);
        break;
    }
    if windows.is_empty() { return Err(Fail::NoLimitsReported); }
    Ok(profile::reading(account, windows, ctx).with_origin(UsageRoute::LocalLogin)
        .with_plan(reply.subscription.and_then(|s| s.product).and_then(|p| p.name)))
}

fn append_bucket(windows: &mut Vec<UsageWindow>, bucket: Bucket, id: String, kind: WindowKind, now: DateTime<Utc>) {
    if !matches!(bucket.status.as_deref(), Some("active" | "exhausted")) || windows.iter().any(|w| w.id == id) { return; }
    let Some((used, limit)) = amount_pair(bucket.used_units, bucket.total_units, bucket.remaining_units) else { return };
    let expiry = profile::date(bucket.expires_at.as_deref());
    if bucket.expires_at.is_some() && expiry.is_none()
        || expiry.is_some_and(|at| at <= now || bucket.remaining_units.is_none()) {
        return;
    }
    let mut window = UsageWindow::new(id.clone(), kind, used / limit, 0).exhausted(bucket.status.as_deref() == Some("exhausted"));
    window.reports_length = false;
    window.amounts = Some(Amounts { used, remaining: bucket.remaining_units, limit, currency: None });
    let cycle_id = bucket.id.map(|id| format!("bucket:{id}"));
    window.cycle_id = cycle_id.clone();
    window.next_expiry = expiry.zip(bucket.remaining_units).map(|(at, amount)| Expiry { at, amount, covers_remainder: true, lots: None, total_amount: None });
    windows.push(window);

    let mut occurrences = BTreeMap::new();
    for token in bucket.window_states.unwrap_or_default() {
        let Some(seconds) = token.window_duration_hours.map(|hours| hours * 3600.0)
            .filter(|seconds| seconds.is_finite() && seconds.fract() == 0.0)
            .and_then(|seconds| UsageWindow::length(seconds as i64, 1)) else { continue };
        let Some((used, limit)) = amount_pair(token.window_token_used, token.window_token_cap, None) else { continue };
        let key = token.id.map_or_else(|| format!("seconds:{seconds}"), |id| format!("id:{id}"));
        let occurrence = occurrences.entry(key.clone()).or_insert(0);
        let token_id = format!("{id}.tokens.{key}.{occurrence}");
        *occurrence += 1;
        let reset = profile::date(token.window_expires_at.as_deref());
        if token.window_expires_at.is_some() && reset.is_none() || reset.is_some_and(|at| at <= now) { continue; }
        let kind = match seconds { 18000 => WindowKind::FiveHour, 86400 => WindowKind::Daily, 604800 => WindowKind::Weekly, _ => WindowKind::Other(seconds) };
        let mut window = UsageWindow::new(token_id, kind, used / limit, seconds).with_reset(reset);
        window.amounts = Some(Amounts { used, remaining: None, limit, currency: None });
        window.cycle_id = cycle_id.clone();
        window.next_expiry = expiry.map(|at| Expiry { at, amount: (limit - used).max(0.0), covers_remainder: true, lots: None, total_amount: None });
        windows.push(window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::profile::test_support::{context, fixture};

    #[test]
    fn keeps_grants_search_and_token_windows_separate() {
        let mut ctx = context();
        let account = AccountKey::primary(Provider::DimAgent);
        let body = fixture("dimagent-usage.json");
        let usage = parse(&body, &ctx, &account).unwrap();
        assert_eq!(usage.plan.as_deref(), Some("Max套餐"));
        assert_eq!(usage.windows.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(), [
            "dimagent.subscription", "dimagent.subscription.tokens.id:2.0", "dimagent.addon.9", "dimagent.web_search"
        ]);
        assert_eq!(usage.windows[0].used_fraction, 0.88);
        assert!(usage.windows[0].resets_at.is_none());
        assert_eq!(usage.windows[1].window_seconds, 9000);
        ctx.now = profile::date(Some("2026-11-15T00:00:00Z")).unwrap();
        assert!(parse(&body, &ctx, &account).unwrap().windows.iter().all(|w| !w.id.starts_with("dimagent.subscription")));
        assert_eq!(exit_reason("Not signed in; run dim auth login"), Fail::LocalLoginMissing);
    }

    #[test]
    fn grant_expiry_bounds_all_its_token_windows_on_refresh() {
        let mut ctx = context();
        let account = AccountKey::primary(Provider::DimAgent);
        let expiry = "2026-10-02T00:00:00Z";
        let body = serde_json::json!({"credits":{"subscription_bucket":{
            "id":1,"status":"active","total_units":100,"used_units":80,"remaining_units":20,
            "expires_at":expiry,"window_states":[
                {"id":1,"window_duration_hours":5,"window_token_cap":100,"window_token_used":95,"window_expires_at":"2026-10-03T00:00:00Z"},
                {"id":2,"window_duration_hours":5,"window_token_cap":100,"window_token_used":95}
            ]
        }}});
        let bytes = serde_json::to_vec(&body).unwrap();
        let first = parse(&bytes, &ctx, &account).unwrap();
        let expiry_at = profile::date(Some(expiry)).unwrap();
        assert_eq!(first.windows.len(), 3);
        assert!(first.windows.iter().all(|w| w.cycle_id.as_deref() == Some("bucket:1")));
        assert!(first.windows.iter().all(|w| w.expired_at(expiry_at)));
        let mut cached = first.clone();
        cached.observed_at = Some(expiry_at - chrono::Duration::minutes(1));
        assert!(cached.current(expiry_at).is_none());
        assert!(first.windows.iter().all(|w| w.next_expiry.as_ref().unwrap().at == expiry_at));
        assert!(first.windows[0].resets_at.is_none() && first.windows[2].resets_at.is_none());
        assert!(first.windows[1].resets_at.unwrap() > expiry_at);

        ctx.now = expiry_at;
        assert_eq!(parse(&bytes, &ctx, &account), Err(Fail::NoLimitsReported));
        let mut malformed = body;
        malformed["credits"]["subscription_bucket"]["expires_at"] = "unknown".into();
        ctx.now = context().now;
        assert_eq!(parse(&serde_json::to_vec(&malformed).unwrap(), &ctx, &account), Err(Fail::NoLimitsReported));
    }
}

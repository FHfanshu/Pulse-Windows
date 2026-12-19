//! Local and remote Magpie gateways. Only read the cached quota report.

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::profile;
use crate::model::{AccountKey, ProviderUsage, Unavailability, UsageRoute, UsageWindow, WindowKind, CACHE_MAXIMUM_AGE_SECONDS};
use crate::provider::Provider;
use crate::service::{FetchContext, UsageService};

pub struct Magpie;

#[async_trait]
impl UsageService for Magpie {
    fn provider(&self) -> Provider {
        Provider::Magpie
    }

    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage {
        match read(ctx, account).await {
            Ok(usage) => usage,
            Err(reason) => ProviderUsage::unavailable(account.clone(), reason),
        }.with_origin(if account.is_primary() { UsageRoute::MagpieGateway } else { UsageRoute::MagpieRemote })
    }
}

/// Magpie accepts both a root and a /v1 base. Only trusted network addresses can use plain HTTP.
pub fn remote_address(input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() || input.bytes().all(|b| b.is_ascii_digit()) || input.contains(['\\', '?', '#', '@'])
        || input.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let url = if input.contains("://") {
        reqwest::Url::parse(input).ok()?
    } else {
        reqwest::Url::parse(&format!("http://{input}")).ok()?
    };
    if url.port() == Some(0) || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?.trim_matches(['[', ']']);
    let local = match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_private() || ip.is_loopback() || ip.is_link_local()
            || matches!(ip.octets(), [100, 64..=127, _, _]),
        Ok(std::net::IpAddr::V6(ip)) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
        Err(_) => host == "localhost" || host.ends_with(".local"),
    };
    match url.scheme() {
        "https" => {}
        "http" if local => {}
        _ => return None,
    }
    // Avoid silently persisting a key pasted into the address field.
    if url.as_str().to_ascii_lowercase().contains("sk-magpie-") {
        return None;
    }
    let root = url.as_str().trim_end_matches('/');
    Some(root.strip_suffix("/v1").unwrap_or(root).trim_end_matches('/').to_owned())
}

/// Editing settings.json must never forward an existing gateway key to a different server.
pub fn remote_secret_id(account: &AccountKey, base: &str) -> String {
    format!("{}:{:x}", account.id(), Sha256::digest(base.as_bytes()))
}

async fn read(ctx: &FetchContext, account: &AccountKey) -> Result<ProviderUsage, Unavailability> {
    let (base, key) = if account.is_primary() {
        let port = ctx.server_address(Provider::Magpie).unwrap_or("3425").parse::<u16>()
            .ok().filter(|&p| p > 0).ok_or(Unavailability::ServerAddressRefused)?;
        (format!("http://127.0.0.1:{port}"), None)
    } else {
        let address = ctx.settings.server_addresses.get(&account.id()).ok_or(Unavailability::ServerAddressMissing)?;
        let base = remote_address(address).ok_or(Unavailability::ServerAddressRefused)?;
        let key = ctx.secrets.get(&remote_secret_id(account, &base))
            .filter(|s| !s.is_empty()).ok_or(Unavailability::MagpieRemoteDenied)?;
        (base, Some(key))
    };
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build().map_err(|_| Unavailability::Unreachable)?;
    let mut request = client.get(format!("{base}/v1/magpie/quotas?kept=1&holds=0"));
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let mut response = request.send().await.map_err(|_| Unavailability::Unreachable)?;
    match response.status().as_u16() {
        200 => {}
        401 if !account.is_primary() => return Err(Unavailability::MagpieRemoteDenied),
        403 if !account.is_primary() => return Err(Unavailability::MagpieRemoteForbidden),
        429 => return Err(Unavailability::RateLimited),
        401 | 403 => return Err(Unavailability::MagpieAccessDenied),
        _ => return Err(Unavailability::ServerError),
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Unavailability::UnreadableReply)? {
        if body.len() + chunk.len() > 2 * 1024 * 1024 {
            return Err(Unavailability::UnreadableReply);
        }
        body.extend_from_slice(&chunk);
    }
    reading(&body, account, ctx.now)
}

#[derive(Deserialize)]
struct Report {
    object: String,
    data: Vec<Card>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Card {
    provider: String,
    name: String,
    kind: String,
    user: String,
    pin: String,
    from: String,
    windows: Vec<Span>,
    balance: String,
    shared_balance: String,
    error: String,
    read_error: String,
    read_at: Option<DateTime<Utc>>,
    as_of: Option<DateTime<Utc>>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Span {
    name: String,
    pool: String,
    used: Option<f64>,
    remaining: Option<f64>,
    resets_at: Option<DateTime<Utc>>,
    not_read_since: Option<DateTime<Utc>>,
    text: bool,
    unlimited: bool,
    balance: Option<f64>,
    unit: String,
    group: bool,
}

impl Span {
    fn window(&self, scope: &str, id: String, now: DateTime<Utc>) -> Option<UsageWindow> {
        if self.text || self.unlimited || self.not_read_since.is_some() || self.resets_at.is_some_and(|t| t <= now) {
            return None;
        }
        let used = self.used.or_else(|| self.remaining.map(|left| 100.0 - left))?;
        if !(0.0..=100.0).contains(&used) || self.name.trim().is_empty() {
            return None;
        }
        let (kind, seconds) = match self.name.to_ascii_lowercase().as_str() {
            "5 hours" | "5h" | "5-hour" if !self.group => (WindowKind::FiveHour, 18_000),
            "7 days" | "7d" | "weekly" if !self.group => (WindowKind::Weekly, 604_800),
            "daily" | "24 hours" | "1 day" if !self.group => (WindowKind::Daily, 86_400),
            _ => (WindowKind::Other(0), 0),
        };
        let mut window = UsageWindow::new(id, kind, used / 100.0, seconds)
            .with_scope(scope).with_reset(self.resets_at).exhausted(used == 100.0);
        window.reports_length = seconds > 0;
        if !self.pool.is_empty() || seconds == 0 {
            let pool = if self.pool.is_empty() { String::new() } else { format!("{} · ", self.pool) };
            window.label = Some(format!("{scope} · {pool}{}", self.name));
        }
        Some(window)
    }
}

fn icon_provider(provider: &str) -> Option<Provider> {
    match provider.rsplit('/').next().unwrap_or(provider) {
        "claude" | "claude-code" | "anthropic" => Some(Provider::ClaudeCode),
        "chatgpt" | "openai" => Some(Provider::Codex),
        "agy" => Some(Provider::Antigravity),
        "github-copilot" => Some(Provider::Copilot),
        "kimi" | "kimi-code" => Some(Provider::KimiCode),
        "deepseek" => Some(Provider::DeepSeek),
        "opencode-go" => Some(Provider::OpenCodeGo),
        "gemini-cli" => Some(Provider::Gemini),
        id => Provider::from_raw(id).filter(|p| p.icon_resource() != "extension"),
    }
}

fn display_name(provider: &str, name: &str) -> String {
    let (namespace, vendor) = provider.rsplit_once('/').unwrap_or(("", provider));
    let name = name.trim();
    let label = if name.is_empty() || name.contains('@') {
        icon_provider(provider).map(Provider::display_name).unwrap_or(if vendor.contains('@') { "Magpie" } else { vendor })
    } else {
        name
    };
    // Forwarded cards usually already include the friendly remote name, which can differ from its id.
    if namespace.is_empty() || namespace.contains('@') || label.contains(" · ") {
        label.to_owned()
    } else {
        format!("{label} · {namespace}")
    }
}

fn reading(data: &[u8], account: &AccountKey, now: DateTime<Utc>) -> Result<ProviderUsage, Unavailability> {
    let report: Report = profile::decode(data)?;
    if report.object != "list" {
        return Err(Unavailability::UnreadableReply);
    }
    let mut windows = Vec::new();
    let mut balances = Vec::new();
    let mut shared = std::collections::HashSet::new();
    let mut counts = HashMap::new();
    let mut observed = now;
    for card in report.data {
        let at = card.read_at.or(card.as_of).unwrap_or(now);
        if card.provider.is_empty() || !card.error.is_empty() || !card.read_error.is_empty()
            || (now - at).num_seconds() > CACHE_MAXIMUM_AGE_SECONDS {
            continue;
        }
        let name = display_name(&card.provider, &card.name);
        let count = counts.entry(name.clone()).or_insert(0);
        *count += 1;
        let scope = if *count == 1 { name } else { format!("{name} #{count}") };
        let before = (windows.len(), balances.len());
        if !card.balance.trim().is_empty() && (card.shared_balance.is_empty() || shared.insert(card.shared_balance)) {
            balances.push(format!("{scope} · {}", card.balance));
        }
        // Stable pins survive reordering without putting a login or gateway pin in Pulse's cache.
        let who = if card.pin.is_empty() { &card.user } else { &card.pin };
        let mut occurrences = HashMap::new();
        for span in card.windows {
            if let Some(amount) = span.balance {
                if span.not_read_since.is_none() && span.resets_at.is_none_or(|t| t > now) {
                    balances.push(format!("{scope} · {amount} {}", span.unit).trim().to_owned());
                }
                continue;
            }
            let identity = [&card.provider, &card.kind, &card.from, who, &span.pool, &span.name].map(String::as_str).join("\0");
            let n = occurrences.entry(identity.clone()).or_insert(0);
            *n += 1;
            let fallback = if who.is_empty() { *count } else { 0 };
            let digest = Sha256::digest(format!("{identity}\0{fallback}\0{n}"));
            if let Some(mut window) = span.window(&scope, format!("magpie:{digest:x}"), now) {
                window.icon_provider = icon_provider(&card.provider);
                windows.push(window);
            }
        }
        if before != (windows.len(), balances.len()) {
            observed = observed.min(at);
        }
    }
    if windows.is_empty() && balances.is_empty() {
        return Err(Unavailability::MagpieNoQuota);
    }
    let mut usage = ProviderUsage::live(account.clone(), windows, observed);
    usage.credit_balance = (!balances.is_empty()).then(|| balances.join("\n"));
    Ok(usage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::profile::test_support::context;

    fn parse(json: &str) -> Result<ProviderUsage, Unavailability> {
        reading(json.as_bytes(), &AccountKey::primary(Provider::Magpie), context().now)
    }

    #[test]
    fn icons_follow_the_gateway_provider_even_for_renamed_accounts() {
        let usage = parse(r#"{"object":"list","data":[
          {"provider":"codex","name":"Work","windows":[{"name":"weekly","used":28}]},
          {"provider":"claude","name":"Home","windows":[{"name":"weekly","used":45}]},
          {"provider":"other","name":"GPT test","windows":[{"name":"weekly","used":1}]}
        ]}"#).unwrap();
        let icons: Vec<_> = usage.windows.iter().map(|w| w.icon_provider).collect();
        assert_eq!(icons, [Some(Provider::Codex), Some(Provider::ClaudeCode), None]);
        let json = serde_json::to_value(usage).unwrap();
        assert_eq!(json["windows"][1]["iconProvider"], "claudeCode");
        assert!(json["windows"][2].get("iconProvider").is_none());
    }

    #[test]
    fn remote_namespaces_keep_vendor_icons_and_distinct_display_scopes() {
        let usage = parse(r#"{"object":"list","data":[
          {"provider":"codex","name":"Work","windows":[{"name":"weekly","used":28}]},
          {"provider":"office/codex","name":"Work","user":"person@example.com","pin":"secret","windows":[{"name":"weekly","used":35}]},
          {"provider":"office/claude","windows":[{"name":"weekly","used":45}]},
          {"provider":"office/deepseek","name":"Renamed","windows":[{"name":"weekly","used":55}]}
        ]}"#).unwrap();
        let scopes: Vec<_> = usage.windows.iter().map(|w| w.scope.as_deref().unwrap()).collect();
        assert_eq!(scopes, ["Work", "Work · office", "Claude Code · office", "Renamed · office"]);
        assert_eq!(display_name("office/deepseek", "DeepSeek · Remote magpie"), "DeepSeek · Remote magpie");
        assert_eq!(display_name("me@example.org/codex", "you@example.org"), "Codex");
        assert_eq!(usage.windows.iter().map(|w| w.icon_provider).collect::<Vec<_>>(), [
            Some(Provider::Codex), Some(Provider::Codex), Some(Provider::ClaudeCode), Some(Provider::DeepSeek)
        ]);
        let json = serde_json::to_string(&usage).unwrap();
        assert!(!json.contains("person@example.com"));
        assert!(!json.contains("secret"));
    }

    #[test]
    fn separate_accounts_keep_their_pins_and_never_publish_logins() {
        let a = r#"{"provider":"codex","name":"Codex","user":"one@example.com","windows":[{"name":"5 hours","used":0.5,"resetsAt":"2026-10-01T17:00:00Z"}]}"#;
        let b = r#"{"provider":"codex","name":"Codex","user":"two@example.com","windows":[{"name":"5 hours","used":100},{"name":"7 days","remaining":25}]}"#;
        let report = |first, second| parse(&format!(r#"{{"object":"list","data":[{first},{second}]}}"#)).unwrap();
        let usage = report(a, b);
        assert_eq!(usage.windows.len(), 3);
        assert_eq!(usage.windows[0].kind, WindowKind::FiveHour);
        assert_eq!(usage.windows[0].used_fraction, 0.005);
        assert!(usage.windows[1].is_exhausted);
        assert_eq!(usage.windows[2].used_fraction, 0.75);
        assert_eq!(usage.windows[2].kind, WindowKind::Weekly);
        assert_ne!(usage.windows[0].scope, usage.windows[1].scope);
        assert_ne!(usage.windows[0].id, usage.windows[1].id);
        assert_eq!(usage.windows[0].id, report(b, a).windows[2].id);
        assert!(!serde_json::to_string(&usage).unwrap().contains("example.com"));
    }

    #[test]
    fn unread_and_balance_rows_are_never_full_allowances() {
        let usage = parse(r#"{"object":"list","data":[
            {"provider":"bad","error":"missing","windows":[{"name":"weekly","used":0}]},
            {"provider":"api","balance":"USD 3","windows":[]},
            {"provider":"test","windows":[
                {"name":"gift","text":true,"used":0},{"name":"cap","unlimited":true,"used":0},
                {"name":"old","used":0,"notReadSince":"2026-09-30T00:00:00Z"},
                {"name":"wallet","used":0,"balance":5,"unit":"credits"},
                {"name":"gone","used":7,"resetsAt":"2026-10-01T10:00:00Z"},
                {"name":"bad","used":-1},{"name":"custom","used":12,"pool":"Pro"}]}
        ]}"#).unwrap();
        assert_eq!(usage.windows.len(), 1);
        assert!(!usage.windows[0].reports_length);
        assert_eq!(usage.windows[0].label.as_deref(), Some("test · Pro · custom"));
        assert_eq!(usage.credit_balance.as_deref(), Some("api · USD 3\ntest · 5 credits"));
        assert_eq!(parse(r#"{"object":"list","data":[]}"#), Err(Unavailability::MagpieNoQuota));
        assert_eq!(parse("{}"), Err(Unavailability::UnreadableReply));
    }

    #[tokio::test]
    async fn primary_gateway_only_gets_a_local_cache_read() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut ctx = context();
        ctx.secrets.set("magpie", Some("not-for-loopback"));
        std::sync::Arc::make_mut(&mut ctx.settings).server_addresses.insert("magpie".into(), socket.local_addr().unwrap().port().to_string());
        let task = tokio::spawn(async move {
            let (mut stream, _) = socket.accept().await.unwrap();
            let mut buf = [0; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]);
            assert!(request.starts_with("GET /v1/magpie/quotas?kept=1&holds=0 HTTP/1.1"));
            assert!(!request.to_lowercase().contains("authorization"));
            stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /elsewhere\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        });
        let account = AccountKey::primary(Provider::Magpie);
        assert_eq!(read(&ctx, &account).await, Err(Unavailability::ServerError));
        task.await.unwrap();
        std::sync::Arc::make_mut(&mut ctx.settings).server_addresses.insert("magpie".into(), "https://elsewhere.example".into());
        assert_eq!(read(&ctx, &account).await, Err(Unavailability::ServerAddressRefused));
    }

    #[test]
    fn remote_addresses_accept_magpie_forms_and_reject_unsafe_destinations() {
        for (input, expected) in [
            ("192.168.1.12:3425", "http://192.168.1.12:3425"),
            ("http://10.0.0.2:3425/v1/", "http://10.0.0.2:3425"),
            ("http://[fd01::2]:3425", "http://[fd01::2]:3425"),
            ("http://100.81.0.10:3425", "http://100.81.0.10:3425"),
            ("https://NAS.Example.com:443/gateway/v1", "https://nas.example.com/gateway"),
        ] {
            assert_eq!(remote_address(input).as_deref(), Some(expected), "{input}");
        }
        for bad in ["", "3425", "http://example.com", "http://192.168.1.1.example.com",
                    "http://100.128.0.1", "https://host:0", "ftp://host", "https://key@host",
                    "https://host?key=123", "https://host/#key", "https://host\\path", "https://host /v1"] {
            assert_eq!(remote_address(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn remote_uses_only_its_bound_key_and_reads_cached_quotas() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let mut ctx = context();
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let account = std::sync::Arc::make_mut(&mut ctx.settings).add_account(Provider::Magpie, "Office");
        assert_eq!(read(&ctx, &account).await, Err(Unavailability::ServerAddressMissing));
        std::sync::Arc::make_mut(&mut ctx.settings).server_addresses.insert(account.id(), base.clone());
        ctx.secrets.set("magpie", Some("never-send-this"));
        ctx.secrets.set(&remote_secret_id(&account, "https://other.example"), Some("unrelated"));
        assert_eq!(read(&ctx, &account).await, Err(Unavailability::MagpieRemoteDenied));
        ctx.secrets.set(&remote_secret_id(&account, &base), Some("fixture-key"));
        let task = tokio::spawn(async move {
            for status in [200, 401, 403, 302] {
                let (mut stream, _) = socket.accept().await.unwrap();
                let mut lines = BufReader::new(&mut stream).lines();
                assert_eq!(lines.next_line().await.unwrap().unwrap(), "GET /v1/magpie/quotas?kept=1&holds=0 HTTP/1.1");
                let mut auth = Vec::new();
                while let Some(line) = lines.next_line().await.unwrap() {
                    if line.is_empty() { break; }
                    if line.to_lowercase().starts_with("authorization:") { auth.push(line); }
                }
                assert_eq!(auth, ["authorization: Bearer fixture-key"]);
                let body = r#"{"object":"list","data":[{"provider":"codex","windows":[{"name":"weekly","used":11}]}]}"#;
                let response = format!("HTTP/1.1 {status} Test\r\nLocation: /other\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let usage = Magpie.fetch(&ctx, &account).await;
        assert_eq!(usage.origin, Some(UsageRoute::MagpieRemote));
        assert_eq!(usage.windows[0].used_fraction, 0.11);
        assert!(!serde_json::to_string(&usage).unwrap().contains("fixture-key"));
        for reason in [Unavailability::MagpieRemoteDenied, Unavailability::MagpieRemoteForbidden, Unavailability::ServerError] {
            assert_eq!(read(&ctx, &account).await, Err(reason));
        }
        task.await.unwrap();
    }
}

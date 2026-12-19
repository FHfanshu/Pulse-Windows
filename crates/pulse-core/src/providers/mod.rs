//! Every shipped `UsageService`. To add one: write `providers/<name>.rs`
//! implementing `UsageService`, declare it here, and add it to `registry()`.

pub mod profile;

pub mod amp;
pub mod antigravity;
pub mod augment;
pub mod claude_code;
pub mod codex;
pub mod copilot;
pub mod credit_balance;
pub mod cursor;
pub mod deepseek;
pub mod deepseek_console;
pub mod dimagent;
pub mod factory;
pub mod gemini;
pub mod grok;
pub mod helmcode;
pub mod kimi_code;
pub mod kiro;
pub mod magpie;
pub mod minimax;
pub mod moonshot;
pub mod openai_platform;
pub mod open_design;
pub mod opencode_console;
pub mod opencode_console_history;
pub mod opencode_go;
pub mod qoder;
pub mod siliconflow;
pub mod siliconflow_china;
pub mod trustedrouter;
pub mod warp;
pub mod windsurf;
pub mod workbuddy;
#[cfg(windows)]
mod workbuddy_desktop;
pub mod zai;
pub mod zai_history;

use std::sync::Arc;
use std::time::Duration;

use crate::model::{AccountKey, Unavailability};
use crate::service::{FetchContext, Registry, UsageService};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const ANALYTICS_COOKIE_PREFIXES: &[&str] = &[
    "_ga", "_gid", "_gat", "_gcl", "_fbp", "_fbc", "_clck", "_clsk", "_hj", "_uet", "_tt_",
    "_ttp", "ajs_", "amp_", "mp_", "hm_", "hmaccount", "intercom-", "__stripe", "_rdt", "_pin",
];

pub fn registry() -> Registry {
    let services: Vec<Arc<dyn UsageService>> = vec![
        Arc::new(amp::Amp),
        Arc::new(antigravity::Antigravity),
        Arc::new(augment::Augment),
        Arc::new(claude_code::ClaudeCode::default()),
        Arc::new(codex::Codex),
        Arc::new(copilot::Copilot),
        Arc::new(cursor::Cursor),
        Arc::new(deepseek::DeepSeek::default()),
        Arc::new(dimagent::DimAgent),
        Arc::new(factory::Factory),
        Arc::new(gemini::Gemini),
        Arc::new(grok::Grok),
        Arc::new(helmcode::Helmcode),
        Arc::new(kimi_code::KimiCode),
        Arc::new(kiro::Kiro),
        Arc::new(magpie::Magpie),
        Arc::new(credit_balance::Meshy),
        Arc::new(minimax::Minimax),
        Arc::new(moonshot::Moonshot::default()),
        Arc::new(openai_platform::OpenAiPlatform),
        Arc::new(open_design::OpenDesign),
        Arc::new(opencode_go::OpenCodeGo),
        Arc::new(qoder::Qoder),
        Arc::new(siliconflow::SiliconFlow),
        Arc::new(siliconflow_china::SiliconFlowChina),
        Arc::new(credit_balance::Tripo),
        Arc::new(trustedrouter::TrustedRouter),
        Arc::new(warp::Warp),
        Arc::new(windsurf::Windsurf),
        Arc::new(workbuddy::WorkBuddy),
        Arc::new(zai::Zai),
    ];
    services.into_iter().map(|s| (s.provider(), s)).collect()
}

async fn profile_api_key(
    ctx: &FetchContext,
    account: &AccountKey,
    endpoint: &str,
) -> Result<Vec<u8>, Unavailability> {
    let key = ctx.api_key(account).ok_or(Unavailability::ApiKeyMissing)?;
    let request = ctx.http
        .get(endpoint)
        .timeout(REQUEST_TIMEOUT)
        .bearer_auth(key.trim())
        .header("Accept", "application/json");
    profile::send(ctx, request, Unavailability::ApiKeyRefused).await
}

fn pasted_cookie(saved: &str, names: &[&str]) -> Option<reqwest::header::HeaderValue> {
    let mut text = saved.trim();
    if text.len() > 32_768 || !text.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
        return None;
    }
    if let Some((name, value)) = text.split_once(':') {
        if name.eq_ignore_ascii_case("cookie") {
            text = value.trim();
        }
    }
    let kept = if names.is_empty() {
        text.split(';')
            .filter_map(|part| {
                let part = part.trim();
                let (name, value) = part.split_once('=')?;
                (!name.is_empty() && !name.contains(char::is_whitespace) && !value.is_empty() && !ANALYTICS_COOKIE_PREFIXES.iter().any(|prefix| name.starts_with(prefix)))
                    .then_some(part)
            })
            .collect::<Vec<_>>()
            .join("; ")
    } else {
        profile::keep_cookies(text, names)?
    };
    if kept.is_empty() {
        return None;
    }
    let mut header = reqwest::header::HeaderValue::from_str(&kept).ok()?;
    header.set_sensitive(true);
    Some(header)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::COOKIE;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn provider_credentials_stop_at_a_redirect_with_their_own_refusal_reason() {
        let ctx = profile::test_support::context();
        let account = AccountKey::primary(crate::Provider::Meshy);
        ctx.secrets.set(&account.id(), Some("fixture-key"));
        for (header, reason) in [
            ("authorization: Bearer fixture-key", Unavailability::ApiKeyRefused),
            ("cookie: fixture=session", Unavailability::SessionExpired),
        ] {
            let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let destination = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/usage", source.local_addr().unwrap());
            let location = format!("http://{}/other", destination.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (socket, _) = source.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut saw_credential = false;
                loop {
                    let mut line = String::new();
                    if socket.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" { break; }
                    saw_credential |= line.trim_end() == header;
                }
                assert!(saw_credential);
                let reply = format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                socket.get_mut().write_all(reply.as_bytes()).await.unwrap();
            });
            let result = if reason == Unavailability::ApiKeyRefused {
                profile_api_key(&ctx, &account, &url).await
            } else {
                let cookie = pasted_cookie("fixture=session", &["fixture"]).unwrap();
                profile::send(&ctx, ctx.http.get(&url).header(COOKIE, cookie), reason).await
            };
            assert_eq!(result, Err(reason));
            server.await.unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(100), destination.accept()).await.is_err());
        }
    }
}

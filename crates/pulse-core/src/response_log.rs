//! The last quota check, in memory only. Neither the reading cache nor the
//! shareable diagnostic report carries these replies.
use std::cell::RefCell;
use std::future::Future;
use std::sync::LazyLock;

use regex::Regex;
use reqwest::{Request, RequestBuilder};
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Serialize)]
pub struct Reply {
    endpoint: String,
    status: Option<u16>,
    body: String,
}

tokio::task_local! {
    static REPLIES: RefCell<Vec<Reply>>;
}

pub(crate) async fn capture<F: Future>(fetch: F) -> (F::Output, Vec<Reply>) {
    REPLIES.scope(RefCell::default(), async {
        let answer = fetch.await;
        (answer, REPLIES.with(RefCell::take))
    }).await
}

const MASK: &str = "••••";

fn sensitive(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["token", "secret", "password", "passwd", "cookie", "session", "credential", "signature",
        "authorization", "private", "jwt", "bearer", "otp", "csrf", "email", "login", "user", "pin"]
        .iter().any(|part| name.contains(part)) || name.ends_with("key")
}

fn secrets(request: &Request) -> Vec<String> {
    let mut values: Vec<_> = request.url().query_pairs().map(|(_, value)| value.into_owned()).collect();
    for (name, header) in request.headers() {
        let Ok(value) = header.to_str() else { continue };
        if name == "cookie" {
            values.extend(value.split(';').filter_map(|p| p.split_once('=').map(|(_, v)| v.trim().to_owned())));
        } else if sensitive(name.as_str()) || header.is_sensitive() {
            values.push(value.split_once(' ').map_or(value, |(_, tail)| tail).to_owned());
        }
    }
    values.retain(|s| !s.is_empty());
    values.sort_by_key(|s| std::cmp::Reverse(s.len()));
    values.dedup();
    values
}

fn clean(bytes: &[u8], secrets: &[String]) -> String {
    static OPAQUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:bearer\s+\S+|(?:sk-|ghp_|eyJ|AIza|xai-)[\w.~+/=-]+|[\w.~+/=-]{24,}|[^\s@]+@[^\s@]+)").unwrap());
    fn text(s: &str, secrets: &[String]) -> String {
        let mut value = s.to_string();
        for secret in secrets { value = value.replace(secret, MASK); }
        OPAQUE.replace_all(&value, MASK).into_owned()
    }
    fn redact(node: &mut Value, secrets: &[String]) {
        match node {
            Value::Object(map) => {
                for (name, mut value) in std::mem::take(map) {
                    if sensitive(&name) && !(name.ends_with("_tokens") && value.is_number()) {
                        value = Value::String(MASK.into());
                    } else {
                        redact(&mut value, secrets);
                    }
                    map.insert(text(&name, secrets), value);
                }
            }
            Value::Array(array) => array.iter_mut().for_each(|v| redact(v, secrets)),
            Value::String(s) => *s = text(s, secrets),
            _ => {}
        }
    }
    // Never try to redact a truncated credential, a login page or binary data.
    if bytes.is_empty() { return String::new(); }
    if bytes.len() > 128 * 1024 || secrets.len() > 64 { return MASK.into(); }
    let Ok(mut root @ (Value::Object(_) | Value::Array(_))) = serde_json::from_slice(bytes) else { return MASK.into() };
    redact(&mut root, secrets);
    serde_json::to_string_pretty(&root).unwrap_or_default().chars().take(4000).collect()
}

/// Use the configured client and preserve reqwest's transport errors for per-route retries.
pub(crate) async fn read(request: RequestBuilder) -> reqwest::Result<(u16, Vec<u8>)> {
    let (client, request) = request.build_split();
    let request = request?;
    let detail = REPLIES.try_with(|_| {
        (format!("{} {}", request.method(), request.url().origin().ascii_serialization()), secrets(&request))
    }).ok();
    let result = async {
        let response = client.execute(request).await?;
        Ok((response.status().as_u16(), response.bytes().await?.to_vec()))
    }.await;
    if let Some((endpoint, secrets)) = detail {
        let (status, body) = match &result {
            Ok((code, data)) => (Some(*code), clean(data, &secrets)),
            Err(_) => (None, String::new()),
        };
        REPLIES.with(|entries| {
            let mut entries = entries.borrow_mut();
            if entries.len() == 8 { entries.remove(0); }
            entries.push(Reply { endpoint, status, body });
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_nested_credentials_and_echoed_request_values_before_truncation() {
        let request = reqwest::Client::new().get("https://example.org/?k=fixture-query").bearer_auth("fixture-auth")
            .header("Cookie", "sid=fixture-cookie; later=short").build().unwrap();
        let secrets = secrets(&request);
        let body = br#"{"message":"fixture-query fixture-auth fixture-cookie short","privateKey":"abc","session":{"id":"xyz"},"input_tokens":130,"address":"test@example.org","credits":18}"#;
        let result = clean(body, &secrets);
        for value in ["fixture-", "short", "abc", "xyz", "example.org"] { assert!(!result.contains(value)); }
        assert!(result.contains("130") && result.contains("18"));
        assert_eq!(clean(b"password=secret", &[]), MASK);
        assert_eq!(clean(&vec![b'x'; 150000], &[]), MASK);
    }
}

//! The seam every provider plugs into, and what it may use while fetching.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::model::{AccountKey, ProviderUsage, Unavailability};
use crate::provider::Provider;
use crate::secrets::SecretStore;
use crate::settings::AppSettings;

mod proxy;
pub use proxy::{configure_proxy_environment, is_loopback, proxy_mode, proxy_route, system_proxy_available, ProxyMode, ProxyRoute, ProxyUnavailable};

/// Everything a fetch may touch. Providers never read settings or secrets any other way.
#[derive(Clone)]
pub struct FetchContext {
    pub http: reqwest::Client,
    pub secrets: Arc<dyn SecretStore>,
    pub settings: Arc<AppSettings>,
    pub now: DateTime<Utc>,
    /// `%USERPROFILE%` — where CLIs keep their dot-folders.
    pub home: PathBuf,
    /// `%APPDATA%` (Roaming).
    pub app_data: PathBuf,
    /// `%LOCALAPPDATA%`.
    pub local_app_data: PathBuf,
}

impl FetchContext {
    pub fn from_env(settings: Arc<AppSettings>, secrets: Arc<dyn SecretStore>) -> Self {
        let env = |k: &str| std::env::var_os(k).map(PathBuf::from).unwrap_or_default();
        Self {
            http: http_client(&settings),
            secrets,
            settings,
            now: Utc::now(),
            home: env("USERPROFILE"),
            app_data: env("APPDATA"),
            local_app_data: env("LOCALAPPDATA"),
        }
    }

    /// The API key the reader pasted for this account, if any.
    pub fn api_key(&self, account: &AccountKey) -> Option<String> {
        self.secrets.get(&self.settings.credential_id(&account.id())).filter(|k| !k.trim().is_empty())
    }

    pub fn source(&self, provider: Provider) -> Option<&str> {
        self.settings.sources.get(provider.raw()).map(String::as_str)
    }

    pub fn server_address(&self, provider: Provider) -> Option<&str> {
        self.settings.server_addresses.get(provider.raw()).map(String::as_str)
    }
}

/// The HTTP client type, for crates that build requests by passing one around (the Tauri shell).
pub use reqwest::Client as HttpClient;

pub fn http_client(settings: &AppSettings) -> reqwest::Client {
    http_client_with_timeout(settings, Duration::from_secs(20)).expect("Pulse HTTP client configuration")
}

/// Use this for isolated clients that need their own deadline and the same proxy policy.
pub fn http_client_with_timeout(settings: &AppSettings, timeout: Duration) -> Result<HttpClient, reqwest::Error> {
    const BLOCKED_HOST: &str = "pulse-proxy-unavailable.invalid";
    let settings = settings.network_proxy.clone();
    let mode = proxy_mode(&settings);
    let blocked = reqwest::Url::parse(&format!("http://{BLOCKED_HOST}:80")).expect("refusal URL");
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(10))
        .user_agent(concat!("Pulse/", env!("CARGO_PKG_VERSION"), " (Windows)"));
    if mode != ProxyMode::Direct {
        let route = proxy::client_routes(settings);
        // An empty DNS override makes a refused request fail before lookup or connect.
        builder = builder.resolve_to_addrs(BLOCKED_HOST, &[]).proxy(reqwest::Proxy::custom(move |target| {
            match route(target) {
                ProxyRoute::Direct => None,
                ProxyRoute::Proxy(proxy) => Some(proxy),
                ProxyRoute::Blocked => Some(blocked.clone()),
            }
        }));
    }
    if mode == ProxyMode::RequireSystem {
        // A new connection checks the current system settings, even on a long-lived client.
        builder = builder.http1_only().pool_max_idle_per_host(0);
    }
    builder.build()
}

#[async_trait]
pub trait UsageService: Send + Sync {
    fn provider(&self) -> Provider;
    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage;
}

/// Map an HTTP outcome to the shared unavailability cases (upstream `UsageServices` helpers).
pub fn classify_status(status: reqwest::StatusCode) -> Option<Unavailability> {
    match status.as_u16() {
        200..=299 => None,
        401 | 403 => Some(Unavailability::ApiKeyRefused),
        429 => Some(Unavailability::RateLimited),
        500..=599 => Some(Unavailability::ServerError),
        _ => Some(Unavailability::ServerError),
    }
}

pub fn classify_error(error: &reqwest::Error) -> Unavailability {
    if error.is_decode() {
        Unavailability::UnreadableReply
    } else {
        Unavailability::Unreachable
    }
}

/// All services this build ships, keyed by provider.
pub type Registry = BTreeMap<Provider, Arc<dyn UsageService>>;

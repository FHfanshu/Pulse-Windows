//! The account pane's "Usage history" over IPC (upstream `AccountHistoryModel`).
//!
//! Console history is independent of the opt-in for reading local records.

use std::path::PathBuf;

use chrono::Utc;
use pulse_core::history::{self, AccountHistory};
use pulse_core::{AccountKey, Provider};
use tauri::{AppHandle, Manager};

use crate::state::AppState;

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

/// What the account's history card draws, for the account `id` ("codex", or "codex#2" for an added
/// one, which is never asked: transcripts do not say which account was signed in at the time).
/// `read` is `unsupported` for a provider whose history this build does not read, and the card is
/// then left out.
#[tauri::command]
pub async fn account_history(app: AppHandle, id: String) -> Result<AccountHistory, String> {
    let account = AccountKey::from_id(&id).ok_or_else(|| format!("not an account: {id}"))?;
    // Providers whose history is their own console's, not this PC's transcripts.
    if account.is_primary() && matches!(account.provider, Provider::DeepSeek | Provider::OpenCodeGo | Provider::Zai) {
        return crate::console_ipc::provider_history(app, id, None).await;
    }
    let state = app.state::<AppState>();
    let settings = state.settings();
    let enabled = settings.reads_token_spend && settings.enabled_accounts.contains(&id);
    tauri::async_runtime::spawn_blocking(move || {
        history::read(account.provider, enabled, account.is_primary(), &home(), Utc::now())
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn qoder_credit_days(app: AppHandle) -> Result<Vec<pulse_core::providers::qoder::QoderCreditDay>, pulse_core::Unavailability> {
    use pulse_core::service::FetchContext;
    use pulse_core::Unavailability;
    let state = app.state::<AppState>();
    let settings = state.settings();
    let id = Provider::Qoder.raw();
    if !settings.enabled_accounts.contains(id) { return Err(Unavailability::NotConnected); }
    let key = settings.credential_id(id);
    let saved = state.secrets.get(&key).ok_or(Unavailability::SessionMissing)?;
    let ctx = FetchContext::from_env(settings, state.secrets.clone());
    let days = pulse_core::providers::qoder::fetch_credit_days(&ctx).await?;
    let current = state.settings();
    if !current.enabled_accounts.contains(id) || current.credential_id(id) != key || state.secrets.get(&key) != Some(saved) {
        return Err(Unavailability::SessionMissing);
    }
    Ok(days)
}

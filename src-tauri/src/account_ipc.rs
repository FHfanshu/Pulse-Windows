//! Glue for the account pane: what a rate-limit window is worth in money (upstream
//! `EstimatedValueGroup`) and
//! opening a help page.

use std::path::PathBuf;

use chrono::Utc;
use pulse_core::spend::{self, budget};
use serde::Serialize;
use tauri::State;

use crate::state::AppState;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowEstimate {
    /// `UsageWindow.id` the figure belongs to.
    pub window: String,
    /// What this PC spent since the window opened.
    pub spent: f64,
    /// What the whole window is worth.
    pub full: f64,
    /// Seen spent where this PC's logs cannot see (upstream `UsageStore.usedElsewhere`): no figure
    /// (`spent` and `full` are zero), and the pane says why.
    pub elsewhere: bool,
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

/// The estimated value of each of an account's windows, from the local transcripts. Empty while
/// Token spend is off, for a provider with no eligible local spend, and for an added account whose
/// billing identity is not the local login's for the whole window.
///
/// `card` is the detailed card's asking: it leaves out a provider that states its limits in money
/// (`budget::estimates_value`) and the windows seen spent elsewhere, which only the settings pane lists.
#[tauri::command]
pub async fn estimated_value(state: State<'_, AppState>, account: String, card: Option<bool>) -> Result<Vec<WindowEstimate>, String> {
    let card = card.unwrap_or(false);
    if !state.settings().reads_token_spend {
        return Ok(Vec::new());
    }
    let Some(usage) = state.snapshot().into_iter().find(|u| u.account.id() == account) else {
        return Ok(Vec::new());
    };
    let provider = usage.account.provider;
    let primary = usage.account.is_primary();
    let antigravity = provider == pulse_core::Provider::Antigravity;
    let live = usage.state == pulse_core::model::UsageState::Live;
    if (!primary && !live) || (card && !budget::estimates_value(provider)) {
        return Ok(Vec::new());
    }
    if antigravity {
        if !primary || !live || usage.is_cached || usage.observed_at.is_none() {
            return Ok(Vec::new());
        }
    } else if !spend::supports(provider) {
        return Ok(Vec::new());
    }
    let data_dir = state.dir.clone();
    let elsewhere: Vec<bool> = usage.windows.iter().map(|w| state.store.used_elsewhere(w, &usage.account)).collect();
    tauri::async_runtime::spawn_blocking(move || {
        let now = Utc::now();
        if primary {
            let (ledger, group_pricing) = if antigravity {
                let prices = spend::ModelPrices::cached(&data_dir);
                let sources = spend::transcripts::Sources::from_env(home());
                let ledger = spend::read_card_ledger_with(provider, &sources, &data_dir, &spend::Calendar::local(), &prices, now)?;
                (ledger, Some((prices, usage.observed_at?)))
            } else {
                (spend::read_ledger(provider, &home(), now).ok()?, None)
            };
            return Some(
                usage
                    .windows
                    .iter()
                    .zip(elsewhere)
                    .filter_map(|(w, elsewhere)| {
                        // A window seen spent off this PC keeps its row, saying why there is no figure.
                        if elsewhere {
                            return (!card).then(|| WindowEstimate { window: w.id.clone(), spent: 0.0, full: 0.0, elsewhere });
                        }
                        let estimate = if let Some((prices, observed)) = &group_pricing {
                            budget::estimate_antigravity(w, &usage.windows, &ledger, prices, *observed, now)
                        } else {
                            budget::estimate(w, &ledger, usage.observed_at, now)
                        };
                        estimate.map(|e| WindowEstimate { window: w.id.clone(), spent: e.spent, full: e.full, elsewhere })
                    })
                    .collect::<Vec<_>>(),
            );
        }
        // Windows difference: an added account is estimated only when the local CLI login is the
        // same billing identity and has been the local one since the window opened.
        let (local, ledger) = spend::account::read_ledger(provider, usage.spend_identity.as_ref(), &home(), now)?;
        let values = usage
                .windows
                .iter()
                .zip(elsewhere)
                .filter_map(|(w, elsewhere)| {
                    if !local.covers_window(w, usage.observed_at.unwrap_or(now).min(now)) {
                        return None;
                    }
                    // A window seen spent off this PC keeps its row, saying why there is no figure: a
                    // value that quietly vanished would read as a bug.
                    if elsewhere {
                        return (!card).then(|| WindowEstimate { window: w.id.clone(), spent: 0.0, full: 0.0, elsewhere });
                    }
                    local.estimate(w, &ledger, usage.observed_at, now)
                        .map(|e| WindowEstimate { window: w.id.clone(), spent: e.spent, full: e.full, elsewhere })
                })
                .collect::<Vec<_>>();
        local.unchanged().then_some(values)
    })
    .await
    .map(Option::unwrap_or_default)
    .map_err(|e| e.to_string())
}

/// Opens an https page in the default browser. Anything else is refused.
#[tauri::command]
pub fn open_external(url: String) -> Result<(), String> {
    if !url.starts_with("https://") || url.contains(char::is_whitespace) {
        return Err("only https links can be opened".into());
    }
    std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", &url])
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

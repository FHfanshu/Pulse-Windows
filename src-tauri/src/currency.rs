//! Currency settings and exchange rates for USD API estimates.

use pulse_core::paths::data_dir;
use pulse_core::spend::currency::{self, CurrencyChange, CurrencyState};
use tauri::{AppHandle, Emitter, Manager};

use crate::state::AppState;

const CHANGED: &str = "display-currency-changed";

#[tauri::command]
pub async fn get_display_currency() -> Result<CurrencyState, String> {
    tauri::async_runtime::spawn_blocking(|| currency::currency_state(&data_dir()).map_err(|error| error.to_string()))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn set_display_currency(app: AppHandle, change: CurrencyChange) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        currency::save_currency(&data_dir(), change).map_err(|error| error.to_string())?;
        let _ = app.emit(CHANGED, ());
        Ok(())
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn refresh_exchange_rates(app: AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    let settings = state.settings();
    if currency::refresh_rates(&state.dir, &settings).await.map_err(|error| error.to_string())? {
        let _ = app.emit(CHANGED, ());
    }
    Ok(())
}

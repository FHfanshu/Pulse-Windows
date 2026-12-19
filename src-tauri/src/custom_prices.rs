//! Custom pricing for the Token spend settings, keyed by the raw ids in the ledgers.

use pulse_core::paths::data_dir;
use pulse_core::spend::{
    prices::{self, CustomModelPrice, CustomPriceChange, CustomPriceTable, PriceSource},
    SpendAgent,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter};

#[derive(Serialize)]
struct DefaultRate {
    price: CustomModelPrice,
    source: PriceSource,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPriceSettings {
    custom: CustomPriceTable,
    default_rate: Option<DefaultRate>,
    max_rate: f64,
}

#[tauri::command]
pub async fn get_custom_model_prices(mut raw_ids: Vec<String>, agents: Vec<SpendAgent>) -> Result<ModelPriceSettings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let dir = data_dir();
        let custom = prices::read_custom_prices(&dir).map_err(|error| error.to_string())?;
        let default_rate = if raw_ids.is_empty() {
            None
        } else {
            raw_ids.sort();
            let published = prices::read_cache(&dir, true).map(|cache| cache.prices).unwrap_or_default();
            agents.iter().filter_map(|agent| agent.price_vendor()).map(Some).chain([None])
                .flat_map(|vendor| raw_ids.iter().map(move |id| (vendor, id)))
                .filter_map(|(vendor, id)| prices::default_price(id, &published, vendor))
                .min_by_key(|(_, source)| *source == PriceSource::MakerPage)
                .map(|(price, source)| DefaultRate { price: price.into(), source })
        };
        Ok(ModelPriceSettings { custom, default_rate, max_rate: prices::MAX_MODEL_RATE })
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn save_custom_model_prices(app: AppHandle, change: CustomPriceChange) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        prices::save_custom_prices(&data_dir(), change).map_err(|error| error.to_string())?;
        crate::spend_ipc::spend_release();
        let _ = app.emit("spend-changed", ());
        Ok(())
    }).await.map_err(|error| error.to_string())?
}

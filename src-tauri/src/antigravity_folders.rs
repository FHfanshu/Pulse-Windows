//! Folder settings IPC. Spend reads stay behind the existing spend settings gate.
use std::path::PathBuf;

use pulse_core::spend::sources::antigravity_cli::folders::{self, Change};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub fn antigravity_folders_list() -> Result<Vec<PathBuf>, &'static str> {
    folders::list(&pulse_core::paths::data_dir())
}

#[tauri::command]
pub async fn antigravity_folders_add(window: WebviewWindow, title: String) -> Result<Option<Vec<PathBuf>>, &'static str> {
    let (send, receive) = tokio::sync::oneshot::channel();
    window.dialog().file().set_parent(&window).set_title(title).pick_folder(move |folder| {
        let _ = send.send(folder);
    });
    let Some(selected) = receive.await.map_err(|_| "folderStoreFailed")? else { return Ok(None) };
    let path = selected.into_path().map_err(|_| "noProfiles")?;
    apply(window.app_handle().clone(), Change::Add(path)).await.map(Some)
}

#[tauri::command]
pub async fn antigravity_folders_remove(app: AppHandle, path: PathBuf) -> Result<Vec<PathBuf>, &'static str> {
    apply(app, Change::Remove(path)).await
}

async fn apply(app: AppHandle, change: Change) -> Result<Vec<PathBuf>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let saved = folders::update(&pulse_core::paths::data_dir(), change)?;
        crate::spend_ipc::spend_release();
        let _ = app.emit("spend-changed", ());
        Ok(saved)
    })
    .await
    .map_err(|_| "folderStoreFailed")?
}

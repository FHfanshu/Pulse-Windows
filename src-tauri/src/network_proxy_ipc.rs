/// Whether the current Windows environment or Internet Settings offer a usable proxy address.
/// No reachability probe is sent.
#[tauri::command]
pub fn network_proxy_available() -> bool {
    pulse_core::service::system_proxy_available()
}

//! Schema 1 extensions, from upstream PulseExtension.swift. Only local native
//! Windows programs discovered under Pulse's own Extensions folder can be run.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, RwLock};

use base64::{engine::general_purpose::STANDARD, Engine};
use pulse_core::providers::deepseek::{advanced, balance_window, BalanceBasis, Mark};
use pulse_core::service::{FetchContext, UsageService};
use pulse_core::settings::{AppSettings, ExtraAccount};
use pulse_core::{AccountKey, Provider, ProviderUsage, Unavailability};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use pulse_core::extension_runner::local_disk;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::state::{self, AppState};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema_version: u32,
    id: String,
    name: String,
    executable: String,
    timeout_seconds: Option<i64>,
    icon: Option<serde_json::Value>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Extension {
    folder: String,
    id: String,
    name: String,
    program: String,
    error: Option<&'static str>,
    #[serde(skip)]
    path: PathBuf,
    #[serde(skip)]
    icon: Option<String>,
    #[serde(skip)]
    timeout: u64,
    #[serde(skip)]
    fingerprint: String,
}

const INVALID: &str = "pulse-extension.json isn't valid JSON, or is missing a field.";
const OUTSIDE: &str = "Its program has to be inside its own folder.";
const MISSING: &str = "Its program isn't there, or isn't executable.";

fn ordinary(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const REPARSE: u32 = 0x400;
    fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & REPARSE == 0)
}

fn inside(folder: &Path, relative: &str) -> Result<PathBuf, &'static str> {
    if relative.contains(':') || !Path::new(relative).components().all(|p| matches!(p, Component::Normal(_) | Component::CurDir)) {
        return Err(OUTSIDE);
    }
    let mut file = folder.to_owned();
    for part in Path::new(relative).components() {
        file.push(part);
        if !ordinary(&file) { return Err(MISSING); }
    }
    let file = file.canonicalize().map_err(|_| MISSING)?;
    if !file.starts_with(folder) { return Err(OUTSIDE); }
    if !file.is_file() { return Err(MISSING); }
    Ok(file)
}

fn bounded(file: &Path) -> Option<Vec<u8>> {
    const MAX: u64 = 256 * 1024;
    let mut bytes = vec![];
    fs::File::open(file).ok()?.take(MAX + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX).then_some(bytes)
}

fn png(folder: &Path, path: &str) -> Option<String> {
    let bytes = bounded(&inside(folder, path).ok()?)?;
    if bytes.get(..8)? != b"\x89PNG\r\n\x1a\n" || bytes.get(12..16)? != b"IHDR" { return None; }
    for offset in [16, 20] {
        let size = u32::from_be_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?);
        if !(1..=1024).contains(&size) { return None; }
    }
    let mut offset = 8;
    while let Some(header) = bytes.get(offset..offset + 8) {
        if &header[4..] == b"acTL" { return None; }
        offset += 12 + u32::from_be_bytes(header[..4].try_into().ok()?) as usize;
    }
    tiny_skia::Pixmap::decode_png(&bytes).ok()?;
    Some(format!("data:image/png;base64,{}", STANDARD.encode(bytes)))
}

// Keep a deny-write, deny-delete handle through execution so the reviewed file stays in place.
fn fingerprint(path: &Path) -> Result<(String, fs::File), &'static str> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new().read(true).share_mode(1).open(path).map_err(|_| MISSING)?;
    let mut digest = Sha256::new();
    digest.update(path.as_os_str().as_encoded_bytes());
    digest.update([0]);
    std::io::copy(&mut file, &mut digest).map_err(|_| MISSING)?;
    Ok((format!("{:x}", digest.finalize()), file))
}

fn program(root: &Path, name: &str) -> Result<Extension, &'static str> {
    if !ordinary(&root.join(name)) { return Err(OUTSIDE); }
    let folder = root.join(name).canonicalize().map_err(|_| MISSING)?;
    if folder.parent() != Some(root) { return Err(OUTSIDE); }
    let file = inside(&folder, "pulse-extension.json").map_err(|_| "No pulse-extension.json in this folder.")?;
    let manifest: Manifest = serde_json::from_slice(&bounded(&file).ok_or(INVALID)?).map_err(|_| INVALID)?;
    if manifest.schema_version != 1 || manifest.name.trim().is_empty() || manifest.id.len() > 64
        || !manifest.id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        || !manifest.id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c)) {
        return Err(INVALID);
    }
    let path = inside(&folder, &manifest.executable)?;
    if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")) { return Err(MISSING); }
    Ok(Extension {
        folder: name.to_owned(),
        id: format!("extension#{}", manifest.id),
        name: manifest.name.trim().chars().take(60).collect(),
        program: manifest.executable,
        error: None,
        fingerprint: fingerprint(&path)?.0,
        path,
        timeout: manifest.timeout_seconds.unwrap_or(20).clamp(1, 60) as u64,
        icon: manifest.icon.and_then(|v| png(&folder, v.as_str()?)),
    })
}

fn scan(dir: &Path) -> std::io::Result<Vec<Extension>> {
    if !local_disk(dir) || !ordinary(dir) { return Ok(vec![]); }
    let root = dir.canonicalize()?;
    if !local_disk(&root) || dir.parent().and_then(|p| p.canonicalize().ok()).as_deref() != root.parent() {
        return Ok(vec![]);
    }
    let mut names = vec![];
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && ordinary(&entry.path()) {
            if let Ok(name) = entry.file_name().into_string() { names.push(name); }
        }
    }
    names.sort();
    let mut seen = HashSet::new();
    Ok(names.into_iter().map(|name| match program(&root, &name) {
        Ok(mut item) => {
            if !seen.insert(item.id.clone()) { item.error = Some("Another extension already uses the id %@."); }
            item
        }
        Err(reason) => Extension { folder: name, id: String::new(), name: String::new(), program: String::new(),
            error: Some(reason), path: PathBuf::new(), icon: None, timeout: 0, fingerprint: String::new() },
    }).collect())
}

fn sync(settings: &mut AppSettings, items: &[Extension]) {
    let valid = items.iter().filter(|item| item.error.is_none()).collect::<Vec<_>>();
    settings.extension_approvals.retain(|id, approved| settings.enabled_accounts.contains(id)
        && valid.iter().any(|item| item.id == *id && item.fingerprint == *approved));
    settings.enabled_accounts.retain(|id| !id.starts_with("extension#") || settings.extension_approvals.contains_key(id));
    settings.extra_accounts.retain(|a| a.provider != "extension" || settings.enabled_accounts.contains(&a.id)
        || valid.iter().any(|item| item.id == a.id));
    for item in valid {
        if let Some(a) = settings.extra_accounts.iter_mut().find(|a| a.id == item.id) {
            a.name.clone_from(&item.name);
        } else {
            settings.extra_accounts.push(ExtraAccount { id: item.id.clone(), provider: "extension".into(), name: item.name.clone() });
            settings.detailed_cards.insert(item.id.clone());
            settings.enabled_accounts.remove(&item.id);
        }
    }
}

#[derive(Default)]
pub struct Extensions {
    entries: RwLock<Vec<Extension>>,
    peaks: Mutex<BTreeMap<String, Mark>>,
    active: Mutex<BTreeMap<String, (String, watch::Sender<()>)>>,
}

impl Extensions {
    pub fn load(dir: &Path, settings: &mut AppSettings) -> Self {
        let items = scan(&dir.join("Extensions")).unwrap_or_default();
        sync(settings, &items);
        let peaks = fs::read(dir.join("extension-balances.json")).ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        let catalog = Self { entries: RwLock::new(items), peaks: Mutex::new(peaks), ..Self::default() };
        catalog.apply(settings);
        catalog
    }

    pub fn authorize(&self, previous: &AppSettings, next: &mut AppSettings, consent: Option<&str>) -> Result<(), String> {
        next.extension_approvals.clone_from(&previous.extension_approvals);
        next.extension_approvals.retain(|id, _| next.enabled_accounts.contains(id));
        for id in next.enabled_accounts.difference(&previous.enabled_accounts).filter(|id| id.starts_with("extension#")) {
            if consent != Some(id.as_str()) { return Err("extensionConsentRequired".into()); }
            let item = self.entry(id).ok_or("extensionMissing")?;
            if !next.extra_accounts.iter().any(|a| a.id == *id && a.provider == "extension") {
                return Err("extensionMissing".into());
            }
            next.extension_approvals.insert(id.clone(), item.fingerprint);
        }
        Ok(())
    }

    pub fn apply(&self, settings: &AppSettings) {
        let mut active = self.active.lock().unwrap();
        active.retain(|id, (hash, _)| settings.enabled_accounts.contains(id) && settings.extension_approvals.get(id) == Some(hash));
        for (id, hash) in &settings.extension_approvals {
            if settings.enabled_accounts.contains(id) {
                active.entry(id.clone()).or_insert_with(|| (hash.clone(), watch::channel(()).0));
            }
        }
    }

    fn entry(&self, id: &str) -> Option<Extension> {
        self.entries.read().unwrap().iter().find(|e| e.id == id && e.error.is_none()).cloned()
    }
}

#[async_trait::async_trait]
impl UsageService for Extensions {
    fn provider(&self) -> Provider { Provider::Extension }

    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage {
        let id = account.id();
        let result = async {
            if account.is_primary() || !ctx.settings.enabled_accounts.contains(&id) || !ctx.settings.has_account(account) {
                return Err(Unavailability::ExtensionMissing);
            }
            let item = self.entry(&id).ok_or(Unavailability::ExtensionMissing)?;
            let dir = pulse_core::paths::data_dir();
            let mut revoked = self.active.lock().unwrap().get(&id)
                .filter(|(hash, _)| *hash == item.fingerprint && ctx.settings.extension_approvals.get(&id) == Some(hash))
                .map(|(_, tx)| tx.subscribe()).ok_or(Unavailability::ExtensionMissing)?;
            if !ordinary(&dir.join("Extensions")) { return Err(Unavailability::ExtensionMissing); }
            let root = dir.join("Extensions").canonicalize().map_err(|_| Unavailability::ExtensionMissing)?;
            if !ordinary(&root.join(&item.folder)) { return Err(Unavailability::ExtensionMissing); }
            let folder = root.join(&item.folder).canonicalize().map_err(|_| Unavailability::ExtensionMissing)?;
            if folder.parent() != Some(&root) || inside(&folder, &item.program).ok().as_ref() != Some(&item.path) {
                return Err(Unavailability::ExtensionMissing);
            }
            let program = item.path.clone();
            let (actual, _locked) = tokio::task::spawn_blocking(move || fingerprint(&program)).await
                .ok().and_then(Result::ok).ok_or(Unavailability::ExtensionMissing)?;
            if actual != item.fingerprint { return Err(Unavailability::ExtensionMissing); }
            let bytes = tokio::select! {
                biased;
                _ = revoked.changed() => return Err(Unavailability::ExtensionMissing),
                result = pulse_core::extension_runner::run(&item.path, &folder, &account.slot, item.timeout, &ctx.settings.network_proxy) => result?,
            };
            let mut reading = pulse_core::extension_report::parse(&bytes, account, ctx.now)?;
            if let Some(balance) = reading.credit_remaining.as_ref().filter(|_| reading.windows.is_empty()) {
                let basis = BalanceBasis::from_setting(ctx.settings.balance_bases.get(&id).map(String::as_str));
                let mut peaks = self.peaks.lock().unwrap();
                let key = format!("{id}|{}", balance.currency);
                let old = peaks.get(&key).copied();
                let mark = advanced(old, balance.amount, ctx.now);
                if Some(mark) != old {
                    peaks.insert(key, mark);
                    let file = dir.join("extension-balances.json");
                    let tmp = file.with_extension("tmp");
                    if let Ok(json) = serde_json::to_vec(&*peaks) {
                        if fs::write(&tmp, json).is_ok() { let _ = fs::rename(tmp, file); }
                    }
                }
                let budget = ctx.settings.balance_budgets.get(&id).copied();
                reading.windows.extend(balance_window(balance.amount, basis, budget, mark.peak, false));
            }
            Ok(reading)
        }.await;
        result.unwrap_or_else(|reason| ProviderUsage::unavailable(account.clone(), reason))
    }
}

#[tauri::command]
pub fn extension_icon(state: State<AppState>, id: String) -> Option<String> {
    state.extensions.entry(&id)?.icon
}

#[tauri::command]
pub fn open_extensions_folder(state: State<AppState>) -> Result<(), String> {
    let dir = state.dir.join("Extensions");
    if !local_disk(&dir) { return Err(OUTSIDE.into()); }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if !ordinary(&dir) { return Err(OUTSIDE.into()); }
    let windows = std::env::var_os("SystemRoot").ok_or("Windows folder unavailable")?;
    std::process::Command::new(Path::new(&windows).join("explorer.exe")).arg(dir).spawn()
        .map(|_| ()).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn scan_extensions(app: AppHandle) -> Result<Vec<Extension>, &'static str> {
    let state = app.state::<AppState>();
    let dir = state.dir.join("Extensions");
    let items = tauri::async_runtime::spawn_blocking(move || scan(&dir)).await
        .map_err(|_| "scanFailed")?.map_err(|_| "scanFailed")?;
    let mut catalog = state.extensions.entries.write().unwrap();
    let previous = state.settings();
    let mut settings = (*previous).clone();
    sync(&mut settings, &items);
    if settings != *previous {
        state.try_save_settings(&previous, settings)?;
        let _ = app.emit("settings-changed", &*state.settings());
    }
    let changed: Vec<_> = catalog.iter().filter(|e| e.error.is_none()
        && !items.iter().any(|next| next.error.is_none() && next.id == e.id && next.fingerprint == e.fingerprint))
        .map(|e| e.id.clone()).collect();
    *catalog = items.clone();
    drop(catalog);
    for id in changed { state::forget_account(&app, &id); }
    let _ = app.emit("extensions-changed", ());
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_never_runs_a_program_and_rejects_outside_paths_and_duplicates() {
        let root = std::env::temp_dir().join(format!("pulse-ext-test-{}-{}", std::process::id(), chrono::Utc::now().timestamp_micros()));
        fs::create_dir(&root).unwrap();
        let icon = tiny_skia::Pixmap::new(2, 2).unwrap().encode_png().unwrap();
        for (name, program) in [("a","local.exe"), ("b","local.exe"), ("c","../a/local.exe"), ("d","local.cmd")] {
            let dir = root.join(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("pulse-extension.json"), serde_json::to_vec(&serde_json::json!({
                "schemaVersion":1, "id":"sample", "name":"Example", "executable":program, "timeoutSeconds":70, "icon":"logo.png"
            })).unwrap()).unwrap();
            fs::write(dir.join("local.exe"), b"test fixture").unwrap();
            fs::write(dir.join("logo.png"), &icon).unwrap();
        }
        let items = scan(&root).unwrap();
        assert_eq!(items[0].timeout, 60);
        assert!(items[0].icon.as_deref().unwrap().starts_with("data:image/png;base64,"));
        assert!(items[1].error.is_some());
        assert_eq!(items[2].error, Some(OUTSIDE));
        assert_eq!(items[3].error, Some(MISSING));
        let mut settings = AppSettings::default();
        sync(&mut settings, &items);
        assert!(settings.enabled_accounts.is_empty());
        assert_eq!(settings.extra_accounts.len(), 1);
        assert!(settings.detailed_cards.contains("extension#sample"));
        let catalog = Extensions { entries: RwLock::new(items.clone()), ..Extensions::default() };
        let previous = settings.clone();
        settings.enabled_accounts.insert("extension#sample".to_string());
        assert!(catalog.authorize(&previous, &mut settings, None).is_err());
        catalog.authorize(&previous, &mut settings, Some("extension#sample")).unwrap();
        catalog.apply(&settings);
        let receiver = catalog.active.lock().unwrap()["extension#sample"].1.subscribe();
        sync(&mut settings, &items);
        assert!(settings.enabled_accounts.contains("extension#sample"));
        fs::write(root.join("a/local.exe"), b"different binary").unwrap();
        sync(&mut settings, &scan(&root).unwrap());
        catalog.apply(&settings);
        assert!(settings.enabled_accounts.is_empty() && settings.extension_approvals.is_empty());
        assert!(receiver.has_changed().is_err());
        assert!(png(&root.canonicalize().unwrap(), "a/local.exe").is_none());
        assert!(inside(&root.canonicalize().unwrap(), "C:/Windows/system32/cmd.exe").is_err());
        fs::remove_dir_all(root).unwrap();
    }
}

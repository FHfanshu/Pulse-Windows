// Ported from upstream Sources/Pulse/Usage/Readers/AntigravityFolders.swift.
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::spend::archive::write_durably;
use crate::spend::transcripts::Sources;

const FILE_NAME: &str = "antigravity-folders.json";
const STORE_FAILED: &str = "folderStoreFailed";
static EDIT: Mutex<()> = Mutex::new(());

pub enum Change {
    Add(PathBuf),
    Remove(PathBuf),
}

/// Read the saved folders even if their disks are currently offline.
pub fn list(data_dir: &Path) -> Result<Vec<PathBuf>, &'static str> {
    match fs::read(data_dir.join(FILE_NAME)) {
        Ok(bytes) => serde_json::from_slice::<Vec<PathBuf>>(&bytes)
            .map(|mut folders| {
                folders.retain(|path| path.is_absolute());
                folders
            })
            .map_err(|_| STORE_FAILED),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(_) => Err(STORE_FAILED),
    }
}

/// Change Pulse's list. Only directory metadata is probed during an add.
pub fn update(data_dir: &Path, change: Change) -> Result<Vec<PathBuf>, &'static str> {
    let _edit = EDIT.lock().map_err(|_| STORE_FAILED)?;
    let mut folders = list(data_dir)?;
    match change {
        Change::Add(selected) => {
            if !selected.is_absolute() || !selected.is_dir() {
                return Err("noProfiles");
            }
            // Keep metadata next to a selected conversations directory, even when it is a junction.
            let selected = if named(&selected, "conversations") {
                selected.parent().ok_or("noProfiles")?
            } else {
                &selected
            };
            let mut folder = selected.canonicalize().map_err(|_| "noProfiles")?;
            if named(&folder, "conversations") {
                folder.pop();
            }
            if folders.iter().any(|saved| saved == &folder || saved.canonicalize().is_ok_and(|path| path == folder)) {
                return Err("duplicateFolder");
            }
            if profiles(&folder).is_empty() {
                return Err("noProfiles");
            }
            folders.push(folder);
        }
        Change::Remove(path) => folders.retain(|folder| folder != &path),
    }
    let bytes = serde_json::to_vec(&folders).map_err(|_| STORE_FAILED)?;
    write_durably(&data_dir.join(FILE_NAME), &bytes).then_some(folders).ok_or(STORE_FAILED)
}

fn named(path: &Path, name: &str) -> bool {
    path.file_name().and_then(|part| part.to_str()).is_some_and(|part| part.eq_ignore_ascii_case(name))
}

fn children(folder: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(folder).into_iter().flatten().filter_map(Result::ok)
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path())
}

fn has_conversations(profile: &Path) -> bool {
    profile.join("conversations").is_dir()
}

fn profiles(folder: &Path) -> Vec<PathBuf> {
    if has_conversations(folder) {
        return vec![folder.to_owned()];
    }
    children(folder)
        .filter_map(|slot| {
            if has_conversations(&slot) {
                return Some(slot);
            }
            if named(folder, "acpx") {
                let profile = slot.join("antigravity-home").join("antigravity-acp");
                return has_conversations(&profile).then_some(profile);
            }
            None
        })
        .collect()
}

fn data_directory(app_data: &Path) -> PathBuf {
    let current = crate::paths::data_dir();
    app_data.join(current.file_name().expect("Pulse data directory has a name"))
}

/// Probe the hosts' known layouts on each CLI scan so new slots are discovered.
pub(super) fn discover(sources: &Sources, root: &Path) -> Vec<PathBuf> {
    let home = &sources.home;
    let app_data = sources.app_data();
    let configured = |key| {
        let value = sources.var(key)?;
        let path = value.to_str()?.trim();
        if let Some(relative) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
            return Some(home.join(relative));
        }
        let path = PathBuf::from(path);
        path.is_absolute().then_some(path)
    };

    let gemini = configured("GEMINI_HOME").unwrap_or_else(|| home.join(".gemini"));
    let mut found = vec![root.join("antigravity-acp"), gemini.join("antigravity-acp")];

    let claw_home = configured("OPENCLAW_HOME").unwrap_or_else(|| home.clone());
    let profile = sources.var("OPENCLAW_PROFILE");
    let profile = profile.as_deref().and_then(Path::to_str).unwrap_or_default().trim();
    let named_profile = !profile.eq_ignore_ascii_case("default")
        && profile.len() <= 64
        && profile.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && profile.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let claw = configured("OPENCLAW_STATE_DIR").unwrap_or_else(|| {
        claw_home.join(if named_profile { format!(".openclaw-{profile}") } else { ".openclaw".into() })
    });
    found.push(claw.join("acpx").join("agy-contained").join("gemini").join("antigravity-cli"));

    let trilium = configured("TRILIUM_DATA_DIR").map_or_else(
        || vec![home.join("trilium-data"), app_data.join("trilium-data")],
        |dir| vec![dir],
    );
    found.extend(trilium.into_iter().map(|dir| dir.join("antigravity-agent").join("home").join("antigravity-acp")));

    let t3 = configured("T3CODE_HOME").unwrap_or_else(|| home.join(".t3"));
    for state in ["userdata", "dev"] {
        // T3 Code uses a 64-character hex key for each provider instance.
        let parent = t3.join(state).join("providers").join("antigravity");
        found.extend(children(&parent).filter(|path| {
            path.file_name().and_then(|name| name.to_str())
                .is_some_and(|key| key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit()))
        }).map(|path| path.join("antigravity-acp")));
    }
    found.retain(|profile| has_conversations(profile));

    // Import links are shared by dev and release. The saved lists follow Pulse's data directory.
    let imports = app_data.join("Pulse").join("UsageImports").join("antigravity-cli");
    let mut parents = vec![app_data.join("orca").join("agy-sessions")];
    if let Some(runner) = configured("PAPERCLIP_RUNNER_HARNESS_STATE_DIR") {
        parents.push(runner.join("acpx"));
    }
    parents.extend(children(&imports));
    parents.extend(list(&data_directory(&app_data)).unwrap_or_default());
    let mut visited = std::collections::HashSet::new();
    for parent in parents.into_iter().filter_map(|path| path.canonicalize().ok()) {
        if visited.insert(parent.clone()) {
            found.extend(profiles(&parent));
        }
    }
    let mut found: Vec<_> = found.into_iter().filter_map(|profile| profile.canonicalize().ok()).collect();
    found.sort();
    found.dedup();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(home: &Path, path: &str) -> PathBuf {
        let path = home.join(path);
        fs::create_dir_all(path.join("conversations")).unwrap();
        path
    }

    #[test]
    fn antigravity_acp_probes_only_the_hosts_known_profiles() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let gemini = home.join("Gemini CLI");
        let t3 = format!("T3/dev/providers/antigravity/{}/antigravity-acp", "b".repeat(64));
        let claw = "acpx/agy-contained/gemini/antigravity-cli";
        let trilium = "antigravity-agent/home/antigravity-acp";
        let app_data = home.join("Roaming");
        let expected = [
            profile(home, "Gemini CLI/antigravity-acp"),
            profile(home, "Gemini ACP/antigravity-acp"),
            profile(home, &t3),
            profile(home, &format!(".openclaw-dev/{claw}")),
            profile(home, &format!("Notes/{trilium}")),
            profile(home, "Roaming/orca/agy-sessions/one"),
            profile(home, "Runner/acpx/chat/antigravity-home/antigravity-acp"),
            profile(home, "Roaming/Pulse/UsageImports/antigravity-cli/imported"),
        ];
        for ignored in [
            "T3/dev/providers/antigravity/invalid/antigravity-acp",
            ".gemini/antigravity-acp",
            &format!(".openclaw/{claw}"),
            &format!("Roaming/trilium-data/{trilium}"),
            "Roaming/orca/agy-sessions/one/too-deep",
            "Roaming/orca/agy-sessions/.hidden",
            "Runner/acpx/chat-2/unrelated/antigravity-acp",
        ] {
            profile(home, ignored);
        }
        let sources = Sources::new(home)
            .with_var("APPDATA", &app_data)
            .with_var("GEMINI_HOME", home.join("Gemini ACP"))
            .with_var("T3CODE_HOME", "~/T3")
            .with_var("OPENCLAW_PROFILE", "dev")
            .with_var("TRILIUM_DATA_DIR", "~/Notes")
            .with_var("PAPERCLIP_RUNNER_HARNESS_STATE_DIR", home.join("Runner"));
        let mut expected = expected.map(|path| path.canonicalize().unwrap());
        expected.sort();
        assert_eq!(discover(&sources, &gemini), expected);

        let default_claw = home.join(format!(".openclaw/{claw}")).canonicalize().unwrap();
        let explicit_claw = profile(home, &format!("State/{claw}")).canonicalize().unwrap();
        let invalid = sources.with_var("OPENCLAW_PROFILE", "../escape");
        assert!(discover(&invalid, &gemini).contains(&default_claw));
        let overridden = invalid.with_var("OPENCLAW_STATE_DIR", home.join("State"));
        let found = discover(&overridden, &gemini);
        assert!(found.contains(&explicit_claw));
        assert!(!found.contains(&default_claw));
    }

    #[test]
    fn antigravity_folder_edits_validate_persist_and_leave_session_files_alone() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let sources = Sources::new(home);
        let data = data_directory(&sources.app_data());
        let custom = profile(home, "Custom profile");
        let first = update(&data, Change::Add(custom.join("conversations"))).unwrap();
        assert_eq!(first, [custom.canonicalize().unwrap()]);
        assert_eq!(update(&data, Change::Add(custom.join("."))), Err("duplicateFolder"));
        assert_eq!(update(&data, Change::Add(home.join("missing"))), Err("noProfiles"));

        profile(home, "Runner/acpx/one/antigravity-home/antigravity-acp");
        let acpx = home.join("Runner/acpx");
        let saved = update(&data, Change::Add(acpx)).unwrap();
        assert_eq!(saved, list(&data).unwrap());
        assert_eq!(saved.len(), 2);
        let configured = sources.with_var("PAPERCLIP_RUNNER_HARNESS_STATE_DIR", home.join("Runner"));
        assert_eq!(discover(&configured, &home.join(".gemini")).len(), 2);

        let database = custom.join("conversations/test.db");
        fs::write(&database, b"fixture").unwrap();
        assert_eq!(update(&data, Change::Remove(first[0].clone())).unwrap(), [saved[1].clone()]);
        assert_eq!(fs::read(database).unwrap(), b"fixture");
        assert_eq!(discover(&configured, &home.join(".gemini")).len(), 1);

        fs::write(data.join(FILE_NAME), b"broken").unwrap();
        assert_eq!(update(&data, Change::Add(custom)), Err(STORE_FAILED));
        assert_eq!(fs::read(data.join(FILE_NAME)).unwrap(), b"broken");
    }
}

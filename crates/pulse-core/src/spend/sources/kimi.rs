// Ported from upstream Sources/Pulse/Usage/KimiCLIStore.swift.
//! Kimi CLI and Kimi Code both write `wire.jsonl`.
//!
//! ```json
//! { "timestamp": 1789372800,
//!   "message": { "payload": { "token_usage": {
//!     "input_other": 4340, "output": 38,
//!     "input_cache_read": 9216, "input_cache_creation": 0 } } } }
//! ```
//!
//! **`input_other` is fresh input**, as the name says: the cache figures are counted beside it
//! rather than inside it, which is the same arrangement Claude Code uses and the opposite of
//! Codex's.
//!
//! Legacy rows leave the model unnamed. Kimi Code records the same request in three places;
//! only `usage.record` names its model. Native and migrated legacy copies share a second and
//! four counts. A copy in the native log takes precedence, including its model and session.
//!
//! Where it lives on Windows: `KIMI_SHARE_DIR` when set, else `%USERPROFILE%\.kimi`, then
//! `sessions\**\wire.jsonl`. Kimi Code (`KIMI_CODE_HOME`, else `%USERPROFILE%\.kimi-code`) is
//! grouped by session over its main and subagent logs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{int, push_unique, SpendSource};
use crate::provider::Provider;
use crate::spend::editorlog::model_id;
use crate::spend::logio;
use crate::spend::record::AgentUsageRecord;
use crate::spend::tally::TokenTally;
use crate::spend::titles::title_from;
use crate::spend::transcripts::Sources;

/// The placeholder model: no price list can match it.
const MODEL: &str = "kimi (unnamed)";

pub struct KimiCli;

impl SpendSource for KimiCli {
    fn raw(&self) -> &'static str {
        "kimiCLI"
    }
    fn source_id(&self) -> &'static str {
        "kimi"
    }
    fn display_name(&self) -> &'static str {
        "Kimi CLI"
    }
    fn card_provider(&self) -> Option<Provider> {
        Some(Provider::KimiCode)
    }
    fn icon(&self) -> Option<&'static str> {
        Some("kimi")
    }
    fn env_vars(&self) -> &'static [&'static str] {
        &["KIMI_SHARE_DIR", "KIMI_CODE_HOME"]
    }
    fn has_captured_validation(&self) -> bool {
        true
    }
    fn inputs(&self, sources: &Sources) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        // WINDOWS-PATH: unverified (`KIMI_SHARE_DIR` is the CLI's own override; the default is
        // the macOS layout carried over)
        push_unique(&mut roots, sources.var("KIMI_SHARE_DIR").unwrap_or_else(|| sources.home.join(".kimi")).join("sessions"));
        // WINDOWS-PATH: unverified
        let code = sources.var("KIMI_CODE_HOME").filter(|dir| !dir.to_string_lossy().trim().is_empty());
        push_unique(&mut roots, code.unwrap_or_else(|| sources.home.join(".kimi-code")).join("sessions"));
        roots
    }
    fn records(&self, roots: &[PathBuf]) -> Vec<AgentUsageRecord> {
        let mut requests = Vec::new();
        let mut native = HashMap::new();
        for file in logio::files(roots, &[], &["wire.jsonl"], &[]) {
            for request in logio::json_lines(&file).filter_map(|row| Request::read(&row, &file)) {
                if !request.legacy {
                    *native.entry(request.identity()).or_insert(0usize) += 1;
                }
                requests.push(request);
            }
        }
        let mut sessions = HashMap::new();
        let mut workspaces = HashMap::new();
        requests.into_iter().filter_map(|request| {
            if request.legacy {
                if let Some(copies) = native.get_mut(&request.identity()).filter(|n| **n > 0) {
                    *copies -= 1;
                    return None;
                }
            }
            let metadata = sessions.entry((request.session, request.legacy)).or_insert_with_key(|(session, legacy)| {
                session_metadata(session, *legacy, &mut workspaces)
            });
            let mut record = request.record.session(&metadata.id);
            record.session_name = metadata.name.clone();
            record.title = metadata.title.clone();
            record.project = metadata.project.clone();
            Some(record)
        }).collect()
    }
}

struct Request {
    record: AgentUsageRecord,
    session: PathBuf,
    legacy: bool,
}

impl Request {
    fn read(row: &Value, file: &Path) -> Option<Self> {
        let parent = file.parent()?;
        let legacy = row["type"].as_str() != Some("usage.record");
        let (usage, timestamp, model, fields, session) = if legacy {
            (
                &row["message"]["payload"]["token_usage"], &row["timestamp"], None,
                ["input_other", "input_cache_creation", "input_cache_read"], parent,
            )
        } else {
            let session = parent.parent().filter(|path| path.ends_with("agents")).and_then(Path::parent).unwrap_or(parent);
            (
                &row["usage"], &row["time"], model_id(logio::text(row.get("model"))),
                ["inputOther", "inputCacheCreation", "inputCacheRead"], session,
            )
        };
        let usage = usage.as_object()?;
        let [input, cache_write, cache_read] = fields.map(|field| int(usage.get(field)));
        let output = int(usage.get("output"));
        let counts = [input, cache_write, cache_read, output];
        if counts.iter().any(|&count| count < 0) || counts.into_iter().try_fold(0i64, i64::checked_add)? == 0 {
            return None;
        }
        let raw = timestamp.as_f64().filter(|&value| value > 0.0)?;
        let at = logio::timestamp(Some(timestamp), raw > 10_000_000_000.0)?;
        let record = AgentUsageRecord::new(at, model.as_deref().unwrap_or(MODEL), TokenTally::new(input, cache_write, cache_read, output));
        Some(Self { record, session: session.to_path_buf(), legacy })
    }

    fn identity(&self) -> (i64, i64, i64, i64, i64) {
        let tally = &self.record.tally;
        (self.record.timestamp.timestamp(), tally.input, tally.cache_write, tally.cache_read, tally.output)
    }
}

struct SessionMetadata {
    id: String,
    name: Option<String>,
    title: Option<String>,
    project: Option<String>,
}

fn session_metadata(session: &Path, legacy: bool, workspaces: &mut HashMap<PathBuf, Option<Value>>) -> SessionMetadata {
    let state = logio::json(&session.join("state.json")).unwrap_or(Value::Null);
    let title_key = if legacy { "custom_title" } else { "title" };
    let title = state[title_key].as_str().and_then(title_from);
    let project = if legacy { None } else { logio::text(state.get("cwd")).or_else(|| workspace(session, workspaces)) };
    let id = if legacy { session.join("wire.jsonl").to_string_lossy().into_owned() } else { session.to_string_lossy().into_owned() };
    SessionMetadata { id, name: session.file_name().map(|name| name.to_string_lossy().into_owned()), title, project }
}

fn workspace(session: &Path, workspaces: &mut HashMap<PathBuf, Option<Value>>) -> Option<String> {
    let bucket = session.parent()?;
    let home = bucket.parent().filter(|path| path.ends_with("sessions"))?.parent()?;
    let index = workspaces.entry(home.to_path_buf()).or_insert_with(|| logio::json(&home.join("workspaces.json"))).as_ref()?;
    let bucket = bucket.file_name()?.to_str()?;
    logio::text(index["workspaces"][bucket].get("root"))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use chrono::{Duration, Utc};
    use serde_json::json;

    use super::*;
    use crate::spend::calendar::Calendar;
    use crate::spend::prices::{ModelPrice, PriceTable};
    use crate::spend::sources::{read_agent, SpendAgent};
    use crate::spend::summary::SpendSummary;

    fn session_folder(home: &std::path::Path) -> PathBuf {
        let folder = home.join(".kimi").join("sessions").join("hash").join("session");
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn priced() -> PriceTable {
        HashMap::from([("priced".to_string(), ModelPrice::new(1.0, 10.0, Some(0.1), Some(1.0), Some("Priced")))])
    }

    #[test]
    fn input_other_is_fresh_input_counted_beside_the_cache() {
        let home = tempfile::tempdir().unwrap();
        let folder = session_folder(home.path());
        let line = json!({"timestamp":1_789_372_800,"message":{"payload":{"model":"priced","token_usage":{
            "input_other":100,"output":15,"input_cache_read":300,"input_cache_creation":20}}}});
        std::fs::write(folder.join("wire.jsonl"), line.to_string()).unwrap();
        let cache = tempfile::tempdir().unwrap();
        let ledger = read_agent(SpendAgent::KimiCli, &Sources::new(home.path()), cache.path(), &Calendar::utc(2), &priced());
        let day = ledger.days.iter().find(|d| d.tokens > 0).unwrap();
        assert_eq!(day.tally, TokenTally::new(100, 20, 300, 15));
    }

    #[test]
    fn an_unnamed_model_is_counted_not_costed_and_the_state_file_names_the_session() {
        let home = tempfile::tempdir().unwrap();
        let folder = session_folder(home.path());
        let calendar = Calendar::local();
        let now = Utc::now();
        let today = (calendar.start_of_day(now) + Duration::hours(12)).timestamp();
        let yesterday = (calendar.add_days(calendar.start_of_day(now), -1) + Duration::hours(12)).timestamp();
        let turn = |at: i64, input: i64| json!({"timestamp":at,"message":{"payload":{"token_usage":{"input_other":input,"output":0,"input_cache_read":0,"input_cache_creation":0}}}});
        // A millisecond timestamp is told from seconds, and a line with none, or none counted, is skipped.
        let lines = [
            turn(today, 100),
            turn(yesterday * 1000, 900),
            json!({"message":{"payload":{"token_usage":{"input_other":5}}}}),
            json!({"timestamp":today,"message":{"payload":{"token_usage":{"input_other":0,"output":0}}}}),
            json!({"timestamp":today,"message":{"payload":{}}}),
        ];
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        std::fs::write(folder.join("wire.jsonl"), text.join("\n")).unwrap();
        std::fs::write(folder.join("state.json"), json!({"custom_title":"Fix the ring"}).to_string()).unwrap();

        let cache = tempfile::tempdir().unwrap();
        let ledger = read_agent(SpendAgent::KimiCli, &Sources::new(home.path()), cache.path(), &calendar, &priced());
        let session = &ledger.sessions[0];
        assert_eq!(session.slots.len(), 2);
        assert_eq!(session.title.as_deref(), Some("Fix the ring"));
        assert_eq!(session.name, "session");
        // Kimi names no model, so nothing is priceable and the cost is exactly zero.
        assert_eq!(session.cost, 0.0);
        assert_eq!(session.unpriced_tokens, 1_000);
        assert_eq!(session.estimated_cost(), None);
        assert_eq!(ledger.days.iter().map(|d| d.tokens).sum::<i64>(), session.tokens);

        let summary = SpendSummary::of(&HashMap::from([(SpendAgent::KimiCli, ledger)]), Some(1), now, &calendar);
        assert_eq!(summary.tokens, 100);
        // No working directory is stated, so it is in the total and not on the project list.
        assert!(summary.projects.is_empty());
        assert_eq!(summary.sessions[0].session.unpriced_tokens, 100);
        assert_eq!(summary.sessions[0].session.estimated_cost(), None);
    }

    #[test]
    fn the_share_directory_override_moves_the_store_and_a_store_that_is_not_there_is_absent() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let sources = Sources::new(home.path()).with_var("KIMI_SHARE_DIR", elsewhere.path());
        assert_eq!(SpendAgent::KimiCli.inputs(&sources)[0], elsewhere.path().join("sessions"));
        let cache = tempfile::tempdir().unwrap();
        assert!(read_agent(SpendAgent::KimiCli, &Sources::new(home.path()), cache.path(), &Calendar::utc(2), &PriceTable::new()).days.is_empty());
    }

    #[test]
    fn native_kimi_groups_agents_and_replaces_only_the_matching_legacy_copy() {
        let home = tempfile::tempdir().unwrap();
        let code = home.path().join("custom-kimi");
        let session = code.join("sessions/wd_pulse_123/session_0001");
        let main = session.join("agents/main");
        let child = session.join("agents/agent-1");
        std::fs::create_dir_all(&main).unwrap();
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(main.join("wire.jsonl"), include_str!("../../../tests/fixtures/kimi-code-wire.jsonl")).unwrap();
        let child_request = json!({"type":"usage.record","time":1789372860000i64,"model":"kimi-code/kimi-for-coding",
            "usage":{"inputOther":200,"output":15,"inputCacheRead":300,"inputCacheCreation":20}});
        std::fs::write(child.join("wire.jsonl"), child_request.to_string()).unwrap();
        std::fs::write(session.join("state.json"), r#"{"title":"Fix the ring"}"#).unwrap();
        std::fs::write(code.join("workspaces.json"), r#"{"workspaces":{"wd_pulse_123":{"root":"C:/work/Pulse"}}}"#).unwrap();
        std::fs::write(session_folder(home.path()).join("wire.jsonl"),
            include_str!("../../../tests/fixtures/kimi-legacy-migration-wire.jsonl")).unwrap();

        let sources = Sources::new(home.path()).with_var("KIMI_CODE_HOME", &code);
        let cache = tempfile::tempdir().unwrap();
        let ledger = read_agent(SpendAgent::KimiCli, &sources, cache.path(), &Calendar::utc(2), &priced());
        assert_eq!(ledger.sessions.len(), 2);
        let native = ledger.sessions.iter().find(|session| session.name == "session_0001").unwrap();
        assert_eq!(native.tokens, 970);
        assert_eq!(native.title.as_deref(), Some("Fix the ring"));
        assert_eq!(native.project.as_ref().unwrap().name, "Pulse");
        assert_eq!(native.unpriced_tokens, 535);
        assert!(native.cost > 0.0);
        let legacy = ledger.sessions.iter().find(|session| session.name == "session").unwrap();
        assert_eq!(legacy.tokens, 443);
        assert!(legacy.project.is_none());
        assert_eq!(ledger.all_time().tokens, 1413);
    }
}

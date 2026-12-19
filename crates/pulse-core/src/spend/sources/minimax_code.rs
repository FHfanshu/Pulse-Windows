//! MiniMax Code's native session messages, with the existing headless capture as a fallback.

use std::path::{Path, PathBuf};

use super::{push_unique, SpendSource};
use crate::provider::Provider;
use crate::spend::ledger::Origin;
use crate::spend::logio;
use crate::spend::record::AgentUsageRecord;
use crate::spend::transcripts::Sources;
use serde_json::Value;

#[path = "mcode.rs"]
mod captured;

pub struct Mcode;

impl SpendSource for Mcode {
    fn raw(&self) -> &'static str {
        captured::Mcode.raw()
    }
    fn source_id(&self) -> &'static str {
        captured::Mcode.source_id()
    }
    fn display_name(&self) -> &'static str {
        captured::Mcode.display_name()
    }
    fn icon(&self) -> Option<&'static str> {
        captured::Mcode.icon()
    }
    fn card_provider(&self) -> Option<Provider> {
        Some(Provider::Minimax)
    }
    fn price_vendor(&self) -> Option<&'static str> {
        Some("minimax")
    }
    fn env_vars(&self) -> &'static [&'static str] {
        captured::Mcode.env_vars()
    }
    fn inputs(&self, sources: &Sources) -> Vec<PathBuf> {
        // WINDOWS-PATH: unverified (%USERPROFILE%\.minimax\v2\sessions).
        let mut roots = vec![sources.home.join(".minimax/v2/sessions")];
        roots.extend(captured::Mcode.inputs(sources));
        roots
    }
    fn records(&self, roots: &[PathBuf]) -> Vec<AgentUsageRecord> {
        read_with_origin(roots).0
    }
    fn requires_usage_export(&self) -> bool {
        captured::Mcode.requires_usage_export()
    }
}

/// Chooses the records and their origin together, leaving captures unread when the native log has usage.
pub fn read_with_origin(roots: &[PathBuf]) -> (Vec<AgentUsageRecord>, Origin) {
    let (native, imports): (Vec<_>, Vec<_>) = roots.iter().cloned().partition(|root| root.ends_with(".minimax/v2/sessions"));
    let records: Vec<_> = logio::files(&native, &[], &["messages.jsonl"], &[]).iter().flat_map(|file| {
        let session = file.parent().and_then(Path::file_name).and_then(|name| name.to_str());
        logio::json_lines(file).filter_map(move |row| native_record(&row, session))
    }).collect();
    if records.is_empty() {
        (captured::Mcode.records(&imports), Origin::ImportedRecords)
    } else {
        (records, Origin::LocalTranscripts)
    }
}

fn native_record(row: &Value, session: Option<&str>) -> Option<AgentUsageRecord> {
    let message = row.get("message")?;
    if message["role"].as_str()? != "assistant" {
        return None;
    }
    let usage = message.get("usage").filter(|item| item.is_object())?;
    let counted = ["input", "output", "cacheRead", "cacheWrite"].into_iter()
        .map(|key| logio::count(usage.get(key)).unwrap_or(0)).try_fold(0i64, i64::checked_add)?;
    if counted == 0 && logio::count(usage.get("totalTokens")).unwrap_or(0) == 0 {
        return None;
    }
    let (tally, unclassified) = super::pi::usage(usage);
    let model = logio::text(message.get("model"))?;
    let at = logio::timestamp(message.get("timestamp"), true).or_else(|| logio::timestamp(row.get("timestamp"), true))?;
    let mut record = AgentUsageRecord::new(at, &model, tally).unclassified(unclassified);
    record.session_id = session.map(str::to_owned);
    record.deduplication_id = logio::text(row.get("message_id")).map(|id| format!("mcode:message:{id}"));
    Some(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spend::calendar::Calendar;
    use crate::spend::prices::PriceTable;
    use crate::spend::sources::{read_agent, SpendAgent};
    use crate::spend::tally::TokenTally;

    const NATIVE: &str = include_str!("../../../tests/fixtures/minimax-code-messages.jsonl");
    const CAPTURE: &str = include_str!("../../../tests/fixtures/minimax-code-capture.jsonl");

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    #[test]
    fn native_messages_price_their_own_models_and_suppress_capture_and_fork_duplicates() {
        let home = tempfile::tempdir().unwrap();
        let sources = Sources::new(home.path());
        let roots = Mcode.inputs(&sources);
        let session = roots[0].join("2026/09/21/session-one");
        write(&session.join("messages.jsonl"), NATIVE);
        write(&session.join("task-1.readable.v1.jsonl"), NATIVE);
        write(&roots[0].join("2026/09/22/session-resumed/messages.jsonl"), NATIVE.lines().nth(1).unwrap());
        write(&roots[1].join("capture.jsonl"), CAPTURE);

        let (records, origin) = read_with_origin(&roots);
        assert_eq!(origin, Origin::LocalTranscripts);
        assert_eq!(records.len(), 4);
        let first = records.iter().find(|record| record.deduplication_id.as_deref() == Some("mcode:message:m-1")).unwrap();
        assert_eq!(first.timestamp.timestamp_millis(), 1_789_999_500_000);
        assert_eq!(first.tally, TokenTally::new(132_719, 0, 439_298, 16_692));
        assert_eq!(first.model, "MiniMax-M2.7");
        let routed = records.iter().find(|record| record.model == "kimi-for-coding").unwrap();
        assert_eq!(routed.unclassified_tokens, 5);
        let second = records.iter().find(|record| record.deduplication_id.as_deref() == Some("mcode:message:m-2")).unwrap();
        assert_eq!(second.timestamp.timestamp_millis(), 1_789_999_560_000);

        let cache = tempfile::tempdir().unwrap();
        let ledger = read_agent(SpendAgent::Mcode, &sources, cache.path(), &Calendar::utc(2), &PriceTable::new());
        assert_eq!(ledger.origin, Origin::LocalTranscripts);
        assert_eq!(ledger.all_time().tokens, 588_709 + 427 + 20);
        assert_eq!(ledger.sessions.len(), 1);
        assert_eq!(SpendAgent::for_card(Provider::Minimax), [SpendAgent::Mcode]);
    }

    #[test]
    fn a_zeroed_native_store_falls_back_to_captures_with_the_capture_origin() {
        let home = tempfile::tempdir().unwrap();
        let roots = Mcode.inputs(&Sources::new(home.path()));
        let native = roots[0].join("2026/09/21/migrated/messages.jsonl");
        let zero = NATIVE.lines().find(|line| line.contains("legacy-1")).unwrap();
        write(&native, zero);
        write(&roots[1].join("capture.jsonl"), CAPTURE);
        let (records, origin) = read_with_origin(&roots);
        assert_eq!(origin, Origin::ImportedRecords);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].tally, TokenTally::new(100, 0, 0, 20));
    }
}

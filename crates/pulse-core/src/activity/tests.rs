use std::fs::{self, File, OpenOptions};
use std::io::Write;

use serde_json::{json, Value};

use super::*;

fn now() -> DateTime<Utc> {
    "2026-12-19T12:00:00Z".parse().unwrap()
}

fn write(path: &Path, at: DateTime<Utc>, append: bool, rows: &[Value]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = OpenOptions::new().create(true).write(true).append(append).truncate(!append).open(path).unwrap();
    for row in rows {
        writeln!(file, "{row}").unwrap();
    }
    touch(&file, at);
}

fn touch(file: &File, at: DateTime<Utc>) {
    file.set_times(fs::FileTimes::new().set_modified(at.into())).unwrap();
}

fn accounts(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|id| id.to_string()).collect()
}

fn reader(home: &Path) -> ActivityReader {
    ActivityReader::with_sources(Sources::new(home))
}

fn codex(at: DateTime<Utc>, kind: &str) -> Value {
    json!({ "timestamp": at, "type": "event_msg", "payload": { "type": kind } })
}

fn usage(at: DateTime<Utc>, tokens: u64) -> Value {
    json!({ "timestamp": at, "type": "token_usage_record", "payload": { "usage": { "output_tokens": tokens } } })
}

#[test]
fn codex_activity_and_step_follow_appends_and_token_spend_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".codex/sessions/old.jsonl");
    let mut activity = reader(dir.path());
    let selected = accounts(&["codex#other"]);
    let start = now();
    write(&path, start, false, &[codex(start, "task_started")]);
    let snapshot = activity.sample(start, &selected, true, false).snapshot;
    assert_eq!(snapshot.busy, ["codex"]);
    assert!(snapshot.last_step.is_none());
    activity.sample(start, &selected, true, true);

    // The start has left the cold tail by the time usage arrives.
    for seconds in [2, 4] {
        let at = start + Duration::seconds(seconds);
        write(&path, at, true, &[json!({ "noise": "x".repeat(72 * 1024) })]);
        assert_eq!(activity.sample(at, &selected, true, true).snapshot.busy, ["codex"]);
    }
    let finished = start + Duration::seconds(20);
    write(&path, finished, true, &[usage(finished, 1_000), codex(finished, "task_complete")]);
    let snapshot = activity.sample(finished, &selected, true, true).snapshot;
    assert!(snapshot.busy.is_empty());
    assert_eq!(snapshot.last_step, Some(CodexStep { at: finished, tokens_per_second: 50.0 }));
    let json = serde_json::to_value(snapshot).unwrap();
    assert_eq!(json, json!({ "busy": [], "lastStep": { "at": finished, "tokensPerSecond": 50.0 } }));
    assert!(activity.sample(finished, &selected, true, false).snapshot.last_step.is_none());
}

#[test]
fn codex_ignores_short_calls_partial_lines_and_pre_turn_timing_after_a_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".codex/sessions/a.jsonl");
    let start = now();
    let first = start + Duration::seconds(20);
    let second = first + Duration::seconds(1);
    let at = second + Duration::seconds(3);
    write(&path, at, false, &[codex(start, "task_started"), usage(first, 1_000), codex(second, "function_call_output"), usage(at, 100)]);
    let mut activity = reader(dir.path());
    let selected = accounts(&["codex"]);
    assert_eq!(activity.sample(at, &selected, false, true).snapshot.last_step.unwrap().at, first);

    let at = at + Duration::seconds(2);
    let aborted = format!("{}\n", codex(at, "turn_aborted"));
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(&aborted.as_bytes()[..aborted.len() - 2]).unwrap();
    touch(&file, at);
    assert_eq!(activity.sample(at, &selected, true, true).snapshot.busy, ["codex"]);
    file.write_all(&aborted.as_bytes()[aborted.len() - 2..]).unwrap();
    touch(&file, at);
    assert!(activity.sample(at, &selected, true, true).snapshot.busy.is_empty());
    drop(file);

    write(&path, at + Duration::seconds(1), false, &[usage(at, 1_000)]);
    assert!(activity.sample(at + Duration::seconds(1), &selected, false, true).snapshot.last_step.is_none());
}

#[test]
fn discovery_rescans_periodically_and_existing_files_react_between_sweeps() {
    let dir = tempfile::tempdir().unwrap();
    let mut activity = reader(dir.path());
    let selected = accounts(&["codex"]);
    let start = now();
    assert!(activity.sample(start, &selected, true, false).snapshot.busy.is_empty());
    let path = dir.path().join(".codex/sessions/a.jsonl");
    let opened = start + Duration::seconds(2);
    write(&path, opened, false, &[codex(opened, "task_started")]);
    assert!(activity.sample(opened, &selected, true, false).snapshot.busy.is_empty());
    assert_eq!(activity.sample(start + Duration::seconds(8), &selected, true, false).snapshot.busy, ["codex"]);
    let finished = start + Duration::seconds(10);
    write(&path, finished, true, &[codex(finished, "task_complete")]);
    assert!(activity.sample(finished, &selected, true, false).snapshot.busy.is_empty());
}

#[test]
fn claude_and_command_code_only_report_lifecycle_work_for_selected_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let claude = dir.path().join(".claude/projects/project/a.jsonl");
    let idle = claude.with_file_name("b.jsonl");
    let command_code = dir.path().join(".commandcode/projects/project/a.jsonl");
    let mut activity = reader(dir.path());
    let start = now();
    write(&claude, start, false, &[json!({ "timestamp": start, "type": "assistant", "message": { "stop_reason": "tool_use" } })]);
    write(&idle, start + Duration::seconds(1), false, &[json!({ "type": "assistant", "message": { "stop_reason": "end_turn" } })]);
    write(&command_code, start, false, &[json!({ "type": "message", "message": { "role": "user" } })]);
    write(&command_code.with_extension("checkpoints.jsonl"), start, false, &[json!({ "type": "message", "message": { "role": "user" } })]);

    let selected = accounts(&["claudeCode#other", "commandCode"]);
    let at = start + Duration::seconds(2);
    let snapshot = activity.sample(at, &selected, true, false);
    assert_eq!(snapshot.snapshot.busy, ["claudeCode", "commandCode"]);
    assert_eq!(snapshot.last_write, Some(start + Duration::seconds(1)));
    let at = start + Duration::seconds(91);
    assert_eq!(activity.sample(at, &selected, true, false).snapshot.busy, ["claudeCode"]);

    write(&claude, at, true, &[json!({ "type": "user", "message": { "content": "<local-command-stdout>Done" } })]);
    assert!(activity.sample(at, &selected, true, false).snapshot.busy.is_empty());
    write(&claude, at, true, &[json!({ "type": "user", "message": { "content": "A prompt" } })]);
    assert!(activity.sample(at, &accounts(&["commandCode"]), true, false).snapshot.busy.is_empty());
    assert!(activity.sample(at, &selected, false, false).snapshot.busy.is_empty());
}

#[test]
fn antigravity_reads_the_latest_step_and_not_fresh_unrelated_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".gemini/antigravity-cli/conversations/one.db");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE steps(idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER);
                      INSERT INTO steps VALUES (1,15,8);").unwrap();
    let wal = path.with_extension("db-wal");
    touch(&OpenOptions::new().write(true).open(&path).unwrap(), now() - Duration::hours(2));
    touch(&OpenOptions::new().write(true).open(&wal).unwrap(), now());
    fs::write(path.with_file_name("unrelated.db"), "not a database").unwrap();

    let mut activity = reader(dir.path());
    let selected = accounts(&["antigravity"]);
    assert_eq!(activity.sample(now(), &selected, true, false).snapshot.busy, ["antigravity"]);
    assert!(activity.sample(now() + Duration::seconds(91), &selected, true, false).snapshot.busy.is_empty());
    db.execute("INSERT INTO steps VALUES (2,15,3)", []).unwrap();
    touch(&OpenOptions::new().write(true).open(&wal).unwrap(), now() + Duration::seconds(92));
    assert!(activity.sample(now() + Duration::seconds(92), &selected, true, false).snapshot.busy.is_empty());
}

use std::collections::hash_map::DefaultHasher;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::Value;

use super::discovery::Stamp;
use super::{Agent, CodexStep, MODEL_GRACE, TOOL_GRACE};

const TAIL_BYTES: u64 = 128 * 1024;

pub(super) fn within(now: DateTime<Utc>, at: DateTime<Utc>, limit: Duration) -> bool {
    let age = now - at;
    age >= -Duration::seconds(2) && age <= limit
}

#[derive(Clone, Copy, Default)]
enum Verdict {
    #[default]
    Unknown,
    Finished,
    Working(DateTime<Utc>, Duration),
}

#[derive(Clone, Default)]
struct Facts {
    verdict: Verdict,
    saw_record: bool,
    start: Option<DateTime<Utc>>,
    step: Option<CodexStep>,
}

pub(super) struct Reading {
    pub(super) stamp: Stamp,
    pub(super) steps: bool,
    offset: u64,
    edge: u64,
    facts: Facts,
}

impl Reading {
    pub(super) fn read(path: &Path, agent: Agent, stamp: Stamp, steps: bool, previous: Option<&Self>) -> Option<Self> {
        if agent == Agent::Antigravity {
            let verdict = antigravity(path, stamp.at)?;
            return Some(Self { stamp, steps, offset: 0, edge: 0, facts: Facts { verdict, ..Facts::default() } });
        }
        Self::transcript(path, agent, stamp, steps, previous).ok()
    }

    fn transcript(path: &Path, agent: Agent, stamp: Stamp, steps: bool, previous: Option<&Self>) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let identity = file.metadata()?;
        if identity.len() < stamp.len || identity.created().ok() != stamp.birth {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "activity transcript changed before opening"));
        }
        // shortcut: append validation samples the old tail, reread the prefix if arbitrary in-place edits are supported.
        let previous = previous.filter(|old| {
            old.steps == steps && stamp.len > old.stamp.len && stamp.at >= old.stamp.at && stamp.birth == old.stamp.birth
                && stamp.len - old.offset <= TAIL_BYTES && fingerprint(&mut file, old.offset).ok() == Some(old.edge)
        });
        let mut start = previous.map_or(stamp.len.saturating_sub(TAIL_BYTES), |old| old.offset);
        let mut facts = previous.map_or_else(Facts::default, |old| old.facts.clone());
        let mut before = [b'\n'];
        if start > 0 {
            file.seek(SeekFrom::Start(start - 1))?;
            file.read_exact(&mut before)?;
        }
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = vec![0; (stamp.len - start) as usize];
        file.read_exact(&mut bytes)?;
        let mut lines = bytes.as_slice();
        if before[0] != b'\n' {
            let skipped = memchr::memchr(b'\n', lines).map_or(lines.len(), |at| at + 1);
            start += skipped as u64;
            lines = &lines[skipped..];
        }
        let complete = memchr::memrchr(b'\n', lines).map_or(0, |at| at + 1);
        for line in lines[..complete].split(|byte| *byte == b'\n').filter(|line| !line.is_empty()) {
            facts.record(agent, line, stamp.at, steps);
        }
        let offset = start + complete as u64;
        Ok(Self { stamp, steps, offset, edge: fingerprint(&mut file, offset)?, facts })
    }

    pub(super) fn busy(&self, now: DateTime<Utc>) -> bool {
        match self.facts.verdict {
            Verdict::Working(at, limit) => within(now, at, limit),
            Verdict::Finished => false,
            Verdict::Unknown => self.facts.saw_record && within(now, self.stamp.at, Duration::seconds(30)),
        }
    }

    pub(super) fn step(&self) -> Option<CodexStep> {
        self.facts.step
    }
}

fn fingerprint(file: &mut File, offset: u64) -> io::Result<u64> {
    let mut edge = [0; 128];
    let len = offset.min(edge.len() as u64) as usize;
    file.seek(SeekFrom::Start(offset - len as u64))?;
    file.read_exact(&mut edge[..len])?;
    let mut hash = DefaultHasher::new();
    edge[..len].hash(&mut hash);
    Ok(hash.finish())
}

fn timestamp(text: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text?).ok().map(Into::into)
}

#[derive(Deserialize)]
struct CodexEvent {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<String>,
    payload: Option<CodexPayload>,
}

#[derive(Deserialize)]
struct CodexPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl Facts {
    fn record(&mut self, agent: Agent, line: &[u8], modified: DateTime<Utc>, steps: bool) {
        if agent == Agent::Codex {
            self.codex(line, modified, steps);
            return;
        }
        let Ok(record) = serde_json::from_slice::<Value>(line) else { return };
        if !record.is_object() {
            return;
        }
        self.saw_record = true;
        let kind = record["type"].as_str();
        let message = &record["message"];
        let at = timestamp(record["timestamp"].as_str()).unwrap_or(modified);
        let verdict = match (agent, kind) {
            (Agent::Claude, Some("assistant")) => match message["stop_reason"].as_str() {
                Some("tool_use") => Verdict::Working(at, TOOL_GRACE),
                Some(_) => Verdict::Finished,
                None => Verdict::Working(at, MODEL_GRACE),
            },
            (Agent::Claude, Some("user")) => {
                if record["isCompactSummary"].as_bool() == Some(true) || claude_local_output(&message["content"]) {
                    Verdict::Finished
                } else {
                    Verdict::Working(at, MODEL_GRACE)
                }
            }
            (Agent::Claude, Some("system")) if record["subtype"].as_str() == Some("local_command") => Verdict::Finished,
            (Agent::CommandCode, Some("message")) => command_code(message, modified),
            _ => Verdict::Unknown,
        };
        if !matches!(verdict, Verdict::Unknown) {
            self.verdict = verdict;
        }
    }

    fn codex(&mut self, line: &[u8], modified: DateTime<Utc>, steps: bool) {
        // This projection skips usage fields entirely unless step timing is opted in.
        let Ok(record) = serde_json::from_slice::<CodexEvent>(line) else { return };
        self.saw_record = true;
        let at = timestamp(record.timestamp.as_deref());
        let observed = at.unwrap_or(modified);
        let payload = record.payload.as_ref().and_then(|payload| payload.kind.as_deref());
        let tool_result = matches!(payload, Some("function_call_output" | "custom_tool_call_output" | "tool_search_output"));
        if tool_result || payload == Some("task_started") {
            self.verdict = Verdict::Working(observed, MODEL_GRACE);
        } else if matches!(payload, Some("task_complete" | "turn_aborted")) {
            self.verdict = Verdict::Finished;
            self.start = None;
        } else if matches!(payload, Some("function_call" | "custom_tool_call" | "local_shell_call" | "web_search_call" | "tool_search_call")) {
            self.verdict = Verdict::Working(observed, TOOL_GRACE);
        }
        if !steps {
            return;
        }
        if tool_result || matches!(payload, Some("task_started" | "user_message" | "token_count")) {
            self.start = at;
        } else if record.kind.as_deref() == Some("token_usage_record") {
            let (Some(start), Some(at)) = (self.start.take(), at) else { return };
            let elapsed = (at - start).num_milliseconds() as f64 / 1000.0;
            if elapsed >= 1.0 {
                let output = serde_json::from_slice::<Value>(line).ok()
                    .and_then(|row| row["payload"]["usage"]["output_tokens"].as_u64()).unwrap_or(0);
                if output >= 200 && self.step.is_none_or(|step| at >= step.at) {
                    self.step = Some(CodexStep { at, tokens_per_second: output as f64 / elapsed });
                }
            }
        }
    }
}

fn claude_local_output(content: &Value) -> bool {
    let check = |text: &str| {
        text.contains("[Request interrupted by user") || ["<local-command-stdout>", "<local-command-stderr>", "<bash-stdout>", "<bash-stderr>"]
            .iter().any(|prefix| text.trim_start().starts_with(prefix))
    };
    content.as_str().is_some_and(check) || content.as_array().is_some_and(|blocks| {
        blocks.iter().filter_map(|block| block["text"].as_str()).any(check)
    })
}

fn command_code(message: &Value, modified: DateTime<Utc>) -> Verdict {
    let at = message["meta"]["createdAt"].as_i64().and_then(DateTime::from_timestamp_millis).unwrap_or(modified);
    match message["role"].as_str() {
        Some("user") => Verdict::Working(at, MODEL_GRACE),
        Some("assistant") => {
            let runs_tool = message["content"].as_array().is_some_and(|blocks| {
                blocks.iter().any(|block| block["type"].as_str() == Some("tool_use"))
            });
            if runs_tool { Verdict::Working(at, TOOL_GRACE) } else { Verdict::Finished }
        }
        _ => Verdict::Unknown,
    }
}

fn antigravity(path: &Path, at: DateTime<Utc>) -> Option<Verdict> {
    use rusqlite::OptionalExtension;

    let db = crate::spend::sqlite::open(path)?;
    db.busy_timeout(std::time::Duration::ZERO).ok()?;
    let step = db.query_row("SELECT step_type, status FROM steps ORDER BY idx DESC LIMIT 1", [], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
    }).optional().ok()?;
    Some(match step {
        Some((_, 1 | 8 | 11)) => Verdict::Working(at, MODEL_GRACE),
        Some((_, 2)) => Verdict::Working(at, TOOL_GRACE),
        Some((kind, 3)) if kind != 15 => Verdict::Working(at, MODEL_GRACE),
        _ => Verdict::Finished,
    })
}

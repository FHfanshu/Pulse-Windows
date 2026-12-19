//! Local agent lifecycle facts for the panel and the adaptive refresh timer.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;

use crate::spend::transcripts::Sources;
use crate::spend::SpendAgent;

mod discovery;
mod records;

use discovery::Lane;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Agent {
    Claude,
    Codex,
    Antigravity,
    CommandCode,
}

impl Agent {
    const ALL: [Self; 4] = [Self::Claude, Self::Codex, Self::Antigravity, Self::CommandCode];

    fn id(self) -> &'static str {
        match self {
            Self::Claude => "claudeCode",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::CommandCode => "commandCode",
        }
    }

    fn supplies_refresh_hint(self) -> bool {
        matches!(self, Self::Claude | Self::Codex)
    }

    fn roots(self, sources: &Sources, now: DateTime<Utc>) -> Vec<(PathBuf, usize)> {
        match self {
            Self::Claude => vec![(sources.claude_root(), 3)],
            Self::Codex => {
                let sessions = sources.codex_root().join("sessions");
                let date = now.with_timezone(&chrono::Local).date_naive();
                let mut roots: Vec<_> = [date, date.pred_opt().unwrap_or(date)].into_iter()
                    .map(|day| (sessions.join(day.format("%Y/%m/%d").to_string()), 0)).collect();
                roots.push((sessions, 3));
                roots
            }
            Self::Antigravity => {
                let mut roots: Vec<_> = [SpendAgent::AntigravityCli, SpendAgent::AntigravityIde].into_iter()
                    .flat_map(|agent| agent.source().inputs(sources))
                    .filter(|path| path.file_name().is_some_and(|name| name == "conversations"))
                    .map(|path| (path, 0)).collect();
                roots.dedup();
                roots
            }
            Self::CommandCode => vec![(sources.home.join(".commandcode").join("projects"), 1)],
        }
    }

    fn matches(self, path: &Path) -> bool {
        if self == Self::Antigravity {
            return path.extension().is_some_and(|ext| ext == "db");
        }
        path.extension().is_some_and(|ext| ext == "jsonl") && !(self == Self::CommandCode
            && path.file_name().is_some_and(|name| name.to_string_lossy().ends_with(".checkpoints.jsonl")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexStep {
    pub at: DateTime<Utc>,
    pub tokens_per_second: f64,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivitySnapshot {
    pub busy: Vec<&'static str>,
    pub last_step: Option<CodexStep>,
}

#[derive(Debug, Default)]
pub struct ActivitySample {
    pub snapshot: ActivitySnapshot,
    pub last_write: Option<DateTime<Utc>>,
}

/// Retains directory cursors, file stamps and parsed facts between samples.
pub struct ActivityReader {
    sources: Sources,
    lanes: HashMap<Agent, Lane>,
}

impl ActivityReader {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self::with_sources(Sources::from_env(home))
    }

    fn with_sources(sources: Sources) -> Self {
        Self { sources, lanes: HashMap::new() }
    }

    pub fn sample(
        &mut self, now: DateTime<Utc>, enabled_accounts: &BTreeSet<String>, rings: bool, token_spend: bool,
    ) -> ActivitySample {
        let mut sample = ActivitySample::default();
        for agent in Agent::ALL {
            let enabled = enabled_accounts.iter().any(|id| id.split('#').next() == Some(agent.id()));
            let steps = agent == Agent::Codex && token_spend;
            if !enabled || !(rings || steps || agent.supplies_refresh_hint()) {
                self.lanes.remove(&agent);
                continue;
            }

            let lane = self.lanes.entry(agent).or_default();
            lane.poll(agent, now, rings, steps, || agent.roots(&self.sources, now));
            if agent.supplies_refresh_hint() {
                sample.last_write = sample.last_write.max(lane.newest());
            }
            if rings && lane.busy(now) {
                sample.snapshot.busy.push(agent.id());
            }
            if steps {
                sample.snapshot.last_step = lane.last_step(now);
            }
        }
        sample
    }
}

/// A one-shot metadata sample for callers outside the refresh loop.
pub fn last_agent_write(home: &Path, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let enabled = [Agent::Claude, Agent::Codex].map(|agent| agent.id().to_owned()).into_iter().collect();
    ActivityReader::new(home).sample(now, &enabled, false, false).last_write
}

/// Modification time of a file, for noticing that a local source changed.
pub fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

const MODEL_GRACE: Duration = Duration::seconds(90);
const TOOL_GRACE: Duration = Duration::minutes(5);
const STEP_AGE: Duration = Duration::hours(1);

#[cfg(test)]
mod tests;

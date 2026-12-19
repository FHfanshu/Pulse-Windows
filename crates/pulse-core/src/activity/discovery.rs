use std::collections::HashMap;
use std::fs::{self, ReadDir};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Duration, Utc};

use super::records::{within, Reading};
use super::{Agent, CodexStep, STEP_AGE, TOOL_GRACE};

const SWEEP_INTERVAL: Duration = Duration::seconds(8);
const DISCOVERY_BUDGET: usize = 128;
const MAX_TRACKED: usize = 32;
const READ_BUDGET: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    pub(super) at: DateTime<Utc>,
    pub(super) len: u64,
    pub(super) birth: Option<SystemTime>,
    journal: Option<(SystemTime, u64)>,
}

impl Stamp {
    fn read(path: &Path, agent: Agent) -> Option<Self> {
        let metadata = fs::symlink_metadata(path).ok()?;
        if !metadata.is_file() || metadata.len() == 0 {
            return None;
        }
        let mut modified = metadata.modified().ok()?;
        let journal = if agent == Agent::Antigravity {
            let mut journal = path.as_os_str().to_owned();
            journal.push("-wal");
            fs::symlink_metadata(journal).ok().filter(|m| m.is_file())
                .and_then(|m| m.modified().ok().map(|at| (at, m.len())))
        } else {
            None
        };
        if let Some((at, _)) = journal {
            modified = modified.max(at);
        }
        Some(Self { at: modified.into(), len: metadata.len(), birth: metadata.created().ok(), journal })
    }
}

struct Walk {
    roots: std::vec::IntoIter<(PathBuf, usize)>,
    stack: Vec<(ReadDir, usize)>,
}

impl Walk {
    fn new(roots: Vec<(PathBuf, usize)>) -> Self {
        Self { roots: roots.into_iter(), stack: Vec::new() }
    }

    /// Each call advances by one directory entry, even when it has no transcript.
    fn next(&mut self) -> Option<Option<PathBuf>> {
        loop {
            if let Some((dir, depth)) = self.stack.last_mut() {
                let Some(entry) = dir.next() else {
                    self.stack.pop();
                    continue;
                };
                let Ok(entry) = entry else { return Some(None) };
                if entry.file_name().to_string_lossy().starts_with('.') {
                    return Some(None);
                }
                let Ok(kind) = entry.file_type() else { return Some(None) };
                if kind.is_dir() && *depth > 0 {
                    let remaining = *depth - 1;
                    if let Ok(dir) = fs::read_dir(entry.path()) {
                        self.stack.push((dir, remaining));
                    }
                }
                return Some(kind.is_file().then(|| entry.path()));
            }
            let (root, depth) = self.roots.next()?;
            if let Ok(dir) = fs::read_dir(root) {
                self.stack.push((dir, depth));
            }
        }
    }
}

struct Seen {
    stamp: Stamp,
    reading: Option<Reading>,
    retry: Option<DateTime<Utc>>,
}

#[derive(Default)]
pub(super) struct Lane {
    files: HashMap<PathBuf, Seen>,
    sweep: Option<Walk>,
    last_sweep: Option<DateTime<Utc>>,
}

impl Lane {
    pub(super) fn poll(
        &mut self, agent: Agent, now: DateTime<Utc>, rings: bool, steps: bool, roots: impl FnOnce() -> Vec<(PathBuf, usize)>,
    ) {
        let keep = Duration::hours(4);
        self.files.retain(|path, file| {
            let Some(stamp) = Stamp::read(path, agent).filter(|stamp| within(now, stamp.at, keep)) else { return false };
            if file.stamp != stamp {
                file.retry = None;
            }
            file.stamp = stamp;
            true
        });
        // shortcut: Windows uses bounded periodic discovery, add a directory watcher if new or old resumed sessions need sub-sweep latency.
        if self.sweep.is_none() && self.last_sweep.is_none_or(|at| now < at || now - at >= SWEEP_INTERVAL) {
            self.sweep = Some(Walk::new(roots()));
        }
        if let Some(walk) = self.sweep.as_mut() {
            for _ in 0..DISCOVERY_BUDGET {
                let Some(path) = walk.next() else {
                    self.sweep = None;
                    self.last_sweep = Some(now);
                    break;
                };
                let Some(path) = path.filter(|p| agent.matches(p) && !self.files.contains_key(p)) else { continue };
                let Some(stamp) = Stamp::read(&path, agent).filter(|stamp| within(now, stamp.at, keep)) else { continue };
                if self.files.len() == MAX_TRACKED {
                    let (old_path, old) = self.files.iter().min_by_key(|(_, file)| file.stamp.at).expect("tracked files");
                    if old.stamp.at >= stamp.at {
                        continue;
                    }
                    let old_path = old_path.clone();
                    self.files.remove(&old_path);
                }
                self.files.insert(path, Seen { stamp, reading: None, retry: None });
            }
        }

        let mut files: Vec<_> = self.files.iter_mut().collect();
        files.sort_unstable_by(|a, b| {
            let last_read = |file: &Seen| file.reading.as_ref().map(|read| read.stamp.at);
            last_read(a.1).cmp(&last_read(b.1)).then_with(|| b.1.stamp.at.cmp(&a.1.stamp.at)).then_with(|| a.0.cmp(b.0))
        });
        let mut remaining = READ_BUDGET;
        for (path, file) in files {
            let wanted = (rings && within(now, file.stamp.at, TOOL_GRACE)) || (steps && within(now, file.stamp.at, STEP_AGE));
            if !wanted || file.reading.as_ref().is_some_and(|read| read.steps != steps) {
                file.reading = None;
            }
            if !wanted || remaining == 0 || file.retry.is_some_and(|at| now < at) {
                continue;
            }
            if file.reading.as_ref().is_some_and(|read| read.stamp == file.stamp) {
                continue;
            }
            remaining -= 1;
            file.reading = Reading::read(path, agent, file.stamp, steps, file.reading.as_ref());
            file.retry = file.reading.is_none().then(|| now + SWEEP_INTERVAL);
        }
    }

    pub(super) fn newest(&self) -> Option<DateTime<Utc>> {
        self.files.values().map(|file| file.stamp.at).max()
    }

    fn readings(&self) -> impl Iterator<Item = &Reading> {
        self.files.values().filter_map(|file| file.reading.as_ref().filter(|read| read.stamp == file.stamp))
    }

    pub(super) fn busy(&self, now: DateTime<Utc>) -> bool {
        self.readings().any(|read| read.busy(now))
    }

    pub(super) fn last_step(&self, now: DateTime<Utc>) -> Option<CodexStep> {
        self.readings().filter_map(Reading::step).filter(|step| within(now, step.at, STEP_AGE)).max_by_key(|step| step.at)
    }
}

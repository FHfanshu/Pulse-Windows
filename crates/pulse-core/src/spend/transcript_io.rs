use std::collections::hash_map::DefaultHasher;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

use super::{Calendar, ClaudeParser, CodexParser, Provider, Scanned, Stamp};
use crate::spend::loglines::CHUNK_SIZE;

const ARCHIVE_LINE_LIMIT: usize = 64 * 1024 * 1024;
const ARCHIVE_BYTE_LIMIT: u64 = 4 * 1024 * 1024 * 1024;
const MIN_CHECKPOINT_SIZE: u64 = 256 * 1024;
const MAX_CHECKPOINTS: usize = 8;
const EDGE: usize = 4096;

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

/// Stream complete frames, with any parse results held back until decoding has succeeded.
pub(super) fn read_archive(path: &Path, calendar: &Calendar) -> io::Result<Scanned> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    if size > ARCHIVE_BYTE_LIMIT {
        return Err(invalid("compressed transcript limit exceeded"));
    }
    let mut magic = [0; 4];
    file.read_exact(&mut magic)?;
    if magic != [0x28, 0xb5, 0x2f, 0xfd] {
        return Err(invalid("expected a zstd frame"));
    }
    file.rewind()?;
    let mut decoder = zstd::stream::read::Decoder::new(file.take(size))?;
    decoder.window_log_max(26)?;
    let mut parser = CodexParser::new(calendar);
    let mut reader = BufReader::with_capacity(CHUNK_SIZE, decoder);
    read_lines(&mut reader, ARCHIVE_LINE_LIMIT, ARCHIVE_BYTE_LIMIT, |line| parser.line(line))?;
    Ok(parser.finish())
}

/// Record the consumed length and whether it ends at a line boundary. In-buffer lines are borrowed.
fn read_lines(
    reader: &mut impl BufRead, line_limit: usize, byte_limit: u64, mut line: impl FnMut(&[u8]),
) -> io::Result<(u64, bool)> {
    let mut bytes = 0;
    let mut newline = false;
    let mut carry = Vec::new();
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            if !carry.is_empty() {
                line(&carry);
            }
            return Ok((bytes, newline));
        }
        let end = memchr::memchr(b'\n', chunk);
        let part = &chunk[..end.unwrap_or(chunk.len())];
        if part.len() > line_limit - carry.len() {
            return Err(invalid("transcript line limit exceeded"));
        }
        newline = end.is_some();
        let consumed = part.len() + usize::from(newline);
        bytes += consumed as u64;
        if bytes > byte_limit {
            return Err(invalid("decoded transcript limit exceeded"));
        }
        if newline && carry.is_empty() {
            if !part.is_empty() {
                line(part);
            }
        } else {
            carry.extend_from_slice(part);
            if newline {
                line(&carry);
                carry.clear();
            }
        }
        reader.consume(consumed);
    }
}

#[derive(Clone)]
enum Parser {
    Claude(ClaudeParser),
    Codex(CodexParser),
}

impl Parser {
    fn new(provider: Provider, calendar: &Calendar) -> Self {
        if provider == Provider::Codex {
            Self::Codex(CodexParser::new(calendar))
        } else {
            Self::Claude(ClaudeParser::new(calendar))
        }
    }

    fn line(&mut self, line: &[u8]) {
        match self {
            Self::Claude(parser) => parser.line(line),
            Self::Codex(parser) => parser.line(line),
        }
    }

    fn finish(self) -> Scanned {
        match self {
            Self::Claude(parser) => parser.finish(),
            Self::Codex(parser) => parser.finish(),
        }
    }

    fn checkpoint_size(&self) -> usize {
        match self {
            Self::Claude(parser) => parser.replies.len() + parser.days.len(),
            Self::Codex(parser) => parser.replies.len() + parser.running_totals.len() + parser.days.len(),
        }
    }
}

#[derive(PartialEq, Eq)]
struct Boundary {
    created: SystemTime,
    edges: u64,
}

impl Boundary {
    fn read(file: &mut File, size: u64) -> io::Result<Self> {
        let created = file.metadata()?.created()?;
        let mut edge = [0; EDGE];
        let mut edges = DefaultHasher::new();
        file.rewind()?;
        file.read_exact(&mut edge)?;
        edge.hash(&mut edges);
        file.seek(SeekFrom::Start(size - EDGE as u64))?;
        file.read_exact(&mut edge)?;
        edge.hash(&mut edges);
        Ok(Self { created, edges: edges.finish() })
    }
}

struct Checkpoint {
    path: PathBuf,
    provider: Provider,
    zone: String,
    stamp: Stamp,
    boundary: Boundary,
    parser: Parser,
}

// Spend readers are recreated between scans, so keep a bounded process-local working set.
static CHECKPOINTS: LazyLock<Mutex<Vec<Checkpoint>>> = LazyLock::new(|| Mutex::new(Vec::new()));

pub(super) fn check_stamp(path: &Path, expected: Stamp) -> io::Result<()> {
    if Stamp::of(&std::fs::metadata(path)?) == Some(expected) {
        Ok(())
    } else {
        Err(invalid("transcript changed during read"))
    }
}

pub(super) fn read_plain(
    path: &Path,
    provider: Provider,
    calendar: &Calendar,
    stamp: Stamp,
    previous: Option<Stamp>,
) -> io::Result<(Scanned, u64)> {
    let mut file = File::open(path)?;
    let eligible = stamp.size >= MIN_CHECKPOINT_SIZE;
    let zone = eligible.then(|| calendar.zone_signature());
    let checkpoint = {
        let mut checkpoints = CHECKPOINTS.lock().expect("transcript checkpoints");
        checkpoints.iter().position(|old| old.path == path).map(|index| checkpoints.swap_remove(index))
    };
    // shortcut: prefix validation samples only the edges, reread the prefix if in-place edits are supported.
    let (offset, mut parser) = match checkpoint {
        Some(old)
            if old.provider == provider
                && zone.as_ref() == Some(&old.zone)
                && previous == Some(old.stamp)
                && stamp.size > old.stamp.size
                && stamp.modified >= old.stamp.modified
                && Boundary::read(&mut file, old.stamp.size).ok().as_ref() == Some(&old.boundary) =>
        {
            (old.stamp.size, old.parser)
        }
        _ => (0, Parser::new(provider, calendar)),
    };
    file.seek(SeekFrom::Start(offset))?;
    let expected = stamp.size - offset;
    let mut reader = BufReader::with_capacity(CHUNK_SIZE, (&mut file).take(expected));
    let (bytes, newline) = read_lines(&mut reader, usize::MAX, expected, |line| parser.line(line))?;
    if bytes != expected {
        return Err(invalid("transcript shrank during read"));
    }
    if let Some(zone) = zone {
        if newline && parser.checkpoint_size() <= 10_000 && check_stamp(path, stamp).is_ok() {
            if let Ok(boundary) = Boundary::read(&mut file, stamp.size) {
                let mut checkpoints = CHECKPOINTS.lock().expect("transcript checkpoints");
                let oldest = checkpoints.iter().enumerate()
                    .map(|(index, old)| (index, old.stamp.modified))
                    .min_by(|(_, a), (_, b)| a.total_cmp(b));
                if checkpoints.len() < MAX_CHECKPOINTS || oldest.is_some_and(|(_, modified)| modified <= stamp.modified) {
                    if checkpoints.len() == MAX_CHECKPOINTS {
                        checkpoints.swap_remove(oldest.expect("full checkpoints").0);
                    }
                    checkpoints.push(Checkpoint {
                        path: path.to_path_buf(), provider, zone, stamp, boundary, parser: parser.clone(),
                    });
                }
            }
        }
    }
    Ok((parser.finish(), bytes))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;
    use super::super::{FileCache, Sources, TranscriptReader};

    #[test]
    fn multi_chunk_lines_enforce_both_limits_before_emitting_the_row() {
        for (line_limit, byte_limit) in [(3, 100), (10, 4)] {
            let mut read = BufReader::with_capacity(2, &b"1234\n"[..]);
            assert!(read_lines(&mut read, line_limit, byte_limit, |_| panic!("row over limit")).is_err());
        }
        let mut read = BufReader::with_capacity(2, &b"\n1234\n\nlast"[..]);
        let mut rows = Vec::new();
        assert_eq!(read_lines(&mut read, 4, 11, |line| rows.push(line.to_vec())).unwrap(), (11, false));
        assert_eq!(rows, [b"1234", b"last"]);
    }

    #[test]
    fn append_reads_only_the_tail_and_stays_equivalent_to_a_cold_parse() {
        let calendar = Calendar::utc(2);
        for provider in [Provider::Codex, Provider::ClaudeCode] {
            let dir = tempfile::tempdir().unwrap();
            let sources = Sources::new(dir.path());
            let cache = dir.path().join("cache");
            let root = &sources.roots(provider)[0];
            std::fs::create_dir_all(root).unwrap();
            let path = root.join("transcript.jsonl");
            let stamp = || Stamp::of(&std::fs::metadata(&path).unwrap()).unwrap();
            let append = |text: &str| {
                std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(text.as_bytes()).unwrap();
            };
            let (header, first, second, third) = if provider == Provider::Codex {
                let count = |output| format!(r#"{{"timestamp":"2026-01-02T09:00:02Z","payload":{{"type":"token_count","info":{{"total_token_usage":{{"output_tokens":{output}}}}}}}}}"#);
                (r#"{"payload":{"model":"gpt-5"}}"#, count(100), count(125), count(156))
            } else {
                let reply = |output| format!(r#"{{"type":"assistant","timestamp":"2026-01-02T09:00:02Z","message":{{"id":"reply","model":"claude-test","usage":{{"output_tokens":{output}}}}}}}"#);
                (r#"{"type":"user","timestamp":"2026-01-02T09:00:00Z","message":{"content":"Do the work"}}"#,
                    reply(100), reply(125), reply(156))
            };
            let padding = format!("{{\"ignored\":\"{}\"}}\n", "x".repeat(MIN_CHECKPOINT_SIZE as usize));
            let initial = format!("{header}\n{padding}{first}\n");
            std::fs::write(&path, &initial).unwrap();
            TranscriptReader::new(sources, cache.clone(), calendar.clone()).scan(provider);
            let start = FileCache::load(provider, &cache).files[&*path.to_string_lossy()].stamp;
            assert_eq!(start, stamp());

            let tail = format!("{second}\n");
            append(&tail);
            let grown = stamp();
            let (incremental, bytes) = read_plain(&path, provider, &calendar, grown, Some(start)).unwrap();
            assert_eq!(bytes, tail.len() as u64);
            let cold = |text: &str| match provider {
                Provider::Codex => super::super::parse_codex(text.as_bytes(), &calendar),
                _ => super::super::parse_claude_code(text.as_bytes(), &calendar),
            };
            assert_eq!(incremental, cold(&format!("{initial}{tail}")));

            append(&third[..third.len() - 1]);
            let partial = stamp();
            read_plain(&path, provider, &calendar, partial, Some(grown)).unwrap();
            append("}\n");
            let complete = stamp();
            let (recovered, bytes) = read_plain(&path, provider, &calendar, complete, Some(partial)).unwrap();
            assert_eq!(bytes, complete.size);
            assert_eq!(recovered, cold(&format!("{initial}{tail}{third}\n")));

            let replacement = format!("{header}\n{third}\n{padding}{padding}");
            std::fs::write(&path, &replacement).unwrap();
            let replaced = stamp();
            let (rescanned, bytes) = read_plain(&path, provider, &calendar, replaced, Some(complete)).unwrap();
            assert_eq!(bytes, replaced.size);
            assert_eq!(rescanned, cold(&replacement));
        }
    }
}

//! Log writer and reader: the append-only JSONL file.
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::log::event::*;

mod framing;
mod sequence;
use framing::{Record, disposition, record_bounds};

/// A log line: envelope plus payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogEvent {
    pub seq: u64,
    pub ts: String,
    #[serde(flatten)]
    pub body: EventBody,
}

impl EventBody {
    /// Token counts from this event, when it carries a provider call's usage.
    pub fn usage(&self) -> Option<&Usage> {
        match self {
            EventBody::Assistant { usage, .. } => usage.as_ref(),
            EventBody::StepUsage(usage) => Some(usage),
            _ => None,
        }
    }
}

impl EventBody {
    /// Every event type the log writes, for the docs drift test.
    pub const NAMES: &'static [&'static str] = &[
        "session_started",
        "user",
        "source",
        "step_started",
        "assistant",
        "step_usage",
        "verb",
        "call_started",
        "call_settled",
        "turn_ended",
        "compacted",
        "error",
        "session_ended",
        "session_title",
        "note",
        "gate",
    ];
}

impl LogEvent {
    pub fn new(seq: u64, body: EventBody) -> Self {
        Self {
            seq,
            ts: now_ts(),
            body,
        }
    }

    pub fn event_type(&self) -> &'static str {
        match self.body {
            EventBody::SessionStarted { .. } => "session_started",
            EventBody::User { .. } => "user",
            EventBody::Source { .. } => "source",
            EventBody::StepStarted { .. } => "step_started",
            EventBody::Assistant { .. } => "assistant",
            EventBody::StepUsage(_) => "step_usage",
            EventBody::Verb { .. } => "verb",
            EventBody::CallStarted(_) => "call_started",
            EventBody::CallSettled(_) => "call_settled",
            EventBody::TurnEnded { .. } => "turn_ended",
            EventBody::Compacted { .. } => "compacted",
            EventBody::Error { .. } => "error",
            EventBody::SessionEnded { .. } => "session_ended",
            EventBody::SessionTitle { .. } => "session_title",
            EventBody::Note(_) => "note",
            EventBody::Gate { .. } => "gate",
        }
    }
}

/// Append-only writer. Sequences continue from an existing file so a session
/// can be reopened without rewriting history.
pub struct EventLog {
    pub path: PathBuf,
    pub file: File,
    next: Option<u64>,
}

impl EventLog {
    /// Open (or create) `path`, continuing strictly increasing record IDs.
    pub fn open(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let next = match std::fs::read(path) {
            Ok(bytes) => {
                let (_, repair, audit) = parse_events(&bytes)?;
                let last = match audit {
                    sequence::Audit::Increasing(last) => last,
                    sequence::Audit::Bad { previous, current } => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "journal sequence is not increasing: {current} after {previous}; start a new session"
                            ),
                        ));
                    }
                };
                let next = sequence::following(last).ok_or_else(exhausted)?;
                repair.apply(path, &bytes)?;
                next
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => 1,
            Err(error) => return Err(error),
        };
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            next: Some(next),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn next_seq(&self) -> io::Result<u64> {
        self.next.ok_or_else(exhausted)
    }

    /// Append one event, assigning the next `seq` and a fresh timestamp. The line is flushed to
    /// the OS; call [`EventLog::sync`] at a batch boundary to fsync it.
    pub fn append(&mut self, body: EventBody) -> io::Result<LogEvent> {
        let seq = sequence::reserve(&mut self.next).ok_or_else(exhausted)?;
        let event = LogEvent::new(seq, body);
        let mut line = serde_json::to_vec(&event)?;
        line.push(b'\n');
        self.file.write_all(&line)?;
        self.file.flush()?;
        Ok(event)
    }

    /// fsync the log (end of a batch; a crash loses at most the in-flight step).
    pub fn sync(&mut self) -> io::Result<()> {
        self.file.flush()?;
        self.file.sync_all()
    }
}

fn exhausted() -> io::Error {
    io::Error::other("journal sequence exhausted; start a new session")
}

enum TailRepair {
    None,
    Seal,
    StashFrom(usize),
}

impl TailRepair {
    fn apply(self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::None => Ok(()),
            Self::Seal => {
                let mut file = OpenOptions::new().append(true).open(path)?;
                file.write_all(b"\n")?;
                file.flush()
            }
            Self::StashFrom(start) => {
                stash_tail(path, &bytes[start..])?;
                let file = OpenOptions::new().write(true).open(path)?;
                file.set_len(start as u64)?;
                file.sync_all()
            }
        }
    }
}

/// Copy a torn fragment to `<log>.torn`, one record per tear.
pub(super) fn stash_tail(path: &Path, tail: &[u8]) -> io::Result<()> {
    let mut name = path.as_os_str().to_os_string();
    name.push(".torn");
    let mut file = OpenOptions::new().create(true).append(true).open(&name)?;
    writeln!(file, "--- torn at {} ({} bytes) ---", now_ts(), tail.len())?;
    file.write_all(tail)?;
    file.write_all(b"\n")?;
    file.flush()?;
    file.sync_all()
}

/// The parsed log plus anything unreadable.
#[derive(Debug, Default)]
pub struct LogRead {
    pub events: Vec<LogEvent>,
    /// An unterminated final record that could not be decoded. Skipped and
    /// reported; a complete event lacking only its newline is retained.
    pub torn_last: Option<String>,
    /// Lines before the last that failed to parse. Kept for reporting; never
    /// silently dropped.
    pub bad_lines: Vec<String>,
}

/// Read every complete event line. A torn last line never fails the read.
/// A log not written by format 1 is refused, with no migration path.
pub const FORMAT_MESSAGE: &str = "written by a different kelir format; start a new session";

pub fn read_events(path: &Path) -> io::Result<LogRead> {
    parse_events(&std::fs::read(path)?).map(|(read, _, _)| read)
}

fn parse_events(bytes: &[u8]) -> io::Result<(LogRead, TailRepair, sequence::Audit)> {
    let mut out = LogRead::default();
    let mut repair = TailRepair::None;
    let mut audit = sequence::Audit::Increasing(0);
    let mut cursor = 0;
    while cursor < bytes.len() {
        let start = cursor;
        let (end, next) = record_bounds(bytes, start);
        let sealed = end < next;
        cursor = next;
        let line = &bytes[start..end];
        if line.is_empty() {
            continue;
        }
        let event = serde_json::from_slice::<LogEvent>(line);
        if out.events.is_empty()
            && !matches!(
                &event,
                Ok(LogEvent {
                    body: EventBody::SessionStarted { format: 1, .. },
                    ..
                })
            )
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, FORMAT_MESSAGE));
        }
        match (disposition(sealed, event.is_ok()), event) {
            (kind @ (Record::Event | Record::SealEvent), Ok(event)) => {
                audit = sequence::inspect(audit, event.seq);
                out.events.push(event);
                if matches!(kind, Record::SealEvent) {
                    repair = TailRepair::Seal;
                }
            }
            (Record::BadLine, _) => out
                .bad_lines
                .push(String::from_utf8_lossy(line).into_owned()),
            (Record::StashTail, _) => {
                out.torn_last = Some(String::from_utf8_lossy(line).into_owned());
                repair = TailRepair::StashFrom(start);
            }
            _ => unreachable!("repair policy disagrees with decoder"),
        }
    }
    if !bytes.is_empty() && out.events.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, FORMAT_MESSAGE));
    }
    Ok((out, repair, audit))
}

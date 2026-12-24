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
    /// Estimated tokens the event adds to the context ([`context_tokens`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tok: Option<u64>,
    /// On an event that carries usage: the context's size in prompt tokens at that point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ctx: Option<u64>,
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
            tok: context_tokens(&body),
            ctx: None,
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
    /// The context's size after the last event, for the `ctx` of the next usage.
    ctx: Option<u64>,
}

impl EventLog {
    /// Open (or create) `path`, continuing strictly increasing record IDs.
    pub fn open(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let (next, ctx) = match std::fs::read(path) {
            Ok(bytes) => {
                let (read, repair, audit) = parse_events(&bytes)?;
                let next = next_after(audit)?;
                repair.apply(path, &bytes)?;
                (next, context_of(&read.events))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (1, None),
            Err(error) => return Err(error),
        };
        Self::append_to(path, next, ctx)
    }

    /// Open a log that [`read_for_append`] already read, without reading and decoding it again.
    ///
    /// A resume reads the whole log once to rebuild the session; decoding it a second time only to
    /// find the next sequence number and the tail to repair doubled the cost of resuming a long
    /// session. The plan is only trusted while the file is still the length it was read at: if
    /// anything appended to it in between, the log is read again from scratch.
    pub fn open_planned(path: &Path, plan: AppendPlan) -> io::Result<Self> {
        let unchanged = std::fs::metadata(path).is_ok_and(|meta| meta.len() == plan.len);
        if !unchanged {
            return Self::open(path);
        }
        let next = next_after(plan.audit)?;
        plan.repair.apply_tail(path, &plan.tail)?;
        Self::append_to(path, next, plan.ctx)
    }

    fn append_to(path: &Path, next: u64, ctx: Option<u64>) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            next: Some(next),
            ctx,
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
        let mut event = LogEvent::new(seq, body);
        self.ctx = context_after(self.ctx, &event.body);
        if event.body.usage().is_some() {
            event.ctx = self.ctx;
        }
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

/// The next sequence number after a log's audited numbering, or why the log cannot be appended to.
fn next_after(audit: sequence::Audit) -> io::Result<u64> {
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
    sequence::following(last).ok_or_else(exhausted)
}

/// What opening a log for append still has to do, worked out by the one read a resume makes.
pub struct AppendPlan {
    /// The log's length when it was read: the plan stands only while the file still has it.
    len: u64,
    repair: TailRepair,
    /// The bytes from the torn record on, when the repair is to stash and cut them.
    tail: Vec<u8>,
    audit: sequence::Audit,
    ctx: Option<u64>,
}

impl std::fmt::Debug for AppendPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppendPlan")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

/// Read a log once for a resume: its events, and the plan [`EventLog::open_planned`] appends with.
pub fn read_for_append(path: &Path) -> io::Result<(LogRead, AppendPlan)> {
    let bytes = std::fs::read(path)?;
    let (read, repair, audit) = parse_events(&bytes)?;
    let tail = match repair {
        TailRepair::StashFrom(start) => bytes[start..].to_vec(),
        TailRepair::None | TailRepair::Seal => Vec::new(),
    };
    let ctx = context_of(&read.events);
    Ok((
        read,
        AppendPlan {
            len: bytes.len() as u64,
            repair,
            tail,
            audit,
            ctx,
        },
    ))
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
        let tail = match self {
            Self::StashFrom(start) => &bytes[start..],
            Self::None | Self::Seal => &[],
        };
        self.apply_tail(path, tail)
    }

    /// The repair, given the bytes from the torn record to the end of the file (empty unless the
    /// repair stashes them).
    fn apply_tail(self, path: &Path, tail: &[u8]) -> io::Result<()> {
        match self {
            Self::None => Ok(()),
            Self::Seal => {
                let mut file = OpenOptions::new().append(true).open(path)?;
                file.write_all(b"\n")?;
                file.flush()
            }
            Self::StashFrom(start) => {
                stash_tail(path, tail)?;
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

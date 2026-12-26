//! Log writer and reader: the append-only JSONL file.
use serde::Serialize;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::log::event::journal::Journal;
use crate::log::event::*;

mod framing;
mod sequence;
use framing::{Record, disposition, record_bounds};

/// A log line: envelope plus payload.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogEvent {
    pub seq: u64,
    pub ts: String,
    /// Estimated tokens the event adds to the context ([`context_tokens`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tok: Option<u64>,
    /// On an event that carries usage: the context's size in prompt tokens at that point.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctx: Option<u64>,
    #[serde(flatten)]
    pub body: EventBody,
}

impl EventBody {
    /// An error row that is only a message: nothing to retry, no HTTP status.
    pub fn problem(location: &str, message: impl Into<String>) -> Self {
        EventBody::Error {
            location: location.into(),
            message: message.into(),
            retryable: false,
            status: None,
            attempt: None,
            retry_in_ms: None,
        }
    }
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
    journal: Journal,
    /// The same file for reading: payloads of appended events are read back from it.
    source: Option<Arc<LogFile>>,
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
        let (next, ctx) = match parse_log(path) {
            Ok(parsed) => {
                let next = next_after(parsed.audit)?;
                parsed.repair.apply(path, &parsed.tail)?;
                (next, context_of(&parsed.read.events))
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
        plan.repair.apply(path, &plan.tail)?;
        Self::append_to(path, next, plan.ctx)
    }

    fn append_to(path: &Path, next: u64, ctx: Option<u64>) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            journal: Journal::new(file),
            source: LogFile::open(path).ok().map(Arc::new),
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
        self.journal.write(&line)?;
        Ok(self.logged(&line).unwrap_or(event))
    }

    /// The event of a line just written, its large payloads left in the file. The running session
    /// then holds what a resumed one would. `None` when the event is small, or the file cannot
    /// say where the line is.
    fn logged(&self, line: &[u8]) -> Option<LogEvent> {
        if line.len() <= SLICE_MIN {
            return None;
        }
        let source = self.source.as_ref()?;
        let offset = source.size().ok()?.checked_sub(line.len() as u64)?;
        with_source(source, line, offset, || serde_json::from_slice(line)).ok()
    }

    /// fsync the log (end of a batch; a crash loses at most the in-flight step).
    pub fn sync(&mut self) -> io::Result<()> {
        self.journal.sync()
    }

    /// fsync the log a few milliseconds from now, on another thread. For a batch nothing outside
    /// the log depends on yet; the next [`EventLog::sync`] still waits for all of it.
    pub fn sync_soon(&mut self) {
        self.journal.sync_soon();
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
    let parsed = parse_log(path)?;
    let ctx = context_of(&parsed.read.events);
    Ok((
        parsed.read,
        AppendPlan {
            len: parsed.len,
            repair: parsed.repair,
            tail: parsed.tail,
            audit: parsed.audit,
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
    StashFrom(u64),
}

impl TailRepair {
    /// The repair, given the bytes from the torn record to the end of the file (empty unless the
    /// repair stashes them).
    fn apply(self, path: &Path, tail: &[u8]) -> io::Result<()> {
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
                file.set_len(start)?;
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
    parse_log(path).map(|parsed| parsed.read)
}

/// How much of a log is held while it is read. A longer line grows the buffer to fit.
const CHUNK: usize = 256 * 1024;

/// A log as read from its file, a chunk at a time.
struct Parsed {
    read: LogRead,
    /// How many bytes the file had.
    len: u64,
    repair: TailRepair,
    /// The bytes from the torn record on, when the repair is to stash and cut them.
    tail: Vec<u8>,
    audit: sequence::Audit,
}

fn parse_log(path: &Path) -> io::Result<Parsed> {
    let file = Arc::new(LogFile::open(path)?);
    let mut parsed = Parsed {
        read: LogRead::default(),
        len: 0,
        repair: TailRepair::None,
        tail: Vec::new(),
        audit: sequence::Audit::Increasing(0),
    };
    let mut buffer = vec![0u8; CHUNK];
    let mut filled = 0;
    // File offset of the first byte in the buffer.
    let mut offset = 0u64;
    loop {
        let read = match file.read_at(&mut buffer[filled..], offset + filled as u64) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        filled += read;
        let last = read == 0;
        let held = &buffer[..filled];
        let done = with_source(&file, held, offset, || parsed.records(held, offset, last))?;
        buffer.copy_within(done..filled, 0);
        filled -= done;
        offset += done as u64;
        if last {
            break;
        }
        if filled == buffer.len() {
            buffer.resize(buffer.len() * 2, 0);
        }
    }
    parsed.len = offset;
    if parsed.len > 0 && parsed.read.events.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, FORMAT_MESSAGE));
    }
    Ok(parsed)
}

impl Parsed {
    /// Take every record that ends in `bytes`, which start at `offset` in the file; at the `last`
    /// call also the one the file ends in without a newline. Returns how many bytes were taken.
    fn records(&mut self, bytes: &[u8], offset: u64, last: bool) -> io::Result<usize> {
        let mut cursor = 0;
        while cursor < bytes.len() {
            let start = cursor;
            // Jump to the newline, or to the last byte when there is none: what is skipped holds
            // no newline, so the record ends where it would when looked for from `start`.
            let near = memchr::memchr(b'\n', &bytes[start..])
                .map_or(bytes.len() - 1, |skipped| start + skipped);
            let (end, next) = record_bounds(bytes, near);
            let sealed = end < next;
            if !sealed && !last {
                return Ok(start);
            }
            cursor = next;
            if start < end {
                self.record(&bytes[start..end], offset + start as u64, sealed)?;
            }
        }
        Ok(cursor)
    }

    fn record(&mut self, line: &[u8], at: u64, sealed: bool) -> io::Result<()> {
        // A line the direct decoder refuses gets a second reading with everything in memory.
        let event = serde_json::from_slice::<LogEvent>(line)
            .or_else(|_| without_source(|| serde_json::from_slice::<LogEvent>(line)));
        if self.read.events.is_empty()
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
                self.audit = sequence::inspect(self.audit, event.seq);
                self.read.events.push(event);
                if matches!(kind, Record::SealEvent) {
                    self.repair = TailRepair::Seal;
                }
            }
            (Record::BadLine, _) => self
                .read
                .bad_lines
                .push(String::from_utf8_lossy(line).into_owned()),
            (Record::StashTail, _) => {
                self.read.torn_last = Some(String::from_utf8_lossy(line).into_owned());
                self.repair = TailRepair::StashFrom(at);
                self.tail = line.to_vec();
            }
            _ => unreachable!("repair policy disagrees with decoder"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

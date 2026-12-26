//! The published state of sessions: what each one is doing, for every reader outside it.
//!
//! `kelir state`, `kelir ls` and `kelir ls sessions` say the same thing because they all read it here. It
//! is derived by the reader, from the log and from which processes live, so a session spends nothing on
//! being watched and a dead one can still be described.

mod fold;
mod watch;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{BufRead as _, Seek as _};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use fold::{Fold, Last, OpenJob, Turn};
pub use watch::Watch;

use crate::ipc::job;
use crate::log::event::LogEvent;

/// The version of the line [`Seen::line`] makes. A field may be added without changing it.
pub const VERSION: u32 = 1;

/// The stored reading beside the log: its [`Top`] on one line, its fold on the next. A file of another
/// layout is rebuilt, never read.
const FILE: &str = "state.json";
const LAYOUT: u32 = 2;

pub const RUNNING: &str = "running";
pub const IDLE: &str = "idle";
pub const ENDED: &str = "ended";
pub const CRASHED: &str = "crashed";

/// The size and modification time of a log: what tells whether it was read already.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Stamp {
    size: u64,
    mtime_ns: u64,
}

impl Stamp {
    fn of(log: &Path) -> Option<Self> {
        let meta = std::fs::metadata(log).ok()?;
        let mtime = meta.modified().ok()?;
        let since = mtime.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some(Self {
            size: meta.len(),
            mtime_ns: u64::try_from(since.as_nanos()).unwrap_or(u64::MAX),
        })
    }
}

/// The first line of the stored file: whether it is still true, and the place of the session in its tree.
/// A listing needs this of every session and the fold only of the few it shows.
#[derive(Serialize, Deserialize)]
struct Top<'a> {
    layout: u32,
    stamp: Stamp,
    offset: u64,
    #[serde(borrow)]
    id: Cow<'a, str>,
    #[serde(borrow)]
    parent: Option<Cow<'a, str>>,
    settled: Cow<'a, BTreeMap<String, String>>,
}

/// The two lines of a stored file, the first one decoded.
fn split(stored: &[u8]) -> Option<(Top<'_>, &[u8])> {
    let end = memchr::memchr(b'\n', stored)?;
    let top: Top = serde_json::from_slice(&stored[..end]).ok()?;
    (top.layout == LAYOUT).then_some((top, &stored[end + 1..]))
}

/// How far a log was read, and what it said up to there.
#[derive(Debug, Clone)]
struct Reading {
    stamp: Stamp,
    /// Just after the last whole line read.
    offset: u64,
    fold: Fold,
}

impl Reading {
    fn from_stored(stored: &[u8]) -> Option<Self> {
        let (top, fold) = split(stored)?;
        Some(Self {
            stamp: top.stamp,
            offset: top.offset,
            fold: serde_json::from_slice(fold).ok()?,
        })
    }

    fn to_stored(&self) -> Option<Vec<u8>> {
        let top = Top {
            layout: LAYOUT,
            stamp: self.stamp,
            offset: self.offset,
            id: Cow::Borrowed(&self.fold.id),
            parent: self.fold.parent.as_deref().map(Cow::Borrowed),
            settled: Cow::Borrowed(&self.fold.settled),
        };
        let mut bytes = serde_json::to_vec(&top).ok()?;
        bytes.push(b'\n');
        serde_json::to_writer(&mut bytes, &self.fold).ok()?;
        Some(bytes)
    }

    /// Read what `log` says beyond `before` (all of it without one). The stamp is taken first, so a log
    /// that grows meanwhile just looks unread next time.
    fn after(before: Option<Reading>, log: &Path) -> Option<Self> {
        let stamp = Stamp::of(log)?;
        // A log only grows; a shorter one is another log.
        let mut reading = before
            .filter(|before| before.offset <= stamp.size)
            .unwrap_or(Self {
                stamp,
                offset: 0,
                fold: Fold::default(),
            });
        reading.stamp = stamp;
        let mut file = std::fs::File::open(log).ok()?;
        file.seek(std::io::SeekFrom::Start(reading.offset)).ok()?;
        let mut file = std::io::BufReader::with_capacity(64 * 1024, file);
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = file.read_until(b'\n', &mut line).ok()?;
            // A line without its end is still being written, or was cut by a crash.
            if line.last() != Some(&b'\n') {
                return Some(reading);
            }
            reading.offset += read as u64;
            if let Ok(event) = serde_json::from_slice::<LogEvent>(&line) {
                reading.fold.take(&event);
            }
        }
    }

    /// The reading of the session in `dir`: the stored one while the log is unchanged, otherwise that one
    /// continued, and stored again (best effort).
    fn load(dir: &Path) -> Option<Self> {
        let log = dir.join("events.jsonl");
        let stamp = Stamp::of(&log)?;
        let stored = std::fs::read(dir.join(FILE))
            .ok()
            .and_then(|bytes| Self::from_stored(&bytes));
        match stored {
            Some(stored) if stored.stamp == stamp => Some(stored),
            stored => Self::read_on(stored, dir, &log),
        }
    }

    /// Continue `stored` to the end of the log and store the result.
    fn read_on(stored: Option<Self>, dir: &Path, log: &Path) -> Option<Self> {
        let reading = Self::after(stored, log)?;
        if let Some(bytes) = reading.to_stored() {
            let _ = crate::sys::atomic::write_atomic_volatile(&dir.join(FILE), &bytes);
        }
        Some(reading)
    }
}

/// What the log of the session in `dir` says, or `None` when it does not say what session it is.
pub fn load(dir: &Path) -> Option<Fold> {
    Some(Reading::load(dir)?.fold).filter(Fold::known)
}

/// The place of a session in its tree. The rest stays undecoded until [`Head::fold`] asks for it.
pub struct Head {
    pub id: String,
    pub parent: Option<String>,
    /// How the children of this session ended, as its own log says.
    pub settled: BTreeMap<String, String>,
    rest: Rest,
}

enum Rest {
    Stored(Vec<u8>),
    Read(Box<Fold>),
}

impl Head {
    pub fn load(dir: &Path) -> Option<Self> {
        let stamp = Stamp::of(&dir.join("events.jsonl"))?;
        if let Ok(bytes) = std::fs::read(dir.join(FILE))
            && let Some((top, _)) = split(&bytes)
            && top.stamp == stamp
        {
            let (id, parent) = (top.id.into_owned(), top.parent.map(Cow::into_owned));
            let settled = top.settled.into_owned();
            return (!id.is_empty()).then_some(Self {
                id,
                parent,
                settled,
                rest: Rest::Stored(bytes),
            });
        }
        let fold = load(dir)?;
        Some(Self {
            id: fold.id.clone(),
            parent: fold.parent.clone(),
            settled: fold.settled.clone(),
            rest: Rest::Read(Box::new(fold)),
        })
    }

    /// Everything the log says.
    pub fn fold(self) -> Option<Fold> {
        match self.rest {
            Rest::Stored(bytes) => Some(Reading::from_stored(&bytes)?.fold),
            Rest::Read(fold) => Some(*fold),
        }
    }
}

/// A background job that is really running.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Job {
    pub id: String,
    pub cmd: String,
    pub started: String,
    pub pid: Option<u32>,
    /// The session that started it is gone, so nothing will report its end.
    pub left_behind: bool,
}

/// One session as it is now: what its log says and what is alive.
#[derive(Debug, Clone)]
pub struct Seen {
    pub fold: Fold,
    pub name: Option<String>,
    /// The session's process, while it lives.
    pub pid: Option<u32>,
    pub jobs: Vec<Job>,
    /// How the parent's log says this child ended (a killed child writes no end of its own).
    settled: Option<String>,
}

impl Seen {
    /// Look at the session in `dir`, whose log says `fold`. `settled` asks a parent how this child ended.
    pub fn new(
        fold: Fold,
        dir: &Path,
        name: Option<String>,
        settled: impl FnOnce(&str) -> Option<String>,
    ) -> Self {
        let pid = crate::features::names::holder(dir);
        let calls = crate::paths::calls_dir(dir);
        let jobs = fold
            .jobs
            .iter()
            .filter_map(|(id, open)| {
                let status = job::Status::read(&job::status_path(&calls, id))?;
                let status = job::observed_in(&calls, &status);
                (!status.settled()).then(|| Job {
                    id: id.clone(),
                    cmd: open.cmd.clone(),
                    started: open.started.clone(),
                    pid: status.pid,
                    left_behind: pid.is_none(),
                })
            })
            .collect();
        let settled = match (&fold.parent, pid) {
            (Some(parent), None) => settled(parent),
            _ => None,
        };
        Self {
            fold,
            name,
            pid,
            jobs,
            settled,
        }
    }

    /// `running` (a turn is under way), `idle` (alive between turns), `ended`, or `crashed` (gone in the
    /// middle of a turn that nothing settled).
    pub fn state(&self) -> &'static str {
        match (self.pid.is_some(), self.fold.turn.is_some()) {
            (true, true) => RUNNING,
            (true, false) => IDLE,
            (false, true) if self.settled.is_none() => CRASHED,
            (false, _) => ENDED,
        }
    }

    /// How the last thing the session did came out; `None` while it works, and after a crash. A child
    /// that is gone has no outcome until its parent recorded one: whoever polls for `done` may then
    /// count on the parent having the answer.
    pub fn outcome(&self) -> Option<&str> {
        match self.state() {
            RUNNING | CRASHED => None,
            ENDED if self.fold.parent.is_some() => self.settled.as_deref(),
            _ => self.settled.as_deref().or(self
                .fold
                .last
                .as_ref()
                .map(|last| last.outcome.as_str())),
        }
    }

    /// Whether anything of the session is still running.
    pub fn alive(&self) -> bool {
        self.pid.is_some() || !self.jobs.is_empty()
    }

    /// The session as one published line. `dir` is where a long final answer is stored.
    pub fn line(&self, dir: &Path) -> Value {
        let fold = &self.fold;
        json!({
            "v": VERSION,
            "id": fold.id,
            "name": self.name,
            "parent": fold.parent,
            "depth": fold.depth,
            "kind": fold.kind,
            "cwd": fold.cwd,
            "provider": fold.provider,
            "model": fold.model,
            "title": fold.title,
            "task": fold.task,
            "started": fold.started,
            "updated": fold.updated,
            "state": self.state(),
            "outcome": self.outcome(),
            "pid": self.pid,
            "turn": fold.turn,
            "last": fold.last.as_ref().map(|last| json!({
                "n": last.n,
                "outcome": last.outcome,
                "reason": last.reason,
                "final_text": last.final_text.as_ref().map(|text| text.resolve_text(dir).ok()),
                "ended": last.ended,
            })),
            "jobs": self.jobs,
            "error": fold.error,
            "steps": fold.steps,
            "tokens": fold.tokens(),
            "context": fold.tally.last.as_ref().map(|last| last.prompt),
            "cache_hit_ratio": fold.cache_hit_ratio(),
        })
    }
}

/// Session to name, for every readable name.
pub fn name_index() -> std::collections::HashMap<String, String> {
    crate::features::names::list()
        .into_iter()
        .filter_map(|row| row.entry.ok().map(|entry| (entry.session, row.name)))
        .collect()
}

/// The session `id` as it is now, or `None` when it has no log.
pub fn see(id: &str, name: Option<String>) -> Option<Seen> {
    let dir = crate::paths::session_dir(id);
    Some(Seen::new(load(&dir)?, &dir, name, |parent| {
        settled_in(parent, id)
    }))
}

/// How the log of `parent` says its child `child` ended.
fn settled_in(parent: &str, child: &str) -> Option<String> {
    load(&crate::paths::session_dir(parent))?
        .settled
        .remove(child)
}

#[cfg(test)]
mod tests;

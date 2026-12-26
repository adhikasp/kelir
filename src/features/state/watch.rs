//! Every session's state, kept current: what `kelir state --follow` polls.
//!
//! A poll asks the file system what changed and reads only that. It looks at processes only for the
//! sessions it last saw alive, because a dead one comes back by writing to its log.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::SystemTime;

use serde_json::Value;

use super::{Reading, Seen, Stamp, name_index};
use crate::paths::{session_dir, sessions_dir, sessions_newest_first};

#[derive(Default)]
struct Row {
    reading: Option<Reading>,
    name: Option<String>,
    alive: bool,
    /// A child that is gone and whose parent has not said yet how it ended.
    unsettled: bool,
    /// A hash of the line last made.
    line: Option<u64>,
}

/// The sessions followed and what was last said about each.
pub struct Watch {
    /// Follow only these; every session otherwise.
    only: Option<Vec<String>>,
    /// Give out sessions that are over at the first poll too.
    all: bool,
    rows: BTreeMap<String, Row>,
    sessions: Option<SystemTime>,
    names: Option<SystemTime>,
    first: bool,
    hasher: std::hash::RandomState,
}

fn changed(dir: &std::path::Path, last: &mut Option<SystemTime>) -> bool {
    let now = std::fs::metadata(dir).and_then(|meta| meta.modified()).ok();
    std::mem::replace(last, now) != now
}

impl Watch {
    pub fn new(only: Option<Vec<String>>, all: bool) -> Self {
        Self {
            all: all || only.is_some(),
            only,
            rows: BTreeMap::new(),
            sessions: None,
            names: None,
            first: true,
            hasher: std::hash::RandomState::new(),
        }
    }

    /// The published line of every session whose line changed since the last poll, oldest session first.
    /// The first poll gives the sessions that have something running, or all of them.
    pub fn poll(&mut self) -> Vec<Value> {
        let mut look: HashSet<String> = HashSet::new();
        let found = self.find_sessions();
        self.find_names(found, &mut look);
        let mut read = HashSet::new();
        for (id, row) in &mut self.rows {
            if row.alive {
                look.insert(id.clone());
            }
            if row.read(id, self.first) {
                read.insert(id.clone());
            }
        }
        // How a child ended is in its parent's log, which gains it after the child is gone.
        for (id, row) in &self.rows {
            let parent = row.reading.as_ref().and_then(|it| it.fold.parent.as_ref());
            if row.unsettled && parent.is_some_and(|parent| read.contains(parent)) {
                look.insert(id.clone());
            }
        }
        look.extend(read);
        let mut out = Vec::new();
        for id in self.rows.keys().cloned().collect::<Vec<_>>() {
            if look.contains(&id) {
                out.extend(self.look(&id));
            }
        }
        self.first = false;
        out
    }

    /// Whether there is a session that was not there before.
    fn find_sessions(&mut self) -> bool {
        let ids = match &self.only {
            Some(only) if self.first => only.clone(),
            None if changed(&sessions_dir(), &mut self.sessions) => sessions_newest_first(),
            _ => return false,
        };
        let there: HashSet<&String> = ids.iter().collect();
        self.rows.retain(|id, _| there.contains(id));
        let before = self.rows.len();
        for id in ids {
            self.rows.entry(id).or_default();
        }
        self.rows.len() > before
    }

    fn find_names(&mut self, found: bool, look: &mut HashSet<String>) {
        // A session can have been named before it was found.
        if !changed(&crate::features::names::dir(), &mut self.names) && !found {
            return;
        }
        let mut names: HashMap<String, String> = name_index();
        for (id, row) in &mut self.rows {
            let name = names.remove(id);
            if row.name != name {
                row.name = name;
                look.insert(id.clone());
            }
        }
    }

    /// See the session as it is now; its line if that differs from the last one.
    fn look(&mut self, id: &str) -> Option<Value> {
        let row = self.rows.get(id)?;
        let fold = row.reading.as_ref().map(|reading| &reading.fold)?;
        if !fold.known() {
            return None;
        }
        let dir = session_dir(id);
        let seen = Seen::new(fold.clone(), &dir, row.name.clone(), |parent| {
            match self.rows.get(parent).and_then(|row| row.reading.as_ref()) {
                Some(reading) => reading.fold.settled.get(id).cloned(),
                None => super::settled_in(parent, id),
            }
        });
        let line = seen.line(&dir);
        let quiet = self.first && !self.all && !seen.alive();
        let row = self.rows.get_mut(id)?;
        row.alive = seen.alive();
        row.unsettled = !seen.alive() && seen.fold.parent.is_some() && seen.outcome().is_none();
        let hash = std::hash::BuildHasher::hash_one(&self.hasher, line.to_string());
        let news = row.line.replace(hash) != Some(hash);
        (news && !quiet).then_some(line)
    }
}

impl Row {
    /// Read what the log gained, and say whether it gained anything. A stored reading is used and written
    /// only at the first poll: a running session's would be stale at once.
    fn read(&mut self, id: &str, first: bool) -> bool {
        let dir = session_dir(id);
        if first {
            self.reading = Reading::load(&dir);
            return self.reading.is_some();
        }
        let log = dir.join("events.jsonl");
        let before = self.reading.as_ref().map(|reading| reading.stamp);
        let now = Stamp::of(&log);
        if now.is_none() || now == before {
            return false;
        }
        self.reading = Reading::after(self.reading.take(), &log);
        true
    }
}

//! A per-session summary that `kelir ls` reads instead of the whole log.
//!
//! Listing hundreds of sessions by parsing every `events.jsonl` is slow and the
//! logs of ended sessions never change. Each session keeps `ls-summary.json`
//! beside its log, valid while the log's size and mtime are as recorded; a stale
//! or missing summary is rebuilt from the log and rewritten, best effort.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::features::children::cli::{Node, node_from};
use crate::log::event::{EventBody, LogEvent};

const FILE: &str = "ls-summary.json";

/// What `ls` needs from one session that does not depend on whether it is running.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Summary {
    size: u64,
    mtime_ns: u128,
    ended: bool,
    /// The usage state a running session reports (`""` while idle).
    tally_state: String,
    /// The node as it reads once the session is not running.
    node: Node,
    /// `(child session, outcome)` for every child this session saw settle.
    pub settled: Vec<(String, String)>,
}

impl Summary {
    pub fn ended(&self) -> bool {
        self.ended
    }

    pub fn parent(&self) -> Option<&str> {
        self.node.parent.as_deref()
    }

    /// The row for this session; `alive` says whether its socket answers.
    pub fn node(&self, alive: bool) -> Node {
        let mut node = self.node.clone();
        if alive {
            node.state = match self.tally_state.as_str() {
                "" => "idle".to_string(),
                other => other.to_string(),
            };
        }
        node
    }
}

fn stamp(log: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(log).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some((meta.len(), mtime.as_nanos()))
}

fn build(id: &str, events: &[LogEvent], size: u64, mtime_ns: u128) -> Option<Summary> {
    let node = node_from(id, events, false)?;
    let started: std::collections::HashMap<&str, &str> = events
        .iter()
        .filter_map(|event| match &event.body {
            EventBody::CallStarted(start) if start.kind == "child" => Some((
                start.id.as_str(),
                start.info.session.as_deref().unwrap_or_default(),
            )),
            _ => None,
        })
        .collect();
    let settled = events
        .iter()
        .filter_map(|event| match &event.body {
            EventBody::CallSettled(settle) if settle.kind == "child" => started
                .get(settle.id.as_str())
                .map(|session| (session.to_string(), settle.outcome.clone())),
            _ => None,
        })
        .collect();
    let tally = crate::provider::usage::Tally::from_events(events, Default::default());
    Some(Summary {
        size,
        mtime_ns,
        ended: matches!(
            events.last().map(|event| &event.body),
            Some(EventBody::SessionEnded { .. })
        ),
        tally_state: tally.state,
        node,
        settled,
    })
}

/// The summary of the session in `dir`: the stored one while the log is
/// unchanged, otherwise rebuilt (and stored). `None` when the log has no start.
pub fn load(id: &str, dir: &Path) -> Option<Summary> {
    let log = dir.join("events.jsonl");
    let (size, mtime_ns) = stamp(&log)?;
    let file = dir.join(FILE);
    if let Ok(text) = std::fs::read_to_string(&file)
        && let Ok(summary) = serde_json::from_str::<Summary>(&text)
        && summary.size == size
        && summary.mtime_ns == mtime_ns
    {
        return Some(summary);
    }
    let read = crate::log::event::read_events(&log).ok()?;
    // The stamp is taken before the read: a log that grows meanwhile just
    // looks stale next time.
    let summary = build(id, &read.events, size, mtime_ns)?;
    if let Ok(bytes) = serde_json::to_vec(&summary) {
        let _ = crate::sys::atomic::write_atomic(&file, &bytes);
    }
    Some(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_log(dir: &Path, events: &[LogEvent]) {
        let lines: Vec<String> = events
            .iter()
            .map(|event| serde_json::to_string(event).unwrap())
            .collect();
        std::fs::write(dir.join("events.jsonl"), lines.join("\n") + "\n").unwrap();
    }

    fn started() -> LogEvent {
        LogEvent::new(
            1,
            EventBody::SessionStarted {
                format: 1,
                id: "ses_a".into(),
                parent: Some("ses_up".into()),
                depth: 1,
                cwd: "work".into(),
                os: "linux".into(),
                kelir_version: "0.1.0".into(),
                provider: "p".into(),
                model: "m".into(),
                system: crate::log::event::SystemInfo {
                    text: "SYS".into(),
                    hash: "h".into(),
                },
                sources: vec![],
                tools: vec![],
                reasoning_effort: None,
                key_origin: None,
            },
        )
    }

    #[test]
    fn a_summary_is_stored_reused_and_rebuilt_when_the_log_changes() {
        let dir = tempfile::tempdir().unwrap();
        write_log(dir.path(), &[started()]);
        let first = load("ses_a", dir.path()).unwrap();
        assert_eq!(first.parent(), Some("ses_up"));
        assert!(!first.ended());
        assert!(dir.path().join(FILE).is_file());

        // An unchanged log is not read again: a stored summary the log
        // cannot explain is served as is.
        let mut stored: Summary =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(FILE)).unwrap()).unwrap();
        stored.node.task = "from the index".into();
        std::fs::write(dir.path().join(FILE), serde_json::to_vec(&stored).unwrap()).unwrap();
        assert_eq!(
            load("ses_a", dir.path()).unwrap().node(false).task,
            "from the index"
        );

        // A log that changed size is read again.
        let ended = LogEvent::new(
            2,
            EventBody::SessionEnded {
                reason: "done".into(),
            },
        );
        write_log(dir.path(), &[started(), ended]);
        let again = load("ses_a", dir.path()).unwrap();
        assert!(again.ended());
        assert_ne!(again.node(false).task, "from the index");
        assert_eq!(again.node(false).state, "ended");

        // A damaged summary is rebuilt, not trusted.
        std::fs::write(dir.path().join(FILE), b"{not json").unwrap();
        assert!(load("ses_a", dir.path()).unwrap().ended());
    }
}

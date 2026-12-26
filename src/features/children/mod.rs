//! Children as a CLI: the registry, the caps, the hand-off to a child process and the pieces of
//! `kelir run --child`, `kelir ls` and `kelir kill` that do not need the session.
//! There is no spawn tool.
//! A child is a `kelir` process the **session** starts on behalf of a `bash` call, so it lands in
//! the session's process group (Unix) or Job Object (Windows) and dies with it.

pub mod cli;
mod feature;
mod ls_index;
pub mod ops;

pub(crate) use feature::*;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::log::event::{EventBody, LogEvent, Payload};

pub const DEFAULT_MAX_DEPTH: u32 = 3;
pub const DEFAULT_MAX_CHILDREN: u32 = 10;
pub const DEFAULT_MAX_LIVE: u32 = 16;

/// The internal verb every child operation travels as (`op` says which).
pub const VERB: &str = "child";
/// The `from` of a request a session sends to its own loop.
pub const FROM_INTERNAL: &str = "child-internal";
pub const KIND_CHILD: &str = "child";
/// `kelir run --child` exit code for a start a cap refused.
pub const EXIT_REFUSED: u8 = 3;
/// How long a foreground `kelir run --child` waits for its answer.
pub const FOREGROUND_WAIT: Duration = Duration::from_secs(24 * 60 * 60);
/// A child that was admitted but never reported a pid is reaped after this.
const NO_PID_GRACE: Duration = Duration::from_secs(120);
pub const RESULT_LIMIT: usize = 1024 * 1024;

// ------------------------------------------------------------------ lineage

/// Who this session is in the tree: exported to its tool children.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lineage {
    pub root: String,
    pub parent: Option<String>,
    pub depth: u32,
    /// This session's own id (what a tool child's `KELIR_PARENT` is).
    pub me: String,
}

static LINEAGE: OnceLock<Lineage> = OnceLock::new();

/// Remember the lineage of the session in this process (once).
pub fn set_lineage(lineage: Lineage) {
    let _ = LINEAGE.set(lineage);
}

/// The environment a tool child gets, beside `KELIR_SOCK`/`KELIR_TOKEN`.
pub fn lineage_env() -> Vec<(&'static str, String)> {
    match LINEAGE.get() {
        Some(lineage) => vec![
            ("KELIR_ROOT", lineage.root.clone()),
            ("KELIR_PARENT", lineage.me.clone()),
            ("KELIR_DEPTH", lineage.depth.to_string()),
        ],
        None => Vec::new(),
    }
}

// --------------------------------------------------------------------- caps

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// The deepest a child may be (the root is 0).
    pub depth: u32,
    pub per_agent: u32,
    pub live: u32,
}

impl Default for Caps {
    fn default() -> Self {
        Caps {
            depth: DEFAULT_MAX_DEPTH,
            per_agent: DEFAULT_MAX_CHILDREN,
            live: DEFAULT_MAX_LIVE,
        }
    }
}

/// Why a start was refused: the message says which cap and the count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Depth { wanted: u32, cap: u32 },
    PerAgent { have: usize, cap: u32 },
    Live { have: usize, cap: u32 },
    UnknownParent,
}

impl Refusal {
    pub fn message(&self) -> String {
        match self {
            Refusal::Depth { wanted, cap } => format!(
                "refused: this child would be at depth {wanted}; the deepest allowed is {cap} \
                 (`[children] max_depth`; the root is depth 0). Do the work in this agent instead"
            ),
            Refusal::PerAgent { have, cap } => format!(
                "refused: this agent already has {have} live children (limit {cap}, \
                 `[children] max_per_agent`). Wait for one to finish or stop one with `kelir kill`"
            ),
            Refusal::Live { have, cap } => format!(
                "refused: this tree already has {have} live descendants (limit {cap}, \
                 `[children] max_live_descendants`). Wait for some to finish or stop one with `kelir kill`"
            ),
            Refusal::UnknownParent => {
                "refused: this agent is not in the root's registry (it may have settled)".into()
            }
        }
    }
}

// ----------------------------------------------------------------- registry

#[derive(Debug, Clone)]
pub struct Entry {
    pub child_id: String,
    pub session: String,
    pub parent: String,
    pub depth: u32,
    pub kind: String,
    pub background: bool,
    pub task: String,
    pub model: String,
    pub pid: Option<u32>,
    /// The child process's start time (ms since the epoch), set with the pid.
    pub started_ms: Option<u64>,
    pub outcome: Option<String>,
    /// A kill was aimed at it: the outcome it settles with.
    pub killed: bool,
    admitted: Instant,
    /// When the process was first seen gone without having been settled.
    dead_since: Option<Instant>,
}

impl Entry {
    pub fn live(&self) -> bool {
        self.outcome.is_none()
    }
}

#[derive(Debug, Clone)]
pub struct Admission {
    pub child_id: String,
    pub session: String,
    pub depth: u32,
}

pub struct NewChild<'a> {
    pub parent: &'a str,
    pub kind: &'a str,
    pub background: bool,
    pub task: &'a str,
    pub model: &'a str,
    pub session: String,
}

/// The root's record of every descendant. Pure data: the session writes the
/// events, this decides.
#[derive(Debug)]
pub struct Registry {
    root: String,
    caps: Caps,
    entries: Vec<Entry>,
}

impl Registry {
    pub fn new(root: &str, caps: Caps) -> Self {
        Registry {
            root: root.to_string(),
            caps,
            entries: Vec::new(),
        }
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    pub fn caps(&self) -> Caps {
        self.caps
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The depth of a session in this tree: the root is 0, a descendant is its entry's depth.
    pub fn depth_of(&self, session: &str) -> Option<u32> {
        if session == self.root {
            return Some(0);
        }
        self.entries
            .iter()
            .find(|entry| entry.session == session && entry.live())
            .map(|entry| entry.depth)
    }

    pub fn live_descendants(&self) -> usize {
        self.entries.iter().filter(|entry| entry.live()).count()
    }

    pub fn live_children_of(&self, session: &str) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.live() && entry.parent == session)
            .count()
    }

    /// Check the caps and, if they allow it, take the slot. One call, so two
    /// starts racing for the last slot cannot both get it.
    pub fn admit(&mut self, new: NewChild<'_>) -> Result<Admission, Refusal> {
        let parent_depth = self.depth_of(new.parent).ok_or(Refusal::UnknownParent)?;
        let depth = parent_depth + 1;
        if depth > self.caps.depth {
            return Err(Refusal::Depth {
                wanted: depth,
                cap: self.caps.depth,
            });
        }
        let mine = self.live_children_of(new.parent);
        if mine >= self.caps.per_agent as usize {
            return Err(Refusal::PerAgent {
                have: mine,
                cap: self.caps.per_agent,
            });
        }
        let live = self.live_descendants();
        if live >= self.caps.live as usize {
            return Err(Refusal::Live {
                have: live,
                cap: self.caps.live,
            });
        }
        let child_id = format!("chd_{}", crate::sys::trust::random_hex(16));
        self.entries.push(Entry {
            child_id: child_id.clone(),
            session: new.session.clone(),
            parent: new.parent.to_string(),
            depth,
            kind: new.kind.to_string(),
            background: new.background,
            task: new.task.to_string(),
            model: new.model.to_string(),
            pid: None,
            started_ms: None,
            outcome: None,
            killed: false,
            admitted: Instant::now(),
            dead_since: None,
        });
        Ok(Admission {
            child_id,
            session: new.session,
            depth,
        })
    }

    /// Record the child's pid and start time once its process exists.
    pub fn up(&mut self, child_id: &str, pid: u32, started_ms: Option<u64>) -> bool {
        match self.find_mut(child_id) {
            // Once: a child's pid is told by its starter, then it stays.
            Some(entry) if entry.live() && entry.pid.is_none() => {
                entry.pid = Some(pid);
                entry.started_ms = started_ms;
                true
            }
            _ => false,
        }
    }

    /// Settle a child (first time only). A child a kill was aimed at settles
    /// `killed` whatever its exit looked like.
    pub fn settle(&mut self, child_id: &str, outcome: &str) -> Option<Entry> {
        let entry = self.find_mut(child_id)?;
        if !entry.live() {
            return None;
        }
        let outcome = if entry.killed { "killed" } else { outcome };
        entry.outcome = Some(outcome.to_string());
        Some(entry.clone())
    }

    /// Settle every live child `alive` says is gone (or never got a pid in time): a crashed child
    /// must not leak its slot. Returns what was reaped.
    pub fn reap(&mut self, alive: &dyn Fn(&Entry) -> bool, grace: Duration) -> Vec<Entry> {
        let mut reaped = Vec::new();
        for entry in &mut self.entries {
            if !entry.live() {
                continue;
            }
            let gone = match entry.pid {
                Some(_) if alive(entry) => {
                    entry.dead_since = None;
                    false
                }
                Some(_) => {
                    let since = *entry.dead_since.get_or_insert_with(Instant::now);
                    entry.killed || since.elapsed() >= grace
                }
                None => entry.admitted.elapsed() > NO_PID_GRACE,
            };
            if gone {
                entry.outcome = Some(if entry.killed { "killed" } else { "lost" }.into());
                reaped.push(entry.clone());
            }
        }
        reaped
    }

    pub fn get(&self, child_id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.child_id == child_id)
    }

    fn find_mut(&mut self, child_id: &str) -> Option<&mut Entry> {
        self.entries
            .iter_mut()
            .find(|entry| entry.child_id == child_id)
    }

    /// Everything below `session`, nearest first.
    pub fn descendants_of(&self, session: &str) -> Vec<&Entry> {
        let mut out: Vec<&Entry> = Vec::new();
        let mut frontier = vec![session.to_string()];
        while let Some(parent) = frontier.pop() {
            for entry in self.entries.iter().filter(|entry| entry.parent == parent) {
                if out.iter().any(|seen| seen.child_id == entry.child_id) {
                    continue;
                }
                out.push(entry);
                frontier.push(entry.session.clone());
            }
        }
        out
    }

    /// Is `target` a (live or settled) descendant of `ancestor`?
    pub fn is_descendant(&self, ancestor: &str, target: &str) -> bool {
        self.descendants_of(ancestor)
            .iter()
            .any(|entry| entry.session == target || entry.child_id == target)
    }

    pub fn mark_killed(&mut self, child_id: &str) -> Option<Entry> {
        let entry = self.find_mut(child_id)?;
        if !entry.live() {
            return None;
        }
        entry.killed = true;
        Some(entry.clone())
    }

    /// Rebuild the live entries a log still holds as unsettled, as `lost`: a resumed root cannot
    /// authenticate or reach what an earlier process started.
    pub fn from_log(root: &str, caps: Caps, events: &[LogEvent]) -> (Registry, Vec<Entry>) {
        let mut registry = Registry::new(root, caps);
        let mut open: Vec<Entry> = Vec::new();
        for event in events {
            match &event.body {
                EventBody::CallStarted(start) if start.kind == "child" => {
                    let info = &start.info;
                    open.push(Entry {
                        child_id: start.id.clone(),
                        session: info.session.clone().unwrap_or_default(),
                        parent: info.parent.clone().unwrap_or_default(),
                        depth: info.depth.unwrap_or(0),
                        kind: info.name.clone(),
                        background: info.background.unwrap_or(false),
                        task: info
                            .input
                            .as_ref()
                            .and_then(Payload::inline_str)
                            .unwrap_or_default()
                            .into_owned(),
                        model: info.model.clone().unwrap_or_default(),
                        pid: None,
                        started_ms: None,
                        outcome: None,
                        killed: false,
                        admitted: Instant::now(),
                        dead_since: None,
                    });
                }
                EventBody::CallSettled(settle) if settle.kind == "child" => {
                    open.retain(|entry| entry.child_id != settle.id);
                }
                _ => {}
            }
        }
        for entry in &mut open {
            entry.outcome = Some("lost".into());
        }
        registry.entries = open.clone();
        (registry, open)
    }
}

/// A registry several threads may use: every call takes the lock, so the cap
/// arithmetic is atomic.
#[derive(Debug, Clone)]
pub struct Shared(Arc<Mutex<Registry>>);

impl Shared {
    pub fn new(registry: Registry) -> Self {
        Shared(Arc::new(Mutex::new(registry)))
    }

    pub fn with<T>(&self, work: impl FnOnce(&mut Registry) -> T) -> T {
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        work(&mut guard)
    }
}

// ----------------------------------------------------------------- liveness

/// Milliseconds since the epoch for a process start time.
pub fn millis(time: std::time::SystemTime) -> u64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// The start time of `pid` in ms, when the platform can say.
pub fn start_ms(pid: u32) -> Option<u64> {
    crate::sys::proc::start_time(pid).map(millis)
}

/// Is `pid` the process that started at `started_ms`, and still running? A
/// recycled pid (a different start time) and a zombie both read as gone.
pub fn process_alive(pid: u32, started_ms: Option<u64>) -> bool {
    if pid == 0 {
        return false;
    }
    if !crate::sys::proc::alive(pid) {
        return false;
    }
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        && let Some(after) = stat.rsplit_once(')').map(|(_, rest)| rest)
        && after.trim_start().starts_with('Z')
    {
        return false;
    }
    match (started_ms, start_ms(pid)) {
        (Some(was), Some(now)) => was.abs_diff(now) <= 2_000,
        // The platform cannot say (macOS) or the process is not ours to look
        // at: liveness is all there is.
        _ => true,
    }
}

/// Kill a registered process tree. The pid comes from the registry (the spawner
/// reported it) or from a session's owner file, never from a caller's guess;
/// its start time must still match. On Unix the registered child leads its own
/// process group, but the tree is killed by pid + identity so a root session
/// that inherited its parent's group is handled by the same path. Windows uses
/// the same `terminate_tree` walk as the rest of kelir.
pub fn kill_registered(pid: u32, started_ms: Option<u64>) -> bool {
    crate::sys::proc::kill_tree(pid, started_ms)
}

// ----------------------------------------------------------------- hand-off

/// What a spawner tells a child host over its stdin pipe. Holds secrets
/// (`root_token`), so `Debug` leaves it out.
#[derive(Clone, Serialize, Deserialize)]
pub struct Handoff {
    pub kind: String,
    pub child_id: String,
    pub session: String,
    pub task: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    pub cwd: String,
    pub parent: String,
    pub parent_pid: u32,
    #[serde(default)]
    pub parent_start_ms: Option<u64>,
    pub depth: u32,
    pub root: String,
    pub root_sock: String,
    pub root_token: String,
}

impl std::fmt::Debug for Handoff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handoff")
            .field("kind", &self.kind)
            .field("child_id", &self.child_id)
            .field("session", &self.session)
            .field("parent", &self.parent)
            .field("depth", &self.depth)
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

/// How a child host reaches the root: kept in memory, never exported.
#[derive(Clone)]
pub struct RootChannel {
    pub sock: String,
    pub token: String,
}

impl std::fmt::Debug for RootChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RootChannel")
            .field("sock", &self.sock)
            .finish_non_exhaustive()
    }
}

/// A started child host: the process, its group, and the pipe its answer comes
/// back on.
pub struct Host {
    pub child: tokio::process::Child,
    pub group: crate::sys::proc::ProcessGroup,
    pub pid: u32,
}

/// Start `kelir child-host` for `handoff` and give it the hand-off on stdin.
pub async fn spawn_host(handoff: &Handoff, stderr_to: &Path) -> Result<Host, String> {
    use tokio::io::AsyncWriteExt as _;
    let binary = crate::util::self_binary()?;
    let mut command = crate::sys::runner::tokio_command(binary);
    command
        .arg("child-host")
        .current_dir(&handoff.cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true);
    // A tool call's lineage is not the child's: it is told its own.
    for name in [
        "KELIR_SOCK",
        "KELIR_TOKEN",
        "KELIR_ROOT",
        "KELIR_PARENT",
        "KELIR_DEPTH",
        "KELIR_CALL_ID",
        "KELIR_SESSION_DIR",
    ] {
        command.env_remove(name);
    }
    match std::fs::File::create(stderr_to) {
        Ok(file) => {
            command.stderr(std::process::Stdio::from(file));
        }
        Err(_) => {
            command.stderr(std::process::Stdio::null());
        }
    }
    #[cfg(windows)]
    let group = crate::sys::runner::job(&format!("kelir-child-{}", handoff.child_id))?;
    #[cfg(not(windows))]
    let group = crate::sys::runner::job("")?;
    let mut child = crate::sys::runner::start_with_group(&mut command, &group)
        .map_err(|error| format!("cannot start the child: {error}"))?;
    let Some(pid) = child.id() else {
        return Err("the child exited at once".into());
    };
    if let Err(error) = group.spawned(pid) {
        let _ = child.kill().await;
        return Err(error);
    }
    let mut stdin = child.stdin.take().ok_or("the child has no stdin")?;
    let mut line = serde_json::to_string(handoff)
        .map_err(|error| format!("cannot serialise the hand-off: {error}"))?;
    line.push('\n');
    if let Err(error) = stdin.write_all(line.as_bytes()).await {
        group.kill();
        return Err(format!("cannot hand the child its task: {error}"));
    }
    let _ = stdin.flush().await;
    drop(stdin);
    Ok(Host { child, group, pid })
}

pub fn read_handoff() -> Result<Handoff, String> {
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|error| format!("cannot read the hand-off: {error}"))?;
    serde_json::from_str(line.trim()).map_err(|error| format!("bad hand-off: {error}"))
}

/// Is the parent still there? Polled by a child host: a hard-killed parent
/// cannot signal its children, so they leave when it does.
pub fn parent_alive(handoff: &Handoff) -> bool {
    process_alive(handoff.parent_pid, handoff.parent_start_ms)
}

/// A child of this session settled: queued as a [`crate::core::verbs::Verb::Child`]
/// and applied at the next boundary.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildNote {
    pub child_id: String,
    pub session: String,
    pub parent: String,
    pub depth: u32,
    pub background: bool,
    pub outcome: String,
    pub exit_code: Option<i32>,
    pub result: String,
}

// --------------------------------------------------------------- the answer

/// The answer to a `kelir run --child` call, as the session
/// sends it and the CLI prints it.
pub fn answer(child_id: &str, session: &str, outcome: &str, exit_code: i32, result: &str) -> Value {
    let (text, truncated) = crate::util::truncate_bytes_boundary(result, RESULT_LIMIT);
    json!({
        "child_id": child_id,
        "session": session,
        "outcome": outcome,
        "exit_code": exit_code,
        "result": text,
        "truncated": truncated,
    })
}

/// `text` cut to at most `max` bytes on a character boundary. `text` for a request line to
/// the root, which reads at most 64 KB of one: cut on a character boundary with a marker.
pub fn clip(text: &str, max: usize) -> String {
    let (kept, cut) = crate::util::truncate_bytes_boundary(text, max);
    if cut {
        format!("{kept} … [cut]")
    } else {
        kept.to_string()
    }
}

pub fn outcome_of(exit_code: i32, signalled: bool) -> &'static str {
    if signalled {
        "killed"
    } else if exit_code == 0 {
        "done"
    } else {
        "error"
    }
}

pub fn succeeded(outcome: &str) -> bool {
    matches!(outcome, "done" | "paused")
}

/// A short, one-line form of a task for `ls` and the events' readers.
/// The directory of a child's session.
pub fn session_dir(session: &str) -> PathBuf {
    crate::paths::session_dir(session)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new<'a>(parent: &'a str, session: &str) -> NewChild<'a> {
        NewChild {
            parent,
            kind: KIND_CHILD,
            background: true,
            task: "work",
            model: "m",
            session: session.to_string(),
        }
    }

    fn new_registry(caps: Caps) -> Registry {
        Registry::new("root", caps)
    }

    #[test]
    fn admission_enforces_depth_per_agent_and_root_caps() {
        let mut registry = new_registry(Caps::default());
        let first = registry.admit(new("root", "c1")).unwrap();
        assert_eq!(first.depth, 1);
        let second = registry.admit(new("c1", "c2")).unwrap();
        assert_eq!(second.depth, 2);
        let third = registry.admit(new("c2", "c3")).unwrap();
        assert_eq!(third.depth, 3);
        let refused = registry.admit(new("c3", "c4")).unwrap_err();
        assert_eq!(refused, Refusal::Depth { wanted: 4, cap: 3 });
        assert!(refused.message().contains("depth 4"));
        assert!(refused.message().contains("[children] max_depth"));
        assert_eq!(registry.live_descendants(), 3, "a refusal takes no slot");

        let mut registry = new_registry(Caps::default());
        for index in 0..10 {
            registry.admit(new("root", &format!("c{index}"))).unwrap();
        }
        let refused = registry.admit(new("root", "c10")).unwrap_err();
        assert_eq!(refused, Refusal::PerAgent { have: 10, cap: 10 });
        assert!(refused.message().contains("10 live children"));
        // Another agent has its own ten.
        registry.admit(new("c0", "d0")).unwrap();

        let mut registry = new_registry(Caps::default());
        for index in 0..10 {
            registry.admit(new("root", &format!("c{index}"))).unwrap();
        }
        for index in 0..6 {
            registry.admit(new("c0", &format!("d{index}"))).unwrap();
        }
        assert_eq!(registry.live_descendants(), 16);
        let refused = registry.admit(new("c1", "x")).unwrap_err();
        assert_eq!(refused, Refusal::Live { have: 16, cap: 16 });
        assert!(refused.message().contains("16 live descendants"));
    }

    #[test]
    fn settling_and_reaping_free_slots_at_the_right_time() {
        let caps = Caps {
            depth: 3,
            per_agent: 1,
            live: 16,
        };
        let mut registry = new_registry(caps);
        let first = registry.admit(new("root", "c1")).unwrap();
        assert!(registry.admit(new("root", "c2")).is_err());
        assert!(registry.settle(&first.child_id, "done").is_some());
        assert!(
            registry.settle(&first.child_id, "done").is_none(),
            "a child settles once"
        );
        registry.admit(new("root", "c2")).unwrap();

        let mut registry = new_registry(Caps::default());
        let first = registry.admit(new("root", "c1")).unwrap();
        registry.settle(&first.child_id, "done");
        assert_eq!(
            registry.admit(new("c1", "c2")).unwrap_err(),
            Refusal::UnknownParent
        );
        assert_eq!(
            registry.admit(new("nobody", "c2")).unwrap_err(),
            Refusal::UnknownParent
        );

        let mut registry = new_registry(caps);
        let first = registry.admit(new("root", "c1")).unwrap();
        registry.up(&first.child_id, 4242, Some(1));
        assert!(registry.reap(&|_| true, Duration::ZERO).is_empty());
        // Seen gone, but not for long enough: its starter may still settle it.
        assert!(
            registry
                .reap(&|_| false, Duration::from_secs(60))
                .is_empty()
        );
        let reaped = registry.reap(&|_| false, Duration::ZERO);
        assert_eq!(reaped.len(), 1);
        assert_eq!(reaped[0].outcome.as_deref(), Some("lost"));
        registry.admit(new("root", "c2")).unwrap();
        // A child that crashed is reaped by liveness and frees its slot at once; a child whose
        // starter has settled it keeps its grace period.
        let mut registry = new_registry(caps);
        let crashed = registry.admit(new("root", "c1")).unwrap();
        registry.up(&crashed.child_id, 4242, Some(1));
        assert!(
            registry
                .reap(&|entry| entry.pid == Some(4242), Duration::from_secs(60))
                .is_empty(),
            "a live process is never reaped"
        );
        assert_eq!(registry.reap(&|_| false, Duration::ZERO).len(), 1);
        registry.admit(new("root", "c2")).unwrap();
    }

    #[test]
    fn kill_marks_the_outcome_and_reaps_at_once() {
        let mut registry = new_registry(Caps::default());
        let finished = registry.admit(new("root", "c1")).unwrap();
        let killed = registry.admit(new("root", "c2")).unwrap();
        registry.up(&finished.child_id, 1, None);
        registry.up(&killed.child_id, 2, None);
        registry.mark_killed(&killed.child_id).unwrap();
        let reaped = registry.reap(&|_| false, Duration::from_secs(60));
        assert_eq!(reaped.len(), 1);
        assert_eq!(reaped[0].child_id, killed.child_id);
        assert_eq!(reaped[0].outcome.as_deref(), Some("killed"));
        // Its starter settles it with the real outcome inside the grace.
        assert_eq!(
            registry
                .settle(&finished.child_id, "done")
                .unwrap()
                .outcome
                .as_deref(),
            Some("done")
        );
        let mut registry = new_registry(Caps::default());
        let first = registry.admit(new("root", "c1")).unwrap();
        registry.mark_killed(&first.child_id).unwrap();
        let settled = registry.settle(&first.child_id, "error").unwrap();
        assert_eq!(settled.outcome.as_deref(), Some("killed"));
    }

    #[test]
    fn concurrent_admissions_never_pass_the_cap() {
        let shared = Shared::new(new_registry(Caps {
            depth: 3,
            per_agent: 7,
            live: 16,
        }));
        let admitted = Arc::new(Mutex::new(0usize));
        let handles: Vec<_> = (0..16)
            .map(|index| {
                let shared = shared.clone();
                let admitted = admitted.clone();
                std::thread::spawn(move || {
                    let result =
                        shared.with(|registry| registry.admit(new("root", &format!("c{index}"))));
                    if result.is_ok() {
                        *admitted.lock().unwrap() += 1;
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(*admitted.lock().unwrap(), 7);
        assert_eq!(shared.with(|registry| registry.live_descendants()), 7);
    }

    /// Handoff and RootChannel hold the root token; their `Debug` must not.
    #[test]
    fn handoff_debug_output_has_no_root_token() {
        const TOKEN: &str = "CANARY-ROOT-TOKEN";
        let handoff = Handoff {
            kind: KIND_CHILD.into(),
            child_id: "chd_1".into(),
            session: "ses_1".into(),
            task: "t".into(),
            model: None,
            provider: None,
            cwd: ".".into(),
            parent: "ses_0".into(),
            parent_pid: 1,
            parent_start_ms: None,
            depth: 1,
            root: "ses_0".into(),
            root_sock: "sock".into(),
            root_token: TOKEN.into(),
        };
        let shown = format!(
            "{handoff:?} {:?}",
            RootChannel {
                sock: "s".into(),
                token: TOKEN.into(),
            }
        );
        assert!(!shown.contains("CANARY"), "{shown}");
    }

    #[test]
    fn a_resumed_root_finds_the_unsettled_children_lost() {
        let started = |child: &str, seq: u64| {
            LogEvent::new(
                seq,
                crate::log::event::call_start(
                    child.to_string(),
                    "child",
                    crate::log::event::CallInfo {
                        session: Some(format!("ses_{child}")),
                        parent: Some("root".into()),
                        depth: Some(1),
                        background: Some(true),
                        model: Some("m".into()),
                        name: KIND_CHILD.into(),
                        input: Some("t".into()),
                        ..crate::log::event::CallInfo::default()
                    },
                ),
            )
        };
        let settled = LogEvent::new(
            3,
            crate::log::event::call_settle(
                "a",
                "child",
                "done",
                crate::log::event::CallSettle {
                    exit_code: Some(0),
                    result: Some("ok".into()),
                    ..crate::log::event::CallSettle::default()
                },
            ),
        );
        let events = vec![started("a", 1), started("b", 2), settled];
        let (registry, lost) = Registry::from_log("root", Caps::default(), &events);
        assert_eq!(lost.len(), 1);
        assert_eq!(lost[0].child_id, "b");
        assert_eq!(
            registry.live_descendants(),
            0,
            "nothing is live after a resume"
        );
    }

    #[test]
    fn a_live_process_is_not_its_recycled_pid() {
        let me = std::process::id();
        let started = start_ms(me);
        assert!(process_alive(me, started));
        if let Some(started) = started {
            assert!(!process_alive(me, Some(started + 60_000)), "a recycled pid");
        }
        assert!(!process_alive(0, None));
    }

    #[test]
    fn outcomes_follow_the_exit() {
        assert_eq!(outcome_of(0, false), "done");
        assert_eq!(outcome_of(1, false), "error");
        assert_eq!(outcome_of(0, true), "killed");
        assert!(succeeded("done") && succeeded("paused") && !succeeded("error"));
    }

    #[test]
    fn descendants_are_found_by_session_or_child_id_and_only_below_the_asker() {
        let mut registry = new_registry(Caps::default());
        let a = registry.admit(new("root", "a")).unwrap();
        let b = registry.admit(new("a", "b")).unwrap();
        registry.admit(new("root", "z")).unwrap();
        assert!(registry.is_descendant("root", "b"));
        assert!(registry.is_descendant("a", "b"));
        assert!(registry.is_descendant("a", &b.child_id));
        assert!(!registry.is_descendant("a", "z"), "z is a's cousin");
        assert!(
            !registry.is_descendant("b", "a"),
            "up the tree is not below"
        );
        assert_eq!(registry.descendants_of("a").len(), 1);
        assert_eq!(registry.descendants_of("root").len(), 3);

        // A child's pid is told once; a second `up` cannot re-point it.
        assert!(registry.up(&a.child_id, 100, Some(1)));
        assert!(!registry.up(&a.child_id, 200, Some(2)));
        assert_eq!(registry.get(&a.child_id).unwrap().pid, Some(100));
    }
}

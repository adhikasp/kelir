//! What a client hands the core to start a session: plain settings, never parsed arguments.
//! The command line, the terminal UI and `kelir channel` all start one through [`Options`].

use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::core::ui::{ModelRow, SkillInfo, View};
use crate::ipc::Incoming;
use crate::log::event::EventBody;

/// The settings every way of starting a session shares.
#[derive(Debug, Clone, Default)]
pub struct Common {
    pub model: Option<String>,
    pub provider: Option<String>,
    pub cwd: Option<PathBuf>,
    pub config: Option<PathBuf>,
    /// Overrides the config's `max_steps`; `0` means no cap.
    pub max_steps: Option<u32>,
}

/// One session, as its client asked for it.
pub struct Options {
    /// Print the event stream and a result line on stdout.
    pub json: bool,
    /// Print only the final answer on stdout.
    pub ask: bool,
    /// Stay up between turns.
    pub keep: bool,
    pub common: Common,
    /// The task words; empty for a session whose first turn a person starts.
    pub task: Vec<String>,
    /// Continue this session (id or unique prefix) from its log.
    pub resume: Option<String>,
    /// The id a fresh session takes; otherwise one is minted.
    pub id: Option<String>,
    /// This process is a child session: who started it, where the root is.
    pub child: Option<crate::features::children::Handoff>,
    /// Who the first task is recorded as coming from.
    pub task_from: &'static str,
    /// The first turn's step cap, over the config's.
    pub step_cap: Option<u32>,
    /// Sources recorded ahead of the first task.
    pub sources: Vec<EventBody>,
    /// A wall clock for the whole session.
    pub deadline: Option<(Duration, Arc<dyn Deadline>)>,
    /// The interactive front end, when there is one.
    pub front: Option<Front>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            json: false,
            ask: false,
            keep: false,
            common: Common::default(),
            task: Vec::new(),
            resume: None,
            id: None,
            child: None,
            task_from: "cli",
            step_cap: None,
            sources: Vec::new(),
            deadline: None,
            front: None,
        }
    }
}

/// What a client does when its session runs past its wall clock.
pub trait Deadline: Send + Sync {
    /// The deadline passed: the session is being told to stop.
    fn passed(&self);
    /// The session did not end by itself: record it and leave the process.
    fn force(self: Arc<Self>) -> Pin<Box<dyn Future<Output = ()> + Send>>;
}

/// Starts the interactive front end beside the loop. The task it returns resolves when the person
/// leaves: `true` asks for a fresh session (`/new`).
pub type Front = Box<dyn FnOnce(FrontStart) -> Result<JoinHandle<bool>, String> + Send>;

/// All a front end gets: what the session shows, a way to send it verbs, and what to draw first.
pub struct FrontStart {
    pub views: mpsc::UnboundedReceiver<View>,
    pub to_views: mpsc::UnboundedSender<View>,
    pub verbs: mpsc::UnboundedSender<Incoming>,
    /// The session's token: its verbs carry it from memory.
    pub token: String,
    pub id: String,
    pub dir: PathBuf,
    pub cwd: PathBuf,
    pub provider: String,
    pub model: String,
    /// One line about the model's window, when it needs saying.
    pub window_note: Option<String>,
    pub max_steps: Option<u32>,
    /// `Some` on a resume: the turns the log holds, and whether one was cut off.
    pub resumed: Option<(u64, bool)>,
    pub title: Option<String>,
    pub models: Vec<ModelRow>,
    pub skills: Vec<SkillInfo>,
}

//! The TUI's state. Every row on screen comes from the events applied here;
//! the transcript is owned by the app and rewrapped on resize, so the terminal
//! never drops or reflows a prompt or an answer.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use ratatui::text::Line;
use tokio::sync::{mpsc, oneshot};

use crate::features::attachments;
use crate::features::herdr;
use crate::ipc::{Incoming, Request};
use crate::tui::activity::{self, Activity, Kind};
use crate::tui::commands::{self, Action, Parsed};
use crate::tui::complete::{Catalogue, Completion, SkillInfo};
use crate::tui::editor::{Chip, Editor, Key, Outcome};
use crate::tui::markdown::Stream;
use crate::tui::theme::Theme;
use crate::tui::tools_view::{self, CallLine};

use super::keys::Press;
use super::view;

use super::{Status, View};

mod entry;
mod events;
mod input;
mod layout;
mod panels;

/// The two voices of a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    You,
    Kelir,
}

impl Speaker {
    pub(in crate::tui) fn label(self) -> &'static str {
        match self {
            Self::You => "You",
            Self::Kelir => "Kelir",
        }
    }
}

/// One transcript item. Source text is kept so a resize can reflow every row
/// from the event that made it: nothing is lost and nothing is written twice.
#[derive(Debug, Clone)]
pub enum Entry {
    /// Assistant prose, rendered as markdown at the current width.
    Markdown(String),
    /// The human's own words.
    User(String),
    /// A change of speaker, rendered once rather than before every paragraph.
    Speaker(Speaker),
    Plain(String),
    Dim(String),
    Error(String),
    /// A settled slice of a long stream: source text plus its rows at `width`.
    /// Re-rendering on every delta would be quadratic; resize re-renders once.
    Settled {
        text: String,
        width: usize,
        lines: Vec<Line<'static>>,
    },
    /// A settled tool call (one line plus a failure tail).
    Call(CallLine),
}

impl Entry {
    pub(super) fn text(&self) -> String {
        match self {
            Self::Markdown(text)
            | Self::User(text)
            | Self::Plain(text)
            | Self::Dim(text)
            | Self::Error(text) => text.clone(),
            Self::Speaker(speaker) => speaker.label().into(),
            Self::Settled { text, .. } => text.clone(),
            Self::Call(call) => call.head.clone(),
        }
    }
}

pub struct App {
    pub editor: Editor,
    pub theme: Theme,
    pub activity: Activity,
    pub status: Status,
    pub width: usize,
    pub height: usize,
    /// The transcript's source entries, in event order.
    entries: Vec<Entry>,
    /// The entries rendered at `width`: the viewport is a window over these rows.
    pub cached_rows: Vec<Line<'static>>,
    /// Speaker changes indexed by rendered row, for context when a heading
    /// has scrolled off the top of the pane.
    speaker_rows: Vec<(usize, Speaker)>,
    /// Rows of the block still streaming, rendered from `draft`. They replace
    /// the last markdown entry until the assistant message settles.
    draft: String,
    draft_entry: Option<usize>,
    draft_rows: std::ops::Range<usize>,
    speaker: Option<Speaker>,
    /// The markdown splitter for the block currently streaming.
    stream: Stream,
    /// The transcript's top row; `usize::MAX` means "follow the bottom".
    scroll: Option<usize>,
    /// Rows added since the reader scrolled away from the bottom.
    pub pending_new: usize,
    /// How many rows `take_scroll` has already returned.
    taken_rows: usize,
    pub tail: String,
    pub show_tail: bool,
    pub(super) help_top: Option<usize>,
    pub(super) find: Option<super::panels::Find>,
    pub(super) delivery: Option<super::panels::Delivery>,
    pub(super) tail_call: Option<u64>,
    pub(super) tail_scroll: Option<usize>,
    pub call_ordinal: u64,
    calls: HashMap<u64, CallLine>,
    /// The call intents already painted, keyed by id, so a settlement can reuse their names.
    call_starts: HashMap<String, (String, serde_json::Value)>,
    /// User prompts echoed locally and not yet matched to their log event.
    /// Matched by text, not by position: a gate or child message between the
    /// echo and its log event must not swallow the wrong row.
    own_user_echoes: Vec<(String, bool)>,
    /// Index of the paused/error summary row; it belongs to one turn only.
    summary_entry: Option<usize>,
    pub frame: u64,
    seen_images: HashMap<u64, String>,
    pub session_id: Option<String>,
    pub session_dir: Option<PathBuf>,
    absorbed: std::collections::HashSet<String>,
    pub note: String,
    retry_deadline: Option<Instant>,
    finished_answer: Option<String>,
    last_ctrl_c: Option<Instant>,
    status_records: Vec<String>,
    pub quit: bool,
    /// `/new` ended this session: the process leaves and starts a fresh one in
    /// the same place instead of returning to the shell.
    pub restart: bool,
    /// The `/` popup's catalogue: the commands, plus the skills this session
    /// found and the models its providers list. Built from the skills at start;
    /// a fetch that lands later replaces only the model rows.
    catalogue: Catalogue,
    /// The skills the catalogue holds, kept so a new model list can rebuild
    /// without asking discovery again.
    skills: Vec<SkillInfo>,
    /// The models the catalogue holds, from the providers' cached lists.
    model_rows: Vec<crate::tui::complete::ModelRow>,
    /// The popup, while the line has a word it can complete.
    completion: Option<Completion>,
    /// The buffer as it was when Esc dismissed the popup: the dismissal holds
    /// until the line changes, so scrolling or walking the history does not
    /// bring the list back under the cursor.
    completion_off: Option<String>,
    to_tui: mpsc::UnboundedSender<View>,
    verbs: mpsc::UnboundedSender<Incoming>,
    token: String,
}

impl App {
    pub fn new(
        width: usize,
        height: usize,
        to_tui: mpsc::UnboundedSender<View>,
        verbs: mpsc::UnboundedSender<Incoming>,
        token: String,
    ) -> Self {
        let mut editor = Editor::default();
        editor.set_width(width);
        Self {
            editor,
            theme: Theme::plain(),
            activity: Activity::idle(Instant::now()),
            status: Status::default(),
            width: width.max(1),
            height,
            entries: Vec::new(),
            cached_rows: Vec::new(),
            speaker_rows: Vec::new(),
            draft: String::new(),
            draft_entry: None,
            draft_rows: 0..0,
            speaker: None,
            stream: Stream::new(),
            scroll: None,
            pending_new: 0,
            taken_rows: 0,
            tail: String::new(),
            show_tail: false,
            help_top: None,
            find: None,
            delivery: None,
            tail_call: None,
            tail_scroll: None,
            call_ordinal: 0,
            calls: HashMap::new(),
            call_starts: HashMap::new(),
            own_user_echoes: Vec::new(),
            summary_entry: None,
            frame: 0,
            seen_images: HashMap::new(),
            session_id: None,
            session_dir: None,
            absorbed: std::collections::HashSet::new(),
            note: String::new(),
            retry_deadline: None,
            finished_answer: None,
            last_ctrl_c: None,
            status_records: Vec::new(),
            quit: false,
            restart: false,
            catalogue: Catalogue::default(),
            skills: Vec::new(),
            model_rows: Vec::new(),
            completion: None,
            completion_off: None,
            to_tui,
            verbs,
            token,
        }
    }

    /// The skills the popup offers: the ones the session's own discovery
    /// found, so the list and the context cannot disagree.
    pub fn set_skills(&mut self, skills: Vec<SkillInfo>) {
        self.skills = skills;
        self.catalogue = Catalogue::new(&self.skills, &self.model_rows);
        self.refresh_completion();
    }

    /// The models the popup offers: every model of every configured provider,
    /// from the cached `GET /models` lists. Called at start with what the cache
    /// already holds and again when a fetch lands, so `/model` completes
    /// without waiting for the network.
    pub fn set_models(&mut self, models: Vec<crate::tui::complete::ModelRow>) {
        // Snapshot the target before the refresh changes catalogue indices.
        let selected = self.chosen_completion_label();
        self.model_rows = models;
        self.catalogue.set_models(&self.model_rows);
        self.refresh_completion_preserving(selected);
    }

    pub fn completion(&self) -> Option<&Completion> {
        self.completion.as_ref()
    }

    /// The row the popup shows, in order: `(label, about, kind)`.
    pub fn completion_rows(&self) -> Vec<(String, String, &'static str)> {
        let Some(completion) = &self.completion else {
            return Vec::new();
        };
        completion
            .rows
            .iter()
            .filter_map(|index| self.catalogue.entries().get(*index))
            .map(|entry| {
                let kind = match entry.kind {
                    crate::tui::complete::Kind::Command => "command",
                    crate::tui::complete::Kind::Skill => "skill",
                    crate::tui::complete::Kind::Model => "model",
                };
                (entry.label.clone(), entry.about.clone(), kind)
            })
            .collect()
    }

    pub fn set_session_dir(&mut self, dir: PathBuf) {
        self.session_dir = Some(dir);
    }

    pub fn set_session_id(&mut self, id: String) {
        self.session_id = Some(id);
    }

    /// Set the title from the session log (a resumed session already has one).
    pub fn set_title(&mut self, title: String) {
        // Older logs clipped the raw pointer before the question.
        let title = if title.starts_with("[image: attachments/") && !title.contains(']') {
            "Image".to_string()
        } else {
            crate::features::attachments::prompt_subject(&title)
                .trim()
                .to_owned()
        };
        self.status.title = title.clone();
        self.status_records.push(herdr::title_record(&title));
    }

    pub fn theme(&self) -> Theme {
        self.theme
    }

    pub fn note(&self) -> &str {
        &self.note
    }

    pub fn take_status_records(&mut self) -> Vec<String> {
        std::mem::take(&mut self.status_records)
    }
}

/// The next quoted or bare path-shaped token in `text`, as `(start, token)`.
fn next_path(text: &str) -> Option<(usize, String)> {
    let mut best: Option<(usize, String)> = None;
    for quote in ['"', '\''] {
        if let Some(open) = text.find(quote) {
            let rest = &text[open + quote.len_utf8()..];
            if let Some(close) = rest.find(quote) {
                let inner = &rest[..close];
                if attachments::extension_ok_str(inner) {
                    best = Some((open, format!("{quote}{inner}{quote}")));
                    break;
                }
            }
        }
    }
    if best.is_none() {
        let mut offset = 0usize;
        for token in text.split_inclusive(char::is_whitespace) {
            let word = token.trim_end();
            if attachments::extension_ok_str(word) {
                best = Some((offset, word.to_string()));
                break;
            }
            offset += token.len();
        }
    }
    best
}

fn osc52(text: &str) -> String {
    // OSC 52: put text on the host clipboard without taking the mouse or
    // adding a dependency. Base64 is small enough to inline here.
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::from("\x1b]52;c;");
    for chunk in text.as_bytes().chunks(3) {
        let n = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        out.push(ALPHABET[(n[0] >> 2) as usize] as char);
        out.push(ALPHABET[(((n[0] & 3) << 4) | (n[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(((n[1] & 15) << 2) | (n[2] >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(n[2] & 63) as usize] as char
        } else {
            '='
        });
    }
    out.push_str("\x1b\\");
    out
}

fn payload_text(value: &crate::log::event::Payload) -> String {
    match value {
        crate::log::event::Payload::Inline(value) => match value {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        },
        crate::log::event::Payload::Logged(slice) => slice.text().unwrap_or_default(),
        crate::log::event::Payload::Blob(reference) => reference.preview.clone(),
    }
}

fn payload_value(value: &crate::log::event::Payload) -> serde_json::Value {
    match value {
        crate::log::event::Payload::Inline(inner) => inner.clone(),
        crate::log::event::Payload::Logged(slice) => slice.value().unwrap_or_default(),
        crate::log::event::Payload::Blob(reference) => {
            serde_json::json!({"path": reference.path, "bytes": reference.bytes})
        }
    }
}

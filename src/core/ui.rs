//! What a session shows a front end: the one stream every view is drawn from, and the small text
//! helpers a status line and a transcript share. Nothing here knows how it is drawn.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::time::Instant;

use serde_json::Value;

use crate::features::herdr::State as HerdrState;
use crate::ipc::Response;
use crate::log::event::{EventBody, LogEvent, Note};

/// The one channel from the session to the view. Log events are the source of
/// truth; live events are the handful of facts that never enter the log.
// LogEvent is already cloned at every append; boxing it would add an
// allocation to the hottest path without making the channel cheaper.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum View {
    Log(LogEvent),
    Live(Live),
}

/// What only the running TUI knows: keystrokes in flight, transient wait
/// countdowns, verb answers and terminal status. Everything else is a log
/// event.
#[derive(Debug, Clone)]
pub enum Live {
    /// Provider text as it arrives, before the assistant event is committed.
    Delta(String),
    /// A rate-limit or slot wait, whose deadline is not a log fact.
    Retrying {
        line: String,
        until: Instant,
        status: Option<u16>,
        attempt: u32,
    },
    RetryingDone,
    /// An answer to a verb the TUI sent itself.
    Reply(Response),
    /// Ctrl-V's clipboard read, done off the UI thread: the image bytes, or
    /// the one line saying why there is none.
    Clipboard(Result<Vec<u8>, String>),
    /// The models `/model` can complete to: every configured provider's list,
    /// sent when the session's own fetch lands or a swap changes provider.
    Models(Vec<ModelRow>),
    /// The session applied a model switch at its actual boundary.
    ModelChanged {
        provider: String,
        model: String,
    },
    /// The Herdr pane's status word.
    Herdr {
        state: HerdrState,
    },
    Quit,
}

/// An out-of-log note shown exactly like a log note. The session records the
/// real event when it has a sequence number; this is for the few UI-only
/// messages whose log copy is written elsewhere.
pub fn note_event(text: impl Into<String>) -> LogEvent {
    LogEvent::new(
        0,
        EventBody::Note(Note {
            kind: "core".into(),
            text: text.into(),
        }),
    )
}

/// The error counterpart of [`note_event`]: a view-only diagnostic, never a
/// record in `events.jsonl`.
pub fn error_event(message: impl Into<String>) -> LogEvent {
    LogEvent::new(
        0,
        EventBody::Error {
            location: "ui".into(),
            message: message.into(),
            retryable: false,
            status: None,
            attempt: None,
            retry_in_ms: None,
        },
    )
}

/// One skill this session can load (`/skill <name>`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillInfo {
    pub name: String,
    pub about: String,
    /// Where the `SKILL.md` is; empty for a skill compiled into the binary.
    pub path: String,
}

/// One model a configured provider lists, with the metadata the popup shows.
/// Built from the provider's `GET /models` answer as cached on disk, so a
/// `/model` swap can be picked without remembering an id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelRow {
    /// The configured provider name (`openrouter`).
    pub provider: String,
    /// The id the provider publishes (`anthropic/claude-sonnet-4.5`).
    pub id: String,
    /// Context window in tokens, when the provider states one.
    pub context: Option<u64>,
    /// Whether the model takes images.
    pub vision: Option<bool>,
    /// Whether the model takes tool calls.
    pub tools: Option<bool>,
    /// Whether the model takes `reasoning_effort`.
    pub reasoning: Option<bool>,
}

impl ModelRow {
    /// What `/model` takes: `provider/model`.
    pub fn target(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }
}

/// The maximum length of a tool call's human-readable `description`.
/// A label is a glance, never a second copy of the command.
pub const DESCRIPTION_MAX: usize = 120;

/// The `description` every native tool call supplies, cleaned for one-line display: folded whitespace,
/// capped at [`DESCRIPTION_MAX`] characters.
pub fn description(input: &Value) -> Option<String> {
    let raw = input.get("description")?.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    // Model-supplied labels must never put control bytes into a terminal or a Herdr OSC record.
    let chars: Vec<char> = raw.chars().collect();
    let mut clean = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // Drop OSC introducers (]8;;, ]7501;, ...) too: without the leading
        // ESC they are still text a viewer could mistake for a control record.
        if c == ']' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < chars.len() && chars[j] == ';' {
                i = j + 1;
                continue;
            }
        }
        clean.push(if c.is_control() { ' ' } else { c });
        i += 1;
    }
    // The cap is in characters, not bytes: a 60-column pane cares about what
    // the human sees, and a non-ASCII label is not shorter for being wide.
    let one_line: String = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= DESCRIPTION_MAX {
        return Some(one_line);
    }
    let cut: String = one_line.chars().take(DESCRIPTION_MAX - 1).collect();
    Some(format!("{cut}…"))
}

/// The last `max` bytes of a call's output, as whole text lines.
pub fn tail_of(bytes: &[u8], max: usize) -> String {
    let start = crate::util::bounds::tail_start(bytes, max);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

/// Read only the end of a call's output file: a 200 MB log costs one `seek`
/// and `max` bytes, not a 200 MB allocation.
pub fn read_tail(path: &std::path::Path, max: usize) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let window = (max as u64).saturating_add(1);
    let start = len.saturating_sub(window);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity((len - start) as usize);
    file.take(window).read_to_end(&mut bytes)?;
    Ok(tail_of(&bytes, max))
}

pub fn last_line(text: &str) -> String {
    text.lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| crate::util::truncate_chars(line.trim(), 200))
        .unwrap_or_default()
}

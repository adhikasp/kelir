//! What one session is doing, folded from its log one event at a time.
//!
//! The log stays the only truth. A fold is a pure function of the events it was given, so a stored one
//! that continues where it stopped equals one built from the first line.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::features::children::KIND_CHILD;
use crate::log::event::{EventBody, LogEvent, Payload};
use crate::provider::usage::Tally;

/// How much of a message or a command the state repeats.
const TEXT_MAX: usize = 200;
const TASK_MAX: usize = 80;

/// The turn under way.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    /// The turn's number in the session, from 1.
    pub n: u64,
    /// Who opened it (`cli`, `channel`, `parent`, …); absent when a resumed session carried on by itself.
    pub origin: Option<String>,
    /// The message that opened it, on one line and shortened.
    pub text: String,
    pub started: String,
    /// Model steps so far.
    pub steps: u64,
}

/// The last turn that ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Last {
    pub n: u64,
    /// `done`, `stopped`, `paused` or `error`.
    pub outcome: String,
    pub reason: Option<String>,
    pub final_text: Option<Payload>,
    pub ended: String,
}

/// A background job the log has started and not settled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenJob {
    pub cmd: String,
    pub started: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Fold {
    pub id: String,
    pub parent: Option<String>,
    pub depth: u32,
    /// `session`, or `child` for one a parent gave its task.
    pub kind: String,
    pub cwd: String,
    pub provider: String,
    pub model: String,
    pub title: Option<String>,
    /// The first message, on one line and shortened.
    pub task: Option<String>,
    pub started: String,
    pub updated: String,
    pub steps: u64,
    pub turn: Option<Turn>,
    pub last: Option<Last>,
    /// The last error since the current or last turn opened.
    pub error: Option<String>,
    /// The log's last word is `session_ended`.
    pub ended: bool,
    pub jobs: BTreeMap<String, OpenJob>,
    /// Child session to outcome, for every child this session saw settle.
    pub settled: BTreeMap<String, String>,
    /// Call to child session, for every child still open.
    children: BTreeMap<String, String>,
    pub tally: Tally,
}

impl Fold {
    /// Whether the log says what session this is: nothing is known before that.
    pub fn known(&self) -> bool {
        !self.id.is_empty()
    }

    pub fn tokens(&self) -> u64 {
        self.tally.prompt + self.tally.completion
    }

    pub fn cache_hit_ratio(&self) -> Option<f64> {
        (self.tally.prompt > 0).then(|| self.tally.cached as f64 / self.tally.prompt as f64)
    }

    pub fn take(&mut self, event: &LogEvent) {
        if self.started.is_empty() {
            self.started = event.ts.clone();
        }
        self.updated = event.ts.clone();
        self.ended = false;
        self.tally.observe(event.seq, &event.body);
        match &event.body {
            EventBody::SessionStarted {
                format: 1,
                id,
                parent,
                depth,
                cwd,
                provider,
                model,
                ..
            } => {
                self.id = id.clone();
                self.parent = parent.clone();
                self.depth = *depth;
                self.kind = "session".into();
                self.cwd = cwd.clone();
                self.provider = provider.clone();
                self.model = model.clone();
            }
            EventBody::SessionTitle { title, .. } => self.title = Some(title.clone()),
            EventBody::User { text, from, .. } => self.message(event, text, from),
            // A `model` verb swaps the model; the last step says what it is now.
            EventBody::StepStarted {
                provider, model, ..
            } => {
                self.provider = provider.clone();
                self.model = model.clone();
                self.steps += 1;
                self.open(event, None, String::new()).steps += 1;
            }
            EventBody::TurnEnded {
                outcome,
                reason,
                final_text,
                ..
            } => self.close(event, outcome, reason.clone(), Some(final_text.clone())),
            EventBody::SessionEnded { reason } => {
                if self.turn.is_some() {
                    self.close(event, "stopped", Some(reason.clone()), None);
                }
                self.ended = true;
            }
            EventBody::Error { message, .. } => {
                self.error = Some(crate::util::truncate_chars(message, 300));
            }
            EventBody::CallStarted(start) if start.kind == "bg" => {
                let cmd = start.info.cmd.as_ref().and_then(Payload::inline_str);
                let job = OpenJob {
                    cmd: crate::util::one_line(&cmd.unwrap_or_default(), TEXT_MAX),
                    started: event.ts.clone(),
                };
                self.jobs.insert(start.id.clone(), job);
            }
            EventBody::CallSettled(settle) if settle.kind == "bg" => {
                self.jobs.remove(&settle.id);
            }
            EventBody::CallStarted(start) if start.kind == KIND_CHILD => {
                if let Some(session) = &start.info.session {
                    self.children.insert(start.id.clone(), session.clone());
                }
            }
            EventBody::CallSettled(settle) if settle.kind == KIND_CHILD => {
                if let Some(session) = self.children.remove(&settle.id) {
                    self.settled.insert(session, settle.outcome.clone());
                }
            }
            _ => {}
        }
    }

    fn message(&mut self, event: &LogEvent, text: &Payload, from: &str) {
        let text = text.inline_str().unwrap_or_default();
        if self.task.is_none() {
            self.task = Some(crate::util::one_line(&text, TASK_MAX));
            if from == "parent" {
                self.kind = KIND_CHILD.into();
            }
        }
        let text = crate::util::one_line(&text, TEXT_MAX);
        self.open(event, Some(from.to_string()), text);
    }

    /// The turn under way, opened now if there is none: a message or a step inside a turn joins it.
    fn open(&mut self, event: &LogEvent, origin: Option<String>, text: String) -> &mut Turn {
        if self.turn.is_none() {
            self.error = None;
        }
        let n = self.last.as_ref().map_or(0, |last| last.n) + 1;
        self.turn.get_or_insert_with(|| Turn {
            n,
            origin,
            text,
            started: event.ts.clone(),
            steps: 0,
        })
    }

    fn close(
        &mut self,
        event: &LogEvent,
        outcome: &str,
        reason: Option<String>,
        final_text: Option<Payload>,
    ) {
        let next = self.last.as_ref().map_or(0, |last| last.n) + 1;
        self.last = Some(Last {
            n: self.turn.take().map_or(next, |turn| turn.n),
            outcome: outcome.to_string(),
            reason,
            final_text,
            ended: event.ts.clone(),
        });
    }
}

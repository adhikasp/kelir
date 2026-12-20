//! Compaction: replace a prefix of the conversation with a summary.
//! Three triggers, one mechanism: the model calls the `compact` tool, a human sends the `compact`
//! verb (`/compact [focus]`, `kelir ctl … compact`), or the context passes the auto fraction of
//! the model's window.
//! Whatever the trigger, it applies at the next `before_step` boundary — never between a tool call

mod policy;

use std::collections::HashMap;
use std::path::Path;

use crate::log::event::{EventBody, LogEvent};
use crate::provider::chat::ChatMessage;
use crate::provider::{BuiltRequest, Client};

/// The summary prompt, embedded; `[compaction] prompt` in the config (or
/// `compact.md` in the config dir) replaces it.
pub const DEFAULT_COMPACT_PROMPT: &str = "\
You are now compacting the conversation above, which belongs to an autonomous coding \
agent, so it can keep working in a smaller context. Do not call any tool.

Write a dense, factual summary of the conversation above: the task and \
its constraints, what was decided, what was changed and where, what was verified \
and how, what failed and why, and what is still open. Keep file paths, command \
lines and identifiers exact; do not invent anything. Do not address the agent, do \
not add advice, and do not use headings — plain prose, under 400 words.";

/// The window used when neither the config nor the provider's model list
/// states one. Provider metadata: [`crate::provider::models`].
pub const DEFAULT_WINDOW: u64 = 128_000;
/// Compaction is triggered when the context passes this fraction of the window.
pub const AUTO_FRACTION: f64 = 0.8;
/// Messages kept verbatim after the summary, so the model still sees what it was
/// doing; `[compaction] keep` in the config overrides it.
pub const DEFAULT_KEEP: usize = 4;

/// Compaction is triggered once the context passes this many tokens, whatever the window is — unless
/// the window-based trigger is smaller.
pub const DEFAULT_SOFT_TARGET: u64 = 150_000;

/// The fraction of the automatic threshold at which the summary starts in the background, so the
/// turn rarely waits for it: by the time the context reaches the threshold the summary is usually
/// in. `[compaction] background_at` overrides it; `0` turns it off.
pub const DEFAULT_BACKGROUND_AT: f64 = 0.9;

/// Compaction is also triggered once the request body the fold builds passes this many bytes, whatever
/// its token count says.
///
/// The provider's `prompt_tokens` counts an image cheaply, so a context that is 124k tokens by its own
/// count can still be a request body a gateway refuses (48 MiB decoded, met on OpenCode Go): 107
/// screenshots cost 131 MB of base64 and almost no tokens, so the token trigger never fires. This one
/// measures the bytes actually sent, and it is set well under the smallest cap met in practice so a
/// summary starts before a request is refused rather than after.
pub const DEFAULT_AT_BYTES: u64 = 24 * 1024 * 1024;

/// The token count at which the auto trigger fires: the window-based threshold (`window * at`) capped
/// by the absolute soft target.
pub fn auto_threshold(window: u64, at: f64, soft_target: u64) -> u64 {
    let by_window = if window == 0 || !(0.0..=1.0).contains(&at) {
        0
    } else {
        (window as f64 * at).ceil() as u64
    };
    match (by_window, soft_target) {
        (0, 0) => 0,
        (0, target) => target,
        (by_window, 0) => by_window,
        (by_window, target) => by_window.min(target),
    }
}

pub fn should_auto(window: u64, at: f64, soft_target: u64, tokens: u64) -> bool {
    let threshold = auto_threshold(window, at, soft_target);
    threshold > 0 && tokens >= threshold
}

/// Whether the request body itself is too big to send, whatever its token count says.
pub fn should_auto_bytes(at_bytes: u64, bytes: u64) -> bool {
    at_bytes > 0 && bytes >= at_bytes
}

/// The size of the request body the provider will receive: the JSON a step sends, `messages` included.
pub fn request_bytes(messages: &[ChatMessage]) -> u64 {
    json_len(&messages)
}

/// The length of `value`'s JSON, counted as it is written rather than built in memory: the
/// triggers ask for a size before every step, and a long context's body is megabytes.
fn json_len<T: serde::Serialize + ?Sized>(value: &T) -> u64 {
    struct Count(u64);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len() as u64;
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value).map_or(0, |()| count.0)
}

/// What one image costs, in tokens, when its bytes are not to be counted.
///
/// A provider charges an image a flat, small amount (on `opencode-go` a measured median of 850 tokens
/// for a 1.2 MB game screenshot), while the wire carries it as a base64 `data:` URL — about 1.33 bytes
/// of JSON per pixel file. Four-bytes-per-token over that JSON therefore priced one screenshot at
/// ~400k tokens instead of ~850, and an image-heavy context read two orders of magnitude above what
/// the provider billed: a resumed session compacted at a real 52k because the estimate said 253k.
///
/// This is a bound, not a measurement: a provider's own `usage.prompt_tokens` is what the auto trigger
/// prefers, and the estimate only stands in for it (the first step, and the step after a compaction).
pub const IMAGE_TOKENS: u64 = 1_000;

/// A token estimate for a request: four bytes per token over the JSON the provider will receive, with
/// every image charged [`IMAGE_TOKENS`] instead of its base64 length.
pub fn estimate_tokens(messages: &[ChatMessage]) -> u64 {
    let mut bytes = 0u64;
    let mut images = 0u64;
    for message in messages {
        images += message.images.len() as u64;
        // The text parts only: an image is priced by the count above, never by its base64 length.
        // A message without images is its own text-only form; one with images is copied without
        // them, so the base64 is never copied just to be thrown away.
        bytes += if message.images.is_empty() {
            json_len(message)
        } else {
            json_len(&ChatMessage {
                role: message.role.clone(),
                content: message.content.clone(),
                tool_calls: message.tool_calls.clone(),
                tool_call_id: message.tool_call_id.clone(),
                images: Vec::new(),
                reasoning: None,
            })
        };
    }
    (bytes.div_ceil(4)).saturating_add(images * IMAGE_TOKENS)
}

/// What a compaction would do, worked out from the log alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Everything up to and including this seq leaves the context.
    pub through_seq: u64,
    /// The user events `fold` renders verbatim in place of the range, in log
    /// order.
    pub pinned_seqs: Vec<u64>,
}

fn bears_a_message(event: &LogEvent) -> bool {
    matches!(
        &event.body,
        EventBody::User { .. } | EventBody::Source { .. } | EventBody::Assistant { .. }
    ) || matches!(&event.body, EventBody::CallSettled(settle) if settle.kind == "tool")
}

/// A message typed by a human (as opposed to a job wake, a gate note or a
/// source). Those are the ones compaction pins.
pub fn human_typed(from: &str) -> bool {
    matches!(from, "tui" | "ctl" | "cli" | "channel")
}

/// Work out the next compaction, or `None` when there is nothing to summarise.
pub fn plan(events: &[LogEvent], keep: usize) -> Option<Plan> {
    let bearing: Vec<policy::Message> = events
        .iter()
        .filter(|event| bears_a_message(event))
        .map(|event| policy::Message {
            seq: event.seq,
            tool_result: matches!(&event.body, EventBody::CallSettled(settle) if settle.kind == "tool"),
        })
        .collect();
    let floor = events
        .iter()
        .filter_map(|event| match &event.body {
            EventBody::Compacted { through_seq, .. } => Some(*through_seq),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let cut = policy::tail_start(&bearing, keep);
    if cut == 0 {
        return None;
    }
    let through_seq = policy::extend_past_results(&bearing, bearing[cut - 1].seq.max(floor));

    let pin_candidates: Vec<policy::PinCandidate> = events
        .iter()
        .take_while(|event| event.seq <= through_seq)
        .filter_map(|event| match &event.body {
            EventBody::User { from, .. } => Some(policy::PinCandidate {
                seq: event.seq,
                human: human_typed(from),
            }),
            _ => None,
        })
        .collect();
    let pinned_seqs = policy::pins(&pin_candidates);
    Some(Plan {
        through_seq,
        pinned_seqs,
    })
}

/// A `compact` call the log shows as queued but that was never applied: the process died between the
/// tool's `compaction queued …` result and the boundary that would have summarised.
/// A `compact` tool call that settled but was never applied (a crash between its result and the
/// next boundary): what to queue again when the session resumes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedCompaction {
    pub focus: Option<String>,
    pub handoff: Option<String>,
}

/// The last settled-but-unapplied `compact` tool call's focus and handoff target, if any.
pub fn queued_compaction(events: &[LogEvent], session_dir: &Path) -> Option<QueuedCompaction> {
    use policy::{QueueEvent, Request};
    const CHUNK: usize = 64;
    let mut ids = HashMap::<&str, (usize, bool)>::new();
    let mut state = (Vec::new(), None);
    let mut commands = Vec::new();
    let mut push = |command| {
        commands.push(command);
        if commands.len() == CHUNK {
            policy::replay_queue(&mut state, &commands);
            commands.clear();
        }
    };
    for event in events {
        match &event.body {
            EventBody::Assistant { tool_calls, .. } => {
                for call in tool_calls {
                    let is_compact = call.name == "compact";
                    let next_id = ids.len();
                    let (id, seen_compact) = ids.entry(&call.id).or_insert((next_id, false));
                    *seen_compact |= is_compact;
                    push(QueueEvent::Requested(Request {
                        id: *id,
                        compact: is_compact.then_some(call),
                    }));
                }
            }
            EventBody::CallSettled(settle) if settle.kind == "tool" => {
                let Some(&(id, seen_compact)) = ids.get(settle.id.as_str()) else {
                    continue;
                };
                let queued = seen_compact
                    && settle.outcome == "ok"
                    && settle.result.as_ref().is_some_and(|result| {
                        result
                            .resolve_text(session_dir)
                            .is_ok_and(|text| text.contains("compaction queued"))
                    });
                push(QueueEvent::Settled { id, queued });
            }
            EventBody::Compacted { .. } => push(QueueEvent::Applied),
            _ => {}
        }
    }
    policy::replay_queue(&mut state, &commands);

    let call = state.1?;
    let args = call.args.resolve(session_dir).ok();
    let string = |key: &str| args.as_ref().and_then(|args| args.get(key)?.as_str());
    let focus = string("focus")
        .filter(|focus| !focus.trim().is_empty())
        .map(str::to_owned);
    let handoff = crate::core::session::types::handoff_target(string("provider"), string("model"))
        .ok()
        .flatten();
    Some(QueuedCompaction { focus, handoff })
}

/// The summarising request. It is the live request up to the cut — same system message, same
/// `tools` array, same messages, so the prefix is byte-identical to a request the provider already
/// cached — followed by one final user message carrying the prompt and the optional focus.
/// `tools` stay in the body only to keep that prefix; `tool_choice: "none"` asks the provider not to
/// use them, and the caller reads only the text of the reply either way.
pub fn summarise_request(
    client: &Client,
    model: &str,
    live: &[ChatMessage],
    tools: &[serde_json::Value],
    parallel_calls: bool,
    prompt: &str,
    focus: Option<&str>,
) -> BuiltRequest {
    let mut user = String::from(prompt);
    if let Some(focus) = focus.map(str::trim).filter(|focus| !focus.is_empty()) {
        user.push_str("\n\nFocus for this summary: ");
        user.push_str(focus);
    }
    let mut messages = live.to_vec();
    messages.push(ChatMessage::user(&user));
    let mut request = client.build_with(model, &messages, tools, parallel_calls);
    if !tools.is_empty() {
        if client.provider_name() == crate::config::ProviderKind::ChatGpt {
            if let Some(input) = request.body["input"].as_array_mut() {
                input.retain(|item| item["type"] != "additional_tools");
            }
            request = request.without_field("parallel_tool_calls");
        } else {
            request.body["tool_choice"] = serde_json::Value::String("none".into());
        }
    }
    request
}

#[cfg(test)]
mod policy_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::event::{LoggedToolCall, Payload, SystemInfo};
    use serde_json::json;

    fn started() -> LogEvent {
        LogEvent::new(
            1,
            EventBody::SessionStarted {
                id: "ses_1".into(),
                format: 1,
                parent: None,
                depth: 0,
                cwd: "/tmp".into(),
                os: "linux".into(),
                kelir_version: "0.1.0".into(),
                provider: "openrouter".into(),
                model: "m".into(),
                system: SystemInfo {
                    text: "SYS".into(),
                    hash: "h".into(),
                },
                sources: vec![],
                tools: vec!["bash".into()],
                reasoning_effort: None,
                key_origin: None,
            },
        )
    }

    fn user(seq: u64, text: &str, from: &str) -> LogEvent {
        LogEvent::new(
            seq,
            EventBody::User {
                text: text.into(),
                from: from.into(),
                delivery: "now".into(),
                attachments: vec![],
            },
        )
    }

    fn assistant_call(seq: u64, id: &str) -> LogEvent {
        LogEvent::new(
            seq,
            EventBody::Assistant {
                step: 1,
                text: "".into(),
                reasoning: None,
                tool_calls: vec![LoggedToolCall {
                    id: id.into(),
                    name: "bash".into(),
                    args: Payload::value(json!({"command": "ls"})),
                }],
                finish_reason: Some("tool_calls".into()),
                usage: None,
            },
        )
    }

    fn settled(seq: u64, id: &str) -> LogEvent {
        LogEvent::new(
            seq,
            crate::log::event::call_settle(
                id,
                "tool",
                "ok",
                crate::log::event::CallSettle {
                    exit_code: Some(0),
                    bytes: Some(2),
                    lines: Some(1),
                    out_path: Some("out".into()),
                    spilled: Some(false),
                    result: Some("hi".into()),
                    ..crate::log::event::CallSettle::default()
                },
            ),
        )
    }

    fn assistant_text(seq: u64, text: &str) -> LogEvent {
        LogEvent::new(
            seq,
            EventBody::Assistant {
                step: 1,
                text: text.into(),
                reasoning: None,
                tool_calls: vec![],
                finish_reason: Some("stop".into()),
                usage: None,
            },
        )
    }

    #[test]
    fn a_zero_soft_target_or_window_is_not_a_threshold() {
        assert_eq!(auto_threshold(0, 0.8, 0), 0);
        assert_eq!(auto_threshold(0, 0.8, 1_000), 1_000);
        assert_eq!(auto_threshold(1_000, 0.5, 0), 500);
        // A nonsense fraction falls back to the target rather than to "never".
        assert_eq!(auto_threshold(1_000, 1.5, 400), 400);
    }

    /// A screenshot is priced by what a provider charges for it, not by its base64 length: the old
    /// bytes/4 read one 1 MB image as ~350k tokens and a resumed session compacted at a real 52k.
    #[test]
    fn an_image_is_charged_a_flat_cost_not_its_bytes() {
        let png = "data:image/png;base64,".to_string() + &"A".repeat(4 * 1024 * 1024);
        let message = crate::provider::chat::ChatMessage::user_with_images(
            "look",
            vec![crate::provider::chat::ImagePart {
                mime: "image/png".into(),
                data_url: png,
            }],
        );
        let estimate = estimate_tokens(std::slice::from_ref(&message));
        assert!(
            estimate < 2 * IMAGE_TOKENS,
            "a 4 MB base64 image estimated at {estimate} tokens"
        );
        // Its text still counts, and one more image costs one more IMAGE_TOKENS.
        let two = crate::provider::chat::ChatMessage::user_with_images(
            "look",
            vec![
                crate::provider::chat::ImagePart {
                    mime: "image/png".into(),
                    data_url: "data:image/png;base64,AAAA".into(),
                },
                crate::provider::chat::ImagePart {
                    mime: "image/png".into(),
                    data_url: "data:image/png;base64,BBBB".into(),
                },
            ],
        );
        let text_only = crate::provider::chat::ChatMessage::user("look");
        assert_eq!(
            estimate_tokens(&[two]) - estimate_tokens(&[text_only]),
            2 * IMAGE_TOKENS,
            "two images cost two flat charges"
        );
        // The body's bytes are unaffected: the trigger that measures size still sees the 4 MB.
        assert!(request_bytes(std::slice::from_ref(&message)) > 4 * 1024 * 1024);
    }

    #[test]
    fn a_plan_keeps_the_tail_and_pins_the_task_and_human_messages() {
        let events = vec![
            started(),
            user(2, "the task", "cli"),
            user(3, "a hint from a job", "job"),
            assistant_call(4, "a"),
            settled(5, "a"),
            user(6, "steering", "tui"),
            assistant_text(7, "answer"),
        ];
        let plan = plan(&events, 1).expect("a plan");
        assert_eq!(plan.through_seq, 6, "everything but the last message goes");
        assert_eq!(
            plan.pinned_seqs,
            vec![2, 6],
            "the first user message and the human one; not the job hint"
        );
    }

    #[test]
    fn nothing_is_compacted_when_the_log_is_shorter_than_the_tail() {
        let events = vec![
            started(),
            user(2, "the task", "cli"),
            assistant_text(3, "hi"),
        ];
        assert_eq!(plan(&events, 4), None);
        assert_eq!(
            plan(&events, 1),
            Some(Plan {
                through_seq: 2,
                pinned_seqs: vec![2],
            })
        );
    }

    #[test]
    fn the_cut_never_starts_the_tail_on_a_tool_result() {
        let events = vec![
            started(),
            user(2, "the task", "cli"),
            assistant_call(3, "a"),
            settled(4, "a"),
        ];
        // keep = 1 would put the cut before the tool result; the assistant call
        // moves back with it, so the tail starts at the assistant instead.
        let plan = plan(&events, 1).expect("a plan");
        assert_eq!(plan.through_seq, 2);
        assert_eq!(plan.pinned_seqs, vec![2]);
    }

    #[test]
    fn the_first_user_message_is_pinned_whatever_its_sender() {
        let events = vec![
            started(),
            user(2, "a job wake", "job"),
            assistant_text(3, "worked on it"),
        ];
        let plan = plan(&events, 1).expect("a plan");
        assert_eq!(plan.through_seq, 2);
        assert_eq!(plan.pinned_seqs, vec![2]);
    }

    #[test]
    fn a_plan_never_reaches_back_before_a_compaction_that_stands() {
        // A `compacted` event whose range ends at 4 is already in the log, but the raw count says the next cut
        // is at 2.
        let events = vec![
            started(),
            user(2, "the task", "cli"),
            assistant_call(3, "a"),
            settled(4, "a"),
            LogEvent::new(
                5,
                EventBody::Compacted {
                    through_seq: 4,
                    summary: "FIRST".into(),
                    pinned_seqs: vec![2],
                    by: "agent".into(),
                    tokens_before: 10,
                    tokens_after: 5,
                    cache_restart: true,
                    provider: None,
                    model: None,
                },
            ),
            assistant_text(6, "after"),
        ];
        let plan = plan(&events, 1).expect("a plan");
        assert_eq!(plan.through_seq, 4, "the old range is covered");
        assert_eq!(plan.pinned_seqs, vec![2]);
    }

    #[test]
    fn a_queued_compaction_is_found_until_one_is_applied() {
        let dir = std::path::Path::new("");
        let mut events = vec![
            started(),
            user(2, "the task", "cli"),
            LogEvent::new(
                3,
                EventBody::Assistant {
                    step: 1,
                    text: "".into(),
                    reasoning: None,
                    tool_calls: vec![LoggedToolCall {
                        id: "call_c".into(),
                        name: "compact".into(),
                        args: Payload::value(json!({"focus": "the api shape"})),
                    }],
                    finish_reason: Some("tool_calls".into()),
                    usage: None,
                },
            ),
            LogEvent::new(
                4,
                crate::log::event::call_settle(
                    "call_c",
                    "tool",
                    "ok",
                    crate::log::event::CallSettle {
                        exit_code: Some(0),
                        bytes: Some(10),
                        lines: Some(1),
                        out_path: Some("out".into()),
                        spilled: Some(false),
                        result: Some("compaction queued: …".into()),
                        ..crate::log::event::CallSettle::default()
                    },
                ),
            ),
        ];
        assert_eq!(
            queued_compaction(&events, dir),
            Some(QueuedCompaction {
                focus: Some("the api shape".to_string()),
                handoff: None,
            }),
            "a settle with no compaction after it is still queued"
        );
        events.push(LogEvent::new(
            5,
            EventBody::Compacted {
                through_seq: 4,
                summary: "SUMMARY".into(),
                pinned_seqs: vec![2],
                by: "agent".into(),
                tokens_before: 10,
                tokens_after: 5,
                cache_restart: true,
                provider: None,
                model: None,
            },
        ));
        assert_eq!(queued_compaction(&events, dir), None, "already applied");
        let mut duplicate = events[3].clone();
        duplicate.seq = 6;
        events.push(duplicate);
        assert_eq!(
            queued_compaction(&events, dir),
            None,
            "an old settlement must not revive a completed compaction"
        );
    }

    #[test]
    fn a_compaction_that_failed_is_not_requeued() {
        let events = vec![
            started(),
            user(2, "the task", "cli"),
            LogEvent::new(
                3,
                EventBody::Assistant {
                    step: 1,
                    text: "".into(),
                    reasoning: None,
                    tool_calls: vec![LoggedToolCall {
                        id: "call_c".into(),
                        name: "compact".into(),
                        args: Payload::value(json!({})),
                    }],
                    finish_reason: Some("tool_calls".into()),
                    usage: None,
                },
            ),
            LogEvent::new(
                4,
                crate::log::event::call_settle(
                    "call_c",
                    "tool",
                    "disabled",
                    crate::log::event::CallSettle {
                        exit_code: None,
                        bytes: Some(4),
                        lines: Some(1),
                        out_path: Some("out".into()),
                        spilled: Some(false),
                        result: Some("disabled by user: compact".into()),
                        ..crate::log::event::CallSettle::default()
                    },
                ),
            ),
        ];
        assert_eq!(queued_compaction(&events, std::path::Path::new("")), None);
    }
}

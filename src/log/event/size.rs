//! How much context an event is: the `tok` and `ctx` fields of the log envelope.
use serde_json::Value;

use crate::core::compact::IMAGE_TOKENS;
use crate::log::event::*;

/// The estimate's rule, the same one a request is estimated with: four bytes per token.
const BYTES_PER_TOKEN: u64 = 4;

/// Estimated tokens this event adds to the conversation the model reads; `None` for an event that
/// adds nothing.
///
/// An answer's reasoning is counted, although only some providers read it back on the next request:
/// a reader that knows the provider's own counts scales the estimate per session (`kelir replay`).
pub fn context_tokens(body: &EventBody) -> Option<u64> {
    let bytes = match body {
        EventBody::SessionStarted { system, .. } => payload_bytes(&system.text),
        EventBody::User { text, .. } => payload_bytes(text),
        EventBody::Source { kind, .. } if kind == "attachment" => return Some(IMAGE_TOKENS),
        EventBody::Source { text, .. } => text.as_ref().map_or(0, payload_bytes),
        EventBody::Assistant {
            text,
            reasoning,
            tool_calls,
            ..
        } => {
            let calls: u64 = tool_calls
                .iter()
                .map(|call| call.name.len() as u64 + payload_bytes(&call.args))
                .sum();
            payload_bytes(text) + reasoning.as_ref().map_or(0, payload_bytes) + calls
        }
        EventBody::CallSettled(settle) if settle.kind == "tool" => {
            settle.result.as_ref().map_or(0, payload_bytes)
        }
        EventBody::Compacted { summary, .. } => payload_bytes(summary),
        _ => 0,
    };
    (bytes > 0).then(|| bytes.div_ceil(BYTES_PER_TOKEN))
}

fn payload_bytes(payload: &Payload) -> u64 {
    match payload {
        Payload::Inline(Value::Null) => 0,
        Payload::Inline(Value::String(text)) => text.len() as u64,
        Payload::Inline(value) => value.to_string().len() as u64,
        Payload::Logged(slice) => slice.text_len() as u64,
        Payload::Blob(blob) => blob.bytes,
    }
}

/// The context's size after this event, given its size before: the provider's own count of the
/// newest request, or what a compaction left. `None` until a request has been measured.
pub fn context_after(before: Option<u64>, body: &EventBody) -> Option<u64> {
    match body {
        EventBody::Assistant {
            usage: Some(usage), ..
        } if usage.prompt_tokens > 0 => Some(usage.prompt_tokens),
        EventBody::Compacted { tokens_after, .. } => Some(*tokens_after),
        _ => before,
    }
}

/// The context's size at the end of a log.
pub fn context_of(events: &[LogEvent]) -> Option<u64> {
    events
        .iter()
        .fold(None, |size, event| context_after(size, &event.body))
}

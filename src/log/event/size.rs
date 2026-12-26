//! How much context an event is: the `tok` and `ctx` fields of the log envelope.
use serde_json::Value;

use crate::log::event::*;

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

/// The estimate's rule, the same one a request is estimated with: four bytes per token.
const BYTES_PER_TOKEN: u64 = 4;

/// Estimated tokens this event adds to the conversation the model reads; `None` for an event that
/// adds nothing.
///
/// An answer's reasoning is counted, although only some providers read it back on the next request:
/// a reader that knows the provider's own counts scales the estimate per session.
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

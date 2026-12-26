//! What a failed provider call means: whether to ask again, wait, or compact.

use std::time::Duration;

use super::stream::Assembler;

/// Does an error message name `field` as the thing it refused?
pub fn names_field(message: &str, field: &str) -> bool {
    message.to_ascii_lowercase().contains(field)
}

/// Does a refusal say the *request body* was too big, rather than the context too long?
///
/// A gateway refuses a body it cannot decode before it counts a token, and it says so in its own
/// words: `decoded body exceeds 50331648 bytes` (OpenCode Go), `Request bodies must be at most 64
/// MiB` (OpenAI), `413` with `context_length_exceeded`. Compaction is the answer to all of them, and
/// the size phrase is what tells it apart from a refusal compaction cannot fix.
pub fn refused_for_size(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    if lower.contains("context_length_exceeded")
        || lower.contains("maximum context length")
        || lower.contains("reduce the length")
        || lower.contains("request entity too large")
        || lower.contains("too large")
        || lower.contains("too big")
        || lower.contains("exceeds")
    {
        return true;
    }
    // "Request bodies must be at most 64 MiB": the cap is only a size cap when it names a unit.
    lower.contains("at most")
        && ["bytes", "mib", " mb", "kb", "tokens"]
            .iter()
            .any(|unit| lower.contains(unit))
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderError {
    pub message: String,
    pub retryable: bool,
    /// The HTTP status, when the failure was a response rather than the
    /// transport (a socket that died has none).
    pub status: Option<u16>,
    /// What the response's own headers asked for (`Retry-After`, a reset
    /// header), when they said anything kelir could read.
    pub retry_after: Option<Duration>,
    /// The stream had already begun a tool call: that step may have work ahead of it, so it is not re-sent
    /// (an assistant message with a half-read call is not a request any provider would take twice).
    pub tool_call_started: bool,
}

impl ProviderError {
    pub fn new(message: impl Into<String>, retryable: bool) -> Self {
        Self {
            message: message.into(),
            retryable,
            status: None,
            retry_after: None,
            tool_call_started: false,
        }
    }

    /// A response kelir must not act on: the status decides whether another
    /// request is worth making.
    pub fn http(status: u16, message: impl Into<String>, retry_after: Option<Duration>) -> Self {
        Self {
            message: message.into(),
            retryable: crate::provider::retry::status_is_retryable(status),
            status: Some(status),
            retry_after,
            tool_call_started: false,
        }
    }

    /// A failure of the request itself (DNS, TLS, connect, a socket that died mid-stream). Always
    /// worth another request — unless a tool call of the step had already begun.
    pub fn transport(message: impl Into<String>) -> Self {
        Self::new(message, true)
    }

    /// Whether compacting the context is the fix: the provider refused the body for its size.
    /// Only a 4xx is one; a 5xx that mentions a body is an outage, and pausing is its answer.
    pub fn too_large(&self) -> bool {
        matches!(self.status, Some(status) if (400..500).contains(&status))
            && refused_for_size(&self.message)
    }

    pub fn reason(&self) -> String {
        match self.status {
            Some(code) => format!("{} ({code})", crate::provider::retry::status_reason(code)),
            None => self.message.clone(),
        }
    }
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ProviderError {}

/// A stream that died part way. Once a tool call has begun, the step is not sent again.
pub(super) fn partial_error(message: impl Into<String>, assembler: &Assembler) -> ProviderError {
    let tool_call_started = !assembler.tool_calls().is_empty();
    let mut error = ProviderError::transport(message);
    error.tool_call_started = tool_call_started;
    if tool_call_started {
        error.retryable = false;
    }
    error
}

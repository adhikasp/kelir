//! Talking to a model provider. [`Client`] sends a step and assembles the stream; what differs
//! between protocols is behind the `Wire` trait, implemented by `completions` (OpenRouter, OpenCode
//! Go, local servers) and `plan` (the ChatGPT plan over Responses).

pub mod body;
pub mod chat;
mod client;
mod completions;
mod error;
pub mod governor;
pub mod keys;
pub mod models;
mod plan;
mod responses;
pub mod retry;
pub mod settings;
pub mod siwc;
pub mod sse;
pub mod stream;
pub mod usage;
mod wire;

use std::time::Duration;

pub use client::Client;
pub(crate) use completions::{chat_completions_url, provider_redirects, request_headers};
pub(crate) use error::refused_for_size;
pub use error::{ProviderError, names_field};
pub use wire::BuiltRequest;

/// Body fields kelir can do without when a provider refuses them.
pub const OPTIONAL_CAPABILITIES: [&str; 4] = [
    "reasoning_effort",
    "reasoning",
    "parallel_tool_calls",
    "tool_choice",
];

/// How many times a *resumed turn* is tried again after a retryable failure: surviving an outage is
/// what `resume` is for.
pub const TURN_ATTEMPTS: u32 = 3;

/// Backoff before attempt `attempt + 1`: 200 ms, 400 ms, 800 ms…
pub fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(200u64.saturating_mul(1u64 << attempt.min(5)))
}

#[cfg(test)]
mod tests {
    use super::chat::{ChatMessage, ToolCall};
    use super::completions::Completions;
    use super::settings::ProviderConfig;
    use super::wire::{BuiltRequest, Step, Wire as _};
    use super::*;
    use crate::provider::settings::ProviderKind;
    use serde_json::{Value, json};
    use std::collections::BTreeMap;

    fn openrouter() -> ProviderConfig {
        ProviderConfig {
            kind: ProviderKind::OpenRouter,
            base_url: "https://openrouter.ai/api/v1".into(),
            key_env: Some("OPENROUTER_API_KEY".into()),
            key: Some("sk-test".into()),
            key_cmd: None,
            refresh_cmd: None,
            key_origin: None,
            key_expires_at_ms: None,
            key_header: None,
            key_prefix: None,
            extra_headers: BTreeMap::new(),
            reasoning_field: None,
            reasoning_effort: None,
            reasoning_effort_explicit: false,
            send_reasoning: false,
            include_stream_usage: true,
            session_header: None,
            max_concurrent_requests: None,
        }
    }

    fn go() -> ProviderConfig {
        ProviderConfig {
            kind: ProviderKind::OpencodeGo,
            base_url: "https://opencode.ai/inference/go/v1".into(),
            key_env: Some("KELIR_GO_API_KEY".into()),
            key: Some("oc_sk-test".into()),
            key_cmd: None,
            refresh_cmd: None,
            key_origin: None,
            key_expires_at_ms: None,
            key_header: None,
            key_prefix: None,
            extra_headers: BTreeMap::new(),
            reasoning_field: None,
            reasoning_effort: None,
            reasoning_effort_explicit: false,
            send_reasoning: false,
            include_stream_usage: true,
            session_header: Some("x-opencode-session".into()),
            max_concurrent_requests: None,
        }
    }

    fn build_request(
        cfg: &ProviderConfig,
        session_id: &str,
        model: &str,
        messages: &[ChatMessage],
        tools: &[Value],
        cache_ttl: Option<&str>,
        parallel_calls: bool,
    ) -> BuiltRequest {
        wire(cfg.clone(), session_id, cache_ttl).build(&Step {
            model,
            messages,
            tools,
            parallel_calls,
        })
    }

    fn wire(cfg: ProviderConfig, session_id: &str, cache_ttl: Option<&str>) -> Completions {
        Completions {
            cfg,
            session_id: session_id.into(),
            cache_ttl: cache_ttl.map(str::to_string),
        }
    }

    fn header<'a>(request: &'a BuiltRequest, name: &str) -> Option<&'a str> {
        request
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn conversation() -> Vec<ChatMessage> {
        vec![ChatMessage::system("sys"), ChatMessage::user("task")]
    }

    #[test]
    fn past_reasoning_goes_back_only_where_the_provider_takes_it() {
        let call = ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            args: json!({"command": "ls"}),
        };
        let mut messages = conversation();
        messages
            .push(ChatMessage::assistant("", vec![(&call).into()]).with_reasoning("look first"));
        messages.push(ChatMessage::tool("c1", "a.txt"));
        let mut cfg = openrouter();
        let off = build_request(&cfg, "s", "m", &messages, &[], None, false);
        assert!(
            off.body.to_value().unwrap()["messages"][2]
                .get("reasoning_content")
                .is_none()
        );
        cfg.send_reasoning = true;
        let on = build_request(&cfg, "s", "m", &messages, &[], None, false);
        assert_eq!(
            on.body.to_value().unwrap()["messages"][2]["reasoning_content"],
            "look first"
        );
        // Only the turn that had reasoning carries it.
        assert!(
            on.body.to_value().unwrap()["messages"][3]
                .get("reasoning_content")
                .is_none()
        );
        cfg.reasoning_field = Some("reasoning".into());
        let named = build_request(&cfg, "s", "m", &messages, &[], None, false);
        assert_eq!(
            named.body.to_value().unwrap()["messages"][2]["reasoning"],
            "look first"
        );
    }

    #[test]
    fn openrouter_sends_session_id_in_the_body() {
        let request = build_request(
            &openrouter(),
            "ses_01ABC",
            "deepseek/deepseek-chat",
            &conversation(),
            &[],
            None,
            false,
        );
        assert_eq!(request.body.to_value().unwrap()["session_id"], "ses_01ABC");
        assert_eq!(request.body.to_value().unwrap()["stream"], true);
        assert_eq!(
            request.body.to_value().unwrap()["stream_options"]["include_usage"],
            true
        );
        assert_eq!(request.body.to_value().unwrap()["usage"]["include"], true);
        assert!(header(&request, "x-opencode-session").is_none());
        assert!(request.body.get("provider").is_none());
        assert_eq!(request.url, "https://openrouter.ai/api/v1/chat/completions");
    }

    #[test]
    fn go_sends_the_session_header_and_ua_and_no_body_session() {
        let request = build_request(
            &go(),
            "ses_01ABC",
            "glm-5",
            &conversation(),
            &[],
            None,
            false,
        );
        assert_eq!(header(&request, "x-opencode-session"), Some("ses_01ABC"));
        assert_eq!(
            header(&request, "user-agent"),
            Some(concat!("kelir/", env!("CARGO_PKG_VERSION")))
        );
        assert_eq!(header(&request, "authorization"), Some("Bearer oc_sk-test"));
        assert!(request.body.get("session_id").is_none());
        assert!(request.body.get("usage").is_none());
        assert!(request.body.get("cache_control").is_none());
        assert_eq!(
            request.url,
            "https://opencode.ai/inference/go/v1/chat/completions"
        );
    }

    #[test]
    fn cache_control_only_for_anthropic_and_qwen() {
        for model in [
            "anthropic/claude-sonnet-4.5",
            "qwen/qwen3-coder",
            "some/claude-x",
        ] {
            let request = build_request(
                &openrouter(),
                "ses_1",
                model,
                &conversation(),
                &[],
                None,
                false,
            );
            assert_eq!(
                request.body.to_value().unwrap()["cache_control"],
                json!({"type": "ephemeral"}),
                "{model}"
            );
        }
        for model in ["deepseek/deepseek-chat", "openai/gpt-5", "x-ai/grok-4"] {
            let request = build_request(
                &openrouter(),
                "ses_1",
                model,
                &conversation(),
                &[],
                None,
                false,
            );
            assert!(
                request.body.get("cache_control").is_none(),
                "{model} must rely on automatic caching"
            );
        }
    }

    #[test]
    fn a_refusal_for_the_body_size_is_read_as_one() {
        // The exact refusals met in practice (2026-12-02 playtest session).
        for message in [
            "http 400: provider refused: {\"error\":{\"message\":\"Upstream request failed: \
             [invalid_request_error] decoded body exceeds 50331648 bytes\"}}",
            "http 413: provider refused: {\"error\":{\"message\":\"Request bodies must be at \
             most 64 MiB. Please reduce the length of the messages or attachments, or run \
             compaction.\"}}",
            "http 400: provider refused: this model's maximum context length is 128000 tokens",
        ] {
            let error = ProviderError::http(400, message, None);
            assert!(error.too_large(), "{message}");
        }
        // A refusal compaction cannot fix, or an outage that merely mentions a byte count.
        for (status, message) in [
            (400, "unknown model"),
            (400, "unsupported image"),
            (400, "messages: field required"),
            (500, "decoded body exceeds 50331648 bytes"),
        ] {
            let error = ProviderError::http(status, message, None);
            assert!(!error.too_large(), "{status} {message}");
        }
        // A transport failure has no status, so it is never a size refusal.
        assert!(!ProviderError::transport("body exceeds the maximum").too_large());
    }

    #[test]
    fn prefix_only_grows_across_steps() {
        let tools = vec![json!({"type": "function"})];
        let mut messages = vec![ChatMessage::system("sys"), ChatMessage::user("task")];

        let step_one = build_request(&openrouter(), "s", "m", &messages, &tools, None, false);
        let first_prefix = step_one.body.to_value().unwrap()["messages"]
            .as_array()
            .unwrap()
            .clone();

        let call = ToolCall {
            id: "call_1".into(),
            name: "bash".into(),
            args: json!({"command": "ls"}),
        };
        messages.push(ChatMessage::assistant("", vec![(&call).into()]));
        messages.push(ChatMessage::tool("call_1", "a.txt"));
        messages.push(ChatMessage::assistant("done", Vec::new()));

        let step_two = build_request(&openrouter(), "s", "m", &messages, &tools, None, false);
        let second = step_two.body.to_value().unwrap()["messages"]
            .as_array()
            .unwrap()
            .clone();

        assert_eq!(second.len(), first_prefix.len() + 3);
        assert_eq!(&second[..first_prefix.len()], first_prefix.as_slice());
        // Tools are frozen too: byte-identical from step to step.
        assert_eq!(
            step_one.body.to_value().unwrap()["tools"],
            step_two.body.to_value().unwrap()["tools"]
        );
    }

    #[test]
    fn a_refusal_keeps_a_redacted_body_and_an_outage_keeps_none() {
        let mut cfg = openrouter();
        cfg.key = Some("fixture-key-not-a-credential".into());
        let wire = wire(cfg, "ses_1", None);
        let message_for = |code, body: &str| wire.refusal(code, body).message;
        // An outage: the status and its class, never the body.
        assert_eq!(
            message_for(
                503,
                "upstream said: Bearer fixture-key-not-a-credential refused"
            ),
            "http 503: provider error"
        );
        assert_eq!(message_for(429, "slow down"), "http 429: rate limited");
        // A refusal: the body is the answer, minus any credential.
        assert_eq!(
            message_for(400, "unknown model; key fixture-key-not-a-credential"),
            "http 400: provider refused: unknown model; key [redacted]"
        );
        assert_eq!(message_for(404, "  "), "http 404: provider refused");
    }

    #[test]
    fn parallel_tool_calls_is_asked_for_only_when_the_model_takes_it() {
        let tools = vec![json!({"type": "function"})];
        let off = build_request(
            &openrouter(),
            "s",
            "m",
            &conversation(),
            &tools,
            None,
            false,
        );
        assert!(off.body.get("parallel_tool_calls").is_none());
        let on = build_request(&openrouter(), "s", "m", &conversation(), &tools, None, true);
        assert_eq!(
            on.body.to_value().unwrap()["parallel_tool_calls"],
            json!(true)
        );
        // Go does not document the field, so it is not guessed at.
        let go_on = build_request(&go(), "s", "m", &conversation(), &tools, None, true);
        assert!(go_on.body.get("parallel_tool_calls").is_none());
    }
}

#[cfg(test)]
#[path = "tests/chatgpt_transport.rs"]
mod chatgpt_transport;

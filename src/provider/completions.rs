//! Chat Completions: OpenRouter, OpenCode Go and any local server that speaks the same protocol.
//! OpenRouter wants the session id in the body (`session_id`) for sticky routing; OpenCode Go
//! wants `x-opencode-session` and a `kelir/<version>` User-Agent header.
//! Neither ever gets `provider.order` (it would undo stickiness).
//! `stream_options.include_usage` is on by default so cache hits can be measured.

use serde_json::{Value, json};

use super::body::{Body, Rope};
use super::error::{ProviderError, partial_error};
use super::models::{self, ModelInfo};
use super::settings::{ProviderConfig, ProviderKind};
use super::sse::SseEvent;
use super::stream::Assembler;
use super::wire::{BoxFuture, BuiltRequest, Refusal, Step, Wire};
use crate::VERSION;

/// Models that need an explicit, forward-moving cache breakpoint on OpenRouter (DeepSeek,
/// OpenAI, Grok, Moonshot, Z.AI and Gemini 2.5+ cache automatically).
pub fn needs_explicit_cache_control(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    model.contains("anthropic/") || model.contains("claude") || model.contains("qwen")
}

pub fn chat_completions_url(base_url: &str) -> String {
    let (path, query) = split_endpoint(base_url);
    if path.ends_with("/chat/completions") {
        format!("{path}{query}")
    } else {
        format!("{path}/chat/completions{query}")
    }
}

/// The provider's model-list URL, derived from the same base as the completion URL: a `base_url` that
/// already names a full path — `…/v1/chat/completions`, which [`chat_completions_url`] accepts, or a
pub fn models_url(base_url: &str) -> String {
    let (base, query) = split_endpoint(base_url);
    format!(
        "{}/models{query}",
        crate::provider::models::normalise_base(base)
    )
}

/// Keep provider query parameters (e.g. Azure's API version) after the route.
fn split_endpoint(endpoint: &str) -> (&str, &str) {
    let endpoint = endpoint.trim();
    let offset = endpoint.find('?').unwrap_or(endpoint.len());
    let (path, query) = endpoint.split_at(offset);
    (path.trim_end_matches('/'), query)
}

/// Arbitrary headers may contain credentials that HTTP libraries do not recognize as sensitive.
pub fn provider_redirects(cfg: &ProviderConfig) -> reqwest::redirect::Policy {
    if cfg.kind == ProviderKind::ChatGpt
        || cfg.key_header.is_some()
        || !cfg.extra_headers.is_empty()
    {
        reqwest::redirect::Policy::none()
    } else {
        reqwest::redirect::Policy::default()
    }
}

/// The headers every provider request shares: content type, client identity, the provider's key,
/// the session header and any configured extras. The streaming client and the gate's auxiliary
/// scorer both go through here so a provider's wire requirements are written once.
pub fn request_headers(
    cfg: &ProviderConfig,
    session_id: &str,
    accept: Option<&str>,
) -> Vec<(String, String)> {
    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
    if let Some(accept) = accept {
        headers.push(("accept".to_string(), accept.to_string()));
    }
    headers.push(("user-agent".to_string(), format!("kelir/{VERSION}")));
    if let Some(key) = cfg.key.as_deref().filter(|key| !key.is_empty()) {
        let name = cfg.key_header.as_deref().unwrap_or("authorization");
        let default_prefix = if name.eq_ignore_ascii_case("authorization") {
            "Bearer "
        } else {
            ""
        };
        let prefix = cfg.key_prefix.as_deref().unwrap_or(default_prefix);
        headers.push((name.to_ascii_lowercase(), format!("{prefix}{key}")));
    }
    if cfg.kind == ProviderKind::OpencodeGo {
        headers.push(("x-opencode-session".to_string(), session_id.to_string()));
    } else if let Some(header) = &cfg.session_header {
        headers.push((header.to_ascii_lowercase(), session_id.to_string()));
    }
    for (name, value) in &cfg.extra_headers {
        headers.retain(|(header, _)| !header.eq_ignore_ascii_case(name));
        headers.push((name.to_ascii_lowercase(), value.clone()));
    }
    headers
}

#[derive(Debug)]
pub(super) struct Completions {
    pub cfg: ProviderConfig,
    pub session_id: String,
    pub cache_ttl: Option<String>,
}

impl Completions {
    fn body(&self, step: &Step<'_>) -> Body {
        let cfg = &self.cfg;
        let reasoning_key = cfg
            .reasoning_field
            .as_deref()
            .unwrap_or("reasoning_content");
        let mut list = Rope::default();
        for message in step.messages {
            if !list.is_empty() {
                list.raw(",");
            }
            message.write(&mut list, cfg.send_reasoning.then_some(reasoning_key));
        }
        let mut body = Body::new("messages", Vec::new(), list);
        body.set("model", json!(step.model));
        body.set("stream", json!(true));
        if !step.tools.is_empty() {
            body.set("tools", Value::Array(step.tools.to_vec()));
        }
        if step.parallel_calls && cfg.kind == ProviderKind::OpenRouter {
            body.set("parallel_tool_calls", json!(true));
        }
        if cfg.include_stream_usage {
            body.set("stream_options", json!({"include_usage": true}));
        }
        // Hidden reasoning is asked for explicitly.
        if let Some(effort) = cfg.reasoning_effort.as_deref().filter(|e| !e.is_empty()) {
            body.set("reasoning_effort", json!(effort));
        }
        if cfg.kind == ProviderKind::OpenRouter {
            body.set("session_id", json!(self.session_id));
            // OpenRouter only includes its billed amount when usage reporting is requested.
            body.set("usage", json!({"include": true}));
            if needs_explicit_cache_control(step.model) {
                let mut cache = json!({"type": "ephemeral"});
                if let Some(ttl) = &self.cache_ttl {
                    cache["ttl"] = Value::String(ttl.clone());
                }
                body.set("cache_control", cache);
            }
        }
        body
    }
}

impl Wire for Completions {
    fn build(&self, step: &Step<'_>) -> BuiltRequest {
        BuiltRequest {
            url: chat_completions_url(&self.cfg.base_url),
            headers: request_headers(&self.cfg, &self.session_id, Some("text/event-stream")),
            body: self.body(step),
        }
    }

    fn call<'a>(
        &'a self,
        http: &'a reqwest::Client,
        request: &'a BuiltRequest,
    ) -> BoxFuture<'a, Result<reqwest::RequestBuilder, ProviderError>> {
        let mut builder = http.post(&request.url);
        for (name, value) in &request.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        Box::pin(std::future::ready(Ok(builder)))
    }

    fn list_models<'a>(
        &'a self,
        http: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<reqwest::RequestBuilder, String>> {
        let mut builder = http.get(models_url(&self.cfg.base_url));
        for (name, value) in request_headers(&self.cfg, &self.session_id, Some("application/json"))
        {
            builder = builder.header(name, value);
        }
        Box::pin(std::future::ready(Ok(builder)))
    }

    fn read_models(&self, body: &str) -> Result<Vec<ModelInfo>, String> {
        models::parse(body).map_err(|error| models::short_reason(&error))
    }

    /// The provider's own words, without any credential they quote. An outage's body says nothing
    /// useful, so only its class is kept.
    fn refusal(&self, code: u16, body: &str) -> Refusal {
        let reason = super::retry::status_reason(code);
        if super::retry::status_is_retryable(code) {
            return Refusal::new(format!("http {code}: {reason}"));
        }
        let mut body = body.trim().to_string();
        let key = self.cfg.key.iter();
        for secret in key.chain(self.cfg.extra_headers.values()) {
            if !secret.is_empty() {
                body = body.replace(secret.as_str(), "[redacted]");
            }
        }
        let body = crate::util::truncate_chars(&body, 500);
        Refusal::new(if body.is_empty() {
            format!("http {code}: {reason}")
        } else {
            format!("http {code}: {reason}: {body}")
        })
    }

    fn feed(&self, assembler: &mut Assembler, event: &SseEvent) -> Result<(), ProviderError> {
        assembler
            .feed_event(event)
            .map_err(|message| partial_error(message, assembler))
    }

    fn finished(&self, assembler: &Assembler) -> bool {
        assembler.done || assembler.finish_reason.is_some()
    }

    fn rereads_key(&self) -> bool {
        true
    }

    fn forbid_tools(&self, body: &mut Body) {
        body.set("tool_choice", Value::String("none".into()));
    }

    fn limit_effort(&self, body: &mut Body, fit: Option<&dyn Fn(&str) -> String>) {
        const FIELD: &str = "reasoning_effort";
        let Some(fit) = fit else {
            body.remove(FIELD);
            return;
        };
        let wanted = body.get(FIELD).and_then(Value::as_str).map(str::to_string);
        if let Some(wanted) = wanted {
            let effort = fit(&wanted);
            if effort != wanted {
                body.set(FIELD, Value::String(effort));
            }
        }
    }
}

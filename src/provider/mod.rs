//! Chat Completions and ChatGPT-plan Responses transports.
//! OpenRouter wants the session id in the body (`session_id`) for sticky routing; OpenCode Go
//! wants `x-opencode-session` and a `kelir/<version>` User-Agent header.
//! Neither ever gets `provider.order` (it would undo stickiness).
//! `stream_options.include_usage` is on by default so cache hits can be measured.

pub mod body;
pub mod chat;
pub mod governor;
pub mod keys;
pub mod models;
mod responses;
pub mod retry;
pub mod settings;
pub mod siwc;
pub mod sse;
pub mod stream;
pub mod usage;

use std::time::Duration;

use serde_json::{Value, json};

use crate::provider::body::{Body, Rope};
use crate::provider::chat::ChatMessage;
use crate::provider::settings::{ProviderConfig, ProviderKind};
use crate::provider::stream::{Assembler, Delta};
use crate::{VERSION, provider::sse::SseParser};

/// A request ready to send: URL, headers and body.
#[derive(Debug, Clone)]
pub struct BuiltRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

impl BuiltRequest {
    /// The same request without one body field: what a retry sends when the provider answered 400 *because*
    pub fn without_field(&self, field: &str) -> BuiltRequest {
        let mut body = self.body.clone();
        body.remove(field);
        BuiltRequest {
            url: self.url.clone(),
            headers: self.headers.clone(),
            body,
        }
    }

    pub fn has_field(&self, field: &str) -> bool {
        self.body.get(field).is_some()
    }
}

/// Does an error message name `field` as the thing it refused?
pub const OPTIONAL_CAPABILITIES: [&str; 4] = [
    "reasoning_effort",
    "reasoning",
    "parallel_tool_calls",
    "tool_choice",
];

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

/// How many times a *resumed turn* is tried again after a retryable failure: surviving an outage is
/// what `resume` is for.
pub const TURN_ATTEMPTS: u32 = 3;

/// Backoff before attempt `attempt + 1`: 200 ms, 400 ms, 800 ms…
pub fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(200u64.saturating_mul(1u64 << attempt.min(5)))
}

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
pub(crate) fn provider_redirects(cfg: &ProviderConfig) -> reqwest::redirect::Policy {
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
    if cfg.kind == ProviderKind::ChatGpt {
        return headers;
    }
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

/// Build the request for one step. `messages` already starts with the frozen system message.
pub fn build_request(
    cfg: &ProviderConfig,
    session_id: &str,
    model: &str,
    messages: &[ChatMessage],
    tools: &[Value],
    cache_ttl: Option<&str>,
    parallel_calls: bool,
) -> BuiltRequest {
    let headers = request_headers(cfg, session_id, Some("text/event-stream"));
    if cfg.kind == ProviderKind::ChatGpt {
        return BuiltRequest {
            url: format!("{}/responses", crate::provider::settings::CHATGPT_BASE_URL),
            headers,
            body: responses::build_request(
                model,
                messages,
                tools,
                cfg.reasoning_effort.as_deref(),
                parallel_calls,
            ),
        };
    }

    let reasoning_key = cfg
        .reasoning_field
        .as_deref()
        .unwrap_or("reasoning_content");
    let mut list = Rope::default();
    for message in messages {
        if !list.is_empty() {
            list.raw(",");
        }
        message.write(&mut list, cfg.send_reasoning.then_some(reasoning_key));
    }
    let mut body = Body::new("messages", Vec::new(), list);
    body.set("model", json!(model));
    body.set("stream", json!(true));
    if !tools.is_empty() {
        body.set("tools", Value::Array(tools.to_vec()));
    }
    if parallel_calls && cfg.kind == ProviderKind::OpenRouter {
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
        body.set("session_id", json!(session_id));
        // OpenRouter only includes its billed amount when usage reporting is requested.
        body.set("usage", json!({"include": true}));
        if needs_explicit_cache_control(model) {
            let mut cache = json!({"type": "ephemeral"});
            if let Some(ttl) = cache_ttl {
                cache["ttl"] = Value::String(ttl.to_string());
            }
            body.set("cache_control", cache);
        }
    }

    BuiltRequest {
        url: chat_completions_url(&cfg.base_url),
        headers,
        body,
    }
}

/// Send `body`. A large one is read from the session log while it goes out, which the HTTP client
/// cannot do a second time, so a redirect that wants the body again gets it from memory.
async fn send(
    builder: reqwest::RequestBuilder,
    body: &Body,
) -> Result<reqwest::Response, ProviderError> {
    let unreadable =
        |error| ProviderError::new(format!("cannot build the request: {error}"), false);
    let failed = |error| ProviderError::transport(format!("request failed: {error}"));
    let again = builder.try_clone();
    let (http, once) = body.to_http().map_err(unreadable)?;
    let response = builder.body(http).send().await.map_err(failed)?;
    match again {
        Some(again) if once && matches!(response.status().as_u16(), 307 | 308) => {
            let bytes = body.to_bytes().map_err(unreadable)?;
            again.body(bytes).send().await.map_err(failed)
        }
        _ => Ok(response),
    }
}

#[derive(Clone, Debug)]
pub struct Client {
    http: reqwest::Client,
    cfg: ProviderConfig,
    chatgpt_account: Option<String>,
    #[cfg(test)]
    chatgpt_fixture: Option<ChatGptFixture>,
    session_id: String,
    cache_ttl: Option<String>,
}

impl Client {
    pub fn new(
        cfg: ProviderConfig,
        session_id: &str,
        cache_ttl: Option<String>,
    ) -> Result<Self, ProviderError> {
        if cfg.key.is_none() && cfg.key_env.is_some() {
            return Err(ProviderError::new(
                format!(
                    "missing API key: set {}",
                    cfg.key_env.as_deref().unwrap_or("<key env>")
                ),
                false,
            ));
        }
        let chatgpt_account = if cfg.kind == ProviderKind::ChatGpt {
            if cfg.base_url != crate::provider::settings::CHATGPT_BASE_URL {
                return Err(ProviderError::new("invalid ChatGPT plan endpoint", false));
            }
            Some(siwc::account_id().map_err(|why| ProviderError::new(why, false))?)
        } else {
            None
        };
        let mut http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .redirect(provider_redirects(&cfg))
            // Streaming chunks are small writes; Nagle would hold them for the
            // peer's delayed ACK.
            .tcp_nodelay(true);
        if chatgpt_account.is_some() {
            // Only the documented host receives the bearer token, including on
            // redirects. Environment proxies are never used for this credential.
            http = http.https_only(true).no_proxy();
        }
        let http = http
            .build()
            .map_err(|error| ProviderError::new(format!("http client: {error}"), false))?;
        Ok(Self {
            http,
            cfg,
            chatgpt_account,
            #[cfg(test)]
            chatgpt_fixture: None,
            session_id: session_id.to_string(),
            cache_ttl,
        })
    }

    pub fn provider_name(&self) -> ProviderKind {
        self.cfg.kind
    }

    /// The session id auxiliary callers must send with the provider's session header.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The base URL this client talks to, as configured (`KELIR_BASE_URL`
    /// included): the endpoint the metadata cache belongs to.
    pub fn base_url(&self) -> String {
        self.cfg.base_url.clone()
    }

    pub fn rereads_api_key(&self, status: Option<u16>) -> bool {
        self.provider_name() != ProviderKind::ChatGpt && matches!(status, Some(401 | 403))
    }

    pub fn catalogue_endpoint(&self) -> String {
        models::account_endpoint(
            self.provider_name().name(),
            &self.base_url(),
            self.chatgpt_account.as_deref(),
        )
    }

    async fn chatgpt_access_token(&self) -> Result<String, String> {
        #[cfg(test)]
        if let Some(mock) = &self.chatgpt_fixture {
            return Ok(mock.token.clone());
        }
        let account = self
            .chatgpt_account
            .as_deref()
            .ok_or("ChatGPT plan is not connected")?;
        siwc::access_token_for(account).await
    }

    /// What the `error` event and the screen say about a refused request.
    fn message_for(&self, code: u16, body: &str) -> String {
        let reason = crate::provider::retry::status_reason(code);
        if crate::provider::retry::status_is_retryable(code) {
            return format!("http {code}: {reason}");
        }
        let mut body = body.trim().to_string();
        if let Some(key) = self.cfg.key.as_deref().filter(|key| !key.is_empty()) {
            body = body.replace(key, "[redacted]");
        }
        for value in self
            .cfg
            .extra_headers
            .values()
            .filter(|value| !value.is_empty())
        {
            body = body.replace(value, "[redacted]");
        }
        let body = crate::util::truncate_chars(&body, 500);
        if body.is_empty() {
            format!("http {code}: {reason}")
        } else {
            format!("http {code}: {reason}: {body}")
        }
    }

    /// The provider's own model list, for the metadata kelir does not hardcode (context window, tool
    /// support, the capability gates).
    pub async fn models(&self) -> Result<Vec<crate::provider::models::ModelInfo>, String> {
        let url = models_url(&self.cfg.base_url);
        #[cfg(test)]
        let url = self
            .chatgpt_fixture
            .as_ref()
            .map_or(url, |mock| format!("{}/models", mock.base));
        let mut request = self.http.get(&url).header("accept", "application/json");
        if self.cfg.kind == ProviderKind::ChatGpt {
            request = request.bearer_auth(self.chatgpt_access_token().await?);
        } else {
            request = self.http.get(&url);
            for (name, value) in
                request_headers(&self.cfg, &self.session_id, Some("application/json"))
            {
                request = request.header(name, value);
            }
        }
        let response = request
            .send()
            .await
            .map_err(|error| crate::provider::models::short_reason(&error.to_string()))?;
        if !response.status().is_success() {
            return Err(format!("http {}", response.status()));
        }
        let body = response
            .text()
            .await
            .map_err(|error| crate::provider::models::short_reason(&error.to_string()))?;
        if self.cfg.kind == ProviderKind::ChatGpt {
            models::parse_chatgpt(&body)
        } else {
            models::parse(&body).map_err(|error| models::short_reason(&error))
        }
    }

    pub fn build(&self, model: &str, messages: &[ChatMessage], tools: &[Value]) -> BuiltRequest {
        build_request(
            &self.cfg,
            &self.session_id,
            model,
            messages,
            tools,
            self.cache_ttl.as_deref(),
            false,
        )
    }

    /// The same, with the model's own `parallel_tool_calls` capability, which
    /// the session resolves from the provider's model list.
    pub fn build_with(
        &self,
        model: &str,
        messages: &[ChatMessage],
        tools: &[Value],
        parallel_calls: bool,
    ) -> BuiltRequest {
        build_request(
            &self.cfg,
            &self.session_id,
            model,
            messages,
            tools,
            self.cache_ttl.as_deref(),
            parallel_calls,
        )
    }

    /// Send one request and assemble the stream. Any connect, transport or
    /// truncated-stream failure comes back as a (usually retryable) error.
    pub async fn stream(&self, request: &BuiltRequest) -> Result<Assembler, ProviderError> {
        self.stream_with(request, &mut |_| {}).await
    }

    /// The same, handing each new piece of text to `on_delta` as it arrives. The callback must
    /// return quickly: it runs on the stream's own task.
    pub async fn stream_with(
        &self,
        request: &BuiltRequest,
        on_delta: &mut (dyn FnMut(Delta) + Send),
    ) -> Result<Assembler, ProviderError> {
        let is_chatgpt = self.cfg.kind == ProviderKind::ChatGpt;
        let url = if is_chatgpt {
            // Do not trust a caller-supplied BuiltRequest's destination or headers.
            format!("{}/responses", crate::provider::settings::CHATGPT_BASE_URL)
        } else {
            request.url.clone()
        };
        #[cfg(test)]
        let url = self
            .chatgpt_fixture
            .as_ref()
            .map_or(url, |mock| format!("{}/responses", mock.base));
        let mut builder = self.http.post(url);
        if is_chatgpt {
            let token = self
                .chatgpt_access_token()
                .await
                .map_err(|why| ProviderError::new(why, false))?;
            builder = builder
                .bearer_auth(token)
                .header("accept", "text/event-stream")
                .header("user-agent", concat!("kelir/", env!("CARGO_PKG_VERSION")));
        } else {
            for (name, value) in &request.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
        }
        if !request
            .headers
            .iter()
            .any(|(name, _)| !is_chatgpt && name.eq_ignore_ascii_case("content-type"))
        {
            builder = builder.header("content-type", "application/json");
        }
        let response = send(builder, &request.body).await?;

        let status = response.status();
        if !status.is_success() {
            let code = status.as_u16();
            // Read the headers before the body: they are gone with it, and they
            // are what says how long the provider wants kelir to wait.
            let retry_after = crate::provider::retry::header_hint(
                response
                    .headers()
                    .iter()
                    .filter_map(|(name, value)| Some((name.as_str(), value.to_str().ok()?))),
                std::time::SystemTime::now(),
            );
            // The body is read to drain the connection, and it is *not* put on the event: a gateway that quotes
            // the request (or a 4xx that prints the key) would write a credential into `events.jsonl` and into
            let body = response.text().await.unwrap_or_default();
            let error_code = if is_chatgpt {
                serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|error| error["error"]["code"].as_str().map(str::to_owned))
            } else {
                None
            };
            let plan_limit =
                error_code.as_deref() == Some("subscription_sharing_usage_limit_exceeded");
            let ineligible =
                error_code.as_deref() == Some("subscription_sharing_user_not_eligible");
            let message = if plan_limit {
                format!(
                    "ChatGPT plan usage limit reached. Manage usage: {}",
                    siwc::USAGE_URL
                )
            } else if ineligible {
                format!(
                    "This ChatGPT account or workspace is not eligible for plan usage in Kelir. Manage usage: {}",
                    siwc::USAGE_URL
                )
            } else if is_chatgpt {
                match code {
                    401 | 403 => "ChatGPT plan authorization was refused. Run `kelir auth login` and check the selected account or workspace.".to_string(),
                    429 => format!("ChatGPT plan temporarily rate limited. Manage usage: {}", siwc::USAGE_URL),
                    // A provider body may echo a request or credential. Match
                    // known recovery conditions without exposing the raw body.
                    400 if refused_for_size(&body) => "ChatGPT plan: request too large".to_string(),
                    400 if names_field(&body, "parallel_tool_calls") => "http 400: ChatGPT plan refused parallel_tool_calls".to_string(),
                    400 if names_field(&body, "reasoning") => "http 400: ChatGPT plan refused reasoning".to_string(),
                    404 => "ChatGPT plan: model not found; run `kelir models --provider chatgpt --refresh`".to_string(),
                    _ => format!("ChatGPT plan: HTTP {code} {}", retry::status_reason(code)),
                }
            } else {
                self.message_for(code, &body)
            };
            let mut error = ProviderError::http(code, message, retry_after);
            if plan_limit || ineligible {
                error.retryable = false;
            }
            return Err(error);
        }

        let mut response = response;
        let mut parser = SseParser::new();
        let mut assembler = Assembler::new(self.cfg.reasoning_field.clone());

        loop {
            if assembler.done {
                break;
            }
            let eof = match response.chunk().await {
                Ok(Some(chunk)) => {
                    parser.push(&chunk);
                    false
                }
                Ok(None) => {
                    parser.finish();
                    true
                }
                Err(error) => {
                    return Err(partial_error(
                        format!("stream interrupted: {error}"),
                        &assembler,
                    ));
                }
            };
            // The text one chunk brought is announced once, however many events it took. A tool
            // is announced at its place in the text, and a bad event still lets the text before
            // it through.
            let mut fed = Ok(());
            while fed.is_ok()
                && !assembler.done
                && let Some(event) = parser.next_event()
            {
                fed = if is_chatgpt {
                    responses::feed_event(&mut assembler, &event)
                } else {
                    assembler
                        .feed_event(&event)
                        .map_err(|message| partial_error(message, &assembler))
                };
                if assembler.has_new_call() {
                    for delta in assembler.take_pending() {
                        on_delta(delta);
                    }
                }
            }
            for delta in assembler.take_pending() {
                on_delta(delta);
            }
            fed?;
            if eof {
                break;
            }
        }

        if !assembler.done && (is_chatgpt || assembler.finish_reason.is_none()) {
            return Err(partial_error(
                "stream ended before the model finished".to_string(),
                &assembler,
            ));
        }
        Ok(assembler)
    }
}

fn partial_error(message: impl Into<String>, assembler: &Assembler) -> ProviderError {
    let tool_call_started = !assembler.tool_calls().is_empty();
    let mut error = ProviderError::transport(message);
    error.tool_call_started = tool_call_started;
    if tool_call_started {
        error.retryable = false;
    }
    error
}

#[cfg(test)]
#[derive(Clone)]
struct ChatGptFixture {
    base: String,
    token: String,
}
#[cfg(test)]
impl std::fmt::Debug for ChatGptFixture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[local ChatGPT fixture]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::chat::ToolCall;
    use crate::provider::settings::ProviderKind;
    use serde_json::json;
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
        let client = Client::new(cfg, "ses_1", None).unwrap();
        // An outage: the status and its class, never the body.
        assert_eq!(
            client.message_for(
                503,
                "upstream said: Bearer fixture-key-not-a-credential refused"
            ),
            "http 503: provider error"
        );
        assert_eq!(
            client.message_for(429, "slow down"),
            "http 429: rate limited"
        );
        // A refusal: the body is the answer, minus any credential.
        assert_eq!(
            client.message_for(400, "unknown model; key fixture-key-not-a-credential"),
            "http 400: provider refused: unknown model; key [redacted]"
        );
        assert_eq!(client.message_for(404, "  "), "http 404: provider refused");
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

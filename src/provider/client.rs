//! Sends a step to the provider and assembles the stream, whatever the protocol.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::body::Body;
use super::chat::ChatMessage;
use super::completions::{Completions, provider_redirects};
use super::error::{ProviderError, partial_error};
use super::models;
use super::plan::Plan;
use super::settings::{ProviderConfig, ProviderKind};
use super::sse::SseParser;
use super::stream::{Assembler, Delta};
use super::wire::{BuiltRequest, Step, Wire};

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
    pub(super) http: reqwest::Client,
    pub(super) wire: Arc<dyn Wire>,
    pub(super) kind: ProviderKind,
    pub(super) base_url: String,
    pub(super) reasoning_field: Option<String>,
    pub(super) session_id: String,
}

impl Client {
    pub fn new(
        cfg: ProviderConfig,
        session_id: &str,
        cache_ttl: Option<String>,
    ) -> Result<Self, ProviderError> {
        if cfg.key.is_none()
            && let Some(name) = &cfg.key_env
        {
            return Err(ProviderError::new(
                format!("missing API key: set {name}"),
                false,
            ));
        }
        let mut http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .redirect(provider_redirects(&cfg))
            // Streaming chunks are small writes; Nagle would hold them for the
            // peer's delayed ACK.
            .tcp_nodelay(true);
        let (kind, base_url) = (cfg.kind, cfg.base_url.clone());
        let reasoning_field = cfg.reasoning_field.clone();
        let wire: Arc<dyn Wire> = if kind == ProviderKind::ChatGpt {
            // Only the documented host receives the bearer token, including on
            // redirects. Environment proxies are never used for this credential.
            http = http.https_only(true).no_proxy();
            Arc::new(Plan::signed_in(&base_url, cfg.reasoning_effort)?)
        } else {
            Arc::new(Completions {
                cfg,
                session_id: session_id.to_string(),
                cache_ttl,
            })
        };
        let http = http
            .build()
            .map_err(|error| ProviderError::new(format!("http client: {error}"), false))?;
        Ok(Self {
            http,
            wire,
            kind,
            base_url,
            reasoning_field,
            session_id: session_id.to_string(),
        })
    }

    /// The session id auxiliary callers must send with the provider's session header.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The base URL this client talks to, as configured (`KELIR_BASE_URL`
    /// included): the endpoint the metadata cache belongs to.
    pub fn base_url(&self) -> String {
        self.base_url.clone()
    }

    pub fn rereads_api_key(&self, status: Option<u16>) -> bool {
        matches!(status, Some(401 | 403)) && self.wire.rereads_key()
    }

    /// Whether this client is tied to a signed-in account, which it then keeps for its whole life.
    pub fn has_account(&self) -> bool {
        self.wire.account().is_some()
    }

    pub fn catalogue_endpoint(&self) -> String {
        models::account_endpoint(self.kind.name(), &self.base_url, self.wire.account())
    }

    /// The provider's own model list, for the metadata kelir does not hardcode (context window, tool
    /// support, the capability gates).
    pub async fn models(&self) -> Result<Vec<models::ModelInfo>, String> {
        let short = |error: reqwest::Error| models::short_reason(&error.to_string());
        let request = self.wire.list_models(&self.http).await?;
        let response = request.send().await.map_err(short)?;
        if !response.status().is_success() {
            return Err(format!("http {}", response.status()));
        }
        self.wire
            .read_models(&response.text().await.map_err(short)?)
    }

    pub fn build(&self, model: &str, messages: &[ChatMessage], tools: &[Value]) -> BuiltRequest {
        self.build_with(model, messages, tools, false)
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
        self.wire.build(&Step {
            model,
            messages,
            tools,
            parallel_calls,
        })
    }

    /// Keep the tools in the request, for the cache, but let the model call none.
    pub fn forbid_tools(&self, request: &mut BuiltRequest) {
        self.wire.forbid_tools(&mut request.body);
    }

    /// Fit the reasoning effort to the model; `None` when the model takes none.
    pub fn limit_effort(&self, request: &mut BuiltRequest, fit: Option<&dyn Fn(&str) -> String>) {
        self.wire.limit_effort(&mut request.body, fit);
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
        let builder = self.wire.call(&self.http, request).await?;
        let response = send(builder, &request.body).await?;
        if !response.status().is_success() {
            return Err(self.refused(response).await);
        }
        self.read(response, on_delta).await
    }

    async fn refused(&self, response: reqwest::Response) -> ProviderError {
        let code = response.status().as_u16();
        // Read the headers before the body: they are gone with it, and they
        // are what says how long the provider wants kelir to wait.
        let retry_after = super::retry::header_hint(
            response
                .headers()
                .iter()
                .filter_map(|(name, value)| Some((name.as_str(), value.to_str().ok()?))),
            std::time::SystemTime::now(),
        );
        let body = response.text().await.unwrap_or_default();
        let refusal = self.wire.refusal(code, &body);
        let mut error = ProviderError::http(code, refusal.message, retry_after);
        error.retryable &= !refusal.last_word;
        error
    }

    async fn read(
        &self,
        mut response: reqwest::Response,
        on_delta: &mut (dyn FnMut(Delta) + Send),
    ) -> Result<Assembler, ProviderError> {
        let mut parser = SseParser::new();
        let mut assembler = Assembler::new(self.reasoning_field.clone());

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
                fed = self.wire.feed(&mut assembler, &event);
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

        if !self.wire.finished(&assembler) {
            return Err(partial_error(
                "stream ended before the model finished".to_string(),
                &assembler,
            ));
        }
        Ok(assembler)
    }
}

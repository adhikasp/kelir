//! The seam between the session and a provider's protocol. The client sends, waits and reads the
//! stream; everything that differs between protocols is a method here.

use std::pin::Pin;

use serde_json::Value;

use super::body::Body;
use super::chat::ChatMessage;
use super::error::ProviderError;
use super::models::ModelInfo;
use super::sse::SseEvent;
use super::stream::Assembler;

pub(super) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What one step asks for. `messages` already starts with the frozen system message.
pub struct Step<'a> {
    pub model: &'a str,
    pub messages: &'a [ChatMessage],
    pub tools: &'a [Value],
    pub parallel_calls: bool,
}

/// A request ready to send: URL, headers and body.
#[derive(Debug, Clone)]
pub struct BuiltRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

impl BuiltRequest {
    /// Leave one body field out: what a retry sends when the provider answered 400 because of it.
    pub fn drop_field(&mut self, field: &str) {
        self.body.remove(field);
    }

    pub fn has_field(&self, field: &str) -> bool {
        self.body.get(field).is_some()
    }
}

/// What a refused request means to the person reading it.
pub(super) struct Refusal {
    pub message: String,
    /// Asking again cannot help, whatever the status says.
    pub last_word: bool,
}

impl Refusal {
    pub fn new(message: String) -> Self {
        Self {
            message,
            last_word: false,
        }
    }
}

/// One provider protocol.
pub(super) trait Wire: std::fmt::Debug + Send + Sync {
    /// The request for one step.
    fn build(&self, step: &Step<'_>) -> BuiltRequest;

    /// Address and authorise a built request. The client adds the body.
    fn call<'a>(
        &'a self,
        http: &'a reqwest::Client,
        request: &'a BuiltRequest,
    ) -> BoxFuture<'a, Result<reqwest::RequestBuilder, ProviderError>>;

    /// The request for the provider's model list.
    fn list_models<'a>(
        &'a self,
        http: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<reqwest::RequestBuilder, String>>;

    fn read_models(&self, body: &str) -> Result<Vec<ModelInfo>, String>;

    /// What a refusal says to the person. It lands in the log, so it carries no credential.
    fn refusal(&self, code: u16, body: &str) -> Refusal;

    fn feed(&self, assembler: &mut Assembler, event: &SseEvent) -> Result<(), ProviderError>;

    /// Whether a stream that has ended really was the whole answer.
    fn finished(&self, assembler: &Assembler) -> bool;

    /// The signed-in account, for a provider that has one.
    fn account(&self) -> Option<&str> {
        None
    }

    /// Whether a 401 or 403 may be cured by reading the API key again.
    fn rereads_key(&self) -> bool;

    /// Keep the tools in the request, for the cache, but let the model call none.
    fn forbid_tools(&self, body: &mut Body);

    /// Fit the reasoning effort to the model; `None` when the model takes none.
    fn limit_effort(&self, body: &mut Body, fit: Option<&dyn Fn(&str) -> String>);
}

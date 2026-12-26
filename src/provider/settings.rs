//! What a provider is configured with: its name, its endpoint and where its key comes from.

use std::collections::BTreeMap;

pub const PROVIDER_OPENROUTER: &str = "openrouter";
pub const PROVIDER_GO: &str = "opencode-go";
/// A self-hosted OpenAI-compatible server (llama.cpp's `llama-server`, an engine's own `/v1`): no
/// account, usually no key, and a `base_url` that is the only thing a config has to say.
pub const PROVIDER_LOCAL: &str = "local";

pub const PROVIDER_CHATGPT: &str = "chatgpt";
pub const CHATGPT_BASE_URL: &str = "https://api.openai.com/v1";
pub const PROVIDERS: [&str; 4] = [
    PROVIDER_OPENROUTER,
    PROVIDER_GO,
    PROVIDER_LOCAL,
    PROVIDER_CHATGPT,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    OpenRouter,
    OpencodeGo,
    ChatGpt,
    /// A self-hosted OpenAI-compatible server: a key only when the config names one.
    Local,
}

impl ProviderKind {
    /// The one name this provider is configured and addressed by.
    pub fn name(self) -> &'static str {
        match self {
            ProviderKind::OpenRouter => PROVIDER_OPENROUTER,
            ProviderKind::OpencodeGo => PROVIDER_GO,
            ProviderKind::Local => PROVIDER_LOCAL,
            ProviderKind::ChatGpt => PROVIDER_CHATGPT,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    pub base_url: String,
    /// The variable this provider's key is read from, when one is named
    /// ([`crate::provider::keys`] has the precedence per provider).
    pub key_env: Option<String>,
    /// Header and optional prefix for the resolved provider key.
    pub key_header: Option<String>,
    pub key_prefix: Option<String>,
    /// A command whose trimmed stdout is the key, when the environment says
    /// nothing. Never a literal in the config file (see [`crate::config::load`]).
    pub key_cmd: Option<Vec<String>>,
    /// Run this once when the key's published expiry is inside its margin, then
    /// read the source again: for `opencode-go`'s store, a command that makes
    /// opencode refresh *itself* (`opencode run …`). Never a refresh of kelir's
    /// own, so the account keeps one refresher.
    pub refresh_cmd: Option<Vec<String>>,
    /// The resolved key. Filled at session start by [`crate::provider::keys`] and
    /// held in memory only; never serialised, logged or put on a command line.
    pub key: Option<String>,
    /// Where the key came from (`env OPENROUTER_API_KEY`, `opencode auth export
    /// opencode`), for `kelir doctor` and a one-line notice. Never the secret.
    pub key_origin: Option<String>,
    /// When the source publishes an expiry (opencode's store does), epoch ms.
    pub key_expires_at_ms: Option<u64>,
    pub extra_headers: BTreeMap<String, String>,
    pub reasoning_field: Option<String>,
    /// How much hidden reasoning the model should spend on this session's requests (`low`, `medium`,
    /// `high`), sent as `reasoning_effort`.
    pub reasoning_effort: Option<String>,
    /// Whether [`ProviderConfig::reasoning_effort`] came from the config file rather than from kelir's own
    /// default (`medium`).
    pub reasoning_effort_explicit: bool,
    /// Whether past assistant turns go back to the model with their reasoning (as `reasoning_content`,
    /// or the configured [`ProviderConfig::reasoning_field`]). Chat templates that keep earlier thinking
    /// (Qwen's, for one) otherwise see every past turn as an empty think block and copy that, so the
    /// model thinks less with each step, and DeepSeek's API refuses a tool-calling request without it. On by
    /// default for every provider; `send_reasoning = false` turns it off for one.
    pub send_reasoning: bool,
    /// Ask a Chat Completions server for the optional final usage chunk.
    pub include_stream_usage: bool,
    pub session_header: Option<String>,
    /// Client-side concurrency governor: at most this many requests in flight
    /// per provider across every local kelir process (`0`/unset = off).
    pub max_concurrent_requests: Option<u32>,
}

/// The settings of the provider called `name`, with the stand-in base URL (`KELIR_BASE_URL`: the mock
/// server in tests, a proxy) applied.
pub fn lookup(providers: &BTreeMap<String, ProviderConfig>, name: &str) -> Option<ProviderConfig> {
    let mut provider = providers.get(name).cloned()?;
    if provider.kind != ProviderKind::ChatGpt
        && let Some(url) = crate::envs::var_os("KELIR_BASE_URL")
            .map(|url| url.to_string_lossy().trim().to_string())
            .filter(|url| !url.is_empty())
    {
        provider.base_url = url;
    }
    Some(provider)
}

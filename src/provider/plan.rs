//! The ChatGPT plan: the Responses protocol, paid for by a signed-in account instead of an API key.

use serde_json::Value;

use super::body::Body;
use super::error::{ProviderError, names_field, refused_for_size};
use super::models::{self, ModelInfo};
use super::settings::CHATGPT_BASE_URL;
use super::sse::SseEvent;
use super::stream::Assembler;
use super::wire::{BoxFuture, BuiltRequest, Refusal, Step, Wire};
use super::{responses, retry, siwc};
use crate::VERSION;

/// Where the bearer token comes from.
#[derive(Clone)]
pub(super) enum Login {
    Account(String),
    #[cfg(test)]
    Fixture(String),
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[ChatGPT login]")
    }
}

#[derive(Debug)]
pub(super) struct Plan {
    /// Always the documented host outside tests: only it may receive the token.
    pub base: String,
    pub login: Login,
    pub effort: Option<String>,
}

impl Plan {
    pub fn signed_in(base_url: &str, effort: Option<String>) -> Result<Self, ProviderError> {
        if base_url != CHATGPT_BASE_URL {
            return Err(ProviderError::new("invalid ChatGPT plan endpoint", false));
        }
        let account = siwc::account_id().map_err(|why| ProviderError::new(why, false))?;
        Ok(Self {
            base: CHATGPT_BASE_URL.to_string(),
            login: Login::Account(account),
            effort,
        })
    }

    async fn token(&self) -> Result<String, String> {
        match &self.login {
            Login::Account(account) => siwc::access_token_for(account).await,
            #[cfg(test)]
            Login::Fixture(token) => Ok(token.clone()),
        }
    }
}

impl Wire for Plan {
    fn build(&self, step: &Step<'_>) -> BuiltRequest {
        BuiltRequest {
            url: format!("{}/responses", self.base),
            headers: vec![
                ("content-type".into(), "application/json".into()),
                ("accept".into(), "text/event-stream".into()),
                ("user-agent".into(), format!("kelir/{VERSION}")),
            ],
            body: responses::build_request(
                step.model,
                step.messages,
                step.tools,
                self.effort.as_deref(),
                step.parallel_calls,
            ),
        }
    }

    /// The destination and headers are fixed here, not taken from the request: a caller's request
    /// must not be able to send the token anywhere else.
    fn call<'a>(
        &'a self,
        http: &'a reqwest::Client,
        _request: &'a BuiltRequest,
    ) -> BoxFuture<'a, Result<reqwest::RequestBuilder, ProviderError>> {
        Box::pin(async move {
            let token = self
                .token()
                .await
                .map_err(|why| ProviderError::new(why, false))?;
            Ok(http
                .post(format!("{}/responses", self.base))
                .bearer_auth(token)
                .header("accept", "text/event-stream")
                .header("user-agent", concat!("kelir/", env!("CARGO_PKG_VERSION")))
                .header("content-type", "application/json"))
        })
    }

    fn list_models<'a>(
        &'a self,
        http: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<reqwest::RequestBuilder, String>> {
        Box::pin(async move {
            Ok(http
                .get(format!("{}/models", self.base))
                .header("accept", "application/json")
                .bearer_auth(self.token().await?))
        })
    }

    fn read_models(&self, body: &str) -> Result<Vec<ModelInfo>, String> {
        models::parse_chatgpt(body)
    }

    /// A provider body may echo a request or credential, so known recovery conditions are matched
    /// and the raw body is never shown.
    fn refusal(&self, code: u16, body: &str) -> Refusal {
        let error_code = serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|error| error["error"]["code"].as_str().map(str::to_owned));
        let usage = siwc::USAGE_URL;
        let last_word = match error_code.as_deref() {
            Some("subscription_sharing_usage_limit_exceeded") => Some(format!(
                "ChatGPT plan usage limit reached. Manage usage: {usage}"
            )),
            Some("subscription_sharing_user_not_eligible") => Some(format!(
                "This ChatGPT account or workspace is not eligible for plan usage in Kelir. Manage usage: {usage}"
            )),
            _ => None,
        };
        if let Some(message) = last_word {
            return Refusal {
                message,
                last_word: true,
            };
        }
        Refusal::new(match code {
            401 | 403 => "ChatGPT plan authorization was refused. Run `kelir auth login` and check the selected account or workspace.".into(),
            429 => format!("ChatGPT plan temporarily rate limited. Manage usage: {usage}"),
            400 if refused_for_size(body) => "ChatGPT plan: request too large".into(),
            400 if names_field(body, "parallel_tool_calls") => {
                "http 400: ChatGPT plan refused parallel_tool_calls".into()
            }
            400 if names_field(body, "reasoning") => {
                "http 400: ChatGPT plan refused reasoning".into()
            }
            404 => "ChatGPT plan: model not found; run `kelir models --provider chatgpt --refresh`".into(),
            _ => format!("ChatGPT plan: HTTP {code} {}", retry::status_reason(code)),
        })
    }

    fn feed(&self, assembler: &mut Assembler, event: &SseEvent) -> Result<(), ProviderError> {
        responses::feed_event(assembler, event)
    }

    fn finished(&self, assembler: &Assembler) -> bool {
        assembler.done
    }

    fn account(&self) -> Option<&str> {
        match &self.login {
            Login::Account(account) => Some(account),
            #[cfg(test)]
            Login::Fixture(_) => Some("fixture"),
        }
    }

    fn rereads_key(&self) -> bool {
        false
    }

    fn forbid_tools(&self, body: &mut Body) {
        body.clear_lead();
        body.remove("parallel_tool_calls");
    }

    fn limit_effort(&self, body: &mut Body, fit: Option<&dyn Fn(&str) -> String>) {
        if fit.is_none() {
            body.remove("reasoning");
        }
    }
}

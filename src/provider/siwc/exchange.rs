//! Token service transport and machine-readable refresh failures. Never expose
//! token service payloads or OAuth parameters in errors.

use reqwest::Client;
use serde_json::Value;

use super::{SIGN_IN, TokenResponse};

pub(super) struct TokenError {
    code: Option<String>,
    pub(super) message: String,
}

impl TokenError {
    pub(super) fn terminal_refresh(&self) -> bool {
        matches!(
            self.code.as_deref(),
            Some(
                "invalid_grant"
                    | "invalid_refresh_token"
                    | "token_expired"
                    | "refresh_token_expired"
                    | "refresh_token_invalidated"
                    | "refresh_token_reused"
            )
        )
    }

    fn transient(message: &str) -> Self {
        Self {
            code: None,
            message: message.into(),
        }
    }
}

pub(super) async fn token_request(
    http: &Client,
    endpoint: &str,
    form: &[(&str, &str)],
) -> Result<TokenResponse, TokenError> {
    let response = http
        .post(endpoint)
        .form(form)
        .send()
        .await
        .map_err(|_| TokenError::transient("could not reach OpenAI's ChatGPT token service"))?;
    let status = response.status();
    if !status.is_success() {
        let code = if matches!(status.as_u16(), 400 | 401 | 403) {
            response.json::<Value>().await.ok().and_then(|body| {
                body["error"]
                    .as_str()
                    .or_else(|| body["error"]["code"].as_str())
                    .map(str::to_owned)
            })
        } else {
            None
        };
        let recovery = if code.as_deref() == Some("invalid_client") {
            "The issued ChatGPT client registration was refused. Check whether the app is still connected in ChatGPT Settings."
        } else {
            SIGN_IN
        };
        return Err(TokenError {
            code,
            message: format!(
                "ChatGPT token service returned HTTP {}. {recovery}",
                status.as_u16()
            ),
        });
    }
    response
        .json()
        .await
        .map_err(|_| TokenError::transient("invalid response from ChatGPT token service"))
}

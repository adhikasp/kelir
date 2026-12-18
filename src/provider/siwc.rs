//! OpenAI's public Sign in with ChatGPT flow for local, user-controlled clients.
//! https://developers.openai.com/siwc/token-sharing-open-source
//! No Codex credentials, API keys, client secrets or project configuration are used here.

use std::collections::BTreeMap;
use std::io;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use reqwest::{Client, Url};
use ring::{
    digest,
    rand::{SecureRandom as _, SystemRandom},
    signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents},
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

mod exchange;
mod store;
use exchange::token_request;
use store::Store;

const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const JWKS: &str = "https://auth.openai.com/.well-known/jwks.json";
const REVOKE: &str = "https://auth.openai.com/api/accounts/oauth/revoke";
const RESOURCE: &str = "https://api.openai.com/v1";
pub const USAGE_URL: &str = "https://chatgpt.com/settings/usage";
const NEW_CLIENT: &str = "dynamic_agent_client";
const DIRECT: &str = "chatgpt.tokens.use.direct";
const INVOKE: &str = "resource.invoke";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const CALLBACK: &str = "/auth/callback";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
const SIGN_IN: &str = "Run `kelir auth login` to continue with ChatGPT.";

#[derive(Serialize, Deserialize, Default)]
struct Vault {
    host_id: String,
    active: Option<String>,
    accounts: BTreeMap<String, Account>,
}

#[derive(Serialize, Deserialize)]
struct Account {
    subject: String,
    email: Option<String>,
    tokens: Option<Tokens>,
}

#[derive(Serialize, Deserialize)]
struct Tokens {
    id: String,
    access: String,
    refresh: String,
    expires_at: u64,
    scopes: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: u64,
    token_type: String,
    scope: Option<String>,
}

#[derive(Deserialize)]
struct JwtHeader {
    alg: String,
    kid: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: Audience,
    azp: Option<String>,
    exp: u64,
    nonce: Option<String>,
    sub: String,
    email: Option<String>,
}

#[derive(Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct Jwk {
    kty: String,
    kid: String,
    alg: Option<String>,
    #[serde(rename = "use")]
    purpose: Option<String>,
    n: Option<String>,
    e: Option<String>,
}

struct Attempt {
    redirect: String,
    state: String,
    nonce: String,
    verifier: String,
}

struct Grant {
    client: String,
    code: String,
}

fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "could not get secure randomness".to_string())?;
    Ok(bytes)
}

fn host_id() -> Result<String, String> {
    let mut b = random::<16>()?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|v| format!("{v:02x}")).collect();
    Ok(format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}

impl Attempt {
    fn new(port: u16) -> Result<Self, String> {
        Ok(Self {
            redirect: format!("http://127.0.0.1:{port}{CALLBACK}"),
            state: B64.encode(random::<32>()?),
            nonce: B64.encode(random::<32>()?),
            verifier: B64.encode(random::<32>()?),
        })
    }

    fn url(&self, host: &str, client: Option<&str>, consent: bool) -> Url {
        let mut url = Url::parse(AUTHORIZE).expect("static authorization URL");
        let digest = digest::digest(&digest::SHA256, self.verifier.as_bytes());
        url.query_pairs_mut().extend_pairs([
            ("client_id", client.unwrap_or(NEW_CLIENT)),
            ("ext_agent_host_id", host),
            ("response_type", "code"),
            ("redirect_uri", &self.redirect),
            ("scope", SCOPES),
            ("resource", RESOURCE),
            ("state", &self.state),
            ("nonce", &self.nonce),
            ("code_challenge_method", "S256"),
            ("code_challenge", &B64.encode(digest.as_ref())),
        ]);
        // No retained ID token (or email) in a URL: account selection still works,
        // and the no-browser handoff can display the link without those secrets.
        if client.is_none() {
            url.query_pairs_mut()
                .append_pair("agent_name_hint", "Kelir");
        }
        if consent && client.is_some() {
            url.query_pairs_mut().append_pair("prompt", "consent");
        }
        url
    }

    fn parse_callback(
        &self,
        request: &[u8],
        selected: Option<&str>,
    ) -> Option<Result<Grant, String>> {
        let first = std::str::from_utf8(request).ok()?.split("\r\n").next()?;
        let mut parts = first.split_ascii_whitespace();
        if parts.next()? != "GET" {
            return None;
        }
        let path = parts.next()?;
        if !path.starts_with("/auth/callback?")
            || !parts.next()?.starts_with("HTTP/1.")
            || parts.next().is_some()
        {
            return None;
        }
        let url = Url::parse(&format!("http://127.0.0.1{path}")).ok()?;
        let mut query = BTreeMap::new();
        for (k, v) in url.query_pairs() {
            if query.insert(k, v).is_some() {
                return None;
            }
        }
        if !query
            .get("state")
            .is_some_and(|s| crate::sys::trust::same(s, &self.state))
        {
            return None;
        }
        if query.get("iss").is_some_and(|iss| iss != ISSUER) {
            return Some(Err("unexpected ChatGPT authorization issuer".into()));
        }
        if query.contains_key("error") {
            return Some(Err(
                "ChatGPT sign-in was declined or is unavailable; no credentials were changed"
                    .into(),
            ));
        }
        let client = match (selected, query.get("client_id").map(|s| s.as_ref())) {
            (Some(expected), None) => expected,
            (Some(expected), Some(actual)) if actual == expected => expected,
            (Some(_), Some(_)) => {
                return Some(Err(
                    "ChatGPT returned a different client registration".into()
                ));
            }
            (None, Some(actual)) if valid_client(actual) => actual,
            (None, _) => return Some(Err("ChatGPT did not return an issued registration".into())),
        };
        Some(match query.get("code").filter(|s| !s.is_empty()) {
            Some(code) => Ok(Grant {
                client: client.into(),
                code: code.to_string(),
            }),
            None => Err("ChatGPT did not return an authorization code".into()),
        })
    }
}

fn valid_client(id: &str) -> bool {
    id.starts_with("oaiapp_")
        && id.len() > 7
        && id.len() <= 200
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn browser(url: &Url) -> bool {
    #[cfg(target_os = "macos")]
    let mut cmd = crate::sys::runner::std_command_name("open");
    #[cfg(windows)]
    let mut cmd = {
        let mut c = crate::sys::runner::std_command_name("rundll32.exe");
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let mut cmd = crate::sys::runner::std_command_name("xdg-open");
    cmd.arg(url.as_str())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

async fn read_header(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut request = Vec::new();
    let mut fragment = [0; 1024];
    while request.len() < 16384 {
        let count = stream.read(&mut fragment).await?;
        if count == 0 {
            break;
        }
        request.extend_from_slice(&fragment[..count]);
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    Ok(request)
}

async fn browser_reply(stream: &mut TcpStream, status: &str, text: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{text}",
        text.len()
    );
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        stream.write_all(response.as_bytes()),
    )
    .await;
}

async fn wait_callback(
    listener: &TcpListener,
    attempt: &Attempt,
    selected: Option<&str>,
) -> Result<Grant, String> {
    let result = tokio::time::timeout(LOGIN_TIMEOUT, async {
        loop {
            let (mut stream, _) = listener
                .accept()
                .await
                .map_err(|_| "could not receive ChatGPT callback")?;
            if let Ok(Ok(request)) =
                tokio::time::timeout(Duration::from_secs(2), read_header(&mut stream)).await
                && let Some(result) = attempt.parse_callback(&request, selected)
            {
                let text = if result.is_ok() {
                    "Authorization received. Return to Kelir to finish sign-in."
                } else {
                    "Sign-in not completed. Return to Kelir."
                };
                browser_reply(&mut stream, "200 OK", text).await;
                return result;
            }
            browser_reply(&mut stream, "400 Bad Request", "No matching Kelir sign-in.").await;
        }
    })
    .await;
    result
        .map_err(|_| "ChatGPT sign-in expired; start again".into())
        .and_then(std::convert::identity)
}

fn http() -> Result<Client, String> {
    Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| "could not create ChatGPT sign-in client".into())
}

fn check_identity(
    id: &str,
    keys: &Jwks,
    expected_client: &str,
    expected_nonce: Option<&str>,
) -> Result<Claims, String> {
    let invalid = || "ChatGPT provided an invalid identity token".to_string();
    let mut parts = id.split('.');
    let header = parts.next().ok_or_else(invalid)?;
    let payload = parts.next().ok_or_else(invalid)?;
    let sig = parts.next().ok_or_else(invalid)?;
    if parts.next().is_some() || id.len() > 64 * 1024 {
        return Err(invalid());
    }
    let h: JwtHeader = serde_json::from_slice(&B64.decode(header).map_err(|_| invalid())?)
        .map_err(|_| invalid())?;
    if h.alg != "RS256" {
        return Err(invalid());
    }
    let mut matching = keys.keys.iter().filter(|k| {
        k.kid == h.kid
            && k.kty == "RSA"
            && k.alg.as_deref().is_none_or(|v| v == "RS256")
            && k.purpose.as_deref().is_none_or(|v| v == "sig")
    });
    let key = matching.next().ok_or_else(invalid)?;
    if matching.next().is_some() {
        return Err(invalid());
    }
    let n = B64
        .decode(key.n.as_ref().ok_or_else(invalid)?)
        .map_err(|_| invalid())?;
    let e = B64
        .decode(key.e.as_ref().ok_or_else(invalid)?)
        .map_err(|_| invalid())?;
    let signature = B64.decode(sig).map_err(|_| invalid())?;
    let signed = &id.as_bytes()[..header.len() + 1 + payload.len()];
    RsaPublicKeyComponents { n: &n, e: &e }
        .verify(&RSA_PKCS1_2048_8192_SHA256, signed, &signature)
        .map_err(|_| invalid())?;
    let claims: Claims = serde_json::from_slice(&B64.decode(payload).map_err(|_| invalid())?)
        .map_err(|_| invalid())?;
    let matches_audience = match &claims.aud {
        Audience::One(a) => a == expected_client,
        Audience::Many(a) => {
            a.iter().any(|v| v == expected_client)
                && (a.len() == 1 || claims.azp.as_deref() == Some(expected_client))
        }
    };
    if claims.iss != ISSUER
        || !matches_audience
        || claims.exp <= timestamp()
        || claims.sub.is_empty()
        || claims
            .azp
            .as_deref()
            .is_some_and(|azp| azp != expected_client)
        || expected_nonce.is_some_and(|nonce| {
            !claims
                .nonce
                .as_deref()
                .is_some_and(|n| crate::sys::trust::same(n, nonce))
        })
    {
        return Err(invalid());
    }
    Ok(claims)
}

async fn checked_identity(
    http: &Client,
    id: &str,
    client: &str,
    nonce: Option<&str>,
) -> Result<Claims, String> {
    let keys = http
        .get(JWKS)
        .send()
        .await
        .map_err(|_| "could not fetch ChatGPT signing keys".to_string())?
        .error_for_status()
        .map_err(|_| "ChatGPT signing keys are unavailable".to_string())?
        .json()
        .await
        .map_err(|_| "invalid ChatGPT signing key response".to_string())?;
    check_identity(id, &keys, client, nonce)
}

fn granted(scope: &str) -> bool {
    scope.split_ascii_whitespace().any(|s| s == DIRECT)
        && scope.split_ascii_whitespace().any(|s| s == INVOKE)
}

fn tokens_from(response: TokenResponse, old: Option<&Tokens>) -> Result<Tokens, String> {
    let scopes = response
        .scope
        .or_else(|| old.map(|t| t.scopes.clone()))
        .unwrap_or_default();
    if !response.token_type.eq_ignore_ascii_case("Bearer")
        || response.access_token.is_empty()
        || response.expires_in == 0
    {
        return Err("invalid ChatGPT access token response".into());
    }
    let refresh = response
        .refresh_token
        .or_else(|| old.map(|t| t.refresh.clone()))
        .unwrap_or_default();
    if granted(&scopes) && refresh.is_empty() {
        return Err("ChatGPT did not grant a renewable session".into());
    }
    let id = response
        .id_token
        .or_else(|| old.map(|t| t.id.clone()))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "ChatGPT omitted its identity token".to_string())?;
    Ok(Tokens {
        id,
        access: response.access_token,
        refresh,
        scopes,
        expires_at: timestamp().saturating_add(response.expires_in),
    })
}

/// Continue the active registration, select another by its issued ID, or add one.
/// In an SSH session, forward the displayed loopback port before opening the authorization URL.
pub async fn login_account(
    open_browser: bool,
    selection: Option<&str>,
    add: bool,
) -> Result<(), String> {
    let store = Store::current();
    let (host, prior, consent) = {
        let _lock = store.lock().await?;
        let mut vault = store.read()?;
        if vault.host_id.is_empty() {
            vault.host_id = host_id()?;
            store.save(&vault)?;
        }
        let explicit = selection.map(str::to_owned);
        let prior = if add {
            None
        } else {
            explicit.or(vault.active.clone())
        };
        if prior
            .as_ref()
            .is_some_and(|c| !vault.accounts.contains_key(c))
        {
            return Err(
                "no saved ChatGPT registration with that ID; see `kelir auth status`".into(),
            );
        }
        let consent = prior
            .as_ref()
            .and_then(|id| vault.accounts.get(id))
            .and_then(|a| a.tokens.as_ref())
            .is_some_and(|t| !granted(&t.scopes));
        (vault.host_id, prior, consent)
    };
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|_| "could not bind ChatGPT sign-in to the loopback interface")?;
    let port = listener
        .local_addr()
        .map_err(|_| "could not read ChatGPT sign-in callback port")?
        .port();
    let attempt = Attempt::new(port)?;
    let auth_url = attempt.url(&host, prior.as_deref(), consent);
    if !open_browser || !browser(&auth_url) {
        eprintln!(
            "Continue with ChatGPT in your browser:\n{auth_url}\n\nIf Kelir runs on another machine, first forward this loopback port from your browser's machine:\n  ssh -N -L 127.0.0.1:{port}:127.0.0.1:{port} <kelir-host>"
        );
    } else {
        eprintln!(
            "Continue with ChatGPT in your browser. If it didn't open, rerun with --no-browser."
        );
    }
    let grant = wait_callback(&listener, &attempt, prior.as_deref()).await?;
    let client = http()?;
    let response = token_request(
        &client,
        TOKEN,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", &grant.client),
            ("code", &grant.code),
            ("code_verifier", &attempt.verifier),
            ("redirect_uri", &attempt.redirect),
            ("resource", RESOURCE),
        ],
    )
    .await
    .map_err(|e| e.message)?;
    let tokens = tokens_from(response, None)?;
    let enabled = granted(&tokens.scopes);
    let claims = checked_identity(&client, &tokens.id, &grant.client, Some(&attempt.nonce)).await?;

    let _lock = store.lock().await?;
    let mut vault = store.read()?;
    if vault.host_id != host
        || vault
            .accounts
            .get(&grant.client)
            .is_some_and(|a| a.subject != claims.sub)
    {
        return Err(
            "ChatGPT sign-in does not match the selected registration; credentials unchanged"
                .into(),
        );
    }
    vault.accounts.insert(
        grant.client.clone(),
        Account {
            subject: claims.sub,
            email: claims.email,
            tokens: Some(tokens),
        },
    );
    vault.active = Some(grant.client);
    store.save(&vault)?;
    if enabled {
        println!(
            "ChatGPT connected. Kelir will use your plan only when you select the ChatGPT provider."
        );
    } else {
        println!(
            "ChatGPT signed in, but plan usage is disabled. Run `kelir auth login` to request plan permission or select a different provider."
        );
    }
    Ok(())
}

/// Return only a human-readable status; no OAuth tokens are exposed.
pub fn status() -> Result<String, String> {
    let vault = Store::current().read()?;
    if vault.accounts.is_empty() {
        return Ok(format!("Not connected. {SIGN_IN}"));
    }
    Ok(vault
        .accounts
        .iter()
        .map(|(id, account)| {
            let mark = if vault.active.as_ref() == Some(id) {
                "*"
            } else {
                " "
            };
            let availability = match &account.tokens {
                Some(tokens) if granted(&tokens.scopes) => "connected",
                Some(_) => "signed in; plan usage disabled",
                None => "signed out",
            };
            let name = account.email.as_deref().unwrap_or("ChatGPT account");
            // Don't permit control characters from identity metadata in the terminal.
            let name: String = name.chars().filter(|c| !c.is_control()).take(160).collect();
            format!("{mark} {name} [{id}]: {availability}")
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

tokio::task_local! {
    static EXPECTED_ACCOUNT: String;
}

/// Bind all client construction in an opted-in owner DM turn to its authorization.
pub(crate) async fn with_expected_account<F: std::future::Future>(
    account: String,
    run: F,
) -> F::Output {
    EXPECTED_ACCOUNT.scope(account, run).await
}

/// The issued registration binds one verified account/workspace to this host. Jobs should pin
/// this value, not whichever account happens to be active on their next request.
pub fn account_id() -> Result<String, String> {
    let vault = Store::current().read()?;
    let active = vault.active.ok_or_else(|| SIGN_IN.to_string())?;
    if !valid_client(&active)
        || vault
            .accounts
            .get(&active)
            .and_then(|a| a.tokens.as_ref())
            .is_none_or(|t| !granted(&t.scopes))
    {
        return Err(SIGN_IN.into());
    }
    if EXPECTED_ACCOUNT
        .try_with(|expected| expected != &active)
        .unwrap_or(false)
    {
        return Err("active ChatGPT account changed; restart the owner-only channel".into());
    }
    Ok(active)
}

pub async fn access_token_for(expected: &str) -> Result<String, String> {
    get_access_token(&Store::current(), TOKEN, expected).await
}

async fn get_access_token(store: &Store, endpoint: &str, account: &str) -> Result<String, String> {
    // Even reads of currently valid tokens take the lock so no new request obtains
    // a token during a local logout. Refresh takes the same cross-process lock.
    let _lock = store.lock().await?;
    let mut vault = store.read()?;
    if vault.active.as_deref() != Some(account) {
        return Err("active ChatGPT account changed; the session did not send a request".into());
    }
    let record = vault
        .accounts
        .get_mut(account)
        .ok_or_else(|| SIGN_IN.to_string())?;
    let current = record
        .tokens
        .as_ref()
        .filter(|t| granted(&t.scopes))
        .ok_or_else(|| SIGN_IN.to_string())?;
    if current.expires_at > timestamp().saturating_add(60) {
        return Ok(current.access.clone());
    }
    let response = match token_request(
        &http_for(endpoint)?,
        endpoint,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", account),
            ("refresh_token", &current.refresh),
            ("resource", RESOURCE),
        ],
    )
    .await
    {
        Ok(response) => response,
        Err(error) if error.terminal_refresh() => {
            record.tokens = None;
            store.save(&vault)?;
            return Err(error.message);
        }
        Err(error) => return Err(error.message),
    };
    let tokens = tokens_from(response, Some(current))?;
    if tokens.id != current.id
        && checked_identity(&http()?, &tokens.id, account, None)
            .await?
            .sub
            != record.subject
    {
        return Err("refreshed ChatGPT identity does not match the saved account".into());
    }
    let access = granted(&tokens.scopes).then(|| tokens.access.clone());
    record.tokens = Some(tokens);
    store.save(&vault)?;
    access.ok_or_else(|| "ChatGPT no longer grants plan usage; no API-key fallback was used".into())
}

// Only a compiled test may drive OAuth with a loopback fixture. No environment or CLI hook.
fn http_for(endpoint: &str) -> Result<Client, String> {
    #[cfg(not(test))]
    let _ = endpoint;
    #[cfg(test)]
    if endpoint.starts_with("http://127.0.0.1:") {
        return Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| "test client".into());
    }
    http()
}

/// Revoke the active refresh token and stop using it locally even if the service is offline.
pub async fn logout() -> Result<(), String> {
    let store = Store::current();
    let _lock = store.lock().await?;
    let mut vault = store.read()?;
    let Some(active) = vault.active.clone() else {
        return Ok(());
    };
    let Some(account) = vault.accounts.get_mut(&active) else {
        return Ok(());
    };
    let Some(tokens) = account.tokens.take() else {
        return Ok(());
    };
    if tokens.refresh.is_empty() {
        return store.save(&vault);
    }
    let client = http().ok();
    let mut revoked = false;
    for attempt in 0..3 {
        let Some(client) = &client else { break };
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(200 * (1 << attempt))).await;
        }
        if let Ok(response) = client
            .post(REVOKE)
            .form(&[
                ("token", tokens.refresh.as_str()),
                ("token_type_hint", "refresh_token"),
                ("client_id", active.as_str()),
            ])
            .send()
            .await
        {
            if response.status() == reqwest::StatusCode::OK {
                revoked = true;
                break;
            }
            if !response.status().is_server_error() {
                break;
            }
        }
    }
    store.save(&vault)?;
    if !revoked {
        return Err("Signed out locally; remote revocation was not confirmed. Disconnect Kelir in ChatGPT Settings if needed.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;

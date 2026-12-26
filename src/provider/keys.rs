//! Where each provider's key comes from.
//! Exactly three providers, and each one has its own first-match-wins list. `local` is the one
//! that may have no key at all: a self-hosted server usually wants none.
//!
//! opencode's stored credential is the one source kelir cannot rotate itself: opencode owns the
//! refresh grant, and a second refresher would log it out of the account they share. A provider's
//! `refresh_cmd` is the supported way to make opencode refresh *itself* when its entry has lapsed:
//! kelir runs that command once and reads the store again, so a host that rarely uses opencode no
//! longer needs a person (or a second machine) to poke it (kelir#61).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::provider::settings::{ProviderConfig, ProviderKind};

/// How long a configured `key_cmd` may take before the whole process tree is killed.
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the built-in opencode credential-store read may take. On Windows the Node/npm shim
/// can take several seconds to start even when the local store is healthy.
pub const OPENCODE_STORE_TIMEOUT: Duration = Duration::from_secs(30);

/// The store read timeout: [`OPENCODE_STORE_TIMEOUT`], unless a test shortened it.
pub fn opencode_store_timeout() -> Duration {
    crate::envs::var("KELIR_TEST_STORE_TIMEOUT_MS")
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(OPENCODE_STORE_TIMEOUT)
}

/// How long a provider's `refresh_cmd` may take. It is a real model call (`opencode run` on a free
/// model), not a store read, so the 5 s `AUTH_TIMEOUT` is too tight; this is still a bound, not an
/// expectation. Past it the tree is killed and the store is read anyway: an expired entry then
/// fails with the command named, never a hang at session start.
pub const REFRESH_TIMEOUT: Duration = Duration::from_secs(30);

/// A credential this close to its expiry is worth re-reading before it is used: opencode
/// refreshes its own token when it runs, so a second read may already carry the new one.
pub const EXPIRY_MARGIN: Duration = Duration::from_secs(120);

/// The environment variable OpenRouter's key is read from when `key_env` says
/// nothing (the machine's usual one).
pub const OPENROUTER_ENV: &str = "OPENROUTER_API_KEY";

/// The explicit override for OpenCode Go's credential: set it and it wins over
/// opencode's own store. It is also the `key_env` a config leaves unset.
pub const GO_ENV: &str = "KELIR_GO_API_KEY";

/// The variables a tool child (a `bash` call, a `kelir bg run` job) does not inherit: the built-in
/// providers' keys.
pub const PROVIDER_KEY_ENVS: [&str; 2] = [OPENROUTER_ENV, GO_ENV];

/// How long to wait before re-reading a store entry that is already expired: opencode rotates a token
/// as a side effect of running, and the CLI call that produced the parse may have been racing exactly
pub const REREAD_DELAY: Duration = Duration::from_millis(250);

/**
 * The most of a helper's stdout kelir reads (64 MiB): a memory bound, not a
 * size expectation. A helper that streams past this is not answering with a
 * credential; without the bound a misbehaving helper could grow this process
 * until the machine swaps.
 */
pub const MAX_HELPER_STDOUT: usize = 64 * 1024 * 1024;

/// Where a key came from. Recorded and printed; the key itself is not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// The named environment variable.
    Env(String),
    /// A command's trimmed stdout.
    KeyCmd(Vec<String>),
    /// opencode's own credential store, through `opencode auth export opencode`.
    OpencodeStore,
    /// No key: a `local` server that names no `key_env`/`key_cmd` is sent no `authorization`.
    NoKey,
    /// OAuth is refreshed and attached by the dedicated ChatGPT transport.
    ChatGptOAuth,
}

impl Origin {
    /// A sentence for `kelir doctor` and the log: the source, never the secret.
    pub fn describe(&self) -> String {
        match self {
            Origin::Env(name) => format!("env {name}"),
            Origin::KeyCmd(argv) => format!("key_cmd {}", program_name(argv)),
            Origin::OpencodeStore => "opencode auth export opencode".to_string(),
            Origin::ChatGptOAuth => "Sign in with ChatGPT".to_string(),
            Origin::NoKey => "none (no key configured)".to_string(),
        }
    }
}

/// A resolved key and everything about it that is safe to show.
#[derive(Clone)]
pub struct Credential {
    key: String,
    pub origin: Origin,
    /// Epoch milliseconds, when the source publishes an expiry (opencode's
    /// store does; an env var does not).
    pub expires_at_ms: Option<u64>,
    /// How long the read took. `kelir doctor` prints it; the session records it
    /// nowhere (it is not part of what the provider was asked for).
    pub read_ms: u64,
}

impl Credential {
    fn new(key: String, origin: Origin) -> Self {
        Self {
            key,
            origin,
            expires_at_ms: None,
            read_ms: 0,
        }
    }

    /// The secret. Callers put it in one place — the provider config the client
    /// holds — and nowhere else.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// A short, secret-free description: `env OPENROUTER_API_KEY`, say.
    pub fn describe(&self) -> String {
        self.origin.describe()
    }

    /// Has this credential already expired (`now_ms` is epoch milliseconds)?
    pub fn is_expired(&self, now_ms: u64) -> bool {
        self.expires_at_ms
            .map(|expires| expires <= now_ms)
            .unwrap_or(false)
    }

    /// Expires soon enough that a re-read is worth doing before a request.
    pub fn expires_within_margin(&self, now_ms: u64) -> bool {
        self.expires_at_ms
            .map(|expires| expires.saturating_sub(now_ms) < EXPIRY_MARGIN.as_millis() as u64)
            .unwrap_or(false)
    }

    /// `expires 2026-11-24T09:51:54Z`, or `no expiry`.
    pub fn expiry_text(&self) -> String {
        match self.expires_at_ms {
            Some(ms) => format!("expires {}", format_ms(ms)),
            None => "no expiry".to_string(),
        }
    }
}

/// A key never comes out of a `{:?}`: a struct that holds one can be printed in
/// a panic message, and a panic message can land in a log.
impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("origin", &self.origin.describe())
            .field("key", &"[redacted]")
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

/// `kelir doctor` prints an `expires` and the fix for a stale one: both need a
/// readable UTC timestamp (epoch milliseconds, as opencode writes it).
pub fn format_ms(ms: u64) -> String {
    let nanos = (ms as i128) * 1_000_000;
    match time::OffsetDateTime::from_unix_timestamp_nanos(nanos) {
        Ok(at) => at
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| ms.to_string()),
        Err(_) => ms.to_string(),
    }
}

/// The fix a person can actually apply when opencode's credential is stale.
pub const REFRESH_FIX: &str =
    "run any `opencode` command once so it refreshes its credential, then retry";

/// Resolve the key for one provider and store it on the config (in memory).
pub fn resolve(provider: &mut ProviderConfig) -> Result<Credential, String> {
    if provider.kind == ProviderKind::ChatGpt {
        let _ = super::siwc::account_id()?;
        let credential = Credential::new(String::new(), Origin::ChatGptOAuth);
        provider.key = None;
        provider.key_origin = Some(credential.describe());
        return Ok(credential);
    }
    let env = |name: &str| crate::envs::named(name);
    let run = |argv: &[String]| {
        let is_store_read = argv
            .iter()
            .map(String::as_str)
            .eq(["opencode", "auth", "export", "opencode"]);
        let timeout = if is_store_read {
            opencode_store_timeout()
        } else {
            AUTH_TIMEOUT
        };
        run_command(argv, timeout)
    };
    let refresh = |argv: &[String]| run_command(argv, REFRESH_TIMEOUT);
    let credential = resolve_with(provider, &env, &run, &refresh)?;
    // The one place the secret lands: memory, on the config the client holds.
    // Everything else records the *source* only.
    provider.key = Some(credential.key.clone());
    provider.key_origin = Some(credential.describe());
    provider.key_expires_at_ms = credential.expires_at_ms;
    Ok(credential)
}

/// The resolution with the environment and the command runners injected, so the precedence
/// rules are unit-testable without touching this process's env or spawning anything.
///
/// `run` reads a configured key source (bounded by [`AUTH_TIMEOUT`]) or the built-in opencode
/// store (bounded by [`OPENCODE_STORE_TIMEOUT`]); `refresh` runs the provider's `refresh_cmd`
/// (bounded by [`REFRESH_TIMEOUT`]), which is a different kind of process.
pub fn resolve_with(
    provider: &ProviderConfig,
    env: &dyn Fn(&str) -> Option<String>,
    run: &dyn Fn(&[String]) -> Result<String, String>,
    refresh: &dyn Fn(&[String]) -> Result<String, String>,
) -> Result<Credential, String> {
    // The default variable first, then the one `key_env` names (when that is a different name), then
    // `key_cmd`: SPEC.md, "first match wins".
    let default_env = match provider.kind {
        ProviderKind::OpenRouter => Some(OPENROUTER_ENV),
        ProviderKind::OpencodeGo => Some(GO_ENV),
        ProviderKind::Local | ProviderKind::ChatGpt => None,
    };
    let named_env = provider
        .key_env
        .clone()
        .filter(|name| !name.trim().is_empty());
    let mut candidates: Vec<String> = default_env.map(str::to_string).into_iter().collect();
    if let Some(name) = named_env
        && Some(name.as_str()) != default_env
    {
        candidates.push(name);
    }
    for env_name in candidates {
        if let Some(value) = env(&env_name)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            return Ok(Credential::new(value, Origin::Env(env_name)));
        }
    }
    if let Some(argv) = provider.key_cmd.as_ref().filter(|argv| !argv.is_empty()) {
        let started = Instant::now();
        let stdout = run(argv).map_err(|error| {
            format!(
                "provider `{}`: key_cmd {}: {error}",
                provider.kind.name(),
                program_name(argv)
            )
        })?;
        let key = stdout.trim().to_string();
        if key.is_empty() {
            return Err(format!(
                "provider `{}`: key_cmd {} printed nothing (the key goes to stdout)",
                provider.kind.name(),
                program_name(argv)
            ));
        }
        let mut credential = Credential::new(key, Origin::KeyCmd(argv.clone()));
        credential.read_ms = started.elapsed().as_millis() as u64;
        return Ok(credential);
    }
    match provider.kind {
        ProviderKind::OpencodeGo => store_credential(
            run,
            provider
                .refresh_cmd
                .as_deref()
                .filter(|argv| !argv.is_empty()),
            refresh,
        ),
        ProviderKind::ChatGpt => Err("run `kelir auth login` for the ChatGPT provider".into()),
        ProviderKind::OpenRouter => Err(format!(
            "provider `openrouter`: missing API key: set {OPENROUTER_ENV} (or `key_env`), or `[providers.openrouter] key_cmd = [\"…\"]`"
        )),
        // A named `key_env` that is unset is a missing key, not "no key": the config asked for one.
        ProviderKind::Local => match provider.key_env.as_deref().filter(|n| !n.trim().is_empty()) {
            Some(name) => Err(format!(
                "provider `local`: missing API key: set {name}, or drop `key_env` for a server that needs none"
            )),
            None => Ok(Credential::new(String::new(), Origin::NoKey)),
        },
    }
}

/// opencode's own credential, read through its supported CLI. An entry that is expired or inside
/// [`EXPIRY_MARGIN`] is given one chance to become fresh: the provider's `refresh_cmd` runs (when
/// configured), then the store is read once more. Without a `refresh_cmd` the re-read happens after
/// a short pause, because the CLI call that produced the parse may have been racing exactly the
/// rotation opencode performs when it runs. Exactly one refresh and one re-read; past that the
/// expiry is the answer.
fn store_credential(
    run: &dyn Fn(&[String]) -> Result<String, String>,
    refresh_cmd: Option<&[String]>,
    refresh: &dyn Fn(&[String]) -> Result<String, String>,
) -> Result<Credential, String> {
    let started = Instant::now();
    let mut credential = read_store(run)?;
    let now = crate::provider::models::now_ms();
    // A failed refresh is not fatal on its own: the re-read below still decides, and an entry that
    // stayed expired reports *why* (the command and its status, never its output).
    let mut refresh_failure: Option<(String, String)> = None;
    let mut refreshed = false;
    if credential.expires_within_margin(now) {
        match refresh_cmd {
            Some(argv) => {
                refreshed = true;
                let name = program_name(argv);
                if let Err(error) = refresh(argv) {
                    refresh_failure = Some((name, error));
                }
            }
            None => pause_before_reread(),
        }
        if let Ok(fresh) = read_store(run)
            && !fresh.expires_within_margin(now)
            && fresh.expires_at_ms != credential.expires_at_ms
        {
            credential = fresh;
        }
    }
    credential.read_ms = started.elapsed().as_millis() as u64;
    if credential.is_expired(crate::provider::models::now_ms()) {
        let at = credential
            .expires_at_ms
            .map(format_ms)
            .unwrap_or_else(|| "an unknown time".to_string());
        let fix = match (&refresh_failure, refresh_cmd) {
            (Some((name, error)), _) => format!(
                "`refresh_cmd {name}` failed ({error}): fix that command, or run `opencode auth \
                 login` if the grant is gone"
            ),
            (None, Some(argv)) if refreshed => format!(
                "`refresh_cmd {}` ran but the store still holds an expired credential: run \
                 `opencode auth login` if the grant is gone",
                program_name(argv)
            ),
            _ => REFRESH_FIX.to_string(),
        };
        return Err(format!("the opencode credential expired at {at}: {fix}"));
    }
    Ok(credential)
}

/// A short, quiet pause before the one re-read: opencode writes the rotated token as a side effect of
/// running, so an immediate second read can win the race against that write.
fn pause_before_reread() {
    #[cfg(not(test))]
    std::thread::sleep(REREAD_DELAY);
}

/// One `opencode auth export opencode` and its parse.
fn read_store(run: &dyn Fn(&[String]) -> Result<String, String>) -> Result<Credential, String> {
    let argv: Vec<String> = ["opencode", "auth", "export", "opencode"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let stdout = run(&argv).map_err(|error| {
        // A timeout says nothing about whether the stored credential is valid. Do not send the
        // user through login when the problem is only a slow CLI startup.
        if error.contains("did not answer within") {
            format!(
                "provider `opencode-go`: opencode's credential store could not be read: {error}; \
                 credential state is unknown (set {GO_ENV} or `[providers.opencode-go] key_cmd` \
                 to use another source)"
            )
        } else {
            // A machine without opencode has two answers: install it or name the key explicitly.
            format!(
                "provider `opencode-go`: opencode's credential store: {error}\
                 (install opencode and run `opencode auth login`, or set {GO_ENV}\
                 / `[providers.opencode-go] key_cmd`)"
            )
        }
    })?;
    let token = parse_auth_export(&stdout)
        .map_err(|error| format!("provider `opencode-go`: opencode's credential store: {error}"))?;
    let key = token.access;
    Ok(Credential {
        key,
        origin: Origin::OpencodeStore,
        expires_at_ms: token.expires_at_ms,
        read_ms: 0,
    })
}

/// The one entry of `opencode auth export`'s JSON that is opencode's own,
/// active credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreToken {
    pub access: String,
    pub expires_at_ms: Option<u64>,
}

/// Parse `opencode auth export opencode` (a JSON array; the entry whose `integrationID` is `opencode`
/// and whose `active` is true; the token is `value.access` and `value.expires` is epoch milliseconds).
pub fn parse_auth_export(json: &str) -> Result<StoreToken, String> {
    let value: serde_json::Value = serde_json::from_str(json.trim())
        .map_err(|error| format!("auth export is not JSON ({error})"))?;
    let entries = value
        .as_array()
        .ok_or_else(|| "auth export is not a JSON array".to_string())?;
    let entry = entries
        .iter()
        .find(|entry| {
            entry["integrationID"].as_str() == Some("opencode")
                && entry["active"].as_bool() == Some(true)
        })
        .ok_or_else(|| {
            "no active `opencode` entry (log in with `opencode auth login`)".to_string()
        })?;
    let value = &entry["value"];
    let access = ["access", "key"]
        .into_iter()
        .find_map(|field| value[field].as_str())
        .map(str::trim)
        .filter(|access| !access.is_empty())
        .ok_or_else(|| {
            "the active `opencode` entry carries no `value.access` (log in again with `opencode auth login`)"
                .to_string()
        })?;
    // `expires` is epoch milliseconds.
    let expires_at_ms = value["expires"].as_u64().or_else(|| {
        value["expires"]
            .as_str()
            .and_then(|text| text.trim().parse().ok())
    });
    // A stale entry parses: the *caller* decides whether to re-read once before failing, because an entry
    // that is expired on the first read may already have been rotated by the time the second one runs.
    Ok(StoreToken {
        access: access.to_string(),
        expires_at_ms,
    })
}

/// The first element of an argv, for a message that names the command but not what it printed.
fn program_name(argv: &[String]) -> String {
    let program = argv.first().map(String::as_str).unwrap_or("<empty>").trim();
    Path::new(program)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| program.to_string())
}

// ------------------------------------------------------------- running it

/// Run one helper command and return its trimmed stdout.
pub fn run_command(argv: &[String], timeout: Duration) -> Result<String, String> {
    run_command_bounded(argv, timeout, MAX_HELPER_STDOUT)
}

/// [`run_command`] with the stdout bound spelled out, so the bound itself is
/// testable without making the test read tens of megabytes.
fn run_command_bounded(
    argv: &[String],
    timeout: Duration,
    max_stdout: usize,
) -> Result<String, String> {
    let program = argv
        .first()
        .ok_or_else(|| "empty command".to_string())?
        .clone();
    let args: Vec<String> = argv[1..].to_vec();
    let path =
        find_program(&program).ok_or_else(|| format!("`{program}` was not found on PATH"))?;
    let mut command = process_command(&path);
    command.args(&args);
    // A helper gets the same allow-list as a gate or server, never a provider key or token:
    // it prints a credential, it has no reason to inherit one.
    command.env_clear();
    for (key, value) in crate::sys::runner::scrubbed_env([]) {
        command.env(key, value);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let group = crate::sys::proc::StdGroup::new()?;
    group.configure(&mut command);
    let started = Instant::now();
    let mut child = crate::sys::runner::start_std(&mut command, &group)
        .map_err(|error| format!("cannot start `{program}`: {error}"))?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    // Set by the reader when the helper outran the bound: the child is then
    // blocked on a pipe nobody drains and has to be stopped, not waited for.
    let overran = Arc::new(AtomicBool::new(false));
    let out_reader = {
        let overran = Arc::clone(&overran);
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(pipe) = stdout_pipe.as_mut() {
                // Bounded: one byte past the limit tells "exactly at the limit"
                // apart from "more than the limit".
                let mut taken = std::io::Read::take(pipe, max_stdout as u64 + 1);
                let _ = std::io::Read::read_to_string(&mut taken, &mut text);
            }
            if text.len() > max_stdout {
                overran.store(true, Ordering::Relaxed);
            }
            text
        })
    };
    let err_reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(pipe) = stderr_pipe.as_mut() {
            let _ = std::io::Read::read_to_string(pipe, &mut text);
        }
        text
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(error) => {
                group.kill();
                let _ = child.wait();
                return Err(format!("`{program}`: cannot read its status: {error}"));
            }
        }
        if overran.load(Ordering::Relaxed) || started.elapsed() >= timeout {
            group.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let stdout = out_reader.join().unwrap_or_default();
    let _ = err_reader.join();
    if stdout.len() > max_stdout {
        // Reading stopped at the bound, so the helper may still be writing into a pipe nobody drains: it must
        // not outlive the read.
        if matches!(child.try_wait(), Ok(None)) {
            group.kill();
            let _ = child.wait();
        }
        return Err(format!(
            "`{program}` printed more than {} MiB; a key or an auth export is far smaller",
            max_stdout.div_ceil(1024 * 1024)
        ));
    }
    match status {
        Some(status) if status.success() => Ok(stdout.trim().to_string()),
        Some(status) => Err(match status.code() {
            Some(code) => format!("`{program}` exited with status {code}"),
            None => format!("`{program}` was killed before it finished"),
        }),
        None => Err(format!(
            "`{program}` did not answer within {} s and was stopped",
            timeout.as_secs()
        )),
    }
}

/// The `Command` for a program, from the one process runner.
fn process_command(path: &Path) -> std::process::Command {
    crate::sys::runner::std_command(path)
}

/// Find a program the way a shell would: `<name>` on Unix (executable bit) and
/// `<name>.exe`/`.cmd`/`.bat`/`.com` on Windows.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.components().count() > 1 {
        // An explicit path: use it as given (the `.cmd` wrapping still applies).
        return path.is_file().then(|| path.to_path_buf());
    }
    let dirs = crate::envs::var_os("PATH")?;
    for dir in std::env::split_paths(&dirs) {
        for candidate in candidates(name) {
            let full = dir.join(candidate);
            if is_executable(&full) {
                return Some(full);
            }
        }
    }
    None
}

fn candidates(name: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        ["exe", "cmd", "bat", "com"]
            .into_iter()
            .map(|extension| format!("{name}.{extension}"))
            .collect()
    }
    #[cfg(not(windows))]
    {
        vec![name.to_string()]
    }
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        // A Windows executable's permission bits mean nothing; clippy's `needless_bool` sees the guard plus
        // this literal and suggests `metadata.is_file()`, which would drop the Unix permission check.
        is_executable_non_unix(&metadata)
    }
}

#[cfg(not(unix))]
fn is_executable_non_unix(_metadata: &std::fs::Metadata) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// A `ProviderConfig` with nothing but the fields the resolver reads.
    fn provider(
        kind: ProviderKind,
        key_env: Option<&str>,
        key_cmd: Option<&[&str]>,
    ) -> ProviderConfig {
        ProviderConfig {
            kind,
            base_url: "https://example.invalid/v1".into(),
            key_env: key_env.map(str::to_string),
            key_cmd: key_cmd.map(|argv| argv.iter().map(|part| part.to_string()).collect()),
            refresh_cmd: None,
            key: None,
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

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        }
    }

    /// A refresh that must not happen: a test that reaches it has a bug.
    fn no_refresh(argv: &[String]) -> Result<String, String> {
        Err(format!("unexpected refresh command {argv:?}"))
    }

    /// The resolver without a `refresh_cmd` (the path before kelir#61). It shadows the glob
    /// import so the existing tests keep exercising exactly that path.
    fn resolve_with(
        provider: &ProviderConfig,
        env: &dyn Fn(&str) -> Option<String>,
        run: &dyn Fn(&[String]) -> Result<String, String>,
    ) -> Result<Credential, String> {
        super::resolve_with(provider, env, run, &no_refresh)
    }

    /// [`store_credential`] with no refresh command configured.
    fn store_without_refresh(
        run: &dyn Fn(&[String]) -> Result<String, String>,
    ) -> Result<Credential, String> {
        store_credential(run, None, &no_refresh)
    }

    // ------------------------------------------------------- JSON shapes

    /// The export shape opencode writes today: an array, one entry per
    /// integration, `value.access` the token and `value.expires` epoch ms.
    /// The expiry is far in the future on purpose: a fixture dated "now" would
    /// turn this suite red the day it lapses (2100-01-01T00:00:00Z).
    const EXPORT: &str = r#"[
      {"id":"id-1","integrationID":"github","label":"gh","active":true,
       "value":{"type":"oauth","access":"gho_not_ours","expires":9999999999999}},
      {"id":"id-2","integrationID":"opencode","label":"opencode","active":true,
       "value":{"type":"oauth","methodID":"m","refresh":"r","access":"oc_sk_live",
                "expires":4102444800000,"metadata":{}}}
    ]"#;

    fn credential_at(expires: Option<u64>) -> Credential {
        Credential {
            key: "oc_sk_x".into(),
            origin: Origin::OpencodeStore,
            expires_at_ms: expires,
            read_ms: 0,
        }
    }

    #[test]
    fn auth_export_parsing_and_reread_decisions() {
        let token = parse_auth_export(EXPORT).unwrap();
        assert_eq!(token.access, "oc_sk_live");
        assert_eq!(token.expires_at_ms, Some(4_102_444_800_000));
        for bad in ["", "not json", "{}", "{\"a\":1}", "[1,2,3]"] {
            assert!(!parse_auth_export(bad).unwrap_err().is_empty(), "{bad:?}");
        }
        for text in [
            r#"[{"integrationID":"opencode","active":true,"value":{"expires":1}}]"#,
            r#"[{"integrationID":"opencode","active":true,"value":{"access":"  ","expires":1}}]"#,
        ] {
            assert!(parse_auth_export(text).is_err(), "{text}");
        }

        let now = crate::provider::models::now_ms();
        let past = now.saturating_sub(60_000);
        let later = now + 3_600_000;
        let export = |access: &str, expires: u64| {
            format!(
                r#"[{{"integrationID":"opencode","active":true,"value":{{"access":"{access}","expires":{expires}}}}}]"#
            )
        };
        // Three store reads: expired-then-fresh, expired-twice, and fresh.
        let reads = std::cell::Cell::new(0);
        let credential = store_without_refresh(&|_| {
            reads.set(reads.get() + 1);
            Ok(export(
                if reads.get() == 1 {
                    "oc_sk_dead"
                } else {
                    "oc_sk_fresh"
                },
                if reads.get() == 1 { past } else { later },
            ))
        })
        .unwrap();
        assert_eq!(reads.get(), 2);
        assert_eq!(credential.key(), "oc_sk_fresh");
        assert_eq!(credential.expires_at_ms, Some(later));

        let reads = std::cell::Cell::new(0);
        let error = store_without_refresh(&|_| {
            reads.set(reads.get() + 1);
            Ok(export("oc_sk_stale", past + reads.get() as u64))
        })
        .unwrap_err();
        assert_eq!(reads.get(), 2, "no third read");
        assert!(error.contains("expired at"), "{error}");

        let reads = std::cell::Cell::new(0);
        let credential = store_without_refresh(&|_| {
            reads.set(reads.get() + 1);
            Ok(export("oc_sk_ok", later))
        })
        .unwrap();
        assert_eq!(reads.get(), 1);
        assert_eq!(credential.key(), "oc_sk_ok");
    }

    #[test]
    fn a_refresh_command_renews_a_lapsed_store_credential() {
        let now = crate::provider::models::now_ms();
        let past = now.saturating_sub(60_000);
        let later = now + 3_600_000;
        let export = |access: &str, expires: u64| {
            format!(
                r#"[{{"integrationID":"opencode","active":true,"value":{{"access":"{access}","expires":{expires}}}}}]"#
            )
        };
        let argv: Vec<String> = [
            "opencode",
            "run",
            "--archived",
            "-m",
            "opencode-go/beam-free",
            "ok",
        ]
        .map(str::to_string)
        .to_vec();
        let reads = std::cell::Cell::new(0);
        let refreshes = std::cell::Cell::new(0);
        let credential = store_credential(
            &|_| {
                reads.set(reads.get() + 1);
                let first = reads.get() == 1;
                Ok(export(
                    if first { "oc_sk_dead" } else { "oc_sk_fresh" },
                    if first { past } else { later },
                ))
            },
            Some(argv.as_slice()),
            &|called| {
                refreshes.set(refreshes.get() + 1);
                assert_eq!(called, argv.as_slice());
                Ok(String::new())
            },
        )
        .unwrap();
        assert_eq!(refreshes.get(), 1, "one refresh, never a second");
        assert_eq!(reads.get(), 2, "one read after the refresh");
        assert_eq!(credential.key(), "oc_sk_fresh");
        assert_eq!(credential.expires_at_ms, Some(later));
    }

    #[test]
    fn a_failed_refresh_is_not_fatal_but_names_the_command_in_the_error() {
        let now = crate::provider::models::now_ms();
        let past = now.saturating_sub(60_000);
        let export = format!(
            r#"[{{"integrationID":"opencode","active":true,"value":{{"access":"oc_sk_stale","expires":{past}}}}}]"#
        );
        let argv: Vec<String> = ["opencode", "run"].map(str::to_string).to_vec();
        let reads = std::cell::Cell::new(0);
        let error = store_credential(
            &|_| {
                reads.set(reads.get() + 1);
                Ok(export.clone())
            },
            Some(argv.as_slice()),
            &|_| Err("`opencode` exited with status 1".into()),
        )
        .unwrap_err();
        assert_eq!(
            reads.get(),
            2,
            "the store is read once after the failed refresh"
        );
        assert!(error.contains("expired at"), "{error}");
        assert!(error.contains("refresh_cmd opencode"), "{error}");
        assert!(error.contains("exited with status 1"), "{error}");
        assert!(!error.contains("oc_sk_stale"), "{error}");
        assert!(
            !error.contains(REFRESH_FIX),
            "the fix that just failed is not repeated: {error}"
        );

        // A refresh that exits cleanly but leaves the store expired says so.
        let error = store_credential(&|_| Ok(export.clone()), Some(argv.as_slice()), &|_| {
            Ok(String::new())
        })
        .unwrap_err();
        assert!(error.contains("ran but the store still holds"), "{error}");
    }

    #[test]
    fn a_refresh_command_runs_only_inside_the_margin() {
        let now = crate::provider::models::now_ms();
        let later = now + 3_600_000;
        let export = format!(
            r#"[{{"integrationID":"opencode","active":true,"value":{{"access":"oc_sk_ok","expires":{later}}}}}]"#
        );
        let argv: Vec<String> = ["opencode", "run"].map(str::to_string).to_vec();
        let credential = store_credential(&|_| Ok(export.clone()), Some(argv.as_slice()), &|_| {
            panic!("a credential far from its expiry must not be refreshed")
        })
        .unwrap();
        assert_eq!(credential.key(), "oc_sk_ok");
    }

    #[test]
    fn an_explicit_key_override_never_runs_the_refresh() {
        let store = provider(ProviderKind::OpencodeGo, None, None);
        let credential = super::resolve_with(
            &store,
            &env_of(&[(GO_ENV, "oc_sk_override")]),
            &|_| panic!("the store must not be read when the override is set"),
            &|_| panic!("a key with no expiry has nothing to refresh"),
        )
        .unwrap();
        assert_eq!(credential.key(), "oc_sk_override");
    }

    #[test]
    fn nothing_that_describes_a_key_can_print_it() {
        let credential = Credential::new("oc_sk_super_secret_value".into(), Origin::OpencodeStore);
        let shown = format!("{credential:?} {}", credential.describe());
        assert!(!shown.contains("super_secret"), "{shown}");
        assert!(shown.contains("[redacted]"), "{shown}");
        assert!(shown.contains("opencode auth export opencode"), "{shown}");
        assert!(credential.expiry_text().contains("no expiry"));
    }

    #[test]
    fn credential_precedence_never_leaks_the_key_in_its_origin() {
        let cfg = provider(ProviderKind::OpenRouter, None, Some(&["pass", "show"]));
        let credential = resolve_with(&cfg, &env_of(&[("OPENROUTER_API_KEY", "sk-env")]), &|_| {
            Ok("sk-cmd\n".into())
        })
        .unwrap();
        assert_eq!(credential.key(), "sk-env");
        assert_eq!(credential.origin.describe(), "env OPENROUTER_API_KEY");
        let credential = resolve_with(&cfg, &env_of(&[]), &|argv| {
            assert_eq!(argv.first().map(String::as_str), Some("pass"));
            Ok("  sk-cmd \r\n".into())
        })
        .unwrap();
        assert_eq!(credential.key(), "sk-cmd");
        assert_eq!(credential.origin.describe(), "key_cmd pass");
        assert_eq!(
            resolve_with(&cfg, &env_of(&[("OPENROUTER_API_KEY", "   ")]), &|_| Ok(
                "sk-cmd".into()
            ))
            .unwrap()
            .key(),
            "sk-cmd",
            "a blank env var is not a key"
        );

        let store = provider(ProviderKind::OpencodeGo, None, None);
        let credential = resolve_with(&store, &env_of(&[]), &|argv| {
            assert_eq!(
                argv,
                ["opencode", "auth", "export", "opencode"]
                    .map(str::to_string)
                    .as_slice()
            );
            Ok(EXPORT.into())
        })
        .unwrap();
        assert_eq!(credential.key(), "oc_sk_live");
        assert_eq!(credential.origin, Origin::OpencodeStore);
        assert_eq!(
            credential.origin.describe(),
            "opencode auth export opencode"
        );
        let credential = resolve_with(&store, &env_of(&[(GO_ENV, "oc_sk_override")]), &|_| {
            panic!("the store must not be read when the override is set")
        })
        .unwrap();
        assert_eq!(credential.key(), "oc_sk_override");
        assert_eq!(credential.origin, Origin::Env(GO_ENV.to_string()));

        let named = provider(ProviderKind::OpencodeGo, Some("MY_GO_KEY"), None);
        for (env, expected) in [
            (vec![("MY_GO_KEY", "oc_sk_named")], "oc_sk_named"),
            (
                vec![("MY_GO_KEY", "oc_sk_named"), (GO_ENV, "oc_sk_default")],
                "oc_sk_default",
            ),
        ] {
            let credential = resolve_with(&named, &env_of(&env), &|_| Ok(EXPORT.into())).unwrap();
            assert_eq!(credential.key(), expected);
            assert!(matches!(credential.origin, Origin::Env(_)));
        }
        let cmd = provider(ProviderKind::OpencodeGo, None, Some(&["go-key"]));
        let credential =
            resolve_with(&cmd, &env_of(&[]), &|_| Ok("oc_sk_from_cmd".into())).unwrap();
        assert_eq!(credential.key(), "oc_sk_from_cmd");
    }

    #[test]
    fn expiry_and_its_two_minute_margin() {
        let now = 1_000_000_000_000;
        let plain = credential_at(None);
        assert!(!plain.is_expired(now));
        assert!(!plain.expires_within_margin(now), "no expiry, no re-read");
        let margin = EXPIRY_MARGIN.as_millis() as u64;
        assert!(!credential_at(Some(now + margin + 1)).expires_within_margin(now));
        assert!(credential_at(Some(now + margin - 1)).expires_within_margin(now));
        assert!(credential_at(Some(now)).is_expired(now));
        assert!(credential_at(Some(now - 1)).is_expired(now));
        assert!(!credential_at(Some(now + 1)).is_expired(now));
    }

    #[test]
    fn a_key_is_never_printed_by_debug() {
        let canary = "oc_sk_canary_never_print_me";
        let credential = Credential {
            key: canary.into(),
            ..credential_at(None)
        };
        let shown = format!("{credential:?}");
        assert!(!shown.contains(canary), "{shown}");
        assert!(shown.contains("[redacted]"), "{shown}");
    }

    // --------------------------------------------------------- running

    #[test]
    fn a_program_is_found_on_path_and_not_invented() {
        assert!(find_program("definitely-not-a-real-program-42").is_none());
        // `cmd` exists on Windows only; on Unix try `sh`, always there.
        #[cfg(windows)]
        assert!(find_program("cmd").is_some(), "the .exe/.cmd search");
        #[cfg(unix)]
        assert!(find_program("sh").is_some());
    }

    /// The read's three hard rules, driven for real: a timeout kills the tree,
    /// a failure says why without echoing output, and stdout is trimmed.
    #[test]
    fn a_helper_is_bounded_and_silent() {
        #[cfg(unix)]
        {
            let out = run_command(
                &["sh".into(), "-c".into(), "printf '  oc_sk_x \\n'".into()],
                Duration::from_secs(5),
            )
            .unwrap();
            assert_eq!(out, "oc_sk_x");
            // A failure carries the exit status, never the helper's stderr: a
            // credential manager prints credentials.
            let error = run_command(
                &[
                    "sh".into(),
                    "-c".into(),
                    "echo oc_sk_leaked >&2; exit 3".into(),
                ],
                Duration::from_secs(5),
            )
            .unwrap_err();
            assert!(error.contains("status 3"), "{error}");
            assert!(!error.contains("leaked"), "{error}");
            // A helper that never answers is killed, not waited for.
            let started = Instant::now();
            let crew = ["sleep".to_string(), "30".to_string()];
            let error = run_command(&crew, Duration::from_millis(300)).unwrap_err();
            assert!(error.contains("did not answer"), "{error}");
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "{:?}",
                started.elapsed()
            );
        }
        #[cfg(windows)]
        {
            let out = run_command(
                &["cmd".into(), "/C".into(), "echo oc_sk_x".into()],
                Duration::from_secs(5),
            )
            .unwrap();
            assert_eq!(out, "oc_sk_x");
            let error = run_command(
                &[
                    "cmd".into(),
                    "/C".into(),
                    "echo oc_sk_leaked 1>&2 & exit 3".into(),
                ],
                Duration::from_secs(5),
            )
            .unwrap_err();
            assert!(error.contains("status 3"), "{error}");
            assert!(!error.contains("leaked"), "{error}");
            let started = Instant::now();
            let crew = [
                "cmd".into(),
                "/C".into(),
                "ping -n 30 127.0.0.1 > NUL".into(),
            ];
            let error = run_command(&crew, Duration::from_millis(300)).unwrap_err();
            assert!(error.contains("did not answer"), "{error}");
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "{:?}",
                started.elapsed()
            );
        }
    }

    /// `local` needs no key: with nothing configured it resolves to an empty key that sends no
    /// `authorization`, never reads another provider's variable, and a named `key_env` that is unset
    /// is a missing key rather than silently none.
    #[test]
    fn local_resolves_to_no_key_unless_the_config_names_one() {
        let bare = provider(ProviderKind::Local, None, None);
        let credential = resolve_with(
            &bare,
            &env_of(&[(OPENROUTER_ENV, "sk-or"), (GO_ENV, "oc_sk")]),
            &|_| panic!("no command may run for a bare local provider"),
        )
        .unwrap();
        assert_eq!(credential.key(), "");
        assert_eq!(credential.origin, Origin::NoKey);

        let named = provider(ProviderKind::Local, Some("LOCAL_KEY"), None);
        let credential = resolve_with(&named, &env_of(&[("LOCAL_KEY", "sk-local")]), &|_| {
            Err("unused".into())
        })
        .unwrap();
        assert_eq!(credential.key(), "sk-local");
        let error = resolve_with(&named, &env_of(&[]), &|_| Err("unused".into())).unwrap_err();
        assert!(error.contains("LOCAL_KEY"), "{error}");

        let cmd = provider(ProviderKind::Local, None, Some(&["local-key"]));
        let credential = resolve_with(&cmd, &env_of(&[]), &|_| Ok("sk-cmd\n".into())).unwrap();
        assert_eq!(credential.key(), "sk-cmd");
    }

    /// A key helper gets the one allow-list: a provider key or a session token set in the
    /// parent cannot reach it, even when another command asks for a key.
    #[test]
    fn helper_errors_name_the_program_and_never_the_secret() {
        let argv =
            |parts: &[&str]| -> Vec<String> { parts.iter().map(|s| s.to_string()).collect() };
        assert_eq!(program_name(&argv(&["/private/bin/pass", "show"])), "pass");
        assert_eq!(program_name(&argv(&[])), "<empty>");
        let cfg = provider(ProviderKind::OpenRouter, None, Some(&["pass", "show"]));
        let error =
            resolve_with(&cfg, &env_of(&[]), &|_| Err("exited with status 2".into())).unwrap_err();
        assert!(error.contains("key_cmd pass"), "{error}");
        let error = resolve_with(&cfg, &env_of(&[]), &|_| Ok("\n  \n".into())).unwrap_err();
        assert!(error.contains("printed nothing"), "{error}");
        let cfg = provider(ProviderKind::OpenRouter, None, None);
        let error = resolve_with(&cfg, &env_of(&[]), &|_| Ok(String::new())).unwrap_err();
        assert!(
            error.contains("OPENROUTER_API_KEY") && !error.contains("sk-"),
            "{error}"
        );
        // Only the active store entry counts, and a string expiry is accepted too.
        let inactive = r#"[{"integrationID":"opencode","active":false,"value":{"access":"sk-live","expires":1}}]"#;
        assert!(parse_auth_export(inactive).is_err());
        let string_expiry = r#"[{"integrationID":"opencode","active":true,"value":{"access":"sk-live","expires":"1795513914282"}}]"#;
        assert_eq!(
            parse_auth_export(string_expiry).unwrap().expires_at_ms,
            Some(1_795_513_914_282)
        );
    }

    #[test]
    fn a_helper_gets_no_provider_key_or_session_token() {
        let env = crate::sys::runner::scrubbed_env([]);
        for secret in [
            "OPENROUTER_API_KEY",
            "KELIR_GO_API_KEY",
            "KELIR_TOKEN",
            "KELIR_SOCK",
        ] {
            assert!(!env.contains_key(secret), "{secret} reaches a key helper");
        }
        assert!(env.contains_key("PATH"));
    }

    /// Nit 6: a helper that streams far past a credential is stopped at the
    /// bound with a clear message — never read into memory without a limit.
    #[test]
    fn a_helper_that_floods_stdout_is_stopped_at_the_bound() {
        let started = Instant::now();
        // A small bound through the same code path the real one uses: the message must name the
        // bound, and the helper must not be left writing into a pipe nobody drains.
        #[cfg(unix)]
        let argv = ["cat".to_string(), "/dev/zero".to_string()];
        #[cfg(windows)]
        let argv = [
            "cmd".to_string(),
            "/C".to_string(),
            "for /L %i in (1,1,900000) do @echo 0123456789abcdef0123456789abcdef".to_string(),
        ];
        let error = run_command_bounded(&argv, Duration::from_secs(30), 4096).unwrap_err();
        assert!(error.contains("more than"), "{error}");
        assert!(error.contains("MiB"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{:?}",
            started.elapsed()
        );
    }
}

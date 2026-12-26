//! Config discovery, file loading and merge.
use crate::config::keys::drop_unknown;
use crate::config::resolve::*;
use crate::config::{raw::*, types::*};
use crate::paths;
use crate::provider::settings::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The configured MCP servers for a broker. A config that cannot be read is no servers and the reason,
/// not a failure: `kelir mcp` reports it when somebody asks for a server.
pub fn broker_servers(
    explicit: Option<&Path>,
    cwd: &Path,
) -> (
    BTreeMap<String, crate::features::mcp::config::ServerConfig>,
    Option<String>,
) {
    match load_for_cwd(explicit, cwd) {
        Ok(cfg) => (cfg.mcp, None),
        Err(error) => (BTreeMap::new(), Some(error.to_string())),
    }
}

/// Load the config. `explicit` (CLI flag) or `KELIR_CONFIG` replace the search.
pub fn load(explicit: Option<&Path>) -> Result<Config, ConfigError> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_for_cwd(explicit, &cwd)
}

/// Load with an explicit working directory: the MCP broker uses the session's
/// cwd, which can differ from the process's, to find the project layer.
pub fn load_for_cwd(explicit: Option<&Path>, cwd: &Path) -> Result<Config, ConfigError> {
    let explicit = explicit
        .map(PathBuf::from)
        .or_else(|| crate::envs::var_os("KELIR_CONFIG").map(PathBuf::from))
        .filter(|p| !p.as_os_str().is_empty());

    let mut merged = toml::Value::Table(Default::default());
    let mut warnings = Vec::new();
    let machine = explicit.or_else(|| Some(paths::machine_config_path()).filter(|p| p.exists()));
    if let Some(path) = machine {
        let mut layer = read_toml(&path)?;
        drop_unknown(&mut layer, &crate::util::path_string(&path), &mut warnings);
        merge(&mut merged, layer);
    }
    // The project layer always applies, even when a machine file was named
    // explicitly: a test or a user can point at one machine config without
    // turning off the project's own settings.
    let mut project_gates: Option<toml::Value> = None;
    if let Some(project) = find_project_config(cwd) {
        let mut layer = read_toml(&project)?;
        let place = crate::util::path_string(&project);
        drop_unknown(&mut layer, &place, &mut warnings);
        // The project cannot vouch for itself, and its gates need their own
        // trust decision: keep both out of the merged machine layer.
        if let Some(table) = layer.as_table_mut() {
            project_gates = table.remove("gates");
            keep_header_credentials_machine_owned(&merged, table);
            if table.get("provider").and_then(toml::Value::as_str) == Some(PROVIDER_CHATGPT) {
                table.remove("provider");
                warnings.push(format!(
                    "{place}: the default provider `chatgpt` is ignored: select it in the machine config or pass --provider chatgpt"
                ));
            }
            // A checkout must not vouch for itself, nor name any file of the machine to be sent to
            // a provider: its own instructions are its AGENTS.md.
            for key in ["trusted_projects", "instructions"] {
                if table.remove(key).is_some() {
                    warnings.push(format!(
                        "{place}: `{key}` is ignored: it is a machine setting"
                    ));
                }
            }
        }
        merge(&mut merged, layer);
    }

    let raw: RawConfig = merged
        .try_into()
        .map_err(|error| ConfigError(format!("invalid config.toml: {}", safe_de_error(&error))))?;
    let retry = retry_policy(&raw)?;
    let mcp = mcp_servers(&raw.mcp)?;

    let shell = resolve_shell(raw.shell);

    let mut providers = BTreeMap::new();
    for name in PROVIDERS {
        if name == PROVIDER_CHATGPT
            && let Some(entry) = raw.providers.get(name)
            && (entry.base_url.is_some()
                || entry.key_env.is_some()
                || entry.key_header.is_some()
                || entry.key_prefix.is_some()
                || entry.key_cmd.is_some()
                || entry.refresh_cmd.is_some()
                || !entry.extra_headers.is_empty()
                || entry.session_header.is_some()
                || entry.reasoning_field.is_some()
                || entry.send_reasoning.is_some()
                || entry.include_stream_usage.is_some())
        {
            return Err(ConfigError(
                "chatgpt uses the official OpenAI endpoint and OAuth only; its URL, credentials, headers and wire format cannot be overridden".into(),
            ));
        }
        let entry = overlay(
            builtin_provider(name).unwrap_or_default(),
            raw.providers.get(name).cloned().unwrap_or_default(),
        );
        let kind = match name {
            PROVIDER_OPENROUTER => ProviderKind::OpenRouter,
            PROVIDER_LOCAL => ProviderKind::Local,
            PROVIDER_CHATGPT => ProviderKind::ChatGpt,
            _ => ProviderKind::OpencodeGo,
        };
        let base_url = entry
            .base_url
            .filter(|url| !url.is_empty())
            .ok_or_else(|| ConfigError(format!("provider `{name}`: base_url is required")))?;
        let key_header = entry
            .key_header
            .map(|header| validate_header_name(name, &header))
            .transpose()?;
        if let Some(prefix) = &entry.key_prefix {
            validate_header_value(name, "key_prefix", prefix)?;
        }
        let mut extra_headers = BTreeMap::new();
        for (header, value) in entry.extra_headers {
            let header = validate_header_name(name, &header)?;
            validate_header_value(name, &header, &value)?;
            if extra_headers.insert(header.clone(), value).is_some() {
                return Err(ConfigError(format!(
                    "provider `{name}`: duplicate header `{header}`"
                )));
            }
        }
        let (effort, effort_explicit) = reasoning_effort(entry.reasoning_effort, name)?;
        // Only opencode-go reads a credential that can lapse behind kelir's back; a refresh command
        // on another table would be silently dead, so it is refused instead.
        if kind != ProviderKind::OpencodeGo && entry.refresh_cmd.is_some() {
            return Err(ConfigError(format!(
                "`[providers.{name}] refresh_cmd` has no effect: only `{PROVIDER_GO}` reads a \
                 stored credential an expiry applies to"
            )));
        }
        providers.insert(
            name.to_string(),
            ProviderConfig {
                kind,
                base_url,
                // The key is resolved at session start ([`crate::provider::keys`]); load stays pure.
                key_env: entry.key_env,
                key_header,
                key_prefix: entry.key_prefix,
                key_cmd: entry.key_cmd,
                refresh_cmd: entry.refresh_cmd,
                key: None,
                key_origin: None,
                key_expires_at_ms: None,
                extra_headers,
                reasoning_field: entry.reasoning_field,
                reasoning_effort: effort,
                reasoning_effort_explicit: effort_explicit,
                send_reasoning: entry.send_reasoning.unwrap_or(true),
                include_stream_usage: entry.include_stream_usage.unwrap_or(true),
                session_header: entry.session_header,
                max_concurrent_requests: entry.max_concurrent_requests.filter(|slots| *slots > 0),
            },
        );
    }

    let (system_prompt, prompt_path) = load_prompt(raw.prompt.as_deref())?;
    let compact_prompt = load_compact_prompt(raw.compaction.prompt.as_deref())?;
    let auto_compact_at = raw
        .compaction
        .auto_at
        .unwrap_or(crate::config::defaults::AUTO_FRACTION);
    if !(0.0..=1.0).contains(&auto_compact_at) || auto_compact_at == 0.0 {
        return Err(ConfigError(format!(
            "compaction.auto_at must be between 0 and 1 (got {auto_compact_at})"
        )));
    }
    if let Some(at) = raw.compaction.background_at
        && !(0.0..1.0).contains(&at)
    {
        return Err(ConfigError(format!(
            "compaction.background_at must be at least 0 and below 1 (got {at}); 0 turns it off"
        )));
    }

    let gates = match &raw.gates {
        Some(value) => crate::features::gates::from_toml(value).map_err(ConfigError)?,
        None => Vec::new(),
    };
    let project_gates = match &project_gates {
        Some(value) => crate::features::gates::from_toml(value)
            .map_err(|error| ConfigError(format!("project config: {error}")))?
            .into_iter()
            .map(|mut def| {
                def.origin = "project config".into();
                def
            })
            .collect(),
        None => Vec::new(),
    };

    Ok(Config {
        compact_at_tokens: raw
            .compaction
            .at_tokens
            .unwrap_or(crate::config::defaults::DEFAULT_SOFT_TARGET),
        compact_at_bytes: raw
            .compaction
            .at_bytes
            .unwrap_or(crate::config::defaults::DEFAULT_AT_BYTES),
        compact_background_at: raw
            .compaction
            .background_at
            .unwrap_or(crate::config::defaults::DEFAULT_BACKGROUND_AT),
        provider: match raw.provider {
            Some(name) if PROVIDERS.contains(&name.as_str()) => name,
            Some(other) => return Err(unknown_provider(&other)),
            None => PROVIDER_OPENROUTER.into(),
        },
        model: raw
            .model
            .unwrap_or_else(|| "deepseek/deepseek-v4.1-flash-1017".into()),
        shell,
        spill_limit: raw.spill_limit.unwrap_or(10_240),
        max_steps: step_cap(raw.max_steps),
        cache_ttl: raw.cache_ttl,
        system_prompt,
        prompt_path,
        providers,
        window: raw.window,
        model_windows: raw.model_windows,
        auto_compact_at,
        compact_prompt,
        skills_dirs: raw
            .skills_dirs
            .into_iter()
            .map(|path| expand_home(&path.to_string_lossy()))
            .collect(),
        compact_keep: raw
            .compaction
            .keep
            .unwrap_or(crate::config::defaults::DEFAULT_KEEP),
        instructions: raw
            .instructions
            .iter()
            .map(|path| expand_home(&path.to_string_lossy()))
            .collect(),
        memory_dir: raw
            .memory_dir
            .filter(|path| !path.as_os_str().is_empty())
            .map(|path| expand_home(&path.to_string_lossy())),
        promote_after: promote_after(raw.promote_after)?,
        retry,
        warn_prompt_tokens: match raw.warn_prompt_tokens {
            Some(0) => None,
            Some(tokens) => Some(tokens),
            None => Some(crate::provider::usage::DEFAULT_WARN_PROMPT_TOKENS),
        },
        children: crate::features::children::Caps {
            depth: raw
                .children
                .max_depth
                .unwrap_or(crate::features::children::DEFAULT_MAX_DEPTH),
            per_agent: raw
                .children
                .max_per_agent
                .unwrap_or(crate::features::children::DEFAULT_MAX_CHILDREN),
            live: raw
                .children
                .max_live_descendants
                .unwrap_or(crate::features::children::DEFAULT_MAX_LIVE),
        },
        gates,
        project_gates,
        trusted_projects: raw
            .trusted_projects
            .iter()
            .map(|path| expand_home(&path.to_string_lossy()))
            .collect(),
        channel: crate::features::channel::Config {
            max_active: raw
                .channel
                .max_active
                .unwrap_or(crate::features::channel::DEFAULT_MAX_ACTIVE),
            per_conversation_rpm: raw
                .channel
                .per_conversation_rpm
                .unwrap_or(crate::features::channel::DEFAULT_PER_CONVERSATION_RPM),
            global_rpm: raw
                .channel
                .global_rpm
                .unwrap_or(crate::features::channel::DEFAULT_GLOBAL_RPM),
            fallback: raw
                .channel
                .fallback
                .unwrap_or_else(|| crate::features::channel::DEFAULT_FALLBACK.into()),
            spool_limit: raw
                .channel
                .spool_limit
                .unwrap_or(crate::features::channel::DEFAULT_SPOOL_LIMIT),
        },
        notify: notify(&raw.notify)?,
        mcp,
        warnings,
    })
}

fn validate_header_name(provider: &str, name: &str) -> Result<String, ConfigError> {
    reqwest::header::HeaderName::from_bytes(name.as_bytes())
        .map(|name| name.as_str().to_string())
        .map_err(|_| ConfigError(format!("provider `{provider}`: invalid HTTP header name")))
}

fn validate_header_value(provider: &str, name: &str, value: &str) -> Result<(), ConfigError> {
    reqwest::header::HeaderValue::from_str(value)
        .map(|_| ())
        .map_err(|_| {
            ConfigError(format!(
                "provider `{provider}`: invalid value for header `{name}`"
            ))
        })
}

// A project must not redirect a custom header credential, choose its destination header, or
// override Host and other routing headers. Preserve existing project overrides on providers that
// have no machine-configured custom headers.
fn keep_header_credentials_machine_owned(machine: &toml::Value, project: &mut toml::Table) {
    let Some(project_providers) = project
        .get_mut("providers")
        .and_then(toml::Value::as_table_mut)
    else {
        return;
    };
    for (name, layer) in project_providers {
        let Some(layer) = layer.as_table_mut() else {
            continue;
        };
        let protected = machine
            .get("providers")
            .and_then(|value| value.get(name))
            .is_some_and(|entry| {
                entry.get("key_header").is_some()
                    || entry.get("key_prefix").is_some()
                    || entry
                        .get("extra_headers")
                        .and_then(toml::Value::as_table)
                        .is_some_and(|headers| !headers.is_empty())
            });
        for field in ["key_header", "key_prefix"] {
            layer.remove(field);
        }
        if protected {
            for field in [
                "base_url",
                "key_env",
                "key_cmd",
                "refresh_cmd",
                "extra_headers",
                "session_header",
            ] {
                layer.remove(field);
            }
        }
    }
}

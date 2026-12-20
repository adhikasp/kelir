//! What a `model` target means, from one place: the `model` verb and the start flags
//! (`--model`, `--provider`, also on a resume) all resolve a target the same way.
//! A `provider/model` is literal when the prefix is a configured provider; a bare id
//! names a *model*, and the providers' cached lists decide who carries it.

use crate::config::ProviderConfig;
use crate::tui::complete::ModelRow;
use std::collections::BTreeMap;

/// Every configured provider's models, from the lists cached on disk. The current
/// session's own list is passed in so a swap made mid-session is included even when
/// its endpoint's cache file is the one this call would have read anyway.
pub fn catalogue(
    cfg: &crate::config::Config,
    cache: Option<&crate::provider::models::Cache>,
) -> Vec<ModelRow> {
    let mut rows: Vec<ModelRow> = lists(cfg, cache)
        .into_iter()
        .flat_map(|(_, rows)| rows)
        .collect();
    rows.sort_by(|a, b| a.provider.cmp(&b.provider).then(a.id.cmp(&b.id)));
    rows
}

/// Each configured provider with its models, from the lists cached on disk (the
/// running session's own list passed in): what the resolver reads.
pub fn lists(
    cfg: &crate::config::Config,
    cache: Option<&crate::provider::models::Cache>,
) -> Vec<(String, Vec<ModelRow>)> {
    cfg.providers
        .keys()
        .filter_map(|name| {
            crate::core::session::provider_list(cfg, cache, name).map(|rows| (name.clone(), rows))
        })
        .collect()
}

/// One resolved target, and the line a person needs when it was not literal.
pub struct Resolved {
    pub provider: String,
    pub model: String,
    pub note: Option<String>,
}

/// Resolve `target` against the configured providers and their cached model lists.
/// `provider/model` stays literal. A bare id stays where it is when the current
/// provider's list names it (spelled the list's way), moves to the provider that
/// names it when that list does not, and is never guessed at when the current list
/// has not answered.
pub fn resolve_target(
    target: &str,
    current: &str,
    providers: &BTreeMap<String, ProviderConfig>,
    lists: &[(String, Vec<ModelRow>)],
) -> Resolved {
    let (named, id) = split_target(target, providers);
    if let Some(provider) = named {
        return Resolved {
            provider: provider.to_string(),
            model: id.to_string(),
            note: None,
        };
    }
    let listed = |name: &str| {
        lists
            .iter()
            .find(|(listed, _)| listed == name)
            .map(|(_, rows)| rows.as_slice())
    };
    // The current provider knows a model of its own: that is the answer, spelled the list's way.
    if let Some(row) = listed(current).and_then(|rows| find_row(rows, id)) {
        let note = (row.id != id).then(|| format!("» {id} → {}", row.id));
        return Resolved {
            provider: current.to_string(),
            model: row.id.clone(),
            note,
        };
    }
    // It does not, and its list is trustworthy (it was fetched): the model belongs to the
    // provider that names it, if one does.
    if listed(current).is_some() {
        if let Some((provider, row)) = lists
            .iter()
            .filter(|(name, _)| name != current)
            .find_map(|(name, rows)| Some((name.clone(), find_row(rows, id)?.clone())))
        {
            return Resolved {
                provider: provider.clone(),
                model: row.id.clone(),
                note: Some(format!(
                    "» {current} does not list {id}; {provider} does → {} on {provider}",
                    row.id
                )),
            };
        }
        // No configured provider lists it. A model a person names from a console the list has
        // not caught up with still goes out (the provider is the authority, the list is a
        // cache); the one line says the lists did not know the name, not that the swap failed.
        return Resolved {
            provider: current.to_string(),
            model: id.to_string(),
            note: Some(format!("» {id}: no configured provider's list names it")),
        };
    }
    // The current provider's list has not answered yet: never move on a guess. Say where the id
    // is listed, so the one command that switches is in view.
    let elsewhere = lists
        .iter()
        .find_map(|(name, rows)| Some((name.clone(), find_row(rows, id)?.id.clone())));
    Resolved {
        provider: current.to_string(),
        model: id.to_string(),
        note: elsewhere.map(|(provider, listed)| {
            format!("» {id} is on {provider} as {listed}: /model {provider}/{listed}")
        }),
    }
}

/// Split `provider/model` when the prefix names a configured provider.
pub fn split_target<'a>(
    target: &'a str,
    providers: &'a BTreeMap<String, ProviderConfig>,
) -> (Option<&'a str>, &'a str) {
    match target.split_once('/') {
        Some((prefix, rest)) if providers.contains_key(prefix) && !rest.is_empty() => {
            (Some(prefix), rest)
        }
        _ => (None, target),
    }
}

/// The row a typed id names: the exact id, then case-insensitively, then the same last segment
/// (`stealth/tinsel-alpha` from `tinsel-alpha`), then a unique last-segment prefix
/// (`tinsel` for `tinsel-alpha`) — the way a person shortens an id. A prefix two rows share names
/// nothing: picking one would be a guess.
pub fn find_row<'a>(rows: &'a [ModelRow], id: &str) -> Option<&'a ModelRow> {
    if let Some(row) = rows.iter().find(|row| row.id == id) {
        return Some(row);
    }
    if let Some(row) = rows.iter().find(|row| row.id.eq_ignore_ascii_case(id)) {
        return Some(row);
    }
    let segment = |value: &str| {
        value
            .rsplit('/')
            .next()
            .unwrap_or(value)
            .to_ascii_lowercase()
    };
    let wanted = segment(id);
    if let Some(row) = rows.iter().find(|row| segment(&row.id) == wanted) {
        return Some(row);
    }
    let mut prefixed = rows
        .iter()
        .filter(|row| segment(&row.id).starts_with(&wanted));
    match (prefixed.next(), prefixed.next()) {
        (Some(row), None) => Some(row),
        _ => None,
    }
}

/// The provider and model a fresh start runs, from the config and the start flags.
/// `--model provider/model` is one command for both; a bare `--model` goes through the
/// shared resolver, and `--provider` alone keeps the chosen model on the new provider
/// (or the config's when no model was named at all).
pub fn start_target(
    cfg: &crate::config::Config,
    provider: Option<&str>,
    model: Option<&str>,
) -> Result<(String, String, Option<String>), String> {
    let (provider, model, note) = match (provider, model) {
        (None, None) => (cfg.provider.clone(), cfg.model.clone(), None),
        (Some(provider), None) => {
            cfg.provider(provider).map_err(|error| error.to_string())?;
            (provider.to_string(), cfg.model.clone(), None)
        }
        (provider, Some(model)) => {
            let current = provider.unwrap_or(&cfg.provider).to_string();
            cfg.provider(&current).map_err(|error| error.to_string())?;
            let lists = lists(cfg, None);
            let resolved = resolve_target(model, &current, &cfg.providers, &lists);
            (resolved.provider, resolved.model, resolved.note)
        }
    };
    Ok((provider, model, note))
}

/// The provider and model a resume continues with: the log's, unless a start flag names
/// another. `--provider` alone moves the log's model to that provider; `--model` resolves
/// exactly as it does on a fresh start, from the provider the resume is on.
pub fn override_target(
    cfg: &crate::config::Config,
    logged_provider: &str,
    logged_model: &str,
    provider: Option<&str>,
    model: Option<&str>,
) -> Result<(String, String), String> {
    match (provider, model) {
        (None, None) => Ok((logged_provider.to_string(), logged_model.to_string())),
        (Some(provider), None) => {
            cfg.provider(provider).map_err(|error| error.to_string())?;
            Ok((provider.to_string(), logged_model.to_string()))
        }
        (provider, Some(model)) => {
            let current = provider.unwrap_or(logged_provider).to_string();
            cfg.provider(&current).map_err(|error| error.to_string())?;
            let lists = lists(cfg, None);
            let resolved = resolve_target(model, &current, &cfg.providers, &lists);
            if let Some(note) = resolved.note {
                eprintln!("{note}");
            }
            Ok((resolved.provider, resolved.model))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{find_row, resolve_target};
    use crate::config::ProviderConfig;
    use crate::tui::complete::ModelRow;
    use std::collections::BTreeMap;

    fn providers() -> BTreeMap<String, ProviderConfig> {
        ["openrouter", "opencode-go"]
            .into_iter()
            .map(|name| {
                (
                    name.to_string(),
                    ProviderConfig {
                        kind: crate::config::ProviderKind::OpenRouter,
                        base_url: format!("https://{name}.invalid/v1"),
                        key_env: None,
                        key: Some("test".into()),
                        key_cmd: None,
                        refresh_cmd: None,
                        key_origin: None,
                        key_expires_at_ms: None,
                        key_header: None,
                        key_prefix: None,
                        extra_headers: Default::default(),
                        reasoning_field: None,
                        reasoning_effort: None,
                        reasoning_effort_explicit: false,
                        send_reasoning: false,
                        include_stream_usage: true,
                        session_header: None,
                        max_concurrent_requests: None,
                    },
                )
            })
            .collect()
    }

    fn row(provider: &str, id: &str) -> ModelRow {
        ModelRow {
            provider: provider.into(),
            id: id.into(),
            ..ModelRow::default()
        }
    }

    fn lists() -> Vec<(String, Vec<ModelRow>)> {
        vec![
            (
                "openrouter".into(),
                vec![row("openrouter", "stealth/tinsel-alpha")],
            ),
            ("opencode-go".into(), vec![row("opencode-go", "glm-5")]),
        ]
    }

    #[test]
    fn a_provider_qualified_target_is_literal() {
        let resolved = resolve_target(
            "openrouter/stealth/tinsel-alpha",
            "opencode-go",
            &providers(),
            &lists(),
        );
        assert_eq!(resolved.provider, "openrouter");
        assert_eq!(resolved.model, "stealth/tinsel-alpha");
        assert!(resolved.note.is_none());
    }

    #[test]
    fn a_bare_id_stays_when_the_current_provider_lists_it() {
        let resolved = resolve_target("glm-5", "opencode-go", &providers(), &lists());
        assert_eq!(resolved.provider, "opencode-go");
        assert_eq!(resolved.model, "glm-5");
    }

    #[test]
    fn a_bare_id_moves_to_the_provider_that_lists_it() {
        let resolved = resolve_target("tinsel-alpha", "opencode-go", &providers(), &lists());
        assert_eq!(resolved.provider, "openrouter");
        assert_eq!(resolved.model, "stealth/tinsel-alpha");
        assert!(resolved.note.as_deref().unwrap().contains("on openrouter"));
    }

    #[test]
    fn an_unknown_id_stays_on_the_current_provider_and_says_so() {
        let resolved = resolve_target("brand-new", "opencode-go", &providers(), &lists());
        assert_eq!(resolved.provider, "opencode-go");
        assert_eq!(resolved.model, "brand-new");
        assert!(
            resolved
                .note
                .as_deref()
                .unwrap()
                .contains("no configured provider")
        );
    }

    #[test]
    fn an_unfetched_current_list_never_moves_the_target() {
        let lists = vec![(
            "openrouter".to_string(),
            vec![row("openrouter", "stealth/tinsel-alpha")],
        )];
        let resolved = resolve_target("tinsel-alpha", "opencode-go", &providers(), &lists);
        assert_eq!(resolved.provider, "opencode-go");
        assert_eq!(resolved.model, "tinsel-alpha");
        assert!(
            resolved
                .note
                .as_deref()
                .unwrap()
                .contains("/model openrouter/stealth/tinsel-alpha")
        );
    }

    #[test]
    fn the_last_segment_and_a_unique_prefix_find_a_row() {
        let rows = vec![
            row("openrouter", "stealth/tinsel-alpha"),
            row("openrouter", "other/x"),
        ];
        assert_eq!(
            find_row(&rows, "tinsel-alpha").unwrap().id,
            "stealth/tinsel-alpha"
        );
        assert_eq!(
            find_row(&rows, "tinsel").unwrap().id,
            "stealth/tinsel-alpha"
        );
        assert!(find_row(&rows, "x").is_some(), "a last segment matches");
    }

    fn rows() -> Vec<ModelRow> {
        [
            "stealth/tinsel-alpha",
            "stealth/tinsel-beta",
            "deepseek/deepseek-v4.1-flash",
            "go/model",
        ]
        .into_iter()
        .map(|id| row("openrouter", id))
        .collect()
    }

    fn with(name: &str, ids: &[&str]) -> (String, Vec<ModelRow>) {
        (
            name.to_string(),
            ids.iter()
                .map(|id| ModelRow {
                    provider: name.to_string(),
                    id: (*id).to_string(),
                    ..ModelRow::default()
                })
                .collect(),
        )
    }

    #[test]
    fn a_typed_id_finds_its_row_by_every_natural_shortening() {
        let rows = rows();
        // Exact, and the same id in another case.
        assert_eq!(find_row(&rows, "go/model").unwrap().id, "go/model");
        assert_eq!(find_row(&rows, "GO/Model").unwrap().id, "go/model");
        // The vendor dropped, which is how a person says an OpenRouter id.
        assert_eq!(
            find_row(&rows, "tinsel-alpha").unwrap().id,
            "stealth/tinsel-alpha"
        );
        assert_eq!(
            find_row(&rows, "deepseek-v4.1-flash").unwrap().id,
            "deepseek/deepseek-v4.1-flash"
        );
        // A unique prefix of the last segment.
        assert_eq!(
            find_row(&rows, "deepseek-v4").unwrap().id,
            "deepseek/deepseek-v4.1-flash"
        );
        // The full id names its own row, vendor and all.
        assert_eq!(
            find_row(&rows, "stealth/tinsel-beta").unwrap().id,
            "stealth/tinsel-beta"
        );
    }

    #[test]
    fn an_ambiguous_or_unknown_id_names_no_row() {
        let rows = rows();
        // `tinsel` is a prefix of two rows: picking one would be a guess.
        assert!(find_row(&rows, "tinsel").is_none());
        assert!(find_row(&rows, "not-a-model").is_none());
        // An empty id matches nothing rather than everything.
        assert!(find_row(&rows, "").is_none());
    }

    /// The bug this fixes: `opencode-go` is the current provider, its list does not name
    /// `tinsel-alpha`, OpenRouter's does (as `stealth/tinsel-alpha`). A bare id must move the
    /// provider instead of sending Go a model Go refuses.
    #[test]
    fn a_bare_id_the_current_provider_does_not_list_moves_to_the_one_that_does() {
        let lists = vec![
            with(
                "openrouter",
                &["stealth/tinsel-alpha", "anthropic/claude-sonnet-4.5"],
            ),
            with("opencode-go", &["deepseek-v4.1-flash", "glm-5"]),
        ];
        let resolved = resolve_target("tinsel-alpha", "opencode-go", &providers(), &lists);
        assert_eq!(resolved.provider, "openrouter");
        assert_eq!(resolved.model, "stealth/tinsel-alpha", "the list's own id");
        let note = resolved.note.expect("a provider move is announced");
        assert!(
            note.contains("opencode-go does not list tinsel-alpha"),
            "{note}"
        );
        assert!(
            note.contains("→ stealth/tinsel-alpha on openrouter"),
            "{note}"
        );
    }

    #[test]
    fn a_bare_id_the_current_provider_lists_stays_put_and_takes_its_listed_spelling() {
        let lists = vec![
            with("openrouter", &["stealth/tinsel-alpha"]),
            with("opencode-go", &["deepseek-v4.1-flash", "glm-5"]),
        ];
        let resolved = resolve_target("glm-5", "opencode-go", &providers(), &lists);
        assert_eq!(resolved.provider, "opencode-go");
        assert_eq!(resolved.model, "glm-5");
        assert!(resolved.note.is_none(), "nothing to explain");
        // Typed short, the list's own spelling wins and the line says so.
        let resolved = resolve_target("deepseek-v4.1-flash", "opencode-go", &providers(), &lists);
        assert_eq!(resolved.provider, "opencode-go");
        assert_eq!(resolved.model, "deepseek-v4.1-flash");
    }

    /// Both providers listing the same last segment: the current one wins, because a bare id is
    /// not a request to move.
    #[test]
    fn a_shared_short_name_prefers_the_current_provider() {
        let lists = vec![
            with("openrouter", &["other/model"]),
            with("opencode-go", &["vendor/model", "vendor/other"]),
        ];
        let resolved = resolve_target("model", "opencode-go", &providers(), &lists);
        assert_eq!(resolved.provider, "opencode-go");
        assert_eq!(resolved.model, "vendor/model");
    }

    #[test]
    fn an_explicit_provider_prefix_moves_as_typed_with_no_note() {
        let lists = vec![
            with("openrouter", &["stealth/tinsel-alpha"]),
            with("opencode-go", &["glm-5"]),
        ];
        let resolved = resolve_target(
            "openrouter/stealth/tinsel-alpha",
            "opencode-go",
            &providers(),
            &lists,
        );
        assert_eq!(resolved.provider, "openrouter");
        assert_eq!(resolved.model, "stealth/tinsel-alpha");
        assert!(resolved.note.is_none());
    }

    /// Nobody lists the id: the current provider still gets it (the console may know a model the
    /// cached list has not caught up with), and the line says the lists did not recognise it.
    #[test]
    fn an_id_no_list_names_stays_on_the_current_provider_and_says_so() {
        let lists = vec![
            with("openrouter", &["stealth/tinsel-alpha"]),
            with("opencode-go", &["glm-5"]),
        ];
        let resolved = resolve_target("brand-new", "opencode-go", &providers(), &lists);
        assert_eq!(resolved.provider, "opencode-go");
        assert_eq!(resolved.model, "brand-new");
        let note = resolved.note.expect("the unknown name is said");
        assert!(
            note.contains("no configured provider's list names it"),
            "{note}"
        );
    }

    /// The current provider's list has never been fetched: the swap must not move on that
    /// absence (a cold start's list is empty, not complete). It stays put and names the command
    /// that would move it.
    #[test]
    fn an_unfetched_current_list_never_moves_the_swap() {
        let lists = vec![with("openrouter", &["stealth/tinsel-alpha"])];
        let resolved = resolve_target("tinsel-alpha", "opencode-go", &providers(), &lists);
        assert_eq!(
            resolved.provider, "opencode-go",
            "no guess from a list we never read"
        );
        assert_eq!(resolved.model, "tinsel-alpha");
        let note = resolved.note.expect("the way to switch is named");
        assert!(
            note.contains("/model openrouter/stealth/tinsel-alpha"),
            "{note}"
        );
    }

    #[test]
    fn no_lists_at_all_leave_the_target_literal() {
        let resolved = resolve_target("anything", "openrouter", &providers(), &[]);
        assert_eq!(resolved.provider, "openrouter");
        assert_eq!(resolved.model, "anything");
        assert!(resolved.note.is_none());
    }
}

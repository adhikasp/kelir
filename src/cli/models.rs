//! `kelir models`: the model list each configured provider serves, cached like a session's
//! metadata, with filters for picking a handoff target (provider, id text, vision, tools).

use serde_json::{Value, json};
use tokio::task::JoinSet;

use crate::cli::args::ModelsArgs;
use crate::config::{self, Config, PROVIDERS};
use crate::provider::models::{Cache, FETCH_TIMEOUT, ModelInfo};
use crate::provider::{Client, keys};

/// One provider's answer: its models (already filtered for printing) and how the list was obtained.
#[derive(Debug, Clone)]
pub struct ProviderReport {
    pub provider: String,
    pub ok: bool,
    /// `cache`, `api`, `stale` (fetch failed, cache shown) or `error`.
    pub source: String,
    pub error: Option<String>,
    pub models: Vec<ModelInfo>,
}

impl ProviderReport {
    fn error(provider: &str, message: impl Into<String>) -> Self {
        Self {
            provider: provider.to_string(),
            ok: false,
            source: "error".into(),
            error: Some(message.into()),
            models: Vec::new(),
        }
    }
}

/// `kelir models [TEXT]... [--provider NAME]... [--filter TEXT]... [--vision] [--tools]
/// [--refresh] [--json] [--config PATH]`.
pub async fn models(args: ModelsArgs) -> u8 {
    let cfg = match config::load(args.config.as_deref()) {
        Ok(cfg) => cfg,
        Err(error) => {
            eprintln!("kelir: {error}");
            return 2;
        }
    };
    for warning in &cfg.warnings {
        eprintln!("kelir: {warning}");
    }
    let wanted = match wanted_providers(&args) {
        Ok(wanted) => wanted,
        Err(message) => {
            eprintln!("kelir: {message}");
            return 2;
        }
    };
    let filters: Vec<String> = args
        .filters
        .iter()
        .chain(args.words.iter())
        .map(|filter| filter.trim().to_lowercase())
        .filter(|filter| !filter.is_empty())
        .collect();

    let mut reports = gather(&cfg, &wanted, args.refresh).await;
    for report in &mut reports {
        report
            .models
            .retain(|model| keeps(model, &filters, args.vision, args.tools));
    }
    let ok = if args.provider.is_empty() {
        reports.iter().any(|report| report.ok)
    } else {
        reports.iter().all(|report| report.ok)
    };

    if args.json {
        println!("{}", json_output(&reports, ok));
    } else {
        println!("kelir {} · {} provider(s)", crate::VERSION, reports.len());
        for report in &reports {
            print_report(report);
        }
    }
    if ok { 0 } else { 1 }
}

fn wanted_providers(args: &ModelsArgs) -> Result<Vec<String>, String> {
    if args.provider.is_empty() {
        return Ok(PROVIDERS.iter().map(|name| name.to_string()).collect());
    }
    let mut wanted = Vec::new();
    for name in &args.provider {
        if !PROVIDERS.contains(&name.as_str()) {
            return Err(config::unknown_provider(name).0);
        }
        if !wanted.contains(name) {
            wanted.push(name.clone());
        }
    }
    Ok(wanted)
}

/// Ask every wanted provider in parallel; each task resolves its own key and client.
async fn gather(cfg: &Config, wanted: &[String], refresh: bool) -> Vec<ProviderReport> {
    let mut set = JoinSet::new();
    for (index, name) in wanted.iter().enumerate() {
        let cfg = cfg.clone();
        let name = name.clone();
        set.spawn(async move { (index, gather_one(&cfg, &name, refresh).await) });
    }
    let mut slots: Vec<Option<ProviderReport>> = vec![None; wanted.len()];
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((index, report)) => slots[index] = Some(report),
            Err(error) => {
                // A panicked task lost its provider name; keep the slot empty and report below.
                if let Some(slot) = slots.iter_mut().find(|slot| slot.is_none()) {
                    *slot = Some(ProviderReport::error("provider", error.to_string()));
                }
            }
        }
    }
    wanted
        .iter()
        .enumerate()
        .map(|(index, name)| {
            slots[index]
                .take()
                .unwrap_or_else(|| ProviderReport::error(name, "task ended without a result"))
        })
        .collect()
}

async fn gather_one(cfg: &Config, name: &str, refresh: bool) -> ProviderReport {
    let mut provider_cfg = match cfg.provider(name) {
        Ok(provider) => provider,
        Err(error) => return ProviderReport::error(name, error.to_string()),
    };
    if let Err(error) = keys::resolve(&mut provider_cfg) {
        return ProviderReport::error(name, error);
    }
    let client = match Client::new(provider_cfg, "models", cfg.cache_ttl.clone()) {
        Ok(client) => client,
        Err(error) => return ProviderReport::error(name, error.message),
    };
    let endpoint = client.catalogue_endpoint();
    let now = crate::provider::models::now_ms();
    let cached = crate::provider::models::load(&endpoint);
    if !refresh
        && let Some(cache) = &cached
        && cache.is_fresh(now)
    {
        return ProviderReport {
            provider: name.to_string(),
            ok: true,
            source: "cache".into(),
            error: None,
            models: cache.models.clone(),
        };
    }
    match tokio::time::timeout(FETCH_TIMEOUT, client.models()).await {
        Ok(Ok(models)) => {
            let mut cache = Cache::new(name, &client.base_url(), models.clone(), now);
            cache.endpoint = endpoint;
            let _ = crate::provider::models::store(&cache);
            ProviderReport {
                provider: name.to_string(),
                ok: true,
                source: "api".into(),
                error: None,
                models,
            }
        }
        fetched => {
            let reason = match fetched {
                Ok(Err(reason)) => reason,
                Err(_) => "timeout".to_string(),
                Ok(Ok(_)) => unreachable!("handled above"),
            };
            match cached {
                Some(cache) => ProviderReport {
                    provider: name.to_string(),
                    ok: true,
                    source: "stale".into(),
                    error: Some(reason),
                    models: cache.models,
                },
                None => ProviderReport::error(name, reason),
            }
        }
    }
}

/// Whether a model passes the id-text and capability filters.
pub fn keeps(model: &ModelInfo, filters: &[String], vision: bool, tools: bool) -> bool {
    if vision && model.vision != Some(true) {
        return false;
    }
    if tools && model.tools != Some(true) {
        return false;
    }
    let id = format!(
        "{} {}",
        model.id,
        model.display_name.as_deref().unwrap_or_default()
    )
    .to_lowercase();
    filters
        .iter()
        .all(|needle| id.contains(&needle.to_lowercase()))
}

/// One model line for the text table: id, then the facts the provider stated.
pub fn format_model(model: &ModelInfo) -> String {
    let mut tags = Vec::new();
    if let Some(context) = model.context {
        tags.push(format!("{context} ctx"));
    }
    if model.vision == Some(true) {
        tags.push("vision".into());
    }
    if model.tools == Some(true) {
        tags.push("tools".into());
    }
    if model.parallel_calls == Some(true) {
        tags.push("parallel".into());
    }
    if let Some(efforts) = &model.efforts
        && !efforts.is_empty()
    {
        tags.push(format!("effort {}", efforts.join("/")));
    }
    let name = model
        .display_name
        .as_ref()
        .filter(|name| !name.chars().any(char::is_control) && *name != &model.id)
        .map_or_else(|| model.id.clone(), |name| format!("{name} ({})", model.id));
    if tags.is_empty() {
        name
    } else {
        format!("{name}  {}", tags.join(" "))
    }
}

fn print_report(report: &ProviderReport) {
    if !report.ok {
        println!(
            "{}: no models ({})",
            report.provider,
            report.error.as_deref().unwrap_or("failed")
        );
        return;
    }
    println!(
        "{} ({} model{}, {})",
        report.provider,
        report.models.len(),
        if report.models.len() == 1 { "" } else { "s" },
        report.source
    );
    for model in &report.models {
        println!("  {}", format_model(model));
    }
    if let Some(error) = &report.error {
        println!("  ! showing the cached list: {error}");
    }
}

fn json_output(reports: &[ProviderReport], ok: bool) -> Value {
    let providers: Vec<Value> = reports
        .iter()
        .map(|report| {
            json!({
                "provider": report.provider,
                "ok": report.ok,
                "source": report.source,
                "error": report.error,
                "count": report.models.len(),
                "models": report.models,
            })
        })
        .collect();
    json!({
        "type": "models",
        "kelir_version": crate::VERSION,
        "ok": ok,
        "providers": providers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, context: u64, vision: Option<bool>, tools: Option<bool>) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            context: Some(context),
            vision,
            tools,
            ..ModelInfo::default()
        }
    }

    #[test]
    fn filters_match_id_text_case_insensitively_and_all_terms() {
        let claude = model(
            "anthropic/claude-sonnet-4.5",
            200_000,
            Some(true),
            Some(true),
        );
        let deepseek = model("deepseek/deepseek-v4.1-flash", 1_048_576, None, Some(true));
        assert!(keeps(&claude, &[], false, false));
        assert!(keeps(&claude, &["claude".into()], false, false));
        assert!(keeps(
            &claude,
            &["CLAUDE".into(), "sonnet".into()],
            false,
            false
        ));
        assert!(!keeps(
            &claude,
            &["claude".into(), "haiku".into()],
            false,
            false
        ));
        assert!(!keeps(&deepseek, &["claude".into()], false, false));
        assert!(keeps(&claude, &[], true, false));
        assert!(
            !keeps(&deepseek, &[], true, false),
            "vision absent is not a yes"
        );
        assert!(keeps(&deepseek, &[], false, true));
    }

    #[test]
    fn a_model_line_shows_the_facts_the_provider_stated() {
        let line = format_model(&model("test/model", 262_144, Some(true), Some(true)));
        assert_eq!(line, "test/model  262144 ctx vision tools");
        let bare = ModelInfo {
            id: "local/id".into(),
            ..ModelInfo::default()
        };
        assert_eq!(format_model(&bare), "local/id");
    }

    #[test]
    fn unknown_provider_is_a_usage_error() {
        let args = ModelsArgs {
            provider: vec!["nope".into()],
            ..ModelsArgs::default()
        };
        let message = wanted_providers(&args).unwrap_err();
        assert!(message.contains("unknown provider `nope`"), "{message}");
    }

    #[test]
    fn a_repeated_provider_is_listed_once_in_order() {
        let args = ModelsArgs {
            provider: vec!["local".into(), "openrouter".into(), "local".into()],
            ..ModelsArgs::default()
        };
        assert_eq!(
            wanted_providers(&args).unwrap(),
            vec!["local".to_string(), "openrouter".to_string()]
        );
    }

    #[test]
    fn json_output_lists_provider_reports_and_counts() {
        let value = json_output(
            &[ProviderReport {
                provider: "openrouter".into(),
                ok: true,
                source: "cache".into(),
                error: None,
                models: vec![model("x/y", 1000, None, Some(true))],
            }],
            true,
        );
        assert_eq!(value["type"], "models");
        assert_eq!(value["ok"], true);
        assert_eq!(value["providers"][0]["count"], 1);
        assert_eq!(value["providers"][0]["models"][0]["id"], "x/y");
    }
}

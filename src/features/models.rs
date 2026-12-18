//! The models/window feature: provider metadata, the context window and model swaps.
//! All model state lives here; the core never names a field of it.

use tokio::sync::oneshot;

use crate::core::boundary::{Cx, Feature};
use crate::provider::Client;
use crate::tui::note_event;

/// The provider's model list and how this process came by it.
pub struct ModelList {
    pub cache: Option<crate::provider::models::Cache>,
    pub fetched: bool,
    pub why: Option<String>,
}

impl ModelList {
    pub fn from_cache(cache: Option<crate::provider::models::Cache>) -> Self {
        Self {
            cache,
            fetched: false,
            why: None,
        }
    }

    fn with_why(mut self, why: Option<String>) -> Self {
        self.why = why;
        self
    }
}

/// A `GET /models` running beside the session, never on its critical path.
pub struct Fetch {
    rx: Option<oneshot::Receiver<ModelList>>,
}

impl Fetch {
    pub fn none() -> Self {
        Self { rx: None }
    }

    pub fn pending(rx: oneshot::Receiver<ModelList>) -> Self {
        Self { rx: Some(rx) }
    }

    pub fn is_running(&self) -> bool {
        self.rx.is_some()
    }

    /// The answer, if the fetch has already finished. Never waits: a fetch that
    /// is still running costs this call nothing at all.
    pub fn take_ready(&mut self) -> Option<ModelList> {
        let rx = self.rx.as_mut()?;
        match rx.try_recv() {
            Ok(list) => {
                self.rx = None;
                Some(list)
            }
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(oneshot::error::TryRecvError::Closed) => {
                // The task ended without sending (it panicked): nothing to
                // apply, and the cache on disk is what the session keeps using.
                self.rx = None;
                Some(ModelList::from_cache(None))
            }
        }
    }

    /// Wait at most `budget` for the answer. Running out of budget leaves the
    /// fetch running for the next boundary.
    pub async fn wait(&mut self, budget: std::time::Duration) -> Option<ModelList> {
        let rx = self.rx.as_mut()?;
        match tokio::time::timeout(budget, rx).await {
            Ok(Ok(list)) => {
                self.rx = None;
                Some(list)
            }
            Ok(Err(_)) => {
                self.rx = None;
                Some(ModelList::from_cache(None))
            }
            // Not ready: keep the receiver, and the fetch keeps running.
            Err(_) => None,
        }
    }
}

/// Spawn the fetch, unless the cache on disk already answers.
pub fn start_fetch(client: &Client, provider: &str, endpoint: &str) -> Fetch {
    let now = crate::provider::models::now_ms();
    let cached = crate::provider::models::load(endpoint);
    if let Some(cache) = &cached
        && (cache.is_fresh(now) || cache.in_backoff(now))
    {
        return Fetch::none();
    }
    let client = client.clone();
    let provider = provider.to_string();
    let endpoint = endpoint.to_string();
    let (tx, rx) = oneshot::channel();
    // The task holds only the sender, so dropping the session (or the grace)
    // never cancels it mid-write; a receiver that is gone just loses the send.
    tokio::spawn(async move {
        let list = fetch_models(&client, &provider, &endpoint, cached).await;
        let _ = tx.send(list);
    });
    Fetch::pending(rx)
}

/// One fetch of `GET /models`, its result written beside the session state.
async fn fetch_models(
    client: &Client,
    provider: &str,
    endpoint: &str,
    cached: Option<crate::provider::models::Cache>,
) -> ModelList {
    let now = crate::provider::models::now_ms();
    let base_url = client.base_url();
    match tokio::time::timeout(crate::provider::models::FETCH_TIMEOUT, client.models()).await {
        Ok(Ok(models)) => {
            let mut cache = crate::provider::models::Cache::new(provider, &base_url, models, now);
            cache.endpoint = endpoint.to_string();
            let _ = crate::provider::models::store(&cache);
            ModelList {
                cache: Some(cache),
                fetched: true,
                why: None,
            }
        }
        Ok(Err(reason)) => {
            let mut cache = cached.unwrap_or_else(|| {
                crate::provider::models::Cache::new(provider, &base_url, Vec::new(), 0)
            });
            cache.endpoint = endpoint.to_string();
            cache.failed_at_ms = Some(now);
            cache.error = Some(reason.clone());
            let _ = crate::provider::models::store(&cache);
            ModelList {
                cache: Some(cache),
                fetched: false,
                why: Some(reason),
            }
        }
        // Slow, not wrong: the cached list keeps its age and the next start
        // asks again. Nothing is remembered as a failure.
        Err(_) => ModelList::from_cache(cached).with_why(Some("timeout".to_string())),
    }
}

/// What a start uses before the fetch lands: the cached list (stale numbers
/// beat the default) and the reason `state` gives for it.
fn cached_list(endpoint: &str) -> ModelList {
    let flushed = crate::provider::models::load(endpoint);
    let why = flushed
        .as_ref()
        .and_then(|cache| cache.error.clone())
        .or_else(|| flushed.is_none().then(|| "fetching".to_string()));
    ModelList::from_cache(flushed).with_why(why)
}

/// The list to start with, and the fetch still running for the rest.
pub async fn begin_models(client: &Client, provider: &str, _base_url: &str) -> (ModelList, Fetch) {
    let endpoint = client.catalogue_endpoint();
    let mut fetch = start_fetch(client, provider, &endpoint);
    if !fetch.is_running() {
        // Fresh (or a failure still inside its backoff): read from disk.
        let list = ModelList::from_cache(crate::provider::models::load(&endpoint));
        let why = list.cache.as_ref().and_then(|cache| cache.error.clone());
        return (list.with_why(why), fetch);
    }
    let early = cached_list(&endpoint);
    match fetch.wait(crate::provider::models::START_GRACE).await {
        Some(list) => (list, fetch),
        // Not a failure, a slow endpoint: use what is cached and let the fetch
        // finish beside the session.
        None => (early, fetch),
    }
}

/// Everything this feature owns: the cache, the in-flight fetch, the window and why it is what it is.
pub struct Models {
    pub window: u64,
    pub window_source: &'static str,
    pub window_note: Option<String>,
    pub window_model: Option<String>,
    pub models: Option<crate::provider::models::Cache>,
    pub fetch: Option<Fetch>,
}

impl Models {
    pub fn new(
        window: u64,
        window_source: &'static str,
        window_note: Option<String>,
        models: Option<crate::provider::models::Cache>,
        fetch: Option<Fetch>,
        model: &str,
    ) -> Self {
        Self {
            window,
            window_source,
            window_note,
            // Seeded from the startup answer, so a later `/model` swap announces a changed window.
            window_model: Some(model.to_string()),
            models,
            fetch,
        }
    }

    /// The list this session holds: the startup answer, or the one a later
    /// fetch or swap applied.
    pub fn list(&self) -> Option<&crate::provider::models::Cache> {
        self.models.as_ref()
    }

    /// The banner's one line about the window, when the window is *not* the provider's.
    pub fn banner_line(&self) -> Option<String> {
        if self.window_source == "api" || self.window_source == "config" {
            return None;
        }
        // "fetching" is not a degradation, it is "the answer is not in yet": `apply_list` says the
        // real reason when it lands, so the banner does not name a window it is about to correct.
        if self.window_note.as_deref() == Some("the model list: fetching") {
            return None;
        }
        match &self.window_note {
            Some(note) => Some(format!(
                "window {} tokens ({}) · {note}",
                self.window, self.window_source
            )),
            // A stale cache or a configured number needs no apology; a fallback to
            // the default with nothing to say about why does.
            None if self.window_source == "default" => Some(format!(
                "window {} tokens (default) · the model list did not answer",
                self.window
            )),
            None => None,
        }
    }

    /// Take the metadata fetch's answer if it has landed, and apply it: the list a `model` swap
    /// or a later step will read, and the window if the configuration does not override it.
    pub async fn apply_models(&mut self, cx: &mut Cx<'_>) {
        let ready = match self.fetch.as_mut() {
            Some(fetch) => fetch.take_ready(),
            None => None,
        };
        if let Some(list) = ready {
            self.apply_list(list, cx);
        }
    }

    /// Apply one answer from the metadata fetch: the list every later step and a `model` swap
    /// read, and the window when the configuration does not override it.
    pub fn apply_list(&mut self, list: ModelList, cx: &mut Cx<'_>) {
        if let Some(cache) = list.cache {
            self.models = Some(cache);
        }
        self.emit_catalogue(cx);
        let over = cx.cfg.override_window(cx.model);
        let (window, source) =
            crate::provider::models::resolve(over, self.models.as_ref(), list.fetched, cx.model);
        // The startup answer is silent: the banner no longer carries the window. Two cases
        // are not silent, and both are one dim line:
        let note = window_note(over, list.why.as_deref(), source);
        let previous = self.window_model.replace(cx.model.clone());
        let swapped = previous.is_some_and(|model| model != *cx.model);
        let moved = swapped && (window != self.window || source != self.window_source);
        // A start whose fetch had not landed says the fallback here instead: the banner could only say
        // "fetching" (the answer did not exist yet), and the reason is what a person needs (F-window).
        let fell_back = source == "default"
            && note.is_some()
            && (note != self.window_note || source != self.window_source);
        if moved || fell_back {
            let mut line = format!("» window {window} tokens ({source})");
            if let Some(note) = &note
                && fell_back
            {
                line.push_str(" · ");
                line.push_str(note);
            }
            cx.emit(crate::tui::View::Log(note_event(&line)));
        }
        self.window = window;
        self.window_source = source;
        self.window_note = note;
    }

    /// `model` swaps the provider/model for the rest of the session.
    ///
    /// A target is `provider/model` (both move) or a bare id. A bare id names a *model*, not a
    /// provider: it stays where it is when the current provider's list names it (typed short, the
    /// list's own id wins), and moves when that list knows the id is not its own and another
    /// configured provider does. Either way a list that cannot answer is never guessed at: the
    /// id goes to the provider it was typed on, and one dim line says what the lists do know.
    pub fn swap_model(&mut self, target: &str, cx: &mut Cx<'_>) -> Result<(), String> {
        let Resolved {
            provider,
            model,
            note,
        } = self.resolve_target(target, cx);
        let provider_cfg = if provider == *cx.provider_name {
            // The same provider: the key already in memory is the live one.
            cx.active_provider.clone()
        } else {
            // A swap to another provider needs *that* provider's key, resolved the same way the start
            // resolved this one.
            let mut provider_cfg = cx
                .cfg
                .provider(&provider)
                .map_err(|error| error.to_string())?;
            crate::provider::keys::resolve(&mut provider_cfg)?;
            provider_cfg
        };
        let client = if provider == *cx.provider_name
            && provider_cfg.kind == crate::config::ProviderKind::ChatGpt
        {
            // A model change must not silently rebind an open plan session to
            // another account after a separate login.
            cx.client.clone()
        } else {
            Client::new(provider_cfg.clone(), cx.id, cx.cfg.cache_ttl.clone())
                .map_err(|error| error.message)?
        };
        *cx.provider_name = provider.clone();
        *cx.model = model.clone();
        *cx.client = client;
        *cx.active_provider = provider_cfg;
        // The governor belongs to the provider a request goes to, and so does everything a 400
        // taught this session about the old one's fields: a body field one provider refuses is
        // not a fact about the next.
        *cx.governor = governor_for(cx.active_provider);
        if let Some(note) = note {
            cx.emit(crate::tui::View::Log(note_event(note)));
        }
        // Another model, possibly another provider: resolve from that endpoint's cache (never the network mid-
        // turn) and start a fetch beside the session when it is stale.
        let endpoint = cx.client.catalogue_endpoint();
        self.models = crate::provider::models::load(&endpoint);
        self.fetch = Some(start_fetch(cx.client, &provider, &endpoint));
        let over = cx.cfg.override_window(&model);
        let (window, source) =
            crate::provider::models::resolve(over, self.models.as_ref(), false, &model);
        // A swap is the one moment a person must be told the window changed.
        if window != self.window || source != self.window_source {
            cx.emit(crate::tui::View::Log(note_event(format!(
                "» window {window} tokens ({source})"
            ))));
        }
        self.window = window;
        self.window_source = source;
        let why = self.models.as_ref().and_then(|cache| cache.error.clone());
        self.window_note = window_note(over, why.as_deref(), source);
        // The swap is already announced; a fetch that lands afterwards is the same model, and the
        // window line must not be said twice.
        self.window_model = Some(model);
        self.emit_catalogue(cx);
        Ok(())
    }

    /// What a `model` target means on this session, and the one line saying so when the target
    /// was not literal. The lists read here are the cached ones: a swap never waits on the network.
    fn resolve_target(&self, target: &str, cx: &Cx<'_>) -> Resolved {
        let lists: Vec<(String, Vec<crate::tui::complete::ModelRow>)> = cx
            .cfg
            .providers
            .keys()
            .filter_map(|name| {
                crate::core::session::util::provider_list(cx.cfg, self.models.as_ref(), name)
                    .map(|rows| (name.clone(), rows))
            })
            .collect();
        resolve_target_from(target, cx.provider_name, &cx.cfg.providers, &lists)
    }

    /// Hand the popup every model of every configured provider, from the
    /// lists cached on disk. A fetch landing (here, or a swap's own) changes
    /// what `/model` can complete to, so the rows are sent whenever the list
    /// moves; the TUI replaces only the model rows of its catalogue.
    pub fn emit_catalogue(&self, cx: &Cx<'_>) {
        cx.emit(crate::tui::View::Live(crate::tui::Live::Models(
            crate::core::session::util::model_catalogue(cx.cfg, self.models.as_ref()),
        )));
    }
}

/// Why this start has the window it has, or `None` when the answer needs no explanation.
pub fn window_note(over: Option<u64>, why: Option<&str>, source: &str) -> Option<String> {
    let why = why?;
    if over.filter(|window| *window > 0).is_some() || source == "api" || source == "cache" {
        return None;
    }
    Some(format!("the model list: {why}"))
}

impl Feature for Models {
    async fn before_step(&mut self, cx: &mut Cx<'_>) {
        self.apply_models(cx).await;
    }

    fn status(&self, out: &mut serde_json::Map<String, serde_json::Value>) {
        out.insert("window".into(), serde_json::json!(self.window));
        out.insert(
            "window_source".into(),
            serde_json::json!(self.window_source),
        );
        out.insert("window_note".into(), serde_json::json!(self.window_note));
        out.insert(
            "models_fetching".into(),
            serde_json::json!(self.fetch.as_ref().is_some_and(Fetch::is_running)),
        );
    }
}

/// Split `provider/model` when the prefix names a configured provider.
fn split_model_target<'a>(
    target: &'a str,
    providers: &'a std::collections::BTreeMap<String, crate::config::ProviderConfig>,
) -> (Option<&'a str>, &'a str) {
    match target.split_once('/') {
        Some((prefix, rest)) if providers.contains_key(prefix) && !rest.is_empty() => {
            (Some(prefix), rest)
        }
        _ => (None, target),
    }
}

/// What one `model` target resolved to, and the line a person needs when it was not literal.
struct Resolved {
    provider: String,
    model: String,
    note: Option<String>,
}

/// The decision a bare `model` target makes, with its inputs passed in: the configured provider
/// table and the lists they have cached (the current provider's included, when its list has
/// answered). `provider/model` stays literal. A bare id names a *model*, not a provider: it stays
/// where it is when the current provider's list names it, moves to the provider that names it when
/// that list does not, and is never guessed at when the current list has not answered.
fn resolve_target_from(
    target: &str,
    current: &str,
    providers: &std::collections::BTreeMap<String, crate::config::ProviderConfig>,
    lists: &[(String, Vec<crate::tui::complete::ModelRow>)],
) -> Resolved {
    let (named, id) = split_model_target(target, providers);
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

/// The row a typed id names: the exact id, then case-insensitively, then the same last segment
/// (`stealth/tinsel-alpha` from `tinsel-alpha`), then a unique last-segment prefix
/// (`tinsel` for `tinsel-alpha`) — the way a person shortens an id. A prefix two rows share names
/// nothing: picking one would be a guess.
fn find_row<'a>(
    rows: &'a [crate::tui::complete::ModelRow],
    id: &str,
) -> Option<&'a crate::tui::complete::ModelRow> {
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

/// The opt-in governor for one provider config.
fn governor_for(
    provider: &crate::config::ProviderConfig,
) -> Option<crate::provider::governor::Governor> {
    provider.max_concurrent_requests.map(|slots| {
        crate::provider::governor::Governor::new(
            &crate::core::session::provider_base(provider),
            slots,
        )
    })
}

#[cfg(test)]
pub fn test_split_model_target<'a>(
    target: &'a str,
    providers: &'a std::collections::BTreeMap<String, crate::config::ProviderConfig>,
) -> (Option<&'a str>, &'a str) {
    split_model_target(target, providers)
}

#[cfg(test)]
mod tests {
    use super::{find_row, resolve_target_from};
    use crate::tui::complete::ModelRow;
    use std::collections::BTreeMap;

    fn row(id: &str) -> ModelRow {
        ModelRow {
            provider: "openrouter".into(),
            id: id.into(),
            ..ModelRow::default()
        }
    }

    fn rows() -> Vec<ModelRow> {
        vec![
            row("stealth/tinsel-alpha"),
            row("stealth/tinsel-beta"),
            row("deepseek/deepseek-v4.1-flash"),
            row("go/model"),
        ]
    }

    /// The two providers kelir has, with the ids each one lists in this scenario: the Go
    /// subscription's own models and OpenRouter's, which is where a model off the plan lives.
    fn providers() -> BTreeMap<String, crate::config::ProviderConfig> {
        let mut table = BTreeMap::new();
        for name in ["openrouter", "opencode-go"] {
            table.insert(
                name.to_string(),
                crate::config::ProviderConfig {
                    kind: crate::config::ProviderKind::OpenRouter,
                    base_url: format!("https://{name}.invalid/v1"),
                    key_env: None,
                    key: Some("test".into()),
                    key_cmd: None,
                    refresh_cmd: None,
                    key_origin: None,
                    key_expires_at_ms: None,
                    extra_headers: Default::default(),
                    reasoning_field: None,
                    reasoning_effort: None,
                    reasoning_effort_explicit: false,
                    send_reasoning: false,
                    session_header: None,
                    max_concurrent_requests: None,
                },
            );
        }
        table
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
        let resolved = resolve_target_from("tinsel-alpha", "opencode-go", &providers(), &lists);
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
        let resolved = resolve_target_from("glm-5", "opencode-go", &providers(), &lists);
        assert_eq!(resolved.provider, "opencode-go");
        assert_eq!(resolved.model, "glm-5");
        assert!(resolved.note.is_none(), "nothing to explain");
        // Typed short, the list's own spelling wins and the line says so.
        let resolved =
            resolve_target_from("deepseek-v4.1-flash", "opencode-go", &providers(), &lists);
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
        let resolved = resolve_target_from("model", "opencode-go", &providers(), &lists);
        assert_eq!(resolved.provider, "opencode-go");
        assert_eq!(resolved.model, "vendor/model");
    }

    #[test]
    fn an_explicit_provider_prefix_moves_as_typed_with_no_note() {
        let lists = vec![
            with("openrouter", &["stealth/tinsel-alpha"]),
            with("opencode-go", &["glm-5"]),
        ];
        let resolved = resolve_target_from(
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
        let resolved = resolve_target_from("brand-new", "opencode-go", &providers(), &lists);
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
        let resolved = resolve_target_from("tinsel-alpha", "opencode-go", &providers(), &lists);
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
        let resolved = resolve_target_from("anything", "openrouter", &providers(), &[]);
        assert_eq!(resolved.provider, "openrouter");
        assert_eq!(resolved.model, "anything");
        assert!(resolved.note.is_none());
    }
}

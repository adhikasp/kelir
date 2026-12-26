//! The built-in `timebox` gate: a turn a person put a clock on does not end
//! before the clock runs out.
//!
//! The clock is derived from the log at every `turn_end`, never stored: the turn's
//! human messages are re-read and the budget runs from the message that set it. A
//! steering message therefore cannot lose a window — "the charger is with the other
//! side" keeps the clock the earlier message started — unless it states a budget of
//! its own, which restarts the clock from that message. That question, and whether
//! stopping now is reasonable at all, is a decision-model call
//! (`perplexity/pplx-decider-flash-v1.3:free` by default: ~0.4 s, $0); the text
//! parser is the fallback when the call cannot be made, and `duration` the last
//! resort.

use std::path::Path;
use std::time::Duration;

use super::super::{BuiltinGate, GateAnswer, GateCtx, GateDef, GateInput};
use super::hint::same_origin;
use crate::features::gates::Event;
use crate::log::event::{EventBody, LogEvent};

/// What the model is sent when it stops early. Placeholders: `{elapsed}`,
/// `{target}`, `{left}`.
pub const DEFAULT_STEERING: &str = "You stopped after {elapsed} of a {target} timebox. That is \
     not the answer yet. Next: {move} You have {left} left.";

/// How many times one turn may be sent back before the gate gives up when the
/// config says nothing. Each block is the model trying to stop, so this is room
/// to keep digging; more than it means the gate is wrong, and the budget stops a
/// model that would otherwise spin.
pub const MAX_DENIES: u32 = 10;

/// The words that make a duration in a prompt a budget rather than a fact: "you
/// have 30 minutes" is a clock, "explain the 5 minute rule" is not.
const CUES: &[&str] = &["you have", "you've got", "youve got", "timebox", "within"];

/// The largest `noul`/`choice` key a decisions request may use.
const MAX_KEY_CHARS: usize = 64;

/// The decision model that reads the clock: free on OpenRouter, ~0.4 s, and it
/// answered every phrasing probed on 2026-12-01 (money amounts, `10m`, Indonesian
/// `20 menit`, `the 5 minute rule`). Swappable per machine.
pub const DEFAULT_MODEL: &str = "perplexity/pplx-decider-flash-v1.3:free";

/// Where the Decisions API lives on a provider's base URL. A `base_url` that a
/// person already pointed at the endpoint is used as-is.
///
/// OpenRouter's chat base is `https://openrouter.ai/api/v1` and its decisions
/// endpoint is `https://openrouter.ai/api/alpha/decisions`: the `/v1` and the
/// `/api` it sits under both have to go, or the path becomes `/api/api/...`.
fn decisions_url(base: &str) -> String {
    let trimmed = base.trim_end_matches('/');
    if trimmed.ends_with("/decisions") {
        return trimmed.to_string();
    }
    let root = trimmed
        .trim_end_matches("/chat/completions")
        .trim_end_matches("/v1")
        .trim_end_matches("/api")
        .trim_end_matches('/');
    format!("{root}/api/alpha/decisions")
}

/// The default move table: what a denial may tell the model to do next. Keys are
/// decisions-API criteria keys; the text is what the steering's `{move}` becomes.
pub fn default_moves() -> Vec<(String, String)> {
    [
        (
            "source",
            "Read the source of the thing you are describing, rather than a summary or the docs about it.",
        ),
        (
            "check",
            "Re-run the check this answer depends on most, from scratch.",
        ),
        (
            "angle",
            "Search a different angle, phrase or synonym the first pass did not try.",
        ),
        (
            "live",
            "Fetch live data (an API, a page, a command's output) instead of reasoning from memory.",
        ),
        (
            "undone",
            "Cover the part of the question this answer did not touch at all.",
        ),
        (
            "numbers",
            "Compute the numbers explicitly, showing the arithmetic, instead of reasoning about them.",
        ),
    ]
    .into_iter()
    .map(|(key, text)| (key.to_string(), text.to_string()))
    .collect()
}

/// A `moves` table from the config: keys must be decisions-API-safe, values text.
fn table_of(value: &toml::Value) -> Result<Vec<(String, String)>, String> {
    let table = value.as_table().ok_or("must be a table of key = text")?;
    if table.is_empty() {
        return Err("must not be empty".into());
    }
    let mut out = Vec::new();
    for (key, text) in table {
        if key.is_empty()
            || key.len() > MAX_KEY_CHARS
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(format!(
                "key `{key}` is 1-{MAX_KEY_CHARS} letters, digits, `_` or `-`"
            ));
        }
        let text = text
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| format!("`{key}` must be a non-empty string"))?;
        out.push((key.clone(), text.to_string()));
    }
    out.sort();
    Ok(out)
}

/// The most characters of one human message a decision call is shown.
pub const MAX_MESSAGE: usize = 2000;
/// The most human messages of one turn a decision call is shown; the newest win.
pub const MAX_MESSAGES: usize = 8;
/// The share of the window that must have run before an honest early stop is taken.
pub const EARLY_STOP_SHARE: f64 = 0.25;
/// The `noul` probability at which stopping counts as a reasonable end.
pub const STOP_WHEN_DONE: f64 = 0.85;

pub struct Timebox {
    duration: Option<Duration>,
    only_when_asked: bool,
    steering: String,
    max_denies: u32,
    /// Whether the budget comes from the text parser alone (`parser = "text"`).
    parser: bool,
    model: String,
    provider_name: String,
    endpoint: Option<String>,
    timeout: Duration,
    /// The `noul` bar for an honest early stop; `1.0` (or more) turns it off.
    stop_when_done: f64,
    /// The moves a denial may name: `key -> what to do next`.
    moves: Vec<(String, String)>,
    /// Built once; `None` inside means the call is off for this session.
    judge: Option<Option<std::sync::Arc<dyn Judge>>>,
}

/// What one decision call says about a turn's clock.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    /// The budget the person set, when they set one.
    pub budget: Option<Duration>,
    /// Which human message sets it: its seq in the log.
    pub source: Option<u64>,
    /// How reasonable stopping now is (0..=1), when the model answered.
    pub done: Option<f64>,
    /// The move a denial names, when the move table was offered.
    pub movement: Option<String>,
}

/// The turn's window: when the budget was set, and how long it is.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    /// The `ts` of the message that set the budget.
    pub started: String,
    pub target: Duration,
}

impl Window {
    /// Wall time since the budget was set.
    pub fn elapsed(&self, now: time::OffsetDateTime) -> Duration {
        match parse_ts(&self.started) {
            Some(started) => (now - started).try_into().unwrap_or(Duration::ZERO),
            None => Duration::ZERO,
        }
    }
}

impl Timebox {
    pub fn new(def: &GateDef) -> Result<Timebox, String> {
        let duration = match def.options.get("duration") {
            None => None,
            Some(value) => Some(parse_value(value).map_err(|why| {
                format!(
                    "a built-in `timebox` needs `duration` as `90s`, `15m`, `2h`, `1h30m` or an \
                     integer of seconds ({why})"
                )
            })?),
        };
        let string = |key: &str| {
            def.options
                .get(key)
                .and_then(toml::Value::as_str)
                .map(str::to_string)
        };
        let only_when_asked = def
            .options
            .get("only_when_asked")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        let steering = string("steering").unwrap_or_else(|| DEFAULT_STEERING.to_string());
        let max_denies = def
            .options
            .get("max_denies")
            .and_then(toml::Value::as_integer)
            .map_or(MAX_DENIES, |n| n.clamp(1, 500) as u32);
        let parser = string("parser").as_deref() == Some("text");
        let model = string("model").unwrap_or_else(|| DEFAULT_MODEL.to_string());
        if !parser && model.trim().is_empty() {
            return Err("a built-in `timebox` needs a `model` (or `parser = \"text\"`)".into());
        }
        let timeout = def
            .options
            .get("timeout_ms")
            .or_else(|| def.options.get("timeout"))
            .and_then(toml::Value::as_integer)
            .map(|ms| Duration::from_millis(ms.max(1) as u64))
            .unwrap_or(Duration::from_secs(4));
        let stop_when_done = def
            .options
            .get("stop_when_done")
            .and_then(toml::Value::as_float)
            .unwrap_or(STOP_WHEN_DONE);
        let moves = match def.options.get("moves") {
            None => default_moves(),
            Some(value) => table_of(value).map_err(|why| format!("`moves` {why}"))?,
        };
        Ok(Timebox {
            duration,
            only_when_asked,
            steering,
            max_denies,
            parser,
            model,
            provider_name: string("provider").unwrap_or_else(|| "openrouter".to_string()),
            endpoint: string("endpoint"),
            timeout,
            stop_when_done,
            moves,
            judge: None,
        })
    }

    /// Whether the steering or the move table can use what a decision call says.
    fn wants_a_move(&self) -> bool {
        self.steering.contains("{move}") && !self.moves.is_empty()
    }
}

impl BuiltinGate for Timebox {
    fn events(&self) -> &[Event] {
        &[Event::TurnEnd]
    }

    fn run<'a>(
        &'a mut self,
        input: &'a GateInput,
        ctx: &'a GateCtx<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<GateAnswer, String>> + Send + 'a>>
    {
        // The clock is read from the log on every call, not carried in a struct or a
        // state file. The log is already the record of what a person said and when,
        // so a resume, a compaction, a crashed process or a second `turn_end` all
        // see the same window. A memo would be a second copy of that truth, and the
        // first thing it would get wrong is a session that was resumed mid-turn.
        Box::pin(async move {
            let messages = turn_messages(ctx.events, ctx.dir);
            if messages.is_empty() {
                // Nobody has said anything in this turn: there is no window.
                return Ok(GateAnswer::allow());
            }
            let reading = self.read(&messages, input, ctx).await.unwrap_or(Reading {
                budget: None,
                source: None,
                done: None,
                movement: None,
            });
            let usage = self
                .judge
                .as_ref()
                .and_then(Option::as_ref)
                .and_then(|judge| judge.take_usage());
            let mut answer = GateAnswer::allow();
            answer.usage = usage.clone();
            let window = self.window(&messages, &reading);
            let Some(window) = window else {
                return Ok(answer);
            };
            let elapsed = window.elapsed(time::OffsetDateTime::now_utc());
            if elapsed >= window.target {
                answer.reason = format!(
                    "window closed ({} of {})",
                    human(elapsed),
                    human(window.target)
                );
                return Ok(answer);
            }
            // An honest ending lands before the clock does: enough of the window has
            // run, and the model itself judged that nothing is left owed.
            let share = elapsed.as_secs_f64() / window.target.as_secs_f64().max(1.0);
            if let Some(done) = reading.done
                && done >= self.stop_when_done
                && share >= EARLY_STOP_SHARE
            {
                answer.reason = format!(
                    "ended honestly at {} of {} (done {done:.2})",
                    human(elapsed),
                    human(window.target)
                );
                return Ok(answer);
            }
            let movement = reading
                .movement
                .as_deref()
                .and_then(|key| self.moves.iter().find(|(name, _)| name == key))
                .map(|(_, text)| text.clone());
            let text = fill(&self.steering, elapsed, window.target, movement.as_deref());
            let mut deny = GateAnswer::deny(text);
            deny.max_denies = self.max_denies;
            deny.usage = usage;
            Ok(deny)
        })
    }
}

impl Timebox {
    /// The window this turn gets: from the decision model, else the parser, else
    /// the configured `duration` (which `only_when_asked` disables).
    fn window(&self, messages: &[Message], reading: &Reading) -> Option<Window> {
        let source = reading.source;
        let from_model = reading.budget.map(|budget| (budget, source));
        let from_text = || {
            messages.iter().rev().find_map(|message| {
                budget_in_prompt(&message.text).map(|budget| (budget, Some(message.seq)))
            })
        };
        // `only_when_asked` turns the configured `duration` off: a window exists
        // only because a person asked for one, never as a timer nobody set.
        let fallback = if self.only_when_asked {
            None
        } else {
            self.duration.map(|budget| (budget, None))
        };
        let chosen = from_model.or_else(from_text).or(fallback)?;
        let (target, seq) = chosen;
        // The clock runs from the message that set the budget; a configured
        // `duration` with no message to date it runs from the turn's first message.
        let started = seq
            .and_then(|seq| messages.iter().find(|message| message.seq == seq))
            .or_else(|| messages.first())
            .map(|message| message.ts.clone())?;
        Some(Window { started, target })
    }

    /// What the decision model says about this turn, or `None` when the call is off
    /// or failed (the caller falls back to the parser and the configured duration).
    async fn read(
        &mut self,
        messages: &[Message],
        input: &GateInput,
        ctx: &GateCtx<'_>,
    ) -> Option<Reading> {
        if self.parser {
            return None;
        }
        let judge = self.judge(ctx).await?;
        let asked = JudgeInput {
            messages: messages.to_vec(),
            final_text: input
                .as_value()
                .get("final_text")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            tools: turn_tools(ctx.events),
            moves: self.wants_a_move().then(|| self.moves.clone()),
        };
        match tokio::time::timeout(self.timeout, judge.read(&asked)).await {
            Ok(Ok(mut reading)) => {
                // The call answers with an index among the messages it was shown;
                // the window needs the message's own seq.
                reading.source = reading.source.and_then(|index| {
                    messages
                        .get(index.saturating_sub(1) as usize)
                        .map(|message| message.seq)
                });
                Some(reading)
            }
            Ok(Err(why)) => {
                (ctx.note)(&format!("timebox: reading the clock from text ({why})"));
                None
            }
            Err(_) => {
                (ctx.note)(&format!(
                    "timebox: reading the clock from text (the decision call took over {} ms)",
                    self.timeout.as_millis()
                ));
                None
            }
        }
    }

    /// The judge, built once per session. `None` inside means this session runs on
    /// the parser: a missing key is a note, not an error that fails the gate open
    /// silently mid-turn.
    async fn judge(&mut self, ctx: &GateCtx<'_>) -> Option<std::sync::Arc<dyn Judge>> {
        if let Some(judge) = &self.judge {
            return judge.clone();
        }
        let built = self.build_judge(ctx).await;
        if let Err(why) = &built {
            (ctx.note)(&format!("timebox: reading the clock from text ({why})"));
        }
        let judge = built.ok();
        self.judge = Some(judge.clone());
        judge
    }

    async fn build_judge(&self, ctx: &GateCtx<'_>) -> Result<std::sync::Arc<dyn Judge>, String> {
        let mut provider = crate::provider::settings::lookup(ctx.providers, &self.provider_name)
            .ok_or_else(|| format!("unknown provider `{}`", self.provider_name))?;
        if self.provider_name == ctx.provider_name {
            provider.key = ctx.provider.key.clone();
        } else {
            let named = self.provider_name.clone();
            let resolved = tokio::task::spawn_blocking(move || {
                let mut provider = provider;
                let outcome = crate::provider::keys::resolve(&mut provider);
                (provider, outcome, named)
            })
            .await
            .map_err(|_| "the key lookup failed".to_string())?;
            provider = resolved.0;
            if let Err(why) = resolved.1
                && self.endpoint.is_none()
            {
                return Err(format!("provider `{}` has no key ({why})", resolved.2));
            }
        }
        if provider.kind == crate::provider::settings::ProviderKind::ChatGpt {
            return Err("this gate needs its own Chat Completions/API-key provider; ChatGPT plan OAuth is only used by the session".into());
        }
        let base = self
            .endpoint
            .clone()
            .unwrap_or_else(|| provider.base_url.clone());
        if self.endpoint.is_some() && !same_origin(&base, &provider.base_url) {
            // A key issued for one origin is never sent to another.
            provider.key = None;
        }
        if provider.key.is_none() && self.endpoint.is_none() {
            return Err(format!("provider `{}` has no key", self.provider_name));
        }
        let url = decisions_url(&base);
        Ok(std::sync::Arc::new(ProviderJudge::new(
            ctx.client,
            &provider,
            &self.model,
            url,
        )))
    }
}

/// One human message of the current turn: what was said, when, and its seq.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub seq: u64,
    pub ts: String,
    pub text: String,
}

/// The current turn's human messages, oldest first.
///
/// "The current turn" is everything after the last `turn_ended`: a log is one
/// append-only file, and an earlier turn's prompt must not move today's clock. A
/// turn that has never ended yet (the one running now) is measured from the start
/// of the log, so a resumed session reads the same messages the first run wrote.
/// Only the newest [`MAX_MESSAGES`] are returned; each is cut to [`MAX_MESSAGE`].
pub fn turn_messages(events: &[LogEvent], dir: &Path) -> Vec<Message> {
    let after = events
        .iter()
        .rposition(|event| matches!(event.body, EventBody::TurnEnded { .. }))
        .map_or(0, |index| index + 1);
    let mut out: Vec<Message> = events[after..]
        .iter()
        .filter_map(|event| match &event.body {
            EventBody::User { text, from, .. } if crate::log::event::human_typed(from) => {
                Some(Message {
                    seq: event.seq,
                    ts: event.ts.clone(),
                    text: crate::util::truncate_chars(
                        &text.resolve_text(dir).unwrap_or_default(),
                        MAX_MESSAGE,
                    ),
                })
            }
            _ => None,
        })
        .collect();
    if out.len() > MAX_MESSAGES {
        out.drain(..out.len() - MAX_MESSAGES);
    }
    out
}

/// What the turn has already run: the tools it called, in order, once each.
///
/// "Read the source rather than a summary" is advice a denial should not give to a
/// turn that has read the source, so the moves offered to the decision model are
/// worded from what has actually happened.
pub fn turn_tools(events: &[LogEvent]) -> Vec<String> {
    let after = events
        .iter()
        .rposition(|event| matches!(event.body, EventBody::TurnEnded { .. }))
        .map_or(0, |index| index + 1);
    let mut out: Vec<String> = Vec::new();
    for event in &events[after..] {
        if let EventBody::CallStarted(start) = &event.body {
            let name = start.info.name.clone();
            if !name.is_empty() && !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// The steering text with its placeholders filled: `{elapsed}`, `{target}`, `{left}`,
/// `{move}`. Whitespace is collapsed at the end, so an unfilled `{move}` leaves no
/// gap in the sentence the model reads.
///
/// The braces are not a format string: they are the names a person writes in
/// `steering`, so clippy's format-argument lint does not apply.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "the braces are documented placeholder names, not a format string"
)]
fn fill(steering: &str, elapsed: Duration, target: Duration, movement: Option<&str>) -> String {
    let left = target.saturating_sub(elapsed);
    let mut text = String::with_capacity(steering.len() + 24);
    let mut rest = steering;
    while let Some(at) = rest.find('{') {
        text.push_str(&rest[..at]);
        let tail = &rest[at..];
        let (word, skip) = if tail.starts_with("{elapsed}") {
            (human(elapsed), "{elapsed}")
        } else if tail.starts_with("{target}") {
            (human(target), "{target}")
        } else if tail.starts_with("{left}") {
            (human(left), "{left}")
        } else if tail.starts_with("{move}") {
            (movement.unwrap_or_default().to_string(), "{move}")
        } else {
            text.push('{');
            rest = &tail[1..];
            continue;
        };
        text.push_str(&word);
        rest = &tail[skip.len()..];
    }
    text.push_str(rest);
    // An unfilled `{move}` (the call offered none, or answered with a key the
    // table does not hold) must not leave a gap or a double space in the line the
    // model reads.
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_ts(text: &str) -> Option<time::OffsetDateTime> {
    time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339).ok()
}

/// A duration as a person writes it.
fn human(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs >= 3600 && secs.is_multiple_of(3600) {
        return format!("{}h", secs / 3600);
    }
    if secs >= 60 {
        return format!("{}m", secs.div_ceil(60));
    }
    format!("{secs}s")
}

/// The budget a prompt states, as a person means it.
///
/// A phrase counts when one of [`CUES`] comes before it (`you have 30 minutes`,
/// `timebox: 90s`), or when the prompt is nothing but durations (`1h30m`), so
/// "explain the 5 minute rule" is a topic and "truncate the first 1 minute 30s"
/// is task content. Several phrases add up; a bare number with no unit is not a
/// duration and is skipped.
///
/// The unit is read **before** the text is lowercased: `115M` is 115 million, not
/// 115 minutes, and a single upper-case letter is a money or size marker unless a
/// cue says otherwise. Lowercasing first made "115M, 200M and 340M" a 655-minute
/// timebox (2026-12-01).
pub fn budget_in_prompt(prompt: &str) -> Option<Duration> {
    // These keywords are English ASCII. Preserve the original byte offsets
    // from quantities even when Unicode case folding would resize a letter.
    let lower = String::from_utf8(
        prompt
            .bytes()
            .map(crate::util::bounds::fold_ascii)
            .collect(),
    )
    .ok()?;
    let spans = quantities(prompt);
    // A prompt that is nothing but durations ("1h30m") is a budget by itself:
    // there is no sentence for the number to be part of.
    let bare = only_durations(prompt, &spans);
    let mut total = 0u64;
    let mut found = false;
    for (at, end, number, unit) in spans {
        let short = unit.len() == 1;
        let upper = unit.chars().next().is_some_and(char::is_uppercase);
        // The ASCII-only fold keeps every start/end offset valid.
        let cued = lower
            .get(..at)
            .is_some_and(|head| CUES.iter().any(|cue| head.contains(cue)));
        // "the last 24h", "over the past 30m", "24h ago" report the past, not a budget.
        let retrospective = lower.get(..at).is_some_and(|head| {
            let head = head.trim_end();
            ["last", "past", "previous", "prev"].iter().any(|word| {
                head.ends_with(word)
                    && !head[..head.len() - word.len()]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_alphanumeric)
            })
        }) || lower
            .get(end..)
            .is_some_and(|tail| tail.trim_start().starts_with("ago"));
        if retrospective {
            continue;
        }
        // A duration is a clock only when a cue introduces it or the whole
        // prompt is durations; otherwise it is the task's subject ("truncate
        // the first 1 minute 30s", "the 5 minute rule"), not a limit on work.
        if !cued && !bare {
            continue;
        }
        // A single upper-case letter is a magnitude (`115M`, `2G`) unless a cue
        // says the phrase is a clock: "within 45M" is 45 minutes.
        if upper && short && !cued {
            continue;
        }
        let seconds = match unit.to_ascii_lowercase().as_str() {
            "seconds" | "second" | "secs" | "sec" | "s" => number,
            "minutes" | "minute" | "mins" | "min" | "m" => number.saturating_mul(60),
            "hours" | "hour" | "hrs" | "hr" | "h" => number.saturating_mul(3600),
            _ => continue,
        };
        total = total.saturating_add(seconds);
        found = true;
    }
    found
        .then(|| Duration::from_secs(total))
        .filter(|d| !d.is_zero())
}

/// Every `<number> <unit>` in `text`, as `(start, end, number, unit)` byte offsets and value.
fn quantities(text: &str) -> Vec<(usize, usize, u64, String)> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if !bytes[at].is_ascii_digit() {
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            at += 1;
        }
        let Ok(number) = text[start..at].parse::<u64>() else {
            continue;
        };
        let mut unit_at = at;
        while unit_at < bytes.len() && bytes[unit_at] == b' ' {
            unit_at += 1;
        }
        let unit_start = unit_at;
        while unit_at < bytes.len() && bytes[unit_at].is_ascii_alphabetic() {
            unit_at += 1;
        }
        found.push((
            start,
            unit_at,
            number,
            text[unit_start..unit_at].to_string(),
        ));
        at = if unit_at > at { unit_at } else { at + 1 };
    }
    found
}

/// Whether nothing but durations, spacing and punctuation is left once the
/// quantity spans are removed ("1h30m" yes, "truncate the first 30s" no).
fn only_durations(text: &str, spans: &[(usize, usize, u64, String)]) -> bool {
    let mut rest = String::new();
    let mut at = 0usize;
    for (start, end, _, _) in spans {
        if let Some(chunk) = text.get(at..*start) {
            rest.push_str(chunk);
        }
        at = *end;
    }
    if let Some(chunk) = text.get(at..) {
        rest.push_str(chunk);
    }
    !rest.chars().any(char::is_alphanumeric)
}

/// `duration` from the config: a string as a person writes it, or integer seconds.
fn parse_value(value: &toml::Value) -> Result<Duration, String> {
    match value {
        toml::Value::Integer(seconds) if *seconds > 0 => Ok(Duration::from_secs(*seconds as u64)),
        toml::Value::Integer(_) => Err("a duration is positive".into()),
        toml::Value::String(text) => {
            // A bare config value is a budget by definition: it needs no cue.
            let bare = format!("you have {text}");
            budget_in_prompt(&bare).ok_or_else(|| format!("`{text}` is not a duration"))
        }
        other => Err(format!(
            "{} is not a string or an integer",
            other.type_str()
        )),
    }
}

/// The judge lives in its own file: see `timebox/judge.rs`.
mod judge;

pub use judge::{BUCKETS, Judge, JudgeInput, ProviderJudge, Scripted, bucket_seconds};

#[cfg(test)]
mod tests {
    use super::*;

    // ------------------------------------------------------------ the parser

    #[test]
    fn a_budget_is_read_the_way_people_write_it() {
        let cases: [(&str, Option<u64>); 21] = [
            ("research this, you have 30 minutes", Some(1800)),
            ("do x, you have 30 min", Some(1800)),
            ("you've got 1h30m to dig", Some(5400)),
            ("you have 2 hours, no rush", Some(7200)),
            ("timebox: 90s", Some(90)),
            ("1h30m", Some(5400)),
            ("you have 5m", Some(300)),
            ("you have 20 menit", None),
            // A duration the prompt does not present as a budget.
            ("explain the 5 minute rule", None),
            ("read 30 files", None),
            ("no clock at all", None),
            ("you have 0 minutes", None),
            ("you have 1h and 1h", Some(7200)),
            // Retrospective phrases are what happened, not a budget.
            ("check the last 24h of sessions", None),
            ("what happened over the past 30m", None),
            ("summarize the previous 2 hours", None),
            ("look at the 24h ago window", None),
            // A duration that is the task's subject is not a clock on the work.
            (
                "Can you just do the first 1 minute 30s, feed the model that. Just truncate the rest",
                None,
            ),
            ("truncate the clip at 30s", None),
            ("show me the 90s intro", None),
            ("summarize the 10:00 to 20:00 part", None),
        ];
        for (prompt, want) in cases {
            assert_eq!(
                budget_in_prompt(prompt).map(|d| d.as_secs()),
                want,
                "{prompt:?}"
            );
        }
    }

    #[test]
    fn money_magnitudes_are_not_minutes() {
        // The bug this guard exists for: a probe turn that quoted "115M, 200M
        // and 340M" IDR became a 655-minute timebox, because the text was
        // lowercased before the unit was read. A single upper-case letter after
        // a number is a magnitude (millions, gigabytes), never a duration.
        assert_eq!(budget_in_prompt("115M, 200M and 340M"), None);
        assert_eq!(budget_in_prompt("1.5G of RAM, 8M rows"), None);
        assert_eq!(budget_in_prompt("it holds 2T"), None);
        // The short forms a person uses for a clock still read as one.
        assert_eq!(
            budget_in_prompt("you have 15m").map(|d| d.as_secs()),
            Some(900)
        );
        assert_eq!(
            budget_in_prompt("within 45M").map(|d| d.as_secs()),
            Some(2700)
        );
        // A word unit is unaffected by case.
        assert_eq!(
            budget_in_prompt("you have 10 Minutes").map(|d| d.as_secs()),
            Some(600)
        );
    }

    #[test]
    fn verus_hunt_budget_cues_survive_length_changing_case_conversion() {
        assert_eq!(
            budget_in_prompt("İİİİ, please finish within 5 minutes"),
            Some(Duration::from_secs(300)),
        );
    }

    #[test]
    fn a_non_ascii_prompt_does_not_slice_a_character() {
        // A multi-byte character before the budget is not part of the cue.
        assert_eq!(
            budget_in_prompt("— you have 30m"),
            Some(Duration::from_secs(1800))
        );
        assert_eq!(budget_in_prompt("é 115M"), None);
    }

    #[test]
    fn a_configured_duration_is_a_string_or_seconds() {
        let seconds = parse_value(&toml::Value::Integer(120)).unwrap();
        assert_eq!(seconds, Duration::from_secs(120));
        assert_eq!(
            parse_value(&toml::Value::Integer(0)).unwrap_err(),
            "a duration is positive"
        );
        for (text, want) in [("90s", 90), ("15m", 900), ("2h", 7200), ("1h30m", 5400)] {
            let value = toml::Value::String(text.into());
            let got = parse_value(&value).unwrap();
            assert_eq!(got, Duration::from_secs(want), "{text}");
        }
        let bad = toml::Value::String("soon".into());
        assert!(
            parse_value(&bad)
                .unwrap_err()
                .contains("`soon` is not a duration")
        );
    }

    // -------------------------------------------------------------- the config

    fn def(options: &[(&str, toml::Value)]) -> GateDef {
        GateDef {
            name: "box".into(),
            event: Event::TurnEnd,
            command: String::new(),
            builtin: Some("timebox".into()),
            options: options
                .iter()
                .map(|(key, value)| ((*key).to_string(), value.clone()))
                .collect(),
            tools: Vec::new(),
            env: Default::default(),
            origin: "config".into(),
        }
    }

    fn text(value: &str) -> toml::Value {
        toml::Value::String(value.into())
    }

    #[test]
    fn the_gate_defaults_to_the_free_decision_model() {
        let gate = Timebox::new(&def(&[])).expect("a gate");
        assert!(!gate.parser, "the decision call is the default reader");
        assert_eq!(
            gate.model, "perplexity/pplx-decider-flash-v1.3:free",
            "a paid model must be opted into, never defaulted to"
        );
        assert_eq!(gate.provider_name, "openrouter");
        assert_eq!(gate.stop_when_done, 0.85);
        assert!(gate.wants_a_move(), "the default steering names a move");
        assert!(!gate.moves.is_empty());
    }

    #[test]
    fn an_empty_model_needs_the_text_parser() {
        assert!(Timebox::new(&def(&[("model", text("  "))])).is_err());
        let gate = Timebox::new(&def(&[("model", text("  ")), ("parser", text("text"))]))
            .expect("the parser needs no model");
        assert!(gate.parser);
        assert!(!gate.wants_a_move() == !gate.steering.contains("{move}"));
    }

    #[test]
    fn a_config_reaches_the_endpoint_settings() {
        let gate = Timebox::new(&def(&[
            ("provider", text("other")),
            ("model", text("someone/decider")),
            ("endpoint", text("http://127.0.0.1:9/decisions")),
            ("timeout", toml::Value::Integer(250)),
            ("stop_when_done", toml::Value::Float(0.5)),
        ]))
        .expect("a gate");
        assert_eq!(gate.provider_name, "other");
        assert_eq!(gate.model, "someone/decider");
        assert_eq!(
            gate.endpoint.as_deref(),
            Some("http://127.0.0.1:9/decisions")
        );
        assert_eq!(gate.timeout, Duration::from_millis(250));
        assert_eq!(gate.stop_when_done, 0.5);
    }

    #[test]
    fn a_move_key_must_be_safe_for_the_decisions_api() {
        assert!(Timebox::new(&def(&[])).is_ok());
        for (why, table) in [
            ("empty", "moves = {}"),
            ("space", "moves = { 'read source' = 'go' }"),
            ("blank text", "moves = { source = ' ' }"),
            ("not text", "moves = { source = 1 }"),
        ] {
            let value: toml::Value = toml::from_str(table).expect("toml");
            let value = value.get("moves").expect("the table").clone();
            let result = Timebox::new(&def(&[("moves", value)]));
            assert!(result.is_err(), "{why} was accepted");
        }
        let parsed: toml::Value =
            toml::from_str("moves = { read_source = 'read it', re-check = 'again' }")
                .expect("toml");
        let value = parsed.get("moves").expect("the table").clone();
        let gate = Timebox::new(&def(&[("moves", value)])).expect("a gate");
        assert_eq!(gate.moves.len(), 2);
        // Sorted, so a log shows the same order every run.
        assert_eq!(gate.moves[0].0, "re-check");
    }

    // ----------------------------------------------------------- the endpoint

    #[test]
    fn the_decisions_endpoint_is_derived_from_a_chat_base() {
        assert_eq!(
            decisions_url("https://openrouter.ai/api/v1"),
            "https://openrouter.ai/api/alpha/decisions"
        );
        assert_eq!(
            decisions_url("https://openrouter.ai/api/v1/"),
            "https://openrouter.ai/api/alpha/decisions"
        );
        assert_eq!(
            decisions_url("https://openrouter.ai/api/v1/chat/completions"),
            "https://openrouter.ai/api/alpha/decisions"
        );
        assert_eq!(
            decisions_url("http://127.0.0.1:8080/v1"),
            "http://127.0.0.1:8080/api/alpha/decisions"
        );
        // An endpoint a person already wrote is used as it stands.
        assert_eq!(
            decisions_url("https://openrouter.ai/api/alpha/decisions"),
            "https://openrouter.ai/api/alpha/decisions"
        );
    }

    // ------------------------------------------------------------- the window

    fn user(text: &str, from: &str) -> EventBody {
        EventBody::User {
            text: crate::log::event::Payload::text(text),
            from: from.into(),
            delivery: "next".into(),
            attachments: Vec::new(),
        }
    }

    fn ended() -> EventBody {
        EventBody::TurnEnded {
            outcome: "done".into(),
            reason: None,
            final_text: crate::log::event::Payload::text(""),
        }
    }

    fn call(name: &str) -> EventBody {
        crate::log::event::call_start(
            format!("call-{name}"),
            "tool",
            crate::log::event::CallInfo {
                name: name.into(),
                ..crate::log::event::CallInfo::default()
            },
        )
    }

    fn log(entries: Vec<(String, EventBody)>) -> Vec<LogEvent> {
        entries
            .into_iter()
            .enumerate()
            .map(|(index, (ts, body))| LogEvent {
                seq: index as u64 + 1,
                ts,
                tok: None,
                ctx: None,
                body,
            })
            .collect()
    }

    #[test]
    fn the_turn_is_the_messages_after_the_last_end() {
        let events = log(vec![
            (
                "2026-12-01T10:00:00Z".to_string(),
                user("old prompt", "tui"),
            ),
            ("2026-12-01T10:05:00Z".to_string(), ended()),
            (
                "2026-12-01T10:06:00Z".to_string(),
                user("prompt, 30 minutes", "tui"),
            ),
            (
                "2026-12-01T10:07:00Z".to_string(),
                user("[gate box] not accepted", "gate"),
            ),
            (
                "2026-12-01T10:08:00Z".to_string(),
                user("job wake-up", "job"),
            ),
            (
                "2026-12-01T10:09:00Z".to_string(),
                user("and also indonesia", "channel"),
            ),
        ]);
        let messages = turn_messages(&events, Path::new("."));
        assert_eq!(messages.len(), 2, "only what a person typed");
        assert_eq!(messages[0].text, "prompt, 30 minutes");
        assert_eq!(messages[1].text, "and also indonesia");
        assert_eq!(messages[1].seq, 6);
    }

    #[test]
    fn a_turn_with_no_human_message_has_no_window() {
        let events = log(vec![
            ("2026-12-01T10:00:00Z".to_string(), ended()),
            (
                "2026-12-01T10:01:00Z".to_string(),
                user("job wake-up", "job"),
            ),
        ]);
        assert!(turn_messages(&events, Path::new(".")).is_empty());
    }

    #[test]
    fn only_the_newest_messages_are_sent() {
        let mut entries = Vec::new();
        for index in 0..12 {
            let ts = format!("2026-12-01T10:{index:02}:00Z");
            entries.push((ts, user(&format!("message {index}"), "tui")));
        }
        let events = log(entries);
        let messages = turn_messages(&events, Path::new("."));
        assert_eq!(messages.len(), MAX_MESSAGES);
        assert_eq!(messages.last().unwrap().text, "message 11");
        assert_eq!(messages[0].text, "message 4");
    }

    #[test]
    fn the_tools_a_turn_ran_are_listed_once() {
        let events = log(vec![
            ("2026-12-01T10:00:01Z".to_string(), call("read")),
            ("2026-12-01T10:05:00Z".to_string(), ended()),
            ("2026-12-01T10:09:00Z".to_string(), user("go", "tui")),
            ("2026-12-01T10:09:01Z".to_string(), call("bash")),
            ("2026-12-01T10:09:02Z".to_string(), call("bash")),
            ("2026-12-01T10:09:03Z".to_string(), call("edit")),
        ]);
        assert_eq!(
            turn_tools(&events),
            vec!["bash".to_string(), "edit".to_string()]
        );
    }

    fn gate(options: &[(&str, toml::Value)]) -> Timebox {
        Timebox::new(&def(options)).expect("a gate")
    }

    fn reading(budget: Option<u64>, source: Option<u64>) -> Reading {
        Reading {
            budget: budget.map(Duration::from_secs),
            source,
            done: None,
            movement: None,
        }
    }

    #[test]
    fn a_steering_message_keeps_the_clock_the_first_one_started() {
        // The point of the whole design: a mid-turn "also check indonesia" must
        // not restart the window. The model says message 1 governs, and the
        // window is dated from that message's `ts`.
        let events = log(vec![
            (
                "2026-12-01T10:00:00Z".to_string(),
                user("research it, you have 30m", "tui"),
            ),
            ("2026-12-01T10:12:00Z".to_string(), ended()),
            (
                "2026-12-01T10:13:00Z".to_string(),
                user("research it, you have 30m", "tui"),
            ),
            (
                "2026-12-01T10:20:00Z".to_string(),
                user("also compare indonesia", "channel"),
            ),
        ]);
        let messages = turn_messages(&events, Path::new("."));
        assert_eq!(messages.len(), 2);
        let window = gate(&[]).window(&messages, &reading(Some(1800), Some(3)));
        let window = window.expect("a window");
        assert_eq!(window.started, "2026-12-01T10:13:00Z");
        assert_eq!(window.target, Duration::from_secs(1800));
        let now = parse_ts("2026-12-01T10:25:00Z").unwrap();
        assert_eq!(window.elapsed(now), Duration::from_secs(720));
    }

    #[test]
    fn a_message_with_its_own_budget_restarts_the_clock() {
        let events = log(vec![
            (
                "2026-12-01T10:00:00Z".to_string(),
                user("research it, you have 30m", "tui"),
            ),
            (
                "2026-12-01T10:20:00Z".to_string(),
                user("actually make it 10m", "channel"),
            ),
        ]);
        let messages = turn_messages(&events, Path::new("."));
        let window = gate(&[])
            .window(&messages, &reading(Some(600), Some(2)))
            .unwrap();
        assert_eq!(
            window.started, "2026-12-01T10:20:00Z",
            "the clock restarted"
        );
        assert_eq!(window.target, Duration::from_secs(600));
    }

    #[test]
    fn the_window_falls_back_model_then_parser_then_duration() {
        let events = log(vec![(
            "2026-12-01T10:00:00Z".to_string(),
            user("go, you have 45m", "tui"),
        )]);
        let messages = turn_messages(&events, Path::new("."));
        // The model's answer wins.
        let from_model =
            gate(&[("duration", text("15m"))]).window(&messages, &reading(Some(600), Some(1)));
        assert_eq!(from_model.unwrap().target, Duration::from_secs(600));
        // No model answer: the parser reads the prompt.
        let from_text = gate(&[("duration", text("15m"))]).window(&messages, &reading(None, None));
        assert_eq!(from_text.unwrap().target, Duration::from_secs(2700));
        // A prompt with no clock: the configured duration is the window, dated
        // from the turn's first message.
        let quiet = log(vec![(
            "2026-12-01T10:00:00Z".to_string(),
            user("go", "tui"),
        )]);
        let quiet = turn_messages(&quiet, Path::new("."));
        let fallback = gate(&[("duration", text("15m"))]).window(&quiet, &reading(None, None));
        let fallback = fallback.unwrap();
        assert_eq!(fallback.target, Duration::from_secs(900));
        assert_eq!(fallback.started, "2026-12-01T10:00:00Z");
    }

    #[test]
    fn only_when_asked_turns_the_configured_duration_off() {
        let options = [
            ("duration", text("15m")),
            ("only_when_asked", toml::Value::Boolean(true)),
        ];
        let asked = log(vec![(
            "2026-12-01T10:00:00Z".to_string(),
            user("you have 30 minutes", "tui"),
        )]);
        let asked = turn_messages(&asked, Path::new("."));
        assert_eq!(
            gate(&options)
                .window(&asked, &reading(None, None))
                .unwrap()
                .target,
            Duration::from_secs(1800)
        );
        let quiet = log(vec![(
            "2026-12-01T10:00:00Z".to_string(),
            user("just look", "tui"),
        )]);
        let quiet = turn_messages(&quiet, Path::new("."));
        assert!(
            gate(&options)
                .window(&quiet, &reading(None, None))
                .is_none()
        );
    }

    // ------------------------------------------------------- the steering text

    #[test]
    fn the_steering_placeholders_are_filled_from_the_window() {
        let text = fill(
            "at {elapsed} of {target}, {left} left: {move}{unknown}",
            Duration::from_secs(120),
            Duration::from_secs(1800),
            Some("read the source"),
        );
        assert_eq!(text, "at 2m of 30m, 28m left: read the source{unknown}");
        // No move chosen: the placeholder disappears without leaving a gap, so a
        // config that writes "{move} You have {left} left." still reads as one line.
        assert_eq!(
            fill(
                "go {move} now",
                Duration::ZERO,
                Duration::from_secs(60),
                None
            ),
            "go now"
        );
        assert_eq!(
            fill(
                "Next: {move} You have {left} left.",
                Duration::ZERO,
                Duration::from_secs(60),
                None
            ),
            "Next: You have 1m left."
        );
    }

    #[test]
    fn durations_read_back_in_the_unit_a_person_used() {
        assert_eq!(human(Duration::from_secs(7200)), "2h");
        assert_eq!(human(Duration::from_secs(1800)), "30m");
        assert_eq!(human(Duration::from_secs(95)), "2m");
        assert_eq!(human(Duration::from_secs(30)), "30s");
    }
}

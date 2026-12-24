//! Replay a recorded session under another context policy: what the same steps would have cost had
//! the context been collapsed at other moments.
//!
//! The steps are the recorded ones: a policy changes what each request carries, never what the
//! model did. Growth per step is the provider's own count, so the size of the context is measured;
//! only the note a checkpoint writes and the share read again afterwards are assumptions.

mod policy;

use std::collections::HashMap;

use crate::log::event::{EventBody, LogEvent, context_tokens};

pub use policy::Policy;
use policy::{Scope, Trigger};

/// The tool whose success is a write.
const WRITE_TOOL: &str = "edit";

/// One measured step of a recorded session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    /// Tokens the context gained since the step before; the whole prompt for the first step.
    pub growth: u64,
    pub output: u64,
    /// A successful `edit` settled between this step and the next.
    pub wrote: bool,
}

/// What a set of requests used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub requests: u64,
    /// Requests that wrote a note or a summary.
    pub checkpoints: u64,
    pub uncached: u64,
    pub cached: u64,
    pub output: u64,
    /// The largest prompt of any request.
    pub peak: u64,
}

impl Totals {
    fn request(&mut self, cached: u64, uncached: u64, output: u64) {
        self.requests += 1;
        self.cached += cached;
        self.uncached += uncached;
        self.output += output;
        self.peak = self.peak.max(cached + uncached);
    }

    pub fn add(&mut self, other: &Totals) {
        self.requests += other.requests;
        self.checkpoints += other.checkpoints;
        self.uncached += other.uncached;
        self.cached += other.cached;
        self.output += other.output;
        self.peak = self.peak.max(other.peak);
    }

    pub fn cost(&self, prices: &Prices) -> f64 {
        (self.uncached as f64 * prices.input
            + self.cached as f64 * prices.cached
            + self.output as f64 * prices.output)
            / 1e6
    }
}

/// USD per million tokens.
#[derive(Debug, Clone, Copy)]
pub struct Prices {
    pub input: f64,
    pub cached: f64,
    pub output: f64,
}

/// A session reduced to what a replay needs.
#[derive(Debug, Clone, Default)]
pub struct Recorded {
    pub steps: Vec<Step>,
    /// One prompt, and no later message from a person or another session.
    pub autonomous: bool,
    /// What the session really used, compactions and cache misses included.
    pub used: Totals,
    /// Over the step pairs where both are known: growth by the provider's count, and by `tok`.
    pub measured: u64,
    pub estimated: u64,
    /// Steps whose growth had to be estimated from `tok`.
    pub estimated_steps: u64,
}

/// A step before its growth is settled.
struct Raw {
    /// Growth by the provider's count, when the step before is comparable.
    growth: Option<u64>,
    tok: u64,
    output: u64,
    wrote: bool,
}

impl Recorded {
    pub fn from_events(events: &[LogEvent]) -> Self {
        let mut out = Recorded::default();
        let mut raw: Vec<Raw> = Vec::new();
        let mut names: HashMap<&str, &str> = HashMap::new();
        let mut previous: Option<u64> = None;
        let mut model: Option<(&str, &str)> = None;
        // Estimated tokens since the last measured step.
        let mut tok = 0;
        let mut prompts = 0;
        let mut steered = false;

        for event in events {
            if let Some(usage) = event.body.usage() {
                let cached = usage.cached_tokens.min(usage.prompt_tokens);
                let fresh = usage.prompt_tokens - cached;
                out.used.request(cached, fresh, usage.completion_tokens);
            }
            match &event.body {
                EventBody::User { from, .. } => match from.as_str() {
                    "cli" | "brief" => prompts += 1,
                    "job" | "gate" | "child" => {}
                    _ => steered = true,
                },
                EventBody::StepStarted {
                    provider, model: m, ..
                } => {
                    let now = (provider.as_str(), m.as_str());
                    // Another model counts the same text differently.
                    if model.is_some_and(|before| before != now) {
                        previous = None;
                    }
                    model = Some(now);
                }
                EventBody::Assistant {
                    usage: Some(usage),
                    tool_calls,
                    ..
                } if usage.prompt_tokens > 0 => {
                    let prompt = usage.prompt_tokens;
                    let growth = if raw.is_empty() {
                        Some(prompt)
                    } else {
                        let grown = previous.and_then(|before| prompt.checked_sub(before));
                        if let Some(grown) = grown {
                            out.measured += grown;
                            out.estimated += tok;
                        }
                        grown
                    };
                    raw.push(Raw {
                        growth,
                        tok,
                        output: usage.completion_tokens,
                        wrote: false,
                    });
                    previous = Some(prompt);
                    tok = 0;
                    for call in tool_calls {
                        names.insert(&call.id, &call.name);
                    }
                }
                EventBody::Compacted { .. } => {
                    out.used.checkpoints += 1;
                    previous = None;
                    // The summary replaces old context; it is not growth.
                    continue;
                }
                EventBody::CallSettled(settle)
                    if settle.outcome == "ok"
                        && names.get(settle.id.as_str()) == Some(&WRITE_TOOL) =>
                {
                    if let Some(step) = raw.last_mut() {
                        step.wrote = true;
                    }
                }
                _ => {}
            }
            tok += event
                .tok
                .or_else(|| context_tokens(&event.body))
                .unwrap_or(0);
        }

        let scale = if out.estimated == 0 {
            1.0
        } else {
            out.measured as f64 / out.estimated as f64
        };
        out.autonomous = prompts == 1 && !steered;
        out.estimated_steps = raw.iter().filter(|step| step.growth.is_none()).count() as u64;
        out.steps = raw
            .iter()
            .map(|step| Step {
                growth: step
                    .growth
                    .unwrap_or_else(|| (step.tok as f64 * scale).round() as u64),
                output: step.output,
                wrote: step.wrote,
            })
            .collect();
        out
    }
}

/// Run recorded steps under a policy.
///
/// Caching is taken as perfect: a request reads everything the one before it sent from the cache,
/// up to the first token a checkpoint changed. A checkpoint is one more request, made between two
/// steps, that reads the live context and writes the note.
pub fn simulate(steps: &[Step], policy: &Policy) -> Totals {
    let mut totals = Totals::default();
    let Some(first) = steps.first() else {
        return totals;
    };
    // What no policy removes: the system prompt, the tools and the task.
    let base = first.growth;
    let mut context = base;
    // The leading part of the context the provider has seen, and the part since the last checkpoint.
    let mut warm = 0;
    let mut tail = 0;
    let mut wrote = false;
    for (index, step) in steps.iter().enumerate() {
        if index > 0 {
            context += step.growth;
            tail += step.growth;
            let kept = match policy.scope {
                Scope::Whole => base,
                Scope::Tail => context - tail,
            };
            let reread = (tail as f64 * policy.reread).round() as u64;
            let after = kept + policy.note + reread;
            let due = match policy.trigger {
                Trigger::Never => false,
                Trigger::Context(limit) => context >= limit && after < limit,
                Trigger::Tail(size) => tail >= size,
                Trigger::Write(least) => wrote && tail >= least,
            };
            if due && after < context {
                let cached = if policy.uncached { 0 } else { warm };
                totals.request(cached, context - cached, policy.note);
                totals.checkpoints += 1;
                context = after;
                warm = kept;
                tail = reread;
            }
        }
        totals.request(warm, context - warm, step.output);
        warm = context;
        wrote = step.wrote;
    }
    totals
}

#[cfg(test)]
mod tests;

//! `kelir replay`: what recorded sessions would have cost under other context policies.
//! It reads `events.jsonl` files and prints a table; it calls no provider and changes nothing.

use std::path::{Path, PathBuf};

use clap::Args;
use serde_json::{Value, json};

use crate::log::event::read_events;
use crate::log::replay::{Policy, Prices, Recorded, Totals, simulate};

/// `kelir replay`: recorded sessions, run again on paper under other context policies.
#[derive(Debug, Args, Clone)]
#[command(
    after_help = "Policies: none | compact:SIZE | compact-every:SIZE | collapse:SIZE | write:SIZE, \
                  with options after commas: note=SIZE, reread=N%, uncached.\n\
                  Exit codes: 0 replayed, 1 no session with a measured step, 2 usage."
)]
pub struct ReplayArgs {
    /// Session ids, unique or shared prefixes, `latest`, or paths to an `events.jsonl` (default: every session).
    #[arg(value_name = "SESSION")]
    pub sessions: Vec<String>,
    /// A policy to run (repeatable), for example `collapse:25k,reread=25%`; without it, a standard set.
    #[arg(long = "policy", value_name = "POLICY")]
    pub policies: Vec<Policy>,
    /// Only sessions that got one prompt and no later message from a person or another session.
    #[arg(long)]
    pub autonomous: bool,
    /// Only sessions with at least this many measured steps.
    #[arg(long, value_name = "N", default_value_t = 1)]
    pub min_steps: usize,
    /// USD per million uncached prompt tokens.
    #[arg(long, value_name = "USD", default_value_t = 0.15)]
    pub price_in: f64,
    /// USD per million cached prompt tokens.
    #[arg(long, value_name = "USD", default_value_t = 0.003)]
    pub price_cached: f64,
    /// USD per million output tokens.
    #[arg(long, value_name = "USD", default_value_t = 0.60)]
    pub price_out: f64,
    /// One JSON object instead of the table.
    #[arg(long)]
    pub json: bool,
}

pub fn replay(args: &ReplayArgs) -> u8 {
    let logs = match logs(&args.sessions) {
        Ok(logs) => logs,
        Err(error) => {
            eprintln!("kelir: {error}");
            return 2;
        }
    };
    let policies = if args.policies.is_empty() {
        Policy::DEFAULTS
            .iter()
            .map(|spec| spec.parse().expect("a default policy parses"))
            .collect()
    } else {
        args.policies.clone()
    };

    let mut sessions = Vec::new();
    let mut unreadable = 0;
    for path in &logs {
        match read_events(path) {
            Ok(read) => {
                let recorded = Recorded::from_events(&read.events);
                if recorded.steps.len() >= args.min_steps.max(1)
                    && (recorded.autonomous || !args.autonomous)
                {
                    sessions.push(recorded);
                }
            }
            Err(error) => {
                unreadable += 1;
                eprintln!("kelir: skipped {}: {error}", path.display());
            }
        }
    }
    if sessions.is_empty() {
        eprintln!(
            "kelir: no session with a measured step in {} log(s)",
            logs.len()
        );
        return 1;
    }

    let prices = Prices {
        input: args.price_in,
        cached: args.price_cached,
        output: args.price_out,
    };
    let sum = |each: &dyn Fn(&Recorded) -> Totals| {
        sessions.iter().fold(Totals::default(), |mut all, session| {
            all.add(&each(session));
            all
        })
    };
    let report = Report {
        steps: sessions.iter().map(|session| session.steps.len()).sum(),
        sessions: sessions.len(),
        unreadable,
        measured: sessions.iter().map(|session| session.measured).sum(),
        estimated: sessions.iter().map(|session| session.estimated).sum(),
        estimated_steps: sessions.iter().map(|session| session.estimated_steps).sum(),
        prices,
        recorded: sum(&|session| session.used),
        none: sum(&|session| simulate(&session.steps, &"none".parse().expect("`none` parses"))),
        rows: policies
            .into_iter()
            .map(|policy| {
                let totals = sum(&|session| simulate(&session.steps, &policy));
                (policy.name, totals)
            })
            .collect(),
    };
    if args.json {
        println!("{}", report.json());
    } else {
        report.print();
    }
    0
}

/// The logs to replay: every session's, or the ones named.
fn logs(specs: &[String]) -> Result<Vec<PathBuf>, String> {
    let of = |id: String| crate::paths::session_dir(&id).join("events.jsonl");
    if specs.is_empty() {
        // A session directory without a log is one that never started.
        return Ok(crate::paths::sessions_newest_first()
            .into_iter()
            .map(of)
            .filter(|path| path.is_file())
            .collect());
    }
    let mut logs = Vec::new();
    for spec in specs {
        let path = Path::new(spec);
        if path.is_file() {
            logs.push(path.to_path_buf());
        } else {
            logs.extend(crate::paths::session_candidates(spec)?.into_iter().map(of));
        }
    }
    logs.sort();
    logs.dedup();
    Ok(logs)
}

struct Report {
    sessions: usize,
    steps: usize,
    unreadable: usize,
    measured: u64,
    estimated: u64,
    estimated_steps: u64,
    prices: Prices,
    recorded: Totals,
    /// What the change columns compare with.
    none: Totals,
    rows: Vec<(String, Totals)>,
}

impl Report {
    /// Provider tokens per estimated token.
    fn scale(&self) -> Option<f64> {
        (self.estimated > 0).then(|| self.measured as f64 / self.estimated as f64)
    }

    fn json(&self) -> Value {
        let row = |name: &str, totals: &Totals| {
            json!({
                "policy": name,
                "cost_usd": totals.cost(&self.prices),
                "requests": totals.requests,
                "checkpoints": totals.checkpoints,
                "uncached_tokens": totals.uncached,
                "cached_tokens": totals.cached,
                "completion_tokens": totals.output,
                "peak_tokens": totals.peak,
            })
        };
        json!({
            "type": "replay",
            "sessions": self.sessions,
            "steps": self.steps,
            "unreadable": self.unreadable,
            "tokens_per_tok": self.scale(),
            "estimated_steps": self.estimated_steps,
            "prices": {
                "in": self.prices.input,
                "cached": self.prices.cached,
                "out": self.prices.output,
            },
            "recorded": row("recorded", &self.recorded),
            "policies": self.rows.iter().map(|(name, totals)| row(name, totals)).collect::<Vec<_>>(),
        })
    }

    fn print(&self) {
        println!(
            "{} session(s), {} steps · per 1M tokens: ${} in, ${} cached, ${} out",
            self.sessions, self.steps, self.prices.input, self.prices.cached, self.prices.output
        );
        if let Some(scale) = self.scale() {
            println!(
                "provider tokens per estimated token: {scale:.2}; growth estimated for {} step(s)",
                self.estimated_steps
            );
        }
        println!();
        println!(
            "{:<28} {:>9} {:>6} {:>12} {:>6} {:>8} {:>11}",
            "policy", "cost", "", "cache reads", "", "peak", "checkpoints"
        );
        self.line("recorded", &self.recorded, false);
        for (name, totals) in &self.rows {
            self.line(name, totals, name != "none");
        }
    }

    fn line(&self, name: &str, totals: &Totals, compare: bool) {
        let change = |now: f64, before: f64| {
            if compare && before > 0.0 {
                format!("{:+.0}%", (now / before - 1.0) * 100.0)
            } else {
                String::new()
            }
        };
        println!(
            "{name:<28} {:>9} {:>6} {:>12} {:>6} {:>8} {:>11}",
            format!("${:.2}", totals.cost(&self.prices)),
            change(totals.cost(&self.prices), self.none.cost(&self.prices)),
            format!("{:.1}M", totals.cached as f64 / 1e6),
            change(totals.cached as f64, self.none.cached as f64),
            format!("{:.0}k", totals.peak as f64 / 1e3),
            totals.checkpoints,
        );
    }
}

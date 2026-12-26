//! `kelir ls sessions`, `rename` and `forget`: the commands over the name index.

use serde::Serialize;

use crate::features::names::{forget, list, rename};
use crate::features::state;

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub session: String,
    pub name: Option<String>,
    pub state: String,
    pub model: String,
    pub started: String,
    pub last_activity: String,
    pub steps: u64,
    pub tokens: u64,
    pub cache_hit_ratio: Option<f64>,
    pub pid: Option<u32>,
    pub parent: Option<String>,
    /// Outcome of the last single-flight run bound to this name, otherwise of the last turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

/// The outcome of the last single-flight run bound to `name`.
fn run_outcome(name: &str) -> Option<String> {
    let status = crate::cli::named_run::read_status(name).ok().flatten()?;
    Some(status.outcome)
}

impl From<state::Seen> for Summary {
    fn from(seen: state::Seen) -> Self {
        Summary {
            state: seen.state().into(),
            outcome: (seen.name.as_deref().and_then(run_outcome))
                .or_else(|| seen.outcome().map(str::to_string)),
            steps: seen.fold.steps,
            tokens: seen.fold.tokens(),
            cache_hit_ratio: seen.fold.cache_hit_ratio(),
            session: seen.fold.id,
            name: seen.name,
            model: seen.fold.model,
            started: seen.fold.started,
            last_activity: seen.fold.updated,
            pid: seen.pid,
            parent: seen.fold.parent,
        }
    }
}

/// How many unnamed root sessions `kelir ls sessions` adds to the named ones.
const RECENT: usize = 20;

pub fn sessions_ls(args: &crate::cli::args::SessionsLsArgs) -> u8 {
    let index = state::name_index();
    let mut rows: Vec<Summary> = Vec::new();
    let mut unnamed = 0usize;
    for id in crate::paths::sessions_newest_first() {
        let named = index.contains_key(&id);
        if args.named && !named {
            continue;
        }
        if !args.all && !named && unnamed >= RECENT {
            continue;
        }
        let Some(summary) = state::see(&id, index.get(&id).cloned()).map(Summary::from) else {
            continue;
        };
        if !args.all && summary.parent.is_some() {
            continue;
        }
        if !named {
            unnamed += 1;
        }
        rows.push(summary);
    }
    // A name whose session has no log yet (bound, never started) still shows.
    let listed: std::collections::HashSet<&str> =
        rows.iter().map(|row| row.session.as_str()).collect();
    let mut dangling: Vec<Summary> = Vec::new();
    for row in list() {
        match row.entry {
            Ok(entry) if !listed.contains(entry.session.as_str()) => {
                if !crate::paths::session_dir(&entry.session)
                    .join("events.jsonl")
                    .is_file()
                {
                    dangling.push(Summary {
                        session: entry.session,
                        name: Some(row.name.clone()),
                        state: "new".into(),
                        model: String::new(),
                        started: entry.created.clone(),
                        last_activity: entry.updated,
                        steps: 0,
                        tokens: 0,
                        cache_hit_ratio: None,
                        pid: None,
                        parent: None,
                        outcome: run_outcome(&row.name),
                    });
                }
            }
            Err(why) => eprintln!("kelir: warning: names/{}: {why}", row.name),
            _ => {}
        }
    }
    rows.extend(dangling);
    if args.json {
        println!(
            "{}",
            serde_json::to_string(&rows).unwrap_or_else(|_| "[]".into())
        );
        return 0;
    }
    if rows.is_empty() {
        println!("no sessions");
        return 0;
    }
    println!(
        "{:<20} {:<30} {:<9} {:<20} {:>9} {:>6} {:<9}",
        "NAME", "SESSION", "STATE", "LAST ACTIVITY", "TOKENS", "CACHE", "OUTCOME"
    );
    for row in &rows {
        println!(
            "{:<20} {:<30} {:<9} {:<20} {:>9} {:>6} {:<9}",
            row.name.as_deref().unwrap_or("-"),
            row.session,
            row.state,
            row.last_activity.chars().take(19).collect::<String>(),
            row.tokens,
            row.cache_hit_ratio
                .map_or("-".to_string(), |ratio| format!("{:.0}%", ratio * 100.0)),
            row.outcome.as_deref().unwrap_or("-")
        );
    }
    0
}

pub fn sessions_rename(args: &crate::cli::args::SessionsRenameArgs) -> u8 {
    match rename(&args.old, &args.new) {
        Ok(()) => {
            println!("renamed `{}` to `{}`", args.old, args.new);
            0
        }
        Err(message) => {
            eprintln!("kelir: {message}");
            1
        }
    }
}

pub fn sessions_forget(args: &crate::cli::args::SessionsForgetArgs) -> u8 {
    match forget(&args.name) {
        Ok(true) => {
            println!("forgot `{}` (the session and its log are kept)", args.name);
            0
        }
        Ok(false) => {
            eprintln!("kelir: no session is named `{}`", args.name);
            1
        }
        Err(message) => {
            eprintln!("kelir: {message}");
            1
        }
    }
}

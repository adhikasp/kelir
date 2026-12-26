//! `kelir ls sessions`, `rename` and `forget`: the commands over the name index.

use serde::Serialize;

use crate::features::names::*;

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub session: String,
    pub name: Option<String>,
    pub state: String,
    pub model: String,
    pub started: String,
    pub last_activity: String,
    pub steps: usize,
    pub tokens: u64,
    pub cache_hit_ratio: Option<f64>,
    pub pid: Option<u32>,
    pub parent: Option<String>,
    /// Outcome of the last single-flight run bound to this name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

/// Summarise one session from its log, or `None` when it has none.
pub fn summarize(id: &str, names: &std::collections::HashMap<String, String>) -> Option<Summary> {
    let dir = crate::paths::session_dir(id);
    let read = crate::log::event::read_events(&dir.join("events.jsonl")).ok()?;
    let events = read.events;
    let first = events.first()?;
    let (mut model, mut parent) = (String::new(), None);
    for event in &events {
        match &event.body {
            crate::log::event::EventBody::SessionStarted {
                format: 1,
                model: m,
                parent: p,
                ..
            } => {
                model = m.clone();
                parent = p.clone();
            }
            crate::log::event::EventBody::StepStarted { model: m, .. } => model = m.clone(),
            _ => {}
        }
    }
    let tally = crate::provider::usage::Tally::from_events(
        &events,
        crate::provider::usage::Warn::default(),
    );
    let pid = holder(&dir);
    let state = if pid.is_some() {
        "running".to_string()
    } else if matches!(
        events.last().map(|event| &event.body),
        Some(crate::log::event::EventBody::SessionEnded { .. })
    ) && tally.state == "running"
    {
        "stopped".to_string()
    } else if tally.state == "running" {
        // The log ends mid-turn and nothing owns it: a crash.
        "crashed".to_string()
    } else {
        tally.state.clone()
    };
    Some(Summary {
        session: id.to_string(),
        name: names.get(id).cloned(),
        state,
        model,
        started: first.ts.clone(),
        last_activity: events.last().map(|e| e.ts.clone()).unwrap_or_default(),
        steps: events
            .iter()
            .filter(|e| matches!(e.body, crate::log::event::EventBody::StepStarted { .. }))
            .count(),
        tokens: tally.prompt + tally.completion,
        cache_hit_ratio: (tally.prompt > 0).then(|| tally.cached as f64 / tally.prompt as f64),
        pid,
        parent,
        outcome: names
            .iter()
            .find(|(session, _)| session.as_str() == id)
            .and_then(|(_, name)| crate::cli::named_run::read_status(name).ok().flatten())
            .map(|status| status.outcome),
    })
}

fn name_index() -> std::collections::HashMap<String, String> {
    list()
        .into_iter()
        .filter_map(|row| row.entry.ok().map(|entry| (entry.session, row.name)))
        .collect()
}

/// How many unnamed root sessions `kelir ls sessions` adds to the named ones.
const RECENT: usize = 20;

pub fn sessions_ls(args: &crate::cli::args::SessionsLsArgs) -> u8 {
    let index = name_index();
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
        let Some(summary) = summarize(&id, &index) else {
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
                        outcome: crate::cli::named_run::read_status(&row.name)
                            .ok()
                            .flatten()
                            .map(|status| status.outcome),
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

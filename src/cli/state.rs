//! `kelir state`: the published state of sessions, one JSON line each.

use std::io::Write as _;
use std::time::Duration;

use serde_json::Value;

use crate::cli::args::StateArgs;
use crate::features::{names, state};

/// How often `--follow` looks. Every line is late by this at most.
const EVERY: Duration = Duration::from_millis(500);

/// `kelir state [SESSION…] [--all] [--follow]`.
pub fn run(args: StateArgs) -> u8 {
    let only = match args.sessions.iter().map(|spec| resolve(spec)).collect() {
        Ok(ids) => Some(ids).filter(|ids: &Vec<String>| !ids.is_empty()),
        Err(why) => {
            eprintln!("kelir: {why}");
            return 1;
        }
    };
    let mut watch = state::Watch::new(only, args.all);
    loop {
        if print(&watch.poll()).is_err() || !args.follow {
            return 0;
        }
        if !crate::sys::reader::wait_while_read(EVERY) {
            return 0;
        }
    }
}

/// A session by its name first, then by its id.
fn resolve(spec: &str) -> Result<String, String> {
    match names::read(spec) {
        Ok(Some(entry)) => Ok(entry.session),
        _ => crate::paths::resolve_session(spec),
    }
}

fn print(lines: &[Value]) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    for line in lines {
        writeln!(out, "{line}")?;
    }
    out.flush()
}

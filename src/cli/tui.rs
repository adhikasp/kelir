//! `kelir` with no subcommand, or `kelir tui`: a session with the terminal UI in front of it.

use std::io::IsTerminal as _;

use tokio::task::JoinHandle;

use crate::cli::args::TuiArgs;
use crate::core::session::{FrontStart, Options, start};
use crate::tui::{self, BannerLine, theme::Theme};

pub async fn run(args: TuiArgs) -> u8 {
    if !std::io::stdout().is_terminal() {
        eprintln!(
            "kelir: no terminal: `kelir` is the interactive session and needs a TTY \
             (use `kelir run <task>` or `kelir run --ask <question>` in a script)"
        );
        return 2;
    }
    start(Options {
        // The TUI stays up between turns, like `run --keep`, and a failed turn never ends it.
        keep: true,
        common: args.common.into(),
        resume: args.resume,
        front: Some(Box::new(open)),
        ..Options::default()
    })
    .await
}

/// The dim lines above an empty transcript: where this session is, and what is unusual about it.
fn banner(at: &FrontStart) -> Vec<BannerLine> {
    let cwd = crate::util::path_string(&at.cwd);
    let mut lines = vec![BannerLine::dim(format!("Workspace: {cwd}"))];
    lines.extend(at.window_note.clone().map(BannerLine::dim));
    // The cap is worth a line only when one is set: the status line shows it from then on.
    if let Some(cap) = at.max_steps {
        lines.push(BannerLine::plain(format!(
            "step cap {cap} per turn · reaching it pauses the turn (say continue)"
        )));
    }
    if let Some((turns, in_flight)) = at.resumed {
        let cut = if in_flight {
            " · continuing the turn that was cut off"
        } else {
            ""
        };
        lines.push(BannerLine::plain(format!(
            "resumed from the event log · {turns} turn(s) recorded{cut}"
        )));
    }
    lines.push(BannerLine::plain(String::new()));
    lines
}

fn open(at: FrontStart) -> Result<JoinHandle<bool>, String> {
    let banner = banner(&at);
    let mut handle = tui::start(
        at.views,
        at.to_views,
        at.verbs,
        &banner,
        at.max_steps,
        at.token,
        Theme::from_env(),
        at.skills,
    )
    .map_err(|error| {
        let _ = ratatui::try_restore();
        format!("cannot start the terminal UI: {error}")
    })?;
    let app = &mut handle.app;
    app.set_session_dir(at.dir);
    app.set_session_id(at.id);
    app.status.provider = at.provider;
    app.status.model = at.model;
    app.set_models(at.models);
    if let Some(title) = at.title {
        app.set_title(title);
    }
    Ok(tokio::spawn(
        async move { handle.run().await.unwrap_or(false) },
    ))
}

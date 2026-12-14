//! PTY-driven TUI cases: turns, markdown, idle, Ctrl-C and panic recovery.
#![allow(clippy::pedantic, clippy::nursery)]

use super::tui_output::{herdr_records, plain};
use super::tui_pty::{
    PtyInput, drive_and_count_idle_bytes, drive_in_a_pty, drive_pty_in_idle_or_turn, panic_in_a_pty,
};
use crate::support::{Mock, Reply, sse, text_turn};

/// The facts row stays calm even with a cap: no step counter is ambient, and
/// the banner is where the cap is named.

#[tokio::test]
async fn the_tui_runs_a_turn_in_a_pty() {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("PARROT", 0)))]).await;
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "provider = \"openrouter\"\nmodel = \"test/model\"\n",
    )
    .unwrap();
    let state = temp.path().join("state");
    let base_url = mock.base_url();
    let run = tokio::task::spawn_blocking(move || {
        drive_in_a_pty(cwd, config, state, base_url, b"", vec!["PARROT".into()])
    })
    .await
    .expect("the pty driver");

    assert_eq!(run.code, 0, "screen: {:?}", run.screen);
    // The answer was rendered (the scrollback ends up in the pty's output).
    assert!(run.screen.contains("PARROT"), "screen: {:?}", run.screen);
    // Every frame is wrapped in synchronised output, so a frame is never torn
    // (`ESC[?2026h` … `ESC[?2026l`). Terminals that do not know the pair ignore
    // it, so nothing has to probe for it.
    assert!(
        run.screen.contains("\u{1b}[?2026h"),
        "frames are not synchronised: {:?}",
        run.screen
    );
    assert!(
        run.screen.contains("\u{1b}[?2026l"),
        "a sync frame is never closed: {:?}",
        run.screen
    );
    // The banner no longer carries the window: the startup answer is silent
    // (it is still in `state`, for anyone who asks).
    assert!(
        !run.screen.contains("window 262144 tokens"),
        "the window is not ambient in the banner; screen: {:?}",
        run.screen
    );
    // Herdr's status: exactly one record per change, in the only form this
    // Herdr accepts (`state=<word>` and nothing else).
    assert_eq!(
        herdr_records(&run.screen),
        vec![
            "\u{1b}]7501;state=working\u{1b}\\".to_string(),
            "\u{1b}]7501;state=done\u{1b}\\".to_string(),
        ],
        "screen: {:?}",
        run.screen
    );

    // The log is the same as any other session's: a `say` from the TUI, the
    // answer, the turn, and the end.
    let text = std::fs::read_to_string(run.session_dir.join("events.jsonl")).unwrap();
    let events: Vec<serde_json::Value> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let types: Vec<&str> = events
        .iter()
        .map(|event| event["type"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(types.first(), Some(&"session_started"), "{types:?}");
    assert_eq!(
        types.iter().filter(|t| **t == "user").count(),
        1,
        "{types:?}"
    );
    let user = events
        .iter()
        .find(|event| event["type"] == "user")
        .expect("a user event");
    assert_eq!(user["text"], "hello there");
    assert_eq!(user["from"], "tui", "the message came from the TUI");
    assert!(types.contains(&"assistant"), "{types:?}");
    assert!(types.contains(&"assistant"), "{types:?}");
    assert!(types.contains(&"turn_ended"), "{types:?}");
    assert_eq!(types.last(), Some(&"session_ended"), "{types:?}");
    let ended = events
        .iter()
        .find(|event| event["type"] == "turn_ended")
        .unwrap();
    assert_eq!(ended["outcome"], "done");
    let verb = events
        .iter()
        .find(|event| event["type"] == "verb")
        .expect("the say was logged as a verb");
    assert_eq!(verb["from"], "tui");
    assert_eq!(verb["name"], "say");
}

/// A markdown answer arrives rendered: the `##`, `**` and `|---|` never reach
/// the screen, and the answer lands in the terminal's scrollback.
#[tokio::test]
async fn the_tui_renders_a_markdown_answer_and_commits_it() {
    let answer = "## Files\n\nSome **bold** words and a `code` span.\n\n\
                  | a | b |\n|---|---|\n| 1 | 2 |\n\n```sh\ncargo test\n```\n";
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn(answer, 0)))]).await;
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "provider = \"openrouter\"\nmodel = \"test/model\"\n",
    )
    .unwrap();
    let state = temp.path().join("state");
    let base_url = mock.base_url();
    let run = tokio::task::spawn_blocking(move || {
        drive_in_a_pty(
            cwd,
            config,
            state,
            base_url,
            b"",
            vec!["cargo test".into(), "Files".into()],
        )
    })
    .await
    .expect("the pty driver");

    assert_eq!(run.code, 0, "screen: {:?}", run.screen);
    for markdown in ["## Files", "**bold**", "|---", "```"] {
        assert!(
            !run.screen.contains(markdown),
            "raw markdown {markdown:?} reached the screen: {:?}",
            run.screen
        );
    }
    // The plain words are there, and the code block keeps its line. The pty
    // stream interleaves escape sequences with the text, so the assertion is
    // on the stripped text (a reader sees the stripped text).
    let text = plain(&run.screen);
    // A differential repaint only writes changed cells, so spaces that were
    // already on screen are absent from the byte stream. Compare words.
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(compact.contains("Someboldwords"), "{text:?}");
    assert!(compact.contains("cargotest"), "{text:?}");
    // A done turn ends on its prose: no check mark line.
    // (the state row's idle text is checked by the snapshot tests; the pty's
    // repaint diff only rewrites what changed, so it need not appear here)
}

/// A long table cell is wrapped on the real screen, not cut: every word of the
/// cell reaches the terminal, and no row carries the renderer's ellipsis. The
/// base build cut the cell at the pane's column width, so this fails there.
#[tokio::test]
async fn the_tui_wraps_a_long_table_cell_instead_of_cutting_it() {
    let answer = "| Tool | What it does |\n|---|---|\n| bash | runs a shell command and returns its output, with a short description on the head; long enough that a one-row cell would have to be cut off somewhere before the tail WORDATTHEEND |\n";
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn(answer, 0)))]).await;
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "provider = \"openrouter\"\nmodel = \"test/model\"\n",
    )
    .unwrap();
    let state = temp.path().join("state");
    let base_url = mock.base_url();
    let run = tokio::task::spawn_blocking(move || {
        drive_in_a_pty(
            cwd,
            config,
            state,
            base_url,
            b"",
            vec!["description".into(), "bash".into()],
        )
    })
    .await
    .expect("the pty driver");

    assert_eq!(run.code, 0, "screen: {:?}", run.screen);
    // A differential repaint only writes changed cells, so spaces drop out of
    // the byte stream; compare letters.
    let text: String = plain(&run.screen)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    // End-of-cell words only: the base build cut this cell at the pane's
    // column, so "returns"/"output" were already past the edge.
    for word in ["description", "WORDATTHEEND"] {
        assert!(
            text.contains(word),
            "{word:?} never reached the screen — the cell was cut: {:?}",
            plain(&run.screen)
        );
    }
    assert!(
        !plain(&run.screen).contains('…'),
        "a table cell was truncated: {:?}",
        plain(&run.screen)
    );
}

/// Idle writes nothing: after the turn ends, the TUI writes nothing for two
/// seconds (no spinner, no elapsed tick). A constant-rate repaint would fail it.
#[tokio::test]
async fn an_idle_tui_writes_nothing_for_two_seconds() {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("DONE", 0)))]).await;
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "provider = \"openrouter\"\nmodel = \"test/model\"\n",
    )
    .unwrap();
    let state = temp.path().join("state");
    let base_url = mock.base_url();
    let quiet = tokio::task::spawn_blocking(move || {
        drive_and_count_idle_bytes(cwd, config, state, base_url)
    })
    .await
    .expect("the pty driver");
    assert_eq!(quiet.code, 0, "{quiet:?}");
    assert_eq!(
        quiet.bytes_while_idle, 0,
        "the idle TUI wrote {} bytes in two seconds",
        quiet.bytes_while_idle
    );
}
/// Ctrl-C with nothing running is a no-op: it must not stop the next turn at
/// its first boundary (the verb is dropped in idle, not queued).
#[tokio::test]
async fn a_ctrl_c_before_the_first_message_does_not_stop_the_turn() {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("PARROT", 0)))]).await;
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "provider = \"openrouter\"\nmodel = \"test/model\"\n",
    )
    .unwrap();
    let state = temp.path().join("state");
    let base_url = mock.base_url();
    let run = tokio::task::spawn_blocking(move || {
        drive_in_a_pty(cwd, config, state, base_url, b"\x03", vec!["PARROT".into()])
    })
    .await
    .expect("the pty driver");

    assert_eq!(run.code, 0, "screen: {:?}", run.screen);
    let text = std::fs::read_to_string(run.session_dir.join("events.jsonl")).unwrap();
    let events: Vec<serde_json::Value> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let stopped = events
        .iter()
        .any(|event| event["type"] == "turn_ended" && event["outcome"] == "stopped");
    assert!(!stopped, "the Ctrl-C stopped the first turn: {text}");
    let done = events
        .iter()
        .find(|event| event["type"] == "turn_ended")
        .expect("a turn ended");
    assert_eq!(done["outcome"], "done", "{text}");
    // The stop verb was still logged: it is a verb like any other.
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "verb" && event["name"] == "stop"),
        "{text}"
    );
}

/// A full-screen app must give the screen back: the TUI enters the alternate
/// buffer, so the turn it painted is never left over the shell's own screen,
/// and on the way out it clears the visible rows and prints one line saying how
/// to resume the session.
#[tokio::test]
async fn the_tui_flushes_the_screen_and_leaves_the_resume_command() {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("PARROT", 0)))]).await;
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "provider = \"openrouter\"\nmodel = \"test/model\"\n",
    )
    .unwrap();
    let state = temp.path().join("state");
    let base_url = mock.base_url();
    let run = tokio::task::spawn_blocking(move || {
        drive_in_a_pty(cwd, config, state, base_url, b"", vec!["PARROT".into()])
    })
    .await
    .expect("the pty driver");

    assert_eq!(run.code, 0, "screen: {:?}", run.screen);
    // Entered, so the transcript was painted on a buffer of its own: the run
    // painted whole frames (`?2026h`) over the caller's screen, so without this
    // the turn stays visible in the shell after the app is gone.
    let enter = run.screen.find("\u{1b}[?1049h").unwrap_or_else(|| {
        panic!(
            "the TUI never entered the alternate screen: {:?}",
            run.screen
        )
    });
    // Left again, exactly once: a second `?1049l` would drop a buffer the app
    // does not own. On Windows ConPTY absorbs the leave-alternate sequence
    // itself (only `?1049h` reaches the outer terminal), so the count is a
    // Unix-side protocol check; the flush ordering below still holds.
    #[cfg(not(windows))]
    let leave = {
        assert_eq!(
            run.screen.matches("\u{1b}[?1049l").count(),
            1,
            "the alternate screen is not left exactly once: {:?}",
            run.screen
        );
        run.screen.find("\u{1b}[?1049l").unwrap()
    };
    #[cfg(windows)]
    let leave = enter;

    // The screen is flushed after the buffer is left, and only the visible rows
    // are cleared: `2J` is the visible screen, `3J` would take the person's own
    // scrollback with it.
    let flush = run
        .screen
        .find("\u{1b}[2J")
        .unwrap_or_else(|| panic!("the screen was never flushed on exit: {:?}", run.screen));
    assert!(
        enter <= flush,
        "the screen was flushed before it was entered: {:?}",
        run.screen
    );
    #[cfg(not(windows))]
    assert!(
        leave < flush,
        "the screen was flushed inside the alternate buffer, not on the shell's: {:?}",
        run.screen
    );
    #[cfg(windows)]
    let _ = leave;
    assert!(
        !run.screen.contains("\u{1b}[3J"),
        "the person's scrollback was wiped: {:?}",
        run.screen
    );

    // And what is left on screen is the hint, exactly one line.
    let hint_at = run
        .screen
        .find("resume: kelir tui --resume ses_")
        .unwrap_or_else(|| panic!("no resume hint: {:?}", run.screen));
    assert!(
        enter < hint_at && flush < hint_at,
        "the hint was printed before the screen was given back: {:?}",
        run.screen
    );
    let session_id = std::fs::read_dir(run.session_dir.parent().unwrap())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| name.starts_with("ses_"))
        .expect("a session id");
    assert!(
        run.screen[hint_at..].contains(&session_id),
        "the hint names no real session: expected {session_id:?} in {:?}",
        &run.screen[hint_at..]
    );
}

/// N5: a panic while the TUI owns the terminal must leave the terminal usable.
/// `KELIR_TEST_PANIC` panics right after raw mode is on, so this drives the
/// real panic path: the hook has to turn bracketed paste off, show the cursor,
/// leave the alternate screen (ratatui's own hook) and drop raw mode.
#[tokio::test]
async fn a_panic_in_the_tui_restores_the_terminal() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "provider = \"openrouter\"\nmodel = \"test/model\"\n",
    )
    .unwrap();
    let state = temp.path().join("state");
    let (screen, code) = tokio::task::spawn_blocking(move || panic_in_a_pty(cwd, config, state))
        .await
        .expect("the pty driver");

    // The TUI panic hook restores the terminal before the panic is printed.
    // `cfg!(debug_assertions)` distinguishes the test build (`panic =
    // "unwind"`, session ends cleanly) from the release binary (`panic =
    // "abort"`, non-zero exit). Both must leave the terminal usable (#23).
    if cfg!(debug_assertions) {
        assert_eq!(
            code, 0,
            "a panic must not hang or crash the session: {screen:?}"
        );
    } else {
        assert_ne!(code, 0, "a release panic must abort: {screen:?}");
    }
    let message = screen
        .find("KELIR_TEST_PANIC: injected panic")
        .unwrap_or_else(|| panic!("no panic message: {screen:?}"));
    // The teardown ran: bracketed paste was turned off after being turned on,
    // before the message was printed. (Cursor visibility is a WinAPI call on
    // Windows, so it is not in the byte stream; the live drive in
    // `scripts/live/m2_status_check.sh` checks the shell is usable after an
    // exit, and `a_ctrl_c...`/`the_tui_runs_a_turn_in_a_pty` check the clean
    // path.)
    let paste_on = screen.rfind("\u{1b}[?2004h").expect("paste was never on");
    let paste_off = screen
        .rfind("\u{1b}[?2004l")
        .expect("bracketed paste left on");
    assert!(
        paste_on < paste_off && paste_off < message,
        "the teardown did not run before the panic message: {screen:?}"
    );
}

/// Opening the help panel must not leave a hidden composer taking input.
#[tokio::test]
async fn shortcut_sheet_keeps_the_draft_and_ignores_keys_until_closed() {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("PARROT", 0)))]).await;
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "provider = \"openrouter\"\nmodel = \"test/model\"\n",
    )
    .unwrap();
    let state = temp.path().join("state");
    let base = mock.base_url();
    // Windows ConPTY + crossterm reads Win32 key records, not CSI-u bytes;
    // a bare ESC closes the panel there.
    let close: &[u8] = if cfg!(windows) {
        b"do not send\r\x1b".as_slice()
    } else {
        b"do not send\r\x1b[27u".as_slice()
    };
    let run = tokio::task::spawn_blocking(move || {
        drive_pty_in_idle_or_turn(
            cwd,
            config,
            state,
            base,
            Some(b"hello there"),
            b"draft: \x1bOP",
            vec!["PARROT".into()],
            PtyInput {
                submit: b"\r",
                message_echo: "hello there",
                panel: Some(("Write & steer", close, "› draft:")),
            },
        )
    })
    .await
    .unwrap();
    let log = std::fs::read_to_string(run.session_dir.join("events.jsonl")).unwrap();
    let prompts: Vec<_> = log
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["type"] == "user")
        .collect();
    assert_eq!(
        prompts.len(),
        1,
        "the panel must not submit a second prompt"
    );
    assert_eq!(prompts[0]["text"], "draft: hello there");
}

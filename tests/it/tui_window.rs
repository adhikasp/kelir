//! TUI banner and window-size tests.
#![allow(clippy::pedantic, clippy::nursery)]

use std::time::Duration;

use crate::support::{Mock, Reply, sse, text_turn};

use super::tui_output::plain;
use super::tui_pty::{drive_idle_in_a_pty, drive_idle_with_preamble, drive_in_a_pty};

/// F-window: the banner stays silent about the window the provider answered,
/// and says one dim line when the start could not read the list — because that
/// fallback silently sets the compaction threshold (STEER-1 review N4). A list
/// endpoint that answers 503 is the offline case, made deterministic here.
#[tokio::test]
async fn the_tui_banner_names_a_window_only_when_it_fell_back() {
    let mock = Mock::start_with_models(
        vec![Reply::Sse(sse(&text_turn("PARROT", 0)))],
        crate::support::ModelsAnswer::http(503, "later"),
    )
    .await;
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
            vec![
                "window 128000 tokens (default)".into(),
                "the model list: http 503".into(),
                "PARROT".into(),
            ],
        )
    })
    .await
    .expect("the pty driver");

    assert_eq!(run.code, 0, "screen: {:?}", run.screen);
    // One line, not two: the same fallback is never announced twice.
    let screen = plain(&run.screen);
    assert_eq!(
        screen.matches("window 128000 tokens").count(),
        1,
        "one fallback line: {:?}",
        run.screen
    );
}

/// A metadata fetch that lands after the start's grace must still be applied to
/// an *idle* session: an idle `--keep`/TUI session used to poll the fetch once
/// and then block on the verb channel, so a slow answer was never applied until
/// a turn began — `state`, and the banner's note about a fallback, stayed on
/// "fetching" for as long as nobody typed. The list here answers 503 after 1.5 s
/// (well past the 250 ms start grace), so the only way its line reaches the
/// screen is the idle loop applying it by itself.
#[tokio::test]
async fn a_slow_list_is_applied_to_an_idle_tui_session() {
    let mock = Mock::start_with_models(
        Vec::new(),
        crate::support::ModelsAnswer::http(503, "later").slow(Duration::from_millis(1500)),
    )
    .await;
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
        // Nothing is typed but `/quit`: the session only idles. The line's form
        // is not the point (the banner's if the answer beat the grace, the `»`
        // one if it did not); that it appears at all while idle is.
        drive_idle_in_a_pty(
            cwd,
            config,
            state,
            base_url,
            vec![
                "window 128000 tokens (default)".into(),
                "the model list: http 503".into(),
            ],
        )
    })
    .await
    .expect("the pty driver");

    let screen = &run.screen;
    let plain_screen = plain(screen);
    assert!(
        plain_screen.matches("window 128000 tokens").count() == 1,
        "the late answer is applied once, while idle: {screen:?}"
    );
}

/// F-window: a `/model` swap announces the window it moved to, once, on the
/// line above the editor — the banner has no window line to update, so without
/// this a person would never learn the compaction threshold changed.
#[tokio::test]
async fn a_model_swap_announces_the_new_window() {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("ok", 0)))]).await;
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let config = temp.path().join("config.toml");
    // A configured window for the *start* model, so the swap has a number to
    // move away from; the new model comes from the mock's list (200000).
    std::fs::write(
        &config,
        "provider = \"openrouter\"\nmodel = \"test/model\"\n[model_windows]\n\"test/model\" = 64000\n",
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
            b"/model anthropic/claude-sonnet-4.5\r",
            vec![
                "» model anthropic/claude-sonnet-4.5".into(),
                "» window 200000 tokens (".into(),
            ],
        )
    })
    .await
    .expect("the pty driver");

    assert_eq!(run.code, 0, "screen: {:?}", run.screen);
    let screen = &run.screen;
    // The source is `cache` or `api` depending on whether the swap's fetch had
    // landed; the point is that the number is said at all, once.
    let plain_screen = plain(screen);
    assert!(
        plain_screen.matches("» window 200000 tokens").count() == 1,
        "the swap's window is announced, once: {screen:?}"
    );
}

/// The fetch that lands *after* the session started must reach the `/model`
/// popup: the start seeded it from an empty cache, the answer arrives while the
/// line already holds `/model `, and the rows appear without a keystroke. This
/// is the wiring the unit tests cannot see (session -> Live::Models -> App ->
/// catalogue).
#[tokio::test]
async fn a_landed_list_reaches_the_model_popup() {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("ok", 0)))]).await;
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
        drive_idle_with_preamble(
            cwd,
            config,
            state,
            base_url,
            b"/model ",
            vec![
                // The mock's list, with the metadata the popup shows beside it.
                "openrouter/anthropic/claude-sonnet-4.5".into(),
                "200k ctx".into(),
            ],
        )
    })
    .await
    .expect("the pty driver");

    assert_eq!(run.code, 0, "screen: {:?}", run.screen);
    assert!(
        run.screen.contains("tools"),
        "the metadata column is missing: {:?}",
        run.screen
    );
}

/// The swap a person actually types: `/model tinsel-alpha` from a session on `opencode-go`, whose
/// list does not name it. The line that says where it went is the only place the move is visible,
/// so it is what the terminal must show — the provider and the list's own id, in one note.
#[tokio::test]
async fn a_swap_that_moves_providers_says_so_on_the_screen() {
    let mock = Mock::start_with_models(
        vec![Reply::Sse(sse(&text_turn("ok", 0)))],
        crate::support::ModelsAnswer::ok(
            r#"{"data":[{"id":"deepseek-v4.1-flash","context_length":1048576,"supported_parameters":["tools"]}]}"#,
        ),
    )
    .await;
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "provider = \"opencode-go\"\nmodel = \"deepseek-v4.1-flash\"\n",
    )
    .unwrap();
    let state = temp.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    // OpenRouter's cached list, keyed by the endpoint the session will use for it: the mock's URL,
    // because the stand-in base URL applies to every provider a session resolves.
    let base_url = mock.base_url();
    let endpoint = kelir::provider::models::endpoint_id("openrouter", &base_url);
    let cache = kelir::provider::models::Cache::new(
        "openrouter",
        &base_url,
        vec![kelir::provider::models::ModelInfo {
            id: "stealth/tinsel-alpha".into(),
            context: Some(1_000_000),
            tools: Some(true),
            ..Default::default()
        }],
        kelir::provider::models::now_ms(),
    );
    kelir::provider::models::store_in(&state, &cache).expect("write the openrouter list");
    assert!(kelir::provider::models::cache_path_in(&state, &endpoint).exists());

    let run = tokio::task::spawn_blocking(move || {
        drive_in_a_pty(
            cwd,
            config,
            state,
            base_url,
            b"/model tinsel-alpha\r",
            vec![
                "opencode-go does not list tinsel-alpha".into(),
                "stealth/tinsel-alpha on openrouter".into(),
            ],
        )
    })
    .await
    .expect("the pty driver");

    assert_eq!(run.code, 0, "screen: {:?}", run.screen);
    // The session's own log says where the swap went, on the step it applied at.
    let log = std::fs::read_to_string(run.session_dir.join("events.jsonl")).unwrap_or_default();
    let line = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| event["type"] == "step_started" && event["provider"] == "openrouter")
        .unwrap_or_else(|| panic!("no step on the new provider: {log}"));
    assert_eq!(line["model"], "stealth/tinsel-alpha");
}

//! End-to-end: `--model` and `--provider` pick one target on a start and on a resume.
//!
//! The real binary runs against the scripted mock. `--model provider/model` is one
//! command for both; a bare `--model` is resolved against the providers' cached lists
//! (the mock's `GET /models`); a resume takes the log's target unless a flag names
//! another, and `--provider` alone keeps the model.

// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

use crate::support::*;
use serde_json::Value;

/// The `(provider, model)` the log's last `step_started` records.
fn last_step(log: &[Value]) -> (String, String) {
    let step = log
        .iter()
        .rev()
        .find(|event| event["type"] == "step_started")
        .expect("a step was recorded");
    (
        step["provider"].as_str().unwrap().to_string(),
        step["model"].as_str().unwrap().to_string(),
    )
}

/// One `--model provider/model` carries both: the log records the provider
/// `--provider` would have chosen and the model exactly as typed.
#[tokio::test]
async fn a_qualified_model_flag_sets_provider_and_model_together() {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("ok", 0)))]).await;
    let run = run_task(
        &mock,
        &["run", "--json", "--model", "opencode-go/go/model", "hi"],
        &[],
        None,
        "",
    )
    .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert_eq!(run.one_event("session_started")["provider"], "opencode-go");
    assert_eq!(
        last_step(&run.events),
        ("opencode-go".to_string(), "go/model".to_string())
    );
}

/// A bare `--model` resolves from the cached list: the model the current provider
/// does not name moves to the provider that does, and the start says so on stderr.
#[tokio::test]
async fn a_bare_model_flag_moves_to_the_provider_that_lists_it() {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("ok", 0)))]).await;
    let sandbox = Sandbox::new("");
    // Warm the cache with a `models` call, the way the list is there before a start.
    let listed = sandbox
        .kelir(
            &mock.base_url(),
            &["models", "--provider", "openrouter"],
            &[],
        )
        .await;
    assert_eq!(listed.code, 0, "stderr: {}", listed.stderr);

    let run = sandbox
        .kelir(
            &mock.base_url(),
            &["run", "--json", "--model", "claude-sonnet-4.5", "hi"],
            &[],
        )
        .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert_eq!(
        last_step(&sandbox.log(&sandbox.only_session())),
        (
            "openrouter".to_string(),
            "anthropic/claude-sonnet-4.5".to_string()
        ),
        "the list's own id, on the provider that lists it"
    );
    assert!(
        run.stderr.contains("→ anthropic/claude-sonnet-4.5"),
        "stderr: {}",
        run.stderr
    );
}

/// `--provider` alone keeps the configured model: the provider is the only thing said.
#[tokio::test]
async fn a_provider_flag_alone_keeps_the_model() {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("ok", 0)))]).await;
    let run = run_task(
        &mock,
        &["run", "--json", "--provider", "opencode-go", "hi"],
        &[],
        None,
        "",
    )
    .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert_eq!(
        last_step(&run.events),
        ("opencode-go".to_string(), "test/model".to_string())
    );
}

/// A resume takes the log's target unless a flag names another: `--model` on a
/// resume changes what the next step asks, and the log keeps its history.
#[tokio::test]
async fn a_resume_takes_the_model_flag_over_the_log() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn("first", 0))),
        Reply::Sse(sse(&text_turn("second", 0))),
    ])
    .await;
    let sandbox = Sandbox::new("");
    let first = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    assert_eq!(first.code, 0, "stderr: {}", first.stderr);
    let id = sandbox.only_session();

    let second = sandbox
        .kelir(
            &mock.base_url(),
            &[
                "run",
                "--json",
                "--resume",
                id.as_str(),
                "--model",
                "openrouter/anthropic/claude-sonnet-4.5",
                "and now the rest",
            ],
            &[],
        )
        .await;
    assert_eq!(second.code, 0, "stderr: {}", second.stderr);
    let log = sandbox.log(&id);
    assert_eq!(
        last_step(&log),
        (
            "openrouter".to_string(),
            "anthropic/claude-sonnet-4.5".to_string()
        )
    );
    // The first turn's own record is still the old model.
    let first_step = log
        .iter()
        .find(|event| event["type"] == "step_started")
        .unwrap();
    assert_eq!(first_step["model"], "test/model");
}

/// `--provider` alone on a resume moves the log's model to the new provider.
#[tokio::test]
async fn a_resume_moves_the_logs_model_to_a_new_provider() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn("first", 0))),
        Reply::Sse(sse(&text_turn("second", 0))),
    ])
    .await;
    let sandbox = Sandbox::new("");
    let first = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    assert_eq!(first.code, 0, "stderr: {}", first.stderr);
    let id = sandbox.only_session();

    let second = sandbox
        .kelir(
            &mock.base_url(),
            &[
                "run",
                "--json",
                "--resume",
                id.as_str(),
                "--provider",
                "opencode-go",
                "and now the rest",
            ],
            &[],
        )
        .await;
    assert_eq!(second.code, 0, "stderr: {}", second.stderr);
    assert_eq!(
        last_step(&sandbox.log(&id)),
        ("opencode-go".to_string(), "test/model".to_string())
    );
}

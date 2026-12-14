//! End-to-end: `kelir models` against the scripted mock provider.

// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

use crate::support::*;
use serde_json::Value;

fn ids(value: &Value) -> Vec<String> {
    let mut ids: Vec<String> = value["providers"][0]["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["id"].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn models_lists_filters_and_caches_provider_lists() {
    let mock = Mock::start(vec![]).await;
    let sandbox = Sandbox::new("");

    let first = sandbox
        .kelir(
            &mock.base_url(),
            &["models", "--provider", "openrouter", "--json"],
            &[],
        )
        .await;
    assert_eq!(first.code, 0, "stderr: {}", first.stderr);
    let value: Value = serde_json::from_str(first.stdout.trim()).expect("models json");
    assert_eq!(value["type"], "models");
    assert_eq!(value["ok"], true);
    assert_eq!(value["providers"][0]["provider"], "openrouter");
    assert_eq!(value["providers"][0]["source"], "api");
    assert!(ids(&value).contains(&"test/model".to_string()));
    assert_eq!(mock.models_requests(), 1);

    // A positional word filters, and the cached list answers without the network.
    let text = sandbox
        .kelir(
            &mock.base_url(),
            &["models", "claude", "--provider", "openrouter"],
            &[],
        )
        .await;
    assert_eq!(text.code, 0, "stderr: {}", text.stderr);
    assert!(
        text.stdout.contains("anthropic/claude-sonnet-4.5"),
        "{}",
        text.stdout
    );
    assert!(!text.stdout.contains("test/model"), "{}", text.stdout);
    assert_eq!(mock.models_requests(), 1, "the cached list should answer");

    // `--refresh` asks the provider again.
    let refreshed = sandbox
        .kelir(
            &mock.base_url(),
            &["models", "--provider", "openrouter", "--json", "--refresh"],
            &[],
        )
        .await;
    assert_eq!(refreshed.code, 0, "stderr: {}", refreshed.stderr);
    let value: Value = serde_json::from_str(refreshed.stdout.trim()).expect("models json");
    assert_eq!(value["providers"][0]["source"], "api");
    assert_eq!(mock.models_requests(), 2);

    // Repeated `--filter` terms all have to match, case-insensitively.
    let filtered = sandbox
        .kelir(
            &mock.base_url(),
            &[
                "models",
                "--provider",
                "openrouter",
                "--json",
                "--filter",
                "DEEPSEEK",
                "--filter",
                "flash",
            ],
            &[],
        )
        .await;
    assert_eq!(filtered.code, 0, "stderr: {}", filtered.stderr);
    let value: Value = serde_json::from_str(filtered.stdout.trim()).expect("models json");
    assert_eq!(ids(&value), vec!["deepseek/deepseek-v4.1-flash-1017"]);
}

#[tokio::test]
async fn models_filters_by_vision_and_tools() {
    let mock = Mock::start_with_models(
        vec![],
        ModelsAnswer::ok(
            r#"{"data":[
              {"id":"vision/free","context_length":32000,"supported_parameters":["vision","tools"]},
              {"id":"text/cheap","context_length":8000,"supported_parameters":["tools"]},
              {"id":"bare/vision","architecture":{"input_modalities":["text","image"]}}
            ]}"#,
        ),
    )
    .await;
    let sandbox = Sandbox::new("");

    let vision = sandbox
        .kelir(
            &mock.base_url(),
            &["models", "--provider", "openrouter", "--json", "--vision"],
            &[],
        )
        .await;
    assert_eq!(vision.code, 0, "stderr: {}", vision.stderr);
    let value: Value = serde_json::from_str(vision.stdout.trim()).expect("models json");
    assert_eq!(ids(&value), vec!["bare/vision", "vision/free"]);

    let tools = sandbox
        .kelir(
            &mock.base_url(),
            &["models", "--provider", "openrouter", "--json", "--tools"],
            &[],
        )
        .await;
    assert_eq!(tools.code, 0, "stderr: {}", tools.stderr);
    let value: Value = serde_json::from_str(tools.stdout.trim()).expect("models json");
    assert_eq!(ids(&value), vec!["text/cheap", "vision/free"]);

    let both = sandbox
        .kelir(
            &mock.base_url(),
            &[
                "models",
                "--provider",
                "openrouter",
                "--json",
                "--vision",
                "--tools",
            ],
            &[],
        )
        .await;
    assert_eq!(both.code, 0, "stderr: {}", both.stderr);
    let value: Value = serde_json::from_str(both.stdout.trim()).expect("models json");
    assert_eq!(ids(&value), vec!["vision/free"]);
}

#[tokio::test]
async fn models_rejects_an_unknown_provider_with_exit_2() {
    let mock = Mock::start(vec![]).await;
    let sandbox = Sandbox::new("");
    let run = sandbox
        .kelir(&mock.base_url(), &["models", "--provider", "nope"], &[])
        .await;
    assert_eq!(run.code, 2, "stdout: {} stderr: {}", run.stdout, run.stderr);
    assert!(
        run.stderr.contains("unknown provider `nope`"),
        "{}",
        run.stderr
    );
}

#[tokio::test]
async fn models_reports_a_failed_fetch_and_exits_1() {
    let mock = Mock::start_with_models(vec![], ModelsAnswer::http(503, "down")).await;
    let sandbox = Sandbox::new("");
    let run = sandbox
        .kelir(
            &mock.base_url(),
            &["models", "--provider", "openrouter", "--json"],
            &[],
        )
        .await;
    assert_eq!(run.code, 1, "stdout: {} stderr: {}", run.stdout, run.stderr);
    let value: Value = serde_json::from_str(run.stdout.trim()).expect("models json");
    assert_eq!(value["ok"], false);
    assert_eq!(value["providers"][0]["ok"], false);
    assert_eq!(value["providers"][0]["source"], "error");
    assert!(
        value["providers"][0]["error"]
            .as_str()
            .unwrap()
            .contains("http 503"),
        "{value}"
    );
}

//! End-to-end: `kelir models` against the scripted mock provider.

// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

use crate::support::*;
use serde_json::{Value, json};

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

#[tokio::test]
async fn custom_compatible_endpoint_uses_configured_headers_for_discovery_and_streaming() {
    let mock = Mock::start_routed(vec![], |r| {
        if r.header("api-key") != Some("fixture-compat-key")
            || r.header("authorization").is_some()
            || r.header("x-tenant") != Some("workspace-a")
            || r.headers
                .iter()
                .filter(|(key, _)| key == "user-agent")
                .count()
                != 1
            || r.header("user-agent") != Some("compat-integration")
        {
            return Some(Reply::Http(401, "incorrect headers".into()));
        }
        match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/v1/models?api-version=example") => Some(Reply::Http(
                200,
                serde_json::json!({"data":[{"id":"test/model","context_length":32768}]})
                    .to_string(),
            )),
            ("POST", "/v1/chat/completions?api-version=example") => {
                assert!(r.body.get("stream_options").is_none());
                assert!(r.body.get("reasoning_effort").is_none());
                Some(Reply::Sse(sse(&text_turn("compatible", 0))))
            }
            _ => Some(Reply::Http(404, "incorrect route".into())),
        }
    })
    .await;
    let sandbox = Sandbox::new(&format!(
        r#"
[providers.local]
base_url = "{}/chat/completions?api-version=example"
key_env = "COMPAT_KEY"
key_header = "Api-Key"
reasoning_effort = "none"
include_stream_usage = false
extra_headers = {{ "X-Tenant" = "workspace-a", "User-Agent" = "compat-integration" }}
"#,
        mock.base_url()
    ));
    let env = [("COMPAT_KEY", "fixture-compat-key")];
    let models = sandbox
        .kelir(
            "",
            &["models", "--provider", "local", "--refresh", "--json"],
            &env,
        )
        .await;
    assert_eq!(models.code, 0, "{}", models.stderr);
    let value: Value = serde_json::from_str(models.stdout.trim()).unwrap();
    assert_eq!(ids(&value), vec!["test/model"]);
    let run = sandbox
        .kelir("", &["run", "--provider", "local", "--json", "go"], &env)
        .await;
    assert_eq!(run.code, 0, "{} {}", run.stdout, run.stderr);
    assert!(run.stdout.contains("compatible"));
    assert!(
        mock.requests()
            .iter()
            .any(|r| r.path == "/v1/chat/completions?api-version=example")
    );
}

#[tokio::test]
async fn custom_headers_do_not_follow_redirects_or_leak_in_provider_errors() {
    let other = Mock::start(vec![]).await;
    let target = format!("{}/chat/completions", other.base_url());
    let mock = Mock::start(vec![
        Reply::HttpWith(307, vec![("location".into(), target)], String::new()),
        Reply::Http(400, "echo: fixture-compat-key fixture-extra-value".into()),
    ])
    .await;
    let cfg = r#"
provider = "local"
[providers.local]
key_env = "COMPAT_KEY"
key_header = "X-Api-Key"
key_prefix = "Token "
extra_headers = { "X-Gateway-Key" = "fixture-extra-value" }
"#;
    let env = [("COMPAT_KEY", "fixture-compat-key")];
    let run = run_task(&mock, &["run", "--json", "go"], &env, None, cfg).await;
    assert_ne!(run.code, 0);
    assert_eq!(other.request_count(), 0);
    assert_eq!(
        mock.requests()[0].header("x-api-key"),
        Some("Token fixture-compat-key")
    );

    let run = run_task(&mock, &["run", "--json", "go"], &env, None, cfg).await;
    assert_ne!(run.code, 0);
    for output in [&run.stdout, &run.stderr] {
        assert!(!output.contains("fixture-compat-key"));
        assert!(!output.contains("fixture-extra-value"));
    }
    let encoded = serde_json::to_string(&run.events).unwrap();
    assert!(encoded.contains("[redacted]"));
    assert!(!encoded.contains("fixture-compat-key"));
    assert!(!encoded.contains("fixture-extra-value"));
}

/// A body this large is sent from the session log, once; a redirect that wants it again gets all of
/// it again.
#[tokio::test]
async fn a_large_request_follows_a_redirect_with_its_whole_body() {
    let other = Mock::start(vec![Reply::Sse(sse(&text_turn("arrived", 0)))]).await;
    let target = format!("{}/chat/completions", other.base_url());
    let mut talk = vec![delta(&"a long \"answer\" \u{e9}\n".repeat(80_000))];
    talk.extend(tool_turn("c1", "bash", &json!({"command": "true"})));
    let away = || {
        Reply::HttpWith(
            307,
            vec![("location".into(), target.clone())],
            String::new(),
        )
    };
    let mock = Mock::start(vec![Reply::Sse(sse(&talk)), away(), away()]).await;
    let run = run_task(&mock, &["run", "--json", "go"], &[], None, "").await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stdout.contains("arrived"));
    let sent = &mock.requests()[1].raw_body;
    assert!(sent.len() > 1 << 20, "{} bytes", sent.len());
    let received = &other.requests()[0].raw_body;
    assert!(
        received == sent,
        "{} of {} bytes",
        received.len(),
        sent.len()
    );
}

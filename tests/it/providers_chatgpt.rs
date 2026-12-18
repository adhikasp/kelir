//! Public CLI contract, without a real account or external provider traffic.

use crate::support::{Mock, run_task};

#[tokio::test]
async fn chatgpt_requires_kelirs_own_login_and_never_falls_back_to_an_api_key() {
    let mock = Mock::start(vec![]).await;
    let run = run_task(
        &mock,
        &[
            "run",
            "--ask",
            "--provider",
            "chatgpt",
            "--model",
            "fixture",
            "hi",
        ],
        &[("OPENAI_API_KEY", "already-not-a-real-key")],
        None,
        "",
    )
    .await;
    assert_ne!(run.code, 0);
    assert!(run.stderr.contains("kelir auth login"), "{}", run.stderr);
    assert!(!run.stderr.contains("already-not-a-real-key"));
    assert_eq!(mock.request_count(), 0);
}

#[tokio::test]
async fn chatgpt_rejects_a_custom_endpoint() {
    let mock = Mock::start(vec![]).await;
    let run = run_task(
        &mock,
        &[
            "run",
            "--ask",
            "--provider",
            "chatgpt",
            "--model",
            "fixture",
            "hi",
        ],
        &[],
        None,
        "[providers.chatgpt]\nbase_url = 'http://127.0.0.1:1234/v1'\n",
    )
    .await;
    assert_eq!(run.code, 2);
    assert!(
        run.stderr.contains("cannot be overridden"),
        "{}",
        run.stderr
    );
    assert_eq!(mock.request_count(), 0);
}

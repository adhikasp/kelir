use super::*;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

const FIXTURE_TOKEN: &str = "local-fixture-not-a-real-token";

async fn fixture(
    response: String,
    status: &str,
    content_type: &str,
) -> (Client, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let headers = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.len()
    );
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut data = Vec::new();
        let mut buf = [0; 8192];
        loop {
            let bytes = stream.read(&mut buf).await.unwrap();
            assert!(bytes > 0);
            data.extend_from_slice(&buf[..bytes]);
            if let Some(i) = data.windows(4).position(|x| x == b"\r\n\r\n") {
                let head = std::str::from_utf8(&data[..i])
                    .unwrap()
                    .to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .map_or(0, |length| length.parse::<usize>().unwrap());
                if data.len() >= i + 4 + length {
                    break;
                }
            }
        }
        stream.write_all(headers.as_bytes()).await.unwrap();
        stream.write_all(response.as_bytes()).await.unwrap();
        String::from_utf8(data).unwrap()
    });
    let mut cfg = config_template();
    cfg.base_url = crate::provider::settings::CHATGPT_BASE_URL.into();
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    (
        Client {
            http,
            cfg,
            chatgpt_account: Some("fixture".into()),
            chatgpt_fixture: Some(ChatGptFixture {
                base,
                token: FIXTURE_TOKEN.into(),
            }),
            session_id: "fixture-session".into(),
            cache_ttl: None,
        },
        task,
    )
}

fn config_template() -> ProviderConfig {
    use std::collections::BTreeMap;
    ProviderConfig {
        kind: ProviderKind::ChatGpt,
        base_url: crate::provider::settings::CHATGPT_BASE_URL.into(),
        key_env: None,
        key: Some("never-used-other-credential".into()),
        key_cmd: None,
        refresh_cmd: None,
        key_origin: None,
        key_expires_at_ms: None,
        key_header: None,
        key_prefix: None,
        extra_headers: BTreeMap::new(),
        reasoning_field: None,
        reasoning_effort: None,
        reasoning_effort_explicit: false,
        send_reasoning: false,
        include_stream_usage: true,
        session_header: None,
        max_concurrent_requests: None,
    }
}

fn events(values: &[Value]) -> String {
    values.iter().map(|v| format!("data: {v}\n\n")).collect()
}

#[tokio::test]
async fn responses_posts_stateless_history_and_only_its_oauth_bearer() {
    let body = events(&[
        json!({"type":"response.output_text.delta","delta":"Done"}),
        json!({"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"Done"}]}]}}),
    ]);
    let (cli, server) = fixture(body, "200 OK", "text/event-stream").await;
    let message = ChatMessage::user("fixture prompt");
    let mut request = cli.build("fixture-model", &[message], &[]);
    // An erroneous or malicious BuiltRequest cannot redirect or add its own credential.
    request.url = "http://127.0.0.1:1/unrelated".into();
    request
        .headers
        .push(("authorization".into(), "Bearer unintended".into()));
    let mut deltas = Vec::new();
    let answer = cli
        .stream_with(&request, &mut |delta| deltas.push(delta))
        .await
        .unwrap();
    assert_eq!(answer.text, "Done");
    assert_eq!(deltas, [Delta::Text("Done".into())]);
    let wire = server.await.unwrap();
    assert!(wire.starts_with("POST /responses "));
    assert!(wire.contains(&format!("authorization: Bearer {FIXTURE_TOKEN}")));
    assert!(!wire.contains("unintended"));
    assert!(!wire.contains("never-used-other-credential"));
    let body: Value = serde_json::from_str(wire.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(
        body,
        json!({"model":"fixture-model","input":[{"role":"user","content":"fixture prompt"}],"store":false,"stream":true})
    );
}

#[tokio::test]
async fn models_use_the_accounts_visible_catalogue_and_display_names() {
    let payload = json!({"models":[{"visibility":"list","slug":"m2","display_name":"Visible"},{"visibility":"hidden","slug":"secret"},{"visibility":"list","slug":"m1"}]});
    let (cli, server) = fixture(payload.to_string(), "200 OK", "application/json").await;
    let models = cli.models().await.unwrap();
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["m2", "m1"]
    );
    assert_eq!(models[0].display_name.as_deref(), Some("Visible"));
    let wire = server.await.unwrap();
    assert!(wire.starts_with("GET /models "));
    assert!(wire.contains(&format!("authorization: Bearer {FIXTURE_TOKEN}")));
}

#[tokio::test]
async fn a_plan_limit_pauses_instead_of_retrying_and_discards_provider_details() {
    let body = json!({"error":{"code":"subscription_sharing_usage_limit_exceeded","message":FIXTURE_TOKEN}});
    let (cli, server) = fixture(
        body.to_string(),
        "429 Too Many Requests",
        "application/json",
    )
    .await;
    let error = cli
        .stream(&cli.build("fixture-model", &[], &[]))
        .await
        .unwrap_err();
    assert!(!error.retryable);
    assert_eq!(error.status, Some(429));
    assert!(error.message.contains(siwc::USAGE_URL));
    assert!(!error.message.contains(FIXTURE_TOKEN));
    let _ = server.await.unwrap();
}

#[tokio::test]
async fn replayed_tool_marker_preserves_unicode_suffix_and_terminal_usage() {
    let marker = json!({"type":"response.output_item.added","output_index":1,"item":{
        "type":"function_call","call_id":"call_1","name":"read"}});
    let body = events(&[
        json!({"type":"response.output_text.delta","delta":"Café☕"}),
        marker.clone(),
        marker,
        json!({"type":"response.completed","response":{"usage":{"input_tokens":7,"output_tokens":3},"output":[
            {"type":"message","content":[{"type":"output_text","text":"Café☕ selesai 🐱"}]},
            {"type":"function_call","call_id":"call_1","name":"read","arguments":"{}"}
        ]}}),
    ]);
    let (cli, server) = fixture(body, "200 OK", "text/event-stream").await;
    let mut deltas = Vec::new();
    let answer = cli
        .stream_with(&cli.build("fixture-model", &[], &[]), &mut |d| {
            deltas.push(d)
        })
        .await
        .unwrap();
    assert_eq!(answer.text, "Café☕ selesai 🐱");
    assert_eq!(
        deltas,
        [
            Delta::Text("Café☕".into()),
            Delta::Tool("read".into()),
            Delta::Text(" selesai 🐱".into())
        ]
    );
    assert_eq!(answer.tool_calls().len(), 1);
    assert_eq!(answer.tool_calls()[0].id, "call_1");
    let usage = answer.usage.unwrap();
    assert_eq!((usage.prompt_tokens, usage.completion_tokens), (7, 3));
    let _ = server.await.unwrap();
}

use std::future::poll_fn;
use std::path::Path;

use serde_json::json;

use super::*;
use crate::log::event::{EventBody, LogEvent, Payload, read_events};
use crate::provider::chat::{ApiToolCall, ChatMessage, ImagePart};

/// `text` as the log hands it back: a slice when it is long.
fn logged(dir: &Path, text: &str) -> Text {
    let path = dir.join("events.jsonl");
    let started = json!({"v": 1, "seq": 1, "ts": "2026-01-01T00:00:00.000Z",
        "type": "session_started", "id": "ses_01", "format": 1, "parent": null, "depth": 0,
        "cwd": "/tmp", "os": "linux", "kelir_version": "0.1.0", "provider": "p", "model": "m",
        "system": {"text": "you are kelir", "hash": "abc"}, "sources": [], "tools": ["bash"]});
    let user = EventBody::User {
        text: text.into(),
        from: "cli".into(),
        delivery: "now".into(),
        attachments: vec![],
    };
    let user = serde_json::to_string(&LogEvent::new(2, user)).unwrap();
    std::fs::write(&path, format!("{started}\n{user}\n")).unwrap();
    let events = read_events(&path).unwrap().events;
    let EventBody::User { text, .. } = &events[1].body else {
        panic!("{events:?}");
    };
    assert!(matches!(text, Payload::Logged(_)), "{text:?}");
    Text::of(text, "[source: file a\"b]\n", dir).unwrap()
}

fn long_text() -> String {
    "tab\t quote\" slash\\ é \u{1F600} \u{1} line\n".repeat(200)
}

/// Every message shape there is, once.
fn messages(dir: &Path) -> Vec<ChatMessage> {
    let call = ApiToolCall {
        id: "c1".into(),
        name: "bash".into(),
        arguments: r#"{"command":"ls"}"#.into(),
    };
    let image = ImagePart::png("data:image/png;base64,dGVzdA==");
    vec![
        ChatMessage::system("sys \"quoted\""),
        ChatMessage::user(logged(dir, &long_text())),
        ChatMessage::user_with_images("look", vec![image.clone(), image.clone()]),
        ChatMessage::user_with_images("", vec![image]),
        ChatMessage::assistant("", vec![call.clone(), call]).with_reasoning("because"),
        ChatMessage::tool("c1", "out\n"),
        ChatMessage::assistant("done", Vec::new()),
    ]
}

fn body(dir: &Path, reasoning_key: Option<&str>) -> Body {
    let mut list = Rope::default();
    for message in messages(dir) {
        if !list.is_empty() {
            list.raw(",");
        }
        message.write(&mut list, reasoning_key);
    }
    let mut body = Body::new("messages", vec![json!({"lead": true})], list);
    body.set("model", json!("m"));
    body.set("a", json!([1, {"b": null}]));
    body.set("stream", json!(true));
    body
}

async fn streamed(body: &Body) -> io::Result<Vec<u8>> {
    let mut stream = body.stream();
    let mut out = Vec::new();
    loop {
        let hint = http_body::Body::size_hint(&stream).exact().unwrap();
        let next = poll_fn(|cx| http_body::Body::poll_frame(Pin::new(&mut stream), cx)).await;
        let Some(frame) = next else {
            assert_eq!(hint, 0);
            return Ok(out);
        };
        let data = frame?.into_data().unwrap();
        assert!(!data.is_empty());
        assert!(data.len() as u64 <= hint);
        out.extend_from_slice(&data);
    }
}

/// The bytes are the ones `serde_json` writes for the same value, whatever key the provider wants
/// reasoning under, so a prefix that was cached before stays cached.
#[tokio::test]
async fn the_bytes_are_those_of_the_same_json_value() {
    let dir = tempfile::tempdir().unwrap();
    for key in [
        None,
        Some("a"),
        Some("reasoning"),
        Some("thinking"),
        Some("role"),
    ] {
        let body = body(dir.path(), key);
        let bytes = body.to_bytes().unwrap();
        let value = body.to_value().unwrap();
        assert_eq!(
            String::from_utf8(bytes.clone()).unwrap(),
            value.to_string(),
            "{key:?}"
        );
        assert_eq!(body.measure().0, bytes.len() as u64);
        assert_eq!(streamed(&body).await.unwrap(), bytes);
        let list = &value["messages"];
        assert_eq!(list[0], json!({"lead": true}));
        assert_eq!(
            list[2]["content"],
            json!("[source: file a\"b]\n".to_string() + &long_text())
        );
        assert_eq!(
            list[3]["content"][0],
            json!({"type": "text", "text": "look"})
        );
        assert_eq!(list[3]["content"].as_array().unwrap().len(), 3);
        assert_eq!(list[4]["content"].as_array().unwrap().len(), 1);
        assert!(list[5].get("content").is_none());
        assert_eq!(list[5]["tool_calls"][1]["function"]["name"], "bash");
        if let Some(key) = key {
            assert_eq!(list[5][key], "because");
        }
    }
}

#[tokio::test]
async fn a_large_body_is_streamed_in_small_chunks() {
    let mut list = Rope::default();
    list.string(&"x".repeat(3 * 1024 * 1024));
    let body = Body::new("input", Vec::new(), list);
    assert!(body.to_http().unwrap().1, "sent from the log, once");
    let mut stream = body.stream();
    let mut total = 0;
    while let Some(frame) =
        poll_fn(|cx| http_body::Body::poll_frame(Pin::new(&mut stream), cx)).await
    {
        let len = frame.unwrap().into_data().unwrap().len();
        assert!(len <= 2 * CHUNK, "{len}");
        total += len as u64;
    }
    assert_eq!(total, body.measure().0);
}

#[test]
fn the_fingerprint_follows_the_content() {
    let dir = tempfile::tempdir().unwrap();
    let one = body(dir.path(), None);
    assert_eq!(one.measure(), body(dir.path(), None).measure());
    let mut other = one.clone();
    other.set("model", json!("n"));
    assert_ne!(one.measure().1, other.measure().1);
    assert_ne!(
        one.measure().1,
        body(dir.path(), Some("reasoning")).measure().1
    );
}

/// A log edited behind kelir's back must fail the request, not send different words.
#[tokio::test]
async fn a_changed_log_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let body = body(dir.path(), None);
    let path = dir.path().join("events.jsonl");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replacen("quote", "QUOTE", 1)).unwrap();
    assert!(body.to_bytes().is_err());
    assert!(streamed(&body).await.is_err());
}

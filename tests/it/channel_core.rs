//! M10 end-to-end: `kelir channel` against a fake channel MCP server and a
//! scripted mock provider. Real processes, in the test's TreeGuard: a failing
//! test cannot leave a server or a channel driver behind.

// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

fn python() -> &'static str {
    if cfg!(windows) { "python" } else { "python3" }
}

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::support::*;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

const SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/it/support/channel_server.py"
);

struct ChannelTest {
    sandbox: Sandbox,
    inbox: PathBuf,
    replies: PathBuf,
    events: PathBuf,
}

impl ChannelTest {
    fn new() -> ChannelTest {
        let sandbox = Sandbox::new("");
        let inbox = sandbox.cwd.join("inbox.jsonl");
        let replies = sandbox.cwd.join("replies.jsonl");
        let events = sandbox.cwd.join("channel-events.jsonl");
        for path in [&inbox, &replies, &events] {
            let _ = std::fs::write(path, "");
        }
        let mcp = format!(
            "[mcp.servers.fake]\ncommand = '{}'\nargs = ['{}']\nchannel = true\n\
             description = \"fake channel\"\n\
             [mcp.servers.fake.env]\nMCP_CHAN_INBOX = '{}'\nMCP_CHAN_REPLIES = '{}'\n\
             MCP_CHAN_EVENTS = '{}'\nMCP_CHAN_SECRETS = 'channel-canary-7f3a'\n",
            python(),
            SCRIPT.replace('\\', "/"),
            inbox.to_string_lossy().replace('\\', "/"),
            replies.to_string_lossy().replace('\\', "/"),
            events.to_string_lossy().replace('\\', "/"),
        );
        let mut full = std::fs::read_to_string(&sandbox.config).unwrap();
        full.push_str(&mcp);
        std::fs::write(&sandbox.config, full).unwrap();
        ChannelTest {
            sandbox,
            inbox,
            replies,
            events,
        }
    }

    async fn inject(&self, message: Value) {
        let mut file = tokio::fs::OpenOptions::new()
            .append(true)
            .open(&self.inbox)
            .await
            .unwrap();
        file.write_all(format!("{}\n", message).as_bytes())
            .await
            .unwrap();
        file.flush().await.unwrap();
    }

    fn lines(&self, path: &PathBuf) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    async fn wait_for<F: Fn(&[Value]) -> bool>(&self, path: &PathBuf, ready: F) -> Vec<Value> {
        let started = Instant::now();
        loop {
            let lines = self.lines(path);
            if ready(&lines) {
                return lines;
            }
            assert!(
                started.elapsed() < Duration::from_secs(90),
                "timed out waiting for {}: {lines:?}",
                path.display()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Spawn `kelir channel`; the guard owns the whole process tree.
    async fn spawn_driver(&self, base_url: &str) -> tokio::process::Child {
        self.spawn_driver_max(base_url, 1).await
    }

    /// The same, answering `max` messages before it exits.
    async fn spawn_driver_max(&self, base_url: &str, max: u32) -> tokio::process::Child {
        let mut command = self.sandbox.kelir_command(base_url);
        command
            .args([
                "channel",
                "--server",
                "fake",
                "--max-messages",
                &max.to_string(),
                "--status-once",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut command: tokio::process::Command = command.into();
        self.sandbox.guard.spawn(&mut command).await.unwrap()
    }
}

async fn one_answer_and_done_spool() {
    let test = ChannelTest::new();
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("hello from kelir", 0)))]).await;
    let mut child = test.spawn_driver(&mock.base_url()).await;
    test.inject(json!({
        "message_id": "m-1",
        "conversation_id": "chat-42",
        "sender": "Ada",
        "content": "please summarize the lighthouse report"
    }))
    .await;
    let replies = test
        .wait_for(&test.replies, |lines| !lines.is_empty())
        .await;
    assert_eq!(replies.len(), 1, "exactly one reply");
    assert_eq!(replies[0]["id"], "m-1");
    assert_eq!(replies[0]["conversation"], "chat-42");
    assert!(
        replies[0]["text"]
            .as_str()
            .unwrap()
            .contains("hello from kelir")
    );
    assert_eq!(replies[0]["duplicate"], false);
    // Capability negotiation declares the channel but never an approval relay.
    let events = test
        .wait_for(&test.events, |lines| {
            lines.iter().any(|line| line["kind"] == "initialize")
        })
        .await;
    let caps = &events
        .iter()
        .find(|line| line["kind"] == "initialize")
        .unwrap()["capabilities"];
    assert!(caps.get("claude/channel").is_some());
    assert!(caps.get("claude/channel/permission").is_none());
    assert!(caps.get("claude/channel/permissions").is_none());
    // The bridge is told the turn is over.
    let _ = test
        .wait_for(&test.events, |lines| {
            lines.iter().any(|line| line["kind"] == "turn_done")
        })
        .await;
    // The user event is marked as coming from a remote chat user.
    let state = &test.sandbox.state;
    let sessions = kelir::paths::sessions_newest_first_in(&state.join("sessions"));
    assert!(!sessions.is_empty(), "a named session was created");
    let log = std::fs::read_to_string(
        state
            .join("sessions")
            .join(&sessions[0])
            .join("events.jsonl"),
    )
    .unwrap();
    assert!(log.contains("\"from\":\"channel\""), "{log}");
    assert!(log.contains("remote chat user"), "{log}");
    assert!(
        !log.contains("channel-canary-7f3a"),
        "no secret canary in the log"
    );
    let spool_path = state.join("spool").join("fake.jsonl");
    let spool = std::fs::read_to_string(&spool_path).unwrap_or_else(|e| {
        panic!(
            "no spool at {}: {e}; state has {:?}",
            spool_path.display(),
            std::fs::read_dir(state)
                .map(|r| r
                    .filter_map(|x| x.ok().map(|y| y.file_name()))
                    .collect::<Vec<_>>())
                .unwrap_or_default()
        );
    });
    assert!(spool.contains("\"op\":\"done\""), "{spool}");
    assert!(
        !spool.contains("channel-canary-7f3a"),
        "no canary in the spool"
    );
    let _ = child.kill().await;
    let _ = child.wait().await;
}

async fn one_fallback_on_failure() {
    let test = ChannelTest::new();
    let mock = Mock::start(vec![Reply::Http(500, "provider down".into())]).await;
    let mut child = test.spawn_driver(&mock.base_url()).await;
    test.inject(json!({
        "message_id": "m-2",
        "conversation_id": "chat-43",
        "sender": "Grace",
        "content": "hello"
    }))
    .await;
    let replies = test
        .wait_for(&test.replies, |lines| !lines.is_empty())
        .await;
    assert_eq!(replies.len(), 1, "exactly one fallback reply");
    assert!(
        replies[0]["text"].as_str().unwrap().contains("Sorry"),
        "{:?}",
        replies[0]
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(test.lines(&test.replies).len(), 1, "never a second reply");
    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// A conversation's second message must be answered, not refused as "already
/// running". One `kelir channel` runs every turn of a conversation in one
/// process, so the turn for `m-1` ends and its session must become resumable
/// again: the owner marker and the listening socket have to be released when a
/// session ends, or the resume sees a live pid and a bound socket and fails the
/// turn with the fallback reply (2026-11-28: every Telegram message after the
/// first in a topic answered "Sorry — I couldn't finish that").
async fn a_second_message_in_one_conversation_is_answered() {
    let test = ChannelTest::new();
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn("first answer", 0))),
        Reply::Sse(sse(&text_turn("second answer", 0))),
    ])
    .await;
    let mut child = test.spawn_driver_max(&mock.base_url(), 2).await;
    for (id, text) in [("m-1", "one"), ("m-2", "two")] {
        test.inject(json!({
            "message_id": id,
            "conversation_id": "chat-second",
            "sender": "Ada",
            "content": text
        }))
        .await;
        // The second message must not go out before the first turn is over: a
        // conversation is single-flight, and the point of the test is a resume
        // of a session that has already ended.
        let want = if id == "m-1" { 1 } else { 2 };
        let _ = test
            .wait_for(&test.replies, |lines| lines.len() >= want)
            .await;
    }
    let replies = test.lines(&test.replies);
    assert_eq!(replies.len(), 2, "one reply per message: {replies:?}");
    assert_eq!(replies[0]["id"], "m-1");
    assert_eq!(replies[1]["id"], "m-2");
    for reply in &replies {
        let text = reply["text"].as_str().unwrap_or_default();
        assert!(
            !text.contains("Sorry"),
            "a live conversation must not get the fallback: {reply:?}"
        );
    }
    assert!(
        replies[1]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("second answer"),
        "the second message is answered by its own turn: {replies:?}"
    );
    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// A turn whose last call is the bridge's own reply tool has already answered the chat. The
/// driver must not post the same text again (2026-11-30: a weather answer went out as 6609 from the
/// model and 6610 from kelir, eight seconds apart). The model sends its reply through `kelir mcp`,
/// the way the reply instructions and the progress nudge tell it to; exactly one reply lands, and it
/// is the model's text, not a fallback.
async fn a_turn_that_already_replied_is_not_answered_twice() {
    let test = ChannelTest::new();
    let answer = "rain all morning, umbrella weather";
    let reply = json!({"conversation_id": "chat-once", "text": answer});
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_reply",
            "bash",
            &json!({"command": format!(
                "\"$KELIR_BIN\" mcp fake reply --json '{}'",
                reply.to_string().replace('\'', "'\\''")
            )}),
        ))),
        Reply::Sse(sse(&text_turn("Sent the forecast (msg 6609).", 0))),
    ])
    .await;
    let mut child = test.spawn_driver(&mock.base_url()).await;
    test.inject(json!({
        "message_id": "m-1",
        "conversation_id": "chat-once",
        "sender": "Ada",
        "content": "what is the forecast"
    }))
    .await;
    let replies = test
        .wait_for(&test.events, |lines| {
            lines.iter().any(|line| line["kind"] == "turn_done")
        })
        .await;
    let _ = replies;
    let lines = test.lines(&test.replies);
    assert_eq!(lines.len(), 1, "one message, one reply: {lines:?}");
    assert_eq!(
        lines[0]["text"], answer,
        "the model's own text is the reply"
    );
    assert_eq!(
        lines[0]["duplicate"], false,
        "one send, not a repeat: {lines:?}"
    );
    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// A message that arrives while the conversation's turn is running steers that turn (a `say`
/// applied at its next boundary) instead of waiting behind it for a second turn: the model sees
/// it in the very next request, one turn answers both, and the spool holds nothing back.
async fn a_message_during_a_turn_steers_it() {
    let test = ChannelTest::new();
    let started = test.sandbox.cwd.join("steer-started");
    let go = test.sandbox.cwd.join("steer-go");
    let started_cmd = started.to_string_lossy().replace('\\', "/");
    let go_cmd = go.to_string_lossy().replace('\\', "/");
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_wait",
            "bash",
            &json!({"command": format!("touch '{started_cmd}'; while [ ! -f '{go_cmd}' ]; do sleep 0.05; done")}),
        ))),
        Reply::Sse(sse(&text_turn("answered both", 0))),
    ])
    .await;
    let mut child = test.spawn_driver_max(&mock.base_url(), 1).await;
    test.inject(json!({
        "message_id": "m-1",
        "conversation_id": "chat-steer",
        "sender": "Ada",
        "content": "start the slow thing"
    }))
    .await;
    let began = Instant::now();
    while !started.exists() && began.elapsed() < Duration::from_secs(20) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(started.exists(), "the tool never started");
    test.inject(json!({
        "message_id": "m-2",
        "conversation_id": "chat-steer",
        "sender": "Ada",
        "content": "actually also do the other thing"
    }))
    .await;
    // Wait for the fake channel to deliver the steering notification, then
    // let the tool finish: the message must be queued as a `next` verb before
    // the turn's next boundary.
    test.wait_for(&test.events, |lines| {
        lines
            .iter()
            .any(|line| line["kind"] == "inbound" && line["message_id"] == "m-2")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    std::fs::write(&go, "go").unwrap();
    let replies = test
        .wait_for(&test.replies, |lines| !lines.is_empty())
        .await;
    assert_eq!(replies.len(), 1, "one turn, one reply: {replies:?}");
    assert_eq!(replies[0]["id"], "m-1");
    let requests = mock.requests();
    assert_eq!(requests.len(), 2, "no second turn was started");
    assert!(
        requests[1]
            .raw_body
            .contains("actually also do the other thing"),
        "the steering message reaches the running turn's next request"
    );
    // It arrived as a `say` from the channel (a user event applied mid-turn), not as a second
    // turn's task.
    let sessions = kelir::paths::sessions_newest_first_in(&test.sandbox.state.join("sessions"));
    let log = std::fs::read_to_string(
        test.sandbox
            .state
            .join("sessions")
            .join(&sessions[0])
            .join("events.jsonl"),
    )
    .unwrap();
    assert!(
        log.lines()
            .any(|line| line.contains("actually also do the other thing")
                && line.contains("\"type\":\"user\"")
                && line.contains("\"delivery\":\"next\"")
                && line.contains("\"from\":\"channel\"")),
        "the steering message is a channel `say` in the running session: {log}"
    );
    let _ = child.kill().await;
    let _ = child.wait().await;
}

async fn dedupe_replayed_id() {
    let test = ChannelTest::new();
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("once", 0)))]).await;
    let mut child = test.spawn_driver(&mock.base_url()).await;
    let message = json!({
        "message_id": "m-3",
        "conversation_id": "chat-44",
        "sender": "Lin",
        "content": "hi"
    });
    test.inject(message.clone()).await;
    test.inject(message).await;
    let replies = test
        .wait_for(&test.replies, |lines| !lines.is_empty())
        .await;
    assert_eq!(replies.len(), 1, "two inbound copies, one reply");
    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// The process-count watchdog from AGENTS.md: count shells before and after
/// the drive, abort if a test leaked more than 20. Counting an image name is
/// allowed; killing one is not — the TreeGuard owns our processes by pid.
fn shell_count() -> usize {
    #[cfg(windows)]
    let output = std::process::Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq sh.exe", "/NH", "/FO", "CSV"])
        .output();
    #[cfg(not(windows))]
    let output = std::process::Command::new("ps").arg("-e").output();
    output
        .map(|out| {
            let text = String::from_utf8_lossy(&out.stdout);
            text.lines()
                .filter(|line| {
                    line.to_ascii_lowercase().contains("sh.exe") || line.contains(" sh ")
                })
                .count()
        })
        .unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread")]
async fn channel_e2e_pyramid() {
    let shells_before = shell_count();
    // One test drives all three cases sequentially: the real-process harness
    // holds a machine-wide spawn budget, and three concurrent drivers make the
    // cases contend for it (then all time out on a busy desktop).
    one_answer_and_done_spool().await;
    one_fallback_on_failure().await;
    dedupe_replayed_id().await;
    a_second_message_in_one_conversation_is_answered().await;
    a_message_during_a_turn_steers_it().await;
    a_turn_that_already_replied_is_not_answered_twice().await;
    let leaked = shell_count().saturating_sub(shells_before);
    assert!(leaked <= 20, "the channel tests leaked {leaked} shells");
}

//! Background compaction, end to end: the summary is asked for at `background_at` of the
//! threshold while the turn goes on, applied at a later boundary, waited for when the context
//! reaches the threshold first, and replaced by the foreground compaction when it fails.

// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::support::*;
use serde_json::{Value, json};

/// A 1M window keeps the threshold at the 150K soft target, so background starts at 135K.
const CONFIG: &str = "window = 1048576\n[compaction]\nkeep = 0\n";

fn is_summary(request: &Recorded) -> bool {
    request.body["messages"]
        .as_array()
        .and_then(|messages| messages.last())
        .and_then(|last| last["content"].as_str())
        .is_some_and(|text| text.contains("You are now compacting"))
}

/// One bash step whose usage reports `prompt` tokens.
fn step(id: &str, prompt: u64) -> String {
    let mut chunks = tool_call_chunks(
        id,
        "bash",
        &json!({"command": "echo ran", "description": "run"}),
    );
    chunks.push(finish("tool_calls"));
    chunks.push(usage_chunk(prompt, 10, 0, 0));
    sse(&chunks)
}

const SUMMARY: &str = "SUMMARY: the agent ran echo twice";

fn summary() -> Reply {
    Reply::Sse(sse(&text_turn(SUMMARY, 0)))
}

fn of_type<'a>(log: &'a [Value], kind: &str) -> Vec<&'a Value> {
    log.iter().filter(|event| event["type"] == kind).collect()
}

#[tokio::test]
async fn a_summary_started_ahead_of_the_threshold_is_applied_without_a_pause() {
    let mock = Mock::start_routed(
        vec![
            Reply::Sse(step("c1", 140_000)),
            // The second step answers late, so the summary is in by the boundary after it.
            Reply::SseAfter(Duration::from_secs(2), step("c2", 145_000)),
            Reply::Sse(sse(&text_turn("done", 0))),
        ],
        |request| is_summary(request).then(summary),
    )
    .await;
    let sandbox = Sandbox::new(CONFIG);
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "t"], &[])
        .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let log = sandbox.log(&sandbox.only_session());
    let compacted = of_type(&log, "compacted");
    assert_eq!(compacted.len(), 1, "{log:?}");
    assert_eq!(compacted[0]["by"], "background");
    let steps = of_type(&log, "step_started");
    assert_eq!(steps.len(), 3, "{log:?}");
    assert!(
        compacted[0]["seq"].as_u64() < steps[2]["seq"].as_u64(),
        "applied before the third step"
    );
    assert!(compacted[0]["tokens_after"].as_u64() < compacted[0]["tokens_before"].as_u64());
    let requests = mock.requests();
    assert_eq!(
        requests.iter().filter(|r| is_summary(r)).count(),
        1,
        "one summary request"
    );
    // The step after it is built from the compacted fold: the summary is in its messages.
    let last = requests
        .iter()
        .rfind(|r| r.method == "POST" && !is_summary(r))
        .unwrap();
    assert!(last.raw_body.contains(SUMMARY), "{}", last.raw_body);
    let usage = of_type(&log, "step_usage");
    assert!(
        usage.iter().any(|u| u["kind"] == "compact"),
        "the summary's tokens are recorded: {usage:?}"
    );
    assert_eq!(of_type(&log, "turn_ended")[0]["outcome"], "done");
}

#[tokio::test]
async fn at_the_threshold_the_running_summary_is_waited_for_not_repeated() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let held = gate.clone();
    let mock = Mock::start_routed(
        vec![
            Reply::Sse(step("c1", 140_000)),
            // Past the 150K threshold while the summary is still held.
            Reply::Sse(step("c2", 160_000)),
            Reply::Sse(sse(&text_turn("done", 0))),
        ],
        move |request| {
            is_summary(request).then(|| Reply::Gated(held.clone(), sse(&text_turn(SUMMARY, 0))))
        },
    )
    .await;
    let opener = gate.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        // `notify_one` stores a permit, so the gate opens whether or not the request is waiting yet.
        opener.notify_one();
    });
    let sandbox = Sandbox::new(CONFIG);
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "t"], &[])
        .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let log = sandbox.log(&sandbox.only_session());
    let compacted = of_type(&log, "compacted");
    assert_eq!(compacted.len(), 1, "{log:?}");
    assert_eq!(compacted[0]["by"], "background");
    let summaries = mock.requests().iter().filter(|r| is_summary(r)).count();
    assert_eq!(summaries, 1, "the threshold waited instead of asking again");
    assert_eq!(of_type(&log, "turn_ended")[0]["outcome"], "done");
}

#[tokio::test]
async fn a_failed_background_summary_leaves_the_threshold_to_the_foreground() {
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let mock = Mock::start_routed(
        vec![
            Reply::Sse(step("c1", 140_000)),
            Reply::SseAfter(Duration::from_secs(1), step("c2", 160_000)),
            Reply::Sse(sse(&text_turn("done", 0))),
        ],
        move |request| {
            is_summary(request).then(|| {
                if count.fetch_add(1, Ordering::SeqCst) == 0 {
                    Reply::Http(400, r#"{"error":{"message":"nope"}}"#.into())
                } else {
                    summary()
                }
            })
        },
    )
    .await;
    let sandbox = Sandbox::new(CONFIG);
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "t"], &[])
        .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let log = sandbox.log(&sandbox.only_session());
    let errors = of_type(&log, "error");
    assert!(
        errors.iter().any(|e| e["message"]
            .as_str()
            .is_some_and(|m| m.contains("background summary failed"))),
        "{errors:?}"
    );
    let compacted = of_type(&log, "compacted");
    assert_eq!(compacted.len(), 1, "{log:?}");
    assert_eq!(compacted[0]["by"], "auto", "the foreground compaction ran");
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn zero_turns_background_compaction_off() {
    let mock = Mock::start_routed(
        vec![
            Reply::Sse(step("c1", 140_000)),
            // Late enough that a background summary, had one started, would have been asked for.
            Reply::SseAfter(Duration::from_secs(1), sse(&text_turn("done", 0))),
        ],
        |request| is_summary(request).then(summary),
    )
    .await;
    let sandbox = Sandbox::new("window = 1048576\n[compaction]\nkeep = 0\nbackground_at = 0\n");
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "t"], &[])
        .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(mock.requests().iter().filter(|r| is_summary(r)).count(), 0);
    let log = sandbox.log(&sandbox.only_session());
    assert!(of_type(&log, "compacted").is_empty());
}

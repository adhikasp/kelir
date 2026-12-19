//! Reviewer-added adversarial tests for M0 (see docs/reviews/M0-review.md).
//!
//! These try to break the loop rather than mirror the implementation. Each test
//! names the finding it proves; a failing test here is a real bug.

// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

use std::time::{Duration, Instant};

use crate::support::*;
use serde_json::{Value, json};

#[tokio::test]
async fn mixed_sse_endings_deliver_text_and_terminal_usage_through_http_eof() {
    let reply = format!(
        "data: {}\r\n\ndata: {}\n\r\ndata: {}\r\r",
        delta("café 🍋"),
        finish("stop"),
        usage_chunk(200, 8, 12, 40),
    );
    let mock = Mock::start(vec![Reply::Sse(reply)]).await;
    let run = run_task(&mock, &["run", "--json", "go"], &[], None, "").await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.result()["final_text"], "café 🍋");
    assert_eq!(run.one_event("assistant")["usage"]["prompt_tokens"], 200);
    assert_eq!(mock.request_count(), 1);
}

/// F1: two parallel `sleep`s must overlap in wall-clock time. The existing
/// ordering test cannot tell concurrent from sequential execution.
#[tokio::test]
async fn parallel_calls_really_overlap() {
    // Each call waits for the other's start marker: a sequential runner has
    // the first call time out without ever seeing the second, so overlap is
    // proved by the handshake rather than a wall-clock threshold (a loaded
    // Windows runner took 4.9 s to run two `done` calls).
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path();
    let dir = path.to_string_lossy().replace('\\', "/");
    let wait_for_other = |me: &str, other: &str| {
        format!(
            "touch '{dir}/{me}.started'; i=0; while [ ! -f '{dir}/{other}.started' ] && [ $i -lt 80 ]; do sleep 0.1; i=$((i+1)); done; if [ -f '{dir}/{other}.started' ]; then touch '{dir}/{me}.saw'; fi"
        )
    };
    let mock = Mock::start(vec![
        Reply::Sse(sse(&two_tool_turn(
            (
                "c1",
                "bash",
                json!({"command": wait_for_other("one", "two")}),
            ),
            (
                "c2",
                "bash",
                json!({"command": wait_for_other("two", "one")}),
            ),
        ))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let run = run_task(&mock, &["run", "--json", "go"], &[], None, "").await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        path.join("one.saw").exists() && path.join("two.saw").exists(),
        "the calls did not overlap: one.saw={} two.saw={}",
        path.join("one.saw").exists(),
        path.join("two.saw").exists()
    );
}

/// F2: a background child that inherits stdout must not hold the call open.
/// `sleep 6 &` returns in milliseconds in any shell; kelir waits for pipe EOF.
#[tokio::test]
async fn background_child_does_not_block_the_call() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "c1",
            "bash",
            &json!({"command": "sleep 6 & echo started"}),
        ))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let started = Instant::now();
    let run = run_task(&mock, &["run", "--json", "go"], &[], None, "").await;
    let wall = started.elapsed();
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        wall < Duration::from_secs(4),
        "`cmd &` blocked the call for {wall:?} (pipe held open by the background child)"
    );
}

/// F3: a provider-supplied call id is used as a directory name. It must not be
/// able to write outside `calls/`.
#[tokio::test]
async fn call_id_cannot_escape_the_calls_dir() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "../../escaped",
            "bash",
            &json!({"command": "echo pwned"}),
        ))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let run = run_task(&mock, &["run", "--json", "go"], &[], None, "").await;
    let escaped = run.session_dir.join("calls").join("../../escaped");
    assert!(
        !escaped.exists(),
        "call id `../../escaped` wrote outside the calls/ dir"
    );
}

/// F4: ids that repeat across steps (some providers send `call_0` every step,
/// and kelir's own fallback is `call_<position>`) must not overwrite an earlier
/// call's full output on disk.
#[tokio::test]
async fn repeated_call_ids_keep_every_output_file() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_0",
            "bash",
            &json!({"command": "echo first"}),
        ))),
        Reply::Sse(sse(&tool_turn(
            "call_0",
            "bash",
            &json!({"command": "echo second"}),
        ))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let run = run_task(&mock, &["run", "--json", "go"], &[], None, "").await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let settled = run.events_of("call_settled");
    assert_eq!(settled.len(), 2);
    let first_path = settled[0]["out_path"].as_str().unwrap();
    let on_disk = std::fs::read_to_string(first_path).unwrap();
    assert_eq!(
        on_disk, "first\n",
        "the first call's out file ({first_path}) was overwritten by the second"
    );
}

/// F5: a file with mixed line endings must still be editable with multi-line
/// `old` text copied from it.
#[tokio::test]
async fn edit_works_on_mixed_line_endings() {
    // The fixture must exist before the run: seed it through a first bash call.
    let mock_seed = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "s1",
            "bash",
            &json!({"command": "printf 'a\\r\\nb\\nc\\n' > mixed.txt"}),
        ))),
        Reply::Sse(sse(&tool_turn(
            "e1",
            "edit",
            &json!({"path": "mixed.txt", "old": "b\nc", "new": "B\nC"}),
        ))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let run = run_task(&mock_seed, &["run", "--json", "go"], &[], None, "").await;
    let settled = run.events_of("call_settled");
    assert_eq!(
        settled[1]["outcome"], "ok",
        "edit result: {}",
        settled[1]["result"]
    );
}

/// F6: a call whose arguments are not valid JSON must come back as an error the
/// model can read, not hang or crash the session.
#[tokio::test]
async fn malformed_tool_arguments_become_an_error_result() {
    let mut chunks = tool_call_chunks("bad1", "bash", &json!({}));
    // Replace the arguments with truncated JSON.
    let text = serde_json::to_string(&chunks)
        .unwrap()
        .replace("{}", "{\\\"command\\\": \\\"ec");
    chunks = serde_json::from_str::<Vec<Value>>(&text).unwrap();
    chunks.push(finish("tool_calls"));
    let mock = Mock::start(vec![
        Reply::Sse(sse(&chunks)),
        Reply::Sse(sse(&text_turn("recovered", 0))),
    ])
    .await;
    let run = run_task(&mock, &["run", "--json", "go"], &[], None, "").await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let settled = run.one_event("call_settled");
    assert_eq!(settled["outcome"], "error");
}

/// F7: non-UTF-8 command output must not break the log or the next request.
#[tokio::test]
async fn non_utf8_output_survives_the_round_trip() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "n1",
            "bash",
            &json!({"command": "printf 'ok\\377\\376end'"}),
        ))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let run = run_task(&mock, &["run", "--json", "go"], &[], None, "").await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let settled = run.one_event("call_settled");
    assert_eq!(settled["bytes"], 7);
    assert!(settled["result"].as_str().unwrap().contains("end"));
}

/// F8: an empty-stdin run with no task is a usage error (exit 2) and must not
/// leave a session half-started that claims success.
#[tokio::test]
async fn empty_stdin_without_a_task_is_exit_2() {
    let mock = Mock::start(vec![]).await;
    let run = run_task(&mock, &["run", "--json"], &[], Some(""), "").await;
    assert_eq!(run.code, 2, "stderr: {}", run.stderr);
    assert_eq!(mock.request_count(), 0);
}

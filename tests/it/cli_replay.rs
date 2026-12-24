//! `kelir replay` over a log the binary itself wrote.
// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

use serde_json::{Value, json};

use crate::support::{Mock, Reply, run_task, sse, text_turn, tool_turn};

/// One tool call and an answer: prompts of 100 and 200 tokens.
async fn recorded() -> crate::support::Run {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "c1",
            "bash",
            &json!({"command": "echo hi"}),
        ))),
        Reply::Sse(sse(&text_turn("done", 100))),
    ])
    .await;
    let run = run_task(&mock, &["run", "say hi"], &[], None, "").await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    run
}

#[tokio::test]
async fn a_log_carries_its_sizes_and_replays_under_the_policies_asked_for() {
    let run = recorded().await;
    let of = |kind: &str| -> Vec<&Value> {
        run.events
            .iter()
            .filter(|event| event["type"] == kind)
            .collect()
    };
    // "say hi" is six bytes, so two estimated tokens.
    assert_eq!(of("user")[0]["tok"], 2);
    assert!(of("call_settled")[0]["tok"].as_u64().unwrap() > 0);
    let sizes: Vec<&Value> = of("assistant").iter().map(|event| &event["ctx"]).collect();
    assert_eq!(sizes, [100, 200]);
    assert!(of("step_started")[0].get("tok").is_none());

    let log = run.session_dir.join("events.jsonl");
    let log = log.to_str().unwrap();
    let mock = Mock::start(vec![]).await;
    let args = [
        "replay",
        "--json",
        "--autonomous",
        "--policy",
        "none",
        "--policy",
        "collapse:60,note=10",
        log,
    ];
    let replay = run_task(&mock, &args, &[], None, "").await;
    assert_eq!(replay.code, 0, "{}", replay.stderr);
    let report: Value = serde_json::from_str(&replay.stdout).unwrap();
    assert_eq!(
        (&report["sessions"], &report["steps"]),
        (&json!(1), &json!(2))
    );
    assert_eq!(report["recorded"]["cached_tokens"], 100);
    let [none, collapse] = report["policies"].as_array().unwrap().as_slice() else {
        panic!("two policies: {report}");
    };
    assert_eq!(none["uncached_tokens"], 200);
    assert_eq!(none["checkpoints"], 0);
    // The checkpoint reads all 200, then the step sends 100 cached and the 10-token note.
    assert_eq!(collapse["checkpoints"], 1);
    assert_eq!(collapse["cached_tokens"], 100 + 100);
    assert_eq!(collapse["uncached_tokens"], 100 + 100 + 10);
    assert_eq!(mock.requests().len(), 0, "a replay calls no provider");

    let table = run_task(&mock, &["replay", log], &[], None, "").await;
    assert_eq!(table.code, 0, "{}", table.stderr);
    for row in [
        "1 session(s), 2 steps",
        "recorded",
        "collapse:25k,reread=50%",
    ] {
        assert!(table.stdout.contains(row), "{row}: {}", table.stdout);
    }
}

#[tokio::test]
async fn a_replay_with_nothing_to_read_or_a_bad_policy_says_so() {
    let mock = Mock::start(vec![]).await;
    let empty = run_task(&mock, &["replay"], &[], None, "").await;
    assert_eq!(empty.code, 1);
    assert!(
        empty.stderr.contains("no session with a measured step"),
        "{}",
        empty.stderr
    );
    let bad = run_task(&mock, &["replay", "--policy", "shrink:1k"], &[], None, "").await;
    assert_eq!(bad.code, 2);
    assert!(bad.stderr.contains("unknown policy"), "{}", bad.stderr);
    let missing = run_task(&mock, &["replay", "no-such-session"], &[], None, "").await;
    assert_eq!(missing.code, 2);
}

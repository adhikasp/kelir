//! Child keep-session, herdr, `ls` and `kill` tests.
#![allow(clippy::pedantic, clippy::nursery)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::children_tree::*;
use crate::support::*;
use crate::support::{CEILING, LiveSession, Mock, Reply};
use serde_json::Value;

#[tokio::test]
async fn an_idle_keep_session_wakes_on_a_background_child() {
    let child_gate = Arc::new(tokio::sync::Notify::new());
    let gate_for_mock = child_gate.clone();
    let mock = Mock::start_routed(vec![], move |request| {
        if last_text(request).starts_with("[child ses_") {
            return Some(say("woke up"));
        }
        let task = task_of(request);
        let results = tool_results(request).len();
        Some(match (task.as_str(), results) {
            ("ROOT", 0) => bash("call_bg", &child_cmd("--background", "QUICK look")),
            ("ROOT", _) => say("started"),
            (quick, _) if quick.starts_with("QUICK") => {
                Reply::Gated(gate_for_mock.clone(), sse(&text_turn("quick answer", 0)))
            }
            _ => return None,
        })
    })
    .await;
    let mut root = LiveSession::start(&mock, &["run", "--keep", "--json", "ROOT"], "").await;
    // Hold the child's answer until the root turn has ended, so the settlement
    // lands on an idle session without a fixed delay in the mock.
    let idle_deadline = Instant::now() + CEILING;
    while !root.log().iter().any(|event| event["type"] == "turn_ended") {
        assert!(Instant::now() < idle_deadline, "the root turn never ended");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    child_gate.notify_one();
    let started = Instant::now();
    loop {
        let log = root.log();
        let assistants: Vec<String> = log
            .iter()
            .filter(|event| event["type"] == "assistant")
            .map(|event| event["text"].as_str().unwrap_or("").to_string())
            .collect();
        if assistants.iter().any(|text| text == "woke up") {
            // The turn ended on "started" first: the session was idle when the
            // child settled, and the settlement started a new turn.
            assert!(
                assistants.iter().any(|text| text == "started"),
                "{assistants:?}"
            );
            let wake = log
                .iter()
                .find(|event| event["type"] == "user" && event["from"] == "child")
                .expect("the wake message");
            assert!(wake["text"].as_str().unwrap().contains("quick answer"));
            break;
        }
        assert!(
            started.elapsed() < CEILING,
            "the idle session never woke: {assistants:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    root.kill().await;
}

#[tokio::test]
async fn only_the_root_writes_the_herdr_status_and_a_long_answer_settles() {
    let long = "x".repeat(100_000);
    let long_for_mock = long.clone();
    let mock = Mock::start_routed(vec![], move |request| {
        let task = task_of(request);
        let done = !tool_results(request).is_empty();
        Some(match (task.as_str(), done) {
            ("ROOT", false) => bash("call_a", &child_cmd("", "CHILD-A work")),
            ("ROOT", true) => say("root done"),
            (a, false) if a.starts_with("CHILD-A") => {
                bash("call_b", &child_cmd("", "CHILD-B leaf"))
            }
            (a, true) if a.starts_with("CHILD-A") => say("A done"),
            (b, _) if b.starts_with("CHILD-B") => say(&long_for_mock),
            _ => return None,
        })
    })
    .await;
    let family = Family::new("");
    // Not `--json`: this is the run that may write OSC status records.
    let out = family
        .sandbox
        .kelir(&mock.base_url(), &["run", "ROOT"], &[("KELIR_HERDR", "1")])
        .await;
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(
        out.stdout.contains("\u{1b}]7501;"),
        "the root writes its status: {:?}",
        out.stdout
    );
    for (id, task, log) in family.by_task() {
        if task.starts_with("CHILD") {
            for event in &log {
                let text = event.to_string();
                // The record is the OSC sequence `ESC ] 7501 ;`. Matching the bare
                // digits "7501" was a flake: a pid, a byte count or a temp-dir
                // name in a child's log contains them now and then (STEER-9,
                // seen once in five loaded runs).
                assert!(
                    !text.contains("\u{1b}]7501") && !text.contains("\\u001b]7501"),
                    "a child wrote a status record: {id}"
                );
            }
        }
    }
    let (_, root) = family.session_for("ROOT");
    let (b_id, _) = family.session_for("CHILD-B");
    // The grandchild's 100 KB answer reached the root's registry (cut to what a
    // request line carries) and the middle agent's whole tool result.
    let settled = calls_of(&root, "call_settled", "child");
    assert_eq!(settled.len(), 2, "{settled:?}");
    let child_starts = calls_of(&root, "call_started", "child");
    let deep = settled
        .iter()
        .find(|event| {
            child_starts.iter().any(|start| {
                start["id"] == event["id"] && start["info"]["session"] == b_id.as_str()
            })
        })
        .unwrap();
    assert_eq!(deep["outcome"], "done");
    let (_, a) = family.session_for("CHILD-A");
    let call_b = a
        .iter()
        .find(|event| event["type"] == "call_settled" && event["id"] == "call_b")
        .unwrap();
    assert_eq!(call_b["bytes"].as_u64().unwrap() as usize, long.len() + 1);
}

#[tokio::test]
async fn ls_shows_the_tree_and_kill_takes_a_subtree_but_only_from_above() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let held_gate = gate.clone();
    let mock = Mock::start_routed(vec![], move |request| {
        let task = task_of(request);
        let results = tool_results(request).len();
        Some(match (task.as_str(), results) {
            ("ROOT", 0) => bash(
                "call_main",
                "for t in NESTK SIB ATTACK; do \"$KELIR_BIN\" run --child --background \"$t x\" >/dev/null; done; for i in $(seq 1 90); do \"$KELIR_BIN\" ls | grep -q 'SLEEP deep' && break; sleep 1; done; \
                 \"$KELIR_BIN\" ls --json; \
                 nk=$(\"$KELIR_BIN\" ls | grep NESTK | grep -o 'ses_[a-z0-9]*' | head -1); \
                 \"$KELIR_BIN\" kill $nk; echo killrc=$?; sleep 2; \"$KELIR_BIN\" ls; for i in $(seq 1 90); do \"$KELIR_BIN\" ls | grep 'ATTACK x' | grep -q ' done ' && break; sleep 1; done",
            ),
            ("ROOT", _) => say("root done"),
            (nest, 0) if nest.starts_with("NESTK") => bash(
                "call_nest",
                "\"$KELIR_BIN\" run --child --background \"SLEEP deep\" >/dev/null; sleep 40",
            ),
            (attack, 0) if attack.starts_with("ATTACK") => bash(
                "call_attack",
                "sleep 3; for s in $(\"$KELIR_BIN\" ls | grep -o 'ses_[a-z0-9]*' | sort -u); do out=$(\"$KELIR_BIN\" kill $s 2>&1); echo \"$s rc=$? $out\"; done",
            ),
            (attack, _) if attack.starts_with("ATTACK") => say("attack done"),
            (other, _) if other.starts_with("SIB") || other.starts_with("SLEEP") => {
                held(&held_gate)
            }
            _ => return None,
        })
    })
    .await;
    let family = Family::new("");
    let out = family.run(&mock, "ROOT").await;
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    let (root_id, root) = family.session_for("ROOT");
    let text = result_of_call(&root, "call_main");

    // `ls --json` is one line holding the tree: the root, with its children.
    let json_line = text
        .lines()
        .find(|line| line.starts_with('['))
        .expect("ls --json");
    let tree: Value = serde_json::from_str(json_line).unwrap();
    assert_eq!(tree[0]["id"], root_id.as_str());
    let kids = tree[0]["children"].as_array().unwrap();
    assert_eq!(kids.len(), 3, "{tree}");
    assert!(
        kids.iter()
            .all(|kid| kid["depth"] == 1 && kid["kind"] == "child")
    );
    let nest = kids
        .iter()
        .find(|kid| kid["task"].as_str().unwrap().starts_with("NESTK"))
        .unwrap();
    assert_eq!(nest["children"][0]["depth"], 2);
    for key in ["state", "model", "cache_hit_ratio", "task"] {
        assert!(tree[0].get(key).is_some(), "missing {key}");
    }

    // Killing the nest stops it and the sleeper below it.
    assert!(text.contains("killrc=0"), "{text}");
    let settled = of_type(&root, "call_settled");
    let killed: Vec<_> = settled
        .iter()
        .filter(|e| e["outcome"] == "killed")
        .collect();
    assert_eq!(killed.len(), 2, "{settled:?}");
    let after = text.split("killrc=").nth(1).unwrap();
    assert!(after.contains("killed"), "{after}");
    assert!(after.contains("SIB x"), "{after}");

    // A child can stop only what is below it: every try from ATTACK is refused.
    let (attack_id, attack) = family.session_for("ATTACK");
    let tries = result_of_call(&attack, "call_attack");
    let lines: Vec<&str> = tries.lines().filter(|l| l.contains(" rc=")).collect();
    assert!(lines.len() >= 4, "{tries}");
    assert!(
        lines
            .iter()
            .all(|line| line.contains("rc=1") && line.contains("refused")),
        "{tries}"
    );
    assert!(
        lines.iter().any(|line| line.starts_with(&attack_id)),
        "it tried itself too: {tries}"
    );
    gate.notify_waiters();
    no_leftovers(&family).await;
}

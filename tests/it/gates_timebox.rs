//! The `timebox.py` example gate: its clock, its decision model, and one whole
//! turn that it holds open.
#![allow(clippy::pedantic, clippy::nursery)]

use std::process::{Command, Stdio};
use std::time::Duration;

use super::gates_core::{fwd, python};
use crate::support::*;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/gates/timebox.py");

/// A session log to judge: each entry is an event and how many seconds ago it
/// was written, so no test waits for a clock. The ages sit between two whole
/// minutes: a slow machine does not change what the gate prints.
struct Turn {
    dir: tempfile::TempDir,
}

impl Turn {
    fn new(events: &[(i64, Value)]) -> Turn {
        let dir = tempfile::tempdir().unwrap();
        let lines: String = events
            .iter()
            .enumerate()
            .map(|(seq, (ago, event))| {
                let at = OffsetDateTime::now_utc() - time::Duration::seconds(*ago);
                let mut line = json!({"seq": seq, "ts": at.format(&Rfc3339).unwrap()});
                for (key, value) in event.as_object().unwrap() {
                    line[key] = value.clone();
                }
                format!("{line}\n")
            })
            .collect();
        std::fs::write(dir.path().join("events.jsonl"), lines).unwrap();
        Turn { dir }
    }

    fn judge(&self, options: &[&str]) -> Value {
        use std::io::Write;
        let stdin = json!({
            "event": "turn_end",
            "log": fwd(self.dir.path().join("events.jsonl")),
            "session_dir": fwd(self.dir.path()),
            "final_text": "an answer",
        });
        let mut child = Command::new(python())
            .arg(SCRIPT)
            .args(options)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = child.stdin.take().unwrap();
        pipe.write_all(stdin.to_string().as_bytes()).unwrap();
        drop(pipe);
        let out = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let errors = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{errors}");
        kelir::features::gates::parse_decision(&text).unwrap_or_else(|e| panic!("{e}: {text}"));
        serde_json::from_str(text.trim()).unwrap()
    }
}

fn said(text: &str) -> Value {
    json!({"type": "user", "text": text, "from": "cli"})
}

/// `(decision, reason)` with a steering text that shows the clock.
fn clock(events: &[(i64, Value)], options: &[&str]) -> (String, String) {
    let steering = ["--steering", "{elapsed} of {target}, {left} left"];
    let answer = Turn::new(events).judge(&[&steering, options].concat());
    let field = |key: &str| answer[key].as_str().unwrap_or("").to_string();
    (field("decision"), field("reason"))
}

fn denied(reason: &str) -> (String, String) {
    ("deny".into(), reason.into())
}

fn allowed() -> (String, String) {
    ("allow".into(), String::new())
}

/// Every phrasing the parser must read or leave alone, in one Python process.
#[test]
fn a_prompt_states_a_budget_only_when_it_is_about_the_work() {
    let cases = json!([
        ["research this, you have 30 minutes", 1800],
        ["do x, you have 30 min", 1800],
        ["you've got 1h30m to dig", 5400],
        ["you have 2 hours, no rush", 7200],
        ["timebox: 90s", 90],
        ["1h30m", 5400],
        ["you have 5m", 300],
        ["you have 20 menit", null],
        ["explain the 5 minute rule", null],
        ["read 30 files", null],
        ["no clock at all", null],
        ["you have 0 minutes", null],
        ["you have 1h and 1h", 7200],
        ["check the last 24h of sessions", null],
        ["what happened over the past 30m", null],
        ["summarize the previous 2 hours", null],
        ["look at the 24h ago window", null],
        ["just do the first 1 minute 30s, truncate the rest", null],
        ["truncate the clip at 30s", null],
        ["show me the 90s intro", null],
        ["summarize the 10:00 to 20:00 part", null],
        ["115M, 200M and 340M", null],
        ["1.5G of RAM, 8M rows", null],
        ["it holds 2T", null],
        ["within 45M", 2700],
        ["you have 10 Minutes", 600],
        ["İİİİ, please finish within 5 minutes", 300],
        ["— you have 30m", 1800],
        ["é 115M", null],
    ]);
    let program =
        "import json, sys; sys.dont_write_bytecode = True; sys.path.insert(0, sys.argv[1])
import timebox
print(json.dumps([[text, timebox.budget_in(text)] for text, _ in json.loads(sys.argv[2])]))";
    let out = Command::new(python())
        .args(["-c", program])
        .arg(std::path::Path::new(SCRIPT).parent().unwrap())
        .arg(cases.to_string())
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    let read: Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {errors}"));
    assert_eq!(read, cases);
}

#[test]
fn the_clock_starts_at_the_message_that_set_it() {
    let budget = || said("dig, you have 10m");
    assert_eq!(clock(&[(90, budget())], &[]), denied("2m of 10m, 9m left"));
    assert_eq!(clock(&[(601, budget())], &[]), allowed());
    assert_eq!(clock(&[(5, said("just answer"))], &[]), allowed());
    // A message that only steers keeps the first clock; one with a budget of
    // its own restarts it; a gate's own message is not the person.
    let steer = |event| [(270, budget()), (90, event)];
    let running = denied("5m of 10m, 6m left");
    assert_eq!(clock(&steer(said("use the docs")), &[]), running);
    let nudge = json!({"type": "user", "text": "you have 1s", "from": "gate"});
    assert_eq!(clock(&steer(nudge), &[]), running);
    let restart = clock(&steer(said("you have 4 minutes more")), &[]);
    assert_eq!(restart, denied("2m of 4m, 3m left"));
    // A finished turn's budget is over.
    let ended = json!({"type": "turn_ended", "outcome": "done"});
    let later = [(300, budget()), (200, ended), (10, said("thanks"))];
    assert_eq!(clock(&later, &[]), allowed());
}

#[test]
fn a_configured_duration_covers_turns_that_name_none() {
    let plain = [(90, said("look into it"))];
    let hour = ["--duration", "1h"];
    assert_eq!(clock(&plain, &hour), denied("2m of 1h, 59m left"));
    let stated = [(90, said("look into it, you have 4m"))];
    assert_eq!(clock(&stated, &hour), denied("2m of 4m, 3m left"));
    let bad = Command::new(python())
        .args([SCRIPT, "--duration", "soon"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!bad.status.success());
    let errors = String::from_utf8_lossy(&bad.stderr);
    assert!(errors.contains("`soon` is not a duration"), "{errors}");
}

/// What the gate answers when the decision endpoint replies with `reply`.
async fn with_model(reply: Reply, events: Vec<(i64, Value)>, extra: &[&str]) -> (Value, Mock) {
    let reply = std::sync::Mutex::new(Some(reply));
    let mock = Mock::start_routed(vec![], move |recorded: &Recorded| {
        let asked = recorded.path.ends_with("/api/alpha/decisions");
        asked.then(|| reply.lock().unwrap().take().unwrap())
    })
    .await;
    let mut options: Vec<String> = ["--model", "decider", "--url", &mock.base_url(), "--key-cmd"]
        .map(String::from)
        .into();
    options.push("echo sk-test".into());
    options.extend(extra.iter().map(|option| option.to_string()));
    let judge = move || {
        let options: Vec<&str> = options.iter().map(String::as_str).collect();
        Turn::new(&events).judge(&options)
    };
    (tokio::task::spawn_blocking(judge).await.unwrap(), mock)
}

fn picks(done: f64) -> Reply {
    let choice =
        |name: &str| json!({"type": "choice", "choice": name, "probabilities": {name: 0.9}});
    let body = json!({
        "answers": {
            "governs": choice("m1"),
            "budget": choice("n20"),
            "done": {"type": "noul", "noul": done},
            "move": choice("numbers"),
        },
        "usage": {"input_tokens": 90, "output_tokens": 4, "cost": 0},
    });
    Reply::Sse(body.to_string())
}

#[tokio::test]
async fn the_decision_model_reads_the_clock_and_picks_the_next_step() {
    // "20 menit" is a budget the parser cannot read and the model can.
    let events = || {
        vec![
            (330, said("riset ini, 20 menit")),
            (60, said("and the docs")),
        ]
    };
    let (answer, mock) = with_model(picks(0.1), events(), &[]).await;
    assert_eq!(answer["decision"], "deny", "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert!(reason.contains("6m of a 20m timebox"), "{reason}");
    assert!(reason.contains("Compute the numbers"), "{reason}");
    assert_eq!(answer["max_denies"], 10);
    assert_eq!(answer["usage"]["input_tokens"], 90);
    let request = &mock.requests()[0];
    assert_eq!(request.body["model"], "decider");
    let state = request.body["state"].as_str().unwrap();
    assert!(state.contains("[message 2] and the docs"), "{state}");
    assert!(state.contains("[answer just given] an answer"), "{state}");
    // The work is done and a quarter of the time is used: the turn may end.
    let (answer, _mock) = with_model(picks(0.95), events(), &[]).await;
    assert_eq!(answer["decision"], "allow", "{answer}");
}

#[tokio::test]
async fn without_a_decision_the_words_still_set_the_clock() {
    let events = || vec![(60, said("dig, you have 10m"))];
    let (answer, _mock) = with_model(Reply::Http(503, "down".into()), events(), &[]).await;
    assert_eq!(answer["decision"], "deny", "{answer}");
    let late = Reply::SseAfter(Duration::from_secs(20), "{}".into());
    let begun = std::time::Instant::now();
    let (answer, _mock) = with_model(late, events(), &["--timeout-ms", "200"]).await;
    assert_eq!(answer["decision"], "deny", "{answer}");
    assert!(begun.elapsed() < Duration::from_secs(10), "the turn waited");
}

/// The gate in a real session: its first denial reaches the model as a message,
/// and its own `max_denies` lets it hold the turn open more than once.
#[tokio::test]
async fn the_gate_holds_a_whole_turn_open() {
    let turns = ["one", "two", "three"].map(|text| Reply::Sse(sse(&text_turn(text, 0))));
    let mock = Mock::start(turns.into()).await;
    let config = format!(
        "[gates]\nturn_end = '''{} \"{}\" --max-denies 2 --steering \"{{left}} left of {{target}}\"'''\n",
        python(),
        fwd(SCRIPT),
    );
    let args = ["run", "--json", "research it, you have 10m"];
    let run = run_task(&mock, &args, &[], None, &config).await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let requests = mock.requests();
    assert_eq!(requests.len(), 3, "sent back twice, then let through");
    assert!(requests[1].body.to_string().contains("10m left of 10m"));
}

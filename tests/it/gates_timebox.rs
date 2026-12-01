//! Integration tests filed by feature: `gates` (the built-in `timebox`).

// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

use std::time::Duration;

use crate::support::*;

/// A config with the built-in timebox as the only gate.
fn timebox(options: &str) -> String {
    format!("[gates.timebox]\nbuiltin = 'timebox'\n{options}")
}

/// One Decisions API answer: `answers` as the endpoint returns them.
fn decision(answers: serde_json::Value) -> String {
    serde_json::json!({
        "model": "perplexity/pplx-decider-flash-v1.3-20261112",
        "answers": answers,
        "usage": {"input_tokens": 90, "output_tokens": 4, "cost": 0},
    })
    .to_string()
}

/// A mock that answers `/decisions` itself and leaves the chat script alone, so
/// a test's `Reply::Sse` list is still only what the model says.
async fn with_decisions(script: Vec<Reply>, answers: serde_json::Value) -> Mock {
    let body = decision(answers);
    Mock::start_routed(script, move |recorded: &Recorded| {
        recorded
            .path
            .contains("/decisions")
            .then(|| Reply::Sse(body.clone()))
    })
    .await
}

#[tokio::test]
async fn a_closed_window_lets_the_turn_end() {
    // A one-second window and a model answer that takes two of them: by the time
    // it stops the clock is out, so the gate has nothing to send back.
    let mock = Mock::start(vec![Reply::SseAfter(
        Duration::from_secs(2),
        sse(&text_turn("done", 0)),
    )])
    .await;
    let run = run_task(
        &mock,
        &["run", "--json", "say hi"],
        &[],
        None,
        &timebox("parser = 'text'\nduration = '1s'\n"),
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let gates = run.events_of("gate");
    assert_eq!(gates.len(), 1, "{}", run.stderr);
    assert_eq!(gates[0]["event"], "turn_end");
    assert_eq!(gates[0]["decision"], "allow");
    assert!(
        gates[0]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("window closed"),
        "{}",
        gates[0]
    );
    assert_eq!(mock.request_count(), 1, "the turn was not sent back");
}

#[tokio::test]
async fn the_gate_stops_the_model_finishing_early_and_speaks_for_itself() {
    // The prompt asks for ten minutes and the model stops at once: the gate
    // denies, the steering reaches the model, and a second stop is refused too
    // while the budget lasts.
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn("first", 0))),
        Reply::Sse(sse(&text_turn("second", 0))),
    ])
    .await;
    let run = run_task(
        &mock,
        &["run", "--json", "research it, you have 10m"],
        &[],
        None,
        &timebox(
            "parser = 'text'\nmax_denies = 1\nsteering = 'only {left} left of {target}, you stopped at {elapsed}'\n",
        ),
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let requests = mock.requests();
    assert_eq!(
        requests.len(),
        2,
        "the first stop was refused, the second was let through"
    );
    let second = requests[1].body.to_string();
    assert!(
        second.contains("only 10m left of 10m, you stopped at 0s"),
        "the steering reached the model: {second}"
    );
    let gates = run.events_of("gate");
    assert_eq!(gates[0]["decision"], "deny", "{}", gates[0]);
    assert_eq!(gates[1]["decision"], "deny", "{}", gates[1]);
    // The second deny is logged but not enforced: the budget is one.
    let nudges = run
        .events_of("user")
        .into_iter()
        .filter(|event| event["from"] == "gate")
        .count();
    assert_eq!(nudges, 1, "one nudge, not two: {}", run.stderr);
    assert!(
        run.events_of("error")
            .iter()
            .any(|event| event["message"].as_str().unwrap_or("").contains("ignored")),
        "{:?}",
        run.events_of("error")
    );
}

#[tokio::test]
async fn max_denies_lets_a_timebox_keep_the_turn_open() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn("one", 0))),
        Reply::Sse(sse(&text_turn("two", 0))),
        Reply::Sse(sse(&text_turn("three", 0))),
    ])
    .await;
    let run = run_task(
        &mock,
        &["run", "--json", "dig, you have 10m"],
        &[],
        None,
        &timebox("parser = 'text'\nmax_denies = 2\n"),
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(mock.request_count(), 3, "{}", run.stderr);
    let reasons: Vec<&str> = run
        .events_of("user")
        .into_iter()
        .filter(|event| event["from"] == "gate")
        .map(|event| event["text"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(reasons.len(), 2, "{reasons:?}");
    assert!(reasons[0].contains("not accepted"), "{reasons:?}");
    assert!(
        reasons[1].contains("Still not accepted (blocked 2 times this turn)"),
        "{reasons:?}"
    );
    // The steering the default prompt gives says what is left, so the model can
    // judge how much more work is owed.
    assert!(reasons[0].contains("You have 10m left."), "{reasons:?}");
}

#[tokio::test]
async fn a_prompt_with_no_clock_is_left_alone() {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("done", 0)))]).await;
    let run = run_task(
        &mock,
        &["run", "--json", "explain the 5 minute rule"],
        &[],
        None,
        &timebox("parser = 'text'\nonly_when_asked = true\n"),
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(mock.request_count(), 1, "{}", run.stderr);
    let gate = run.one_event("gate");
    assert_eq!(gate["decision"], "allow");
    assert_eq!(gate["reason"], "", "no window, no comment");
}

#[tokio::test]
async fn the_configured_duration_timeboxes_every_turn() {
    // No clock in the prompt, so the gate's own `duration` is the window.
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn("one", 0))),
        Reply::Sse(sse(&text_turn("two", 0))),
    ])
    .await;
    let run = run_task(
        &mock,
        &["run", "--json", "look into it"],
        &[],
        None,
        &timebox("parser = 'text'\nduration = '15m'\nmax_denies = 1\nsteering = 'keep going'\n"),
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(mock.request_count(), 2, "{}", run.stderr);
    let requests = mock.requests();
    assert!(
        requests[1].body.to_string().contains("keep going"),
        "the steering reached the model"
    );
}

#[tokio::test]
async fn a_bad_duration_is_a_config_error_before_the_model_is_called() {
    for duration in ["'soon'", "0", "[]"] {
        let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("x", 0)))]).await;
        let run = run_task(
            &mock,
            &["run", "--json", "go"],
            &[],
            None,
            &timebox(&format!("duration = {duration}\n")),
        )
        .await;
        assert_ne!(run.code, 0, "duration {duration} was accepted");
        assert!(
            run.stderr.contains("duration"),
            "duration {duration}: {}",
            run.stderr
        );
        assert_eq!(mock.request_count(), 0, "a bad config reached the model");
    }
}

#[tokio::test]
async fn the_timebox_only_runs_at_turn_end() {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("x", 0)))]).await;
    let run = run_task(
        &mock,
        &["run", "--json", "go"],
        &[],
        None,
        "[gates.timebox]\nbuiltin = 'timebox'\nevent = 'before_tool'\n",
    )
    .await;
    assert_ne!(run.code, 0);
    assert!(
        run.stderr.contains("turn_end"),
        "the error names the event it supports: {}",
        run.stderr
    );
    assert_eq!(mock.request_count(), 0);
}

#[tokio::test]
async fn the_gate_document_names_the_budget_it_measured() {
    // A closed window still reports what it measured, so a session's log says
    // whether a turn was ever timeboxed and for how long.
    let mock = Mock::start(vec![Reply::SseAfter(
        Duration::from_secs(2),
        sse(&text_turn("done", 0)),
    )])
    .await;
    let run = run_task(
        &mock,
        &["run", "--json", "check"],
        &[],
        None,
        &timebox("parser = 'text'\nduration = '1s'\n"),
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let gate = run.one_event("gate");
    assert_eq!(gate["decision"], "allow");
    assert_eq!(gate["gate"], "timebox");
    let reason = gate["reason"].as_str().unwrap_or("");
    assert!(reason.contains("of 1s"), "{reason:?}");
}

// ------------------------------------------------------- the decision call

#[tokio::test]
async fn the_decision_call_reads_the_clock_the_prompt_states() {
    // "you have 10m" in the prompt, but the answer says 20: the model's reading
    // is the one the gate uses, and the deny says so.
    let mock = with_decisions(
        vec![
            Reply::Sse(sse(&text_turn("one", 0))),
            Reply::Sse(sse(&text_turn("two", 0))),
        ],
        serde_json::json!({
            "governs": {"type": "choice", "choice": "m1",
                        "probabilities": {"m1": 0.98, "none": 0.02}},
            "budget": {"type": "choice", "choice": "n20",
                       "probabilities": {"n20": 0.97}},
            "done": {"type": "noul", "noul": 0.1},
            "move": {"type": "choice", "choice": "source",
                     "probabilities": {"source": 0.81}}
        }),
    )
    .await;
    let run = run_task(
        &mock,
        &["run", "--json", "dig into it, you have 10m"],
        &[],
        None,
        &timebox("max_denies = 1\n"),
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let requests = mock.requests();
    let decisions: Vec<&Recorded> = requests
        .iter()
        .filter(|request| request.path.contains("/decisions"))
        .collect();
    // One call per `turn_end`, carrying every question at once: the gate ran
    // twice (deny, then the budget was spent), so two calls, not eight.
    assert_eq!(
        decisions.len(),
        2,
        "one call per turn end, not one per question"
    );
    // The call is the one the gate documents: messages and answer, no tool output.
    let body = &decisions[0].body;
    assert_eq!(body["model"], "perplexity/pplx-decider-flash-v1.3:free");
    assert!(
        body["state"]
            .as_str()
            .unwrap_or("")
            .contains("you have 10m"),
        "{}",
        body["state"]
    );
    assert!(body["questions"]["governs"].is_object());
    let chat = requests
        .iter()
        .filter(|request| !request.path.contains("/decisions"))
        .count();
    assert_eq!(chat, 2, "two completions: {}", run.stderr);
    // The window came from the model (`n20`), not from the parser's `10m`.
    let gate = run.events_of("gate");
    let first = gate[0]["reason"].as_str().unwrap_or("");
    assert!(
        first.contains("20m"),
        "the model's budget was used: {first:?}"
    );
    // And the move it picked is the sentence the model is told to do next.
    assert!(
        first.contains("Read the source"),
        "the chosen move reached the steering: {first:?}"
    );
}

#[tokio::test]
async fn a_failed_decision_call_falls_back_to_the_text_parser() {
    // The endpoint is down. The gate must still timebox the prompt: the parser
    // reads "you have 10m" and the deny reports it, and the session says why it
    // fell back rather than failing the turn.
    let mock = Mock::start_routed(
        vec![
            Reply::Sse(sse(&text_turn("one", 0))),
            Reply::Sse(sse(&text_turn("two", 0))),
        ],
        |recorded: &Recorded| {
            recorded
                .path
                .contains("/decisions")
                .then(|| Reply::Http(503, "down".into()))
        },
    )
    .await;
    let run = run_task(
        &mock,
        &["run", "--json", "dig into it, you have 10m"],
        &[],
        None,
        &timebox("max_denies = 1\nsteering = 'keep going, {left} left of {target}'\n"),
    )
    .await;
    assert_eq!(run.code, 0, "a dead decision call does not fail the turn");
    let nudges: Vec<String> = run
        .events_of("user")
        .into_iter()
        .filter(|event| event["from"] == "gate")
        .filter_map(|event| event["text"].as_str().map(str::to_string))
        .collect();
    assert_eq!(nudges.len(), 1, "{nudges:?}");
    assert!(
        nudges[0].contains("10m of 10m") || nudges[0].contains("10m left of 10m"),
        "the parser's budget was used: {nudges:?}"
    );
    // The fallback is said out loud in the session log, once.
    // The fallback is in the log, as a gate error record: the reason a turn went
    // to the parser is not something a person has to guess later.
    let notes: Vec<String> = run
        .events_of("error")
        .into_iter()
        .filter(|event| event["where"] == "gate")
        .filter_map(|event| event["message"].as_str().map(str::to_string))
        .collect();
    assert!(
        notes
            .iter()
            .any(|note| note.contains("reading the clock from text")),
        "the fallback is recorded: {notes:?}"
    );
}

#[tokio::test]
async fn a_slow_decision_call_does_not_hold_the_turn() {
    // A decision call slower than `timeout` is given up on, and the turn goes on
    // with the parser: a gate that waits on a nice-to-have is a gate that hangs.
    let mock = Mock::start_routed(
        vec![
            Reply::Sse(sse(&text_turn("one", 0))),
            Reply::Sse(sse(&text_turn("two", 0))),
        ],
        |recorded: &Recorded| {
            recorded.path.contains("/decisions").then(|| {
                Reply::SseAfter(
                    Duration::from_secs(3),
                    decision(serde_json::json!({
                        "governs": {"type": "choice", "choice": "m1"},
                        "budget": {"type": "choice", "choice": "n60"}
                    })),
                )
            })
        },
    )
    .await;
    let started = std::time::Instant::now();
    let run = run_task(
        &mock,
        &["run", "--json", "dig into it, you have 10m"],
        &[],
        None,
        &timebox("max_denies = 1\ntimeout_ms = 150\nsteering = '{left} left of {target}'\n"),
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the gate waited out the decision call"
    );
    let nudges: Vec<String> = run
        .events_of("user")
        .into_iter()
        .filter(|event| event["from"] == "gate")
        .filter_map(|event| event["text"].as_str().map(str::to_string))
        .collect();
    // `n60` would have been the model's answer; the parser's 10m is what ran.
    assert_eq!(nudges.len(), 1, "{nudges:?}");
    assert!(nudges[0].contains("of 10m"), "{nudges:?}");
    let notes: Vec<String> = run
        .events_of("error")
        .into_iter()
        .filter(|event| event["where"] == "gate")
        .filter_map(|event| event["message"].as_str().map(str::to_string))
        .collect();
    assert!(
        notes.iter().any(|note| note.contains("took over")),
        "{notes:?}"
    );
}

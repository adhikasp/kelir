use super::*;
use crate::log::event::{CallInfo, CallSettle, EventBody, SystemInfo, call_settle, call_start};

fn started(id: &str, parent: Option<&str>) -> EventBody {
    EventBody::SessionStarted {
        format: 1,
        id: id.into(),
        parent: parent.map(str::to_string),
        depth: u32::from(parent.is_some()),
        cwd: "/w".into(),
        os: "linux".into(),
        kelir_version: "0".into(),
        provider: "p".into(),
        model: "m".into(),
        system: SystemInfo {
            text: "s".into(),
            hash: "h".into(),
        },
        sources: vec![],
        tools: vec![],
        reasoning_effort: None,
        key_origin: None,
    }
}

fn user(text: &str, from: &str) -> EventBody {
    EventBody::User {
        text: text.into(),
        from: from.into(),
        delivery: "now".into(),
        attachments: vec![],
    }
}

fn step(n: u32) -> EventBody {
    EventBody::StepStarted {
        step: n,
        provider: "p".into(),
        model: "m2".into(),
        request_hash: "h".into(),
    }
}

fn turn_ended(outcome: &str, text: &str) -> EventBody {
    EventBody::TurnEnded {
        outcome: outcome.into(),
        reason: None,
        final_text: text.into(),
    }
}

fn session_ended() -> EventBody {
    EventBody::SessionEnded {
        reason: "stopped".into(),
    }
}

fn error(message: &str) -> EventBody {
    EventBody::problem("config", message)
}

fn lines(from: u64, bodies: &[EventBody]) -> String {
    (from..)
        .zip(bodies)
        .map(|(seq, body)| serde_json::to_string(&LogEvent::new(seq, body.clone())).unwrap() + "\n")
        .collect()
}

fn append(dir: &Path, text: &str) {
    use std::io::Write as _;
    std::fs::File::options()
        .create(true)
        .append(true)
        .open(dir.join("events.jsonl"))
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

fn fold(bodies: &[EventBody]) -> Fold {
    let mut fold = Fold::default();
    for line in lines(1, bodies).lines() {
        fold.take(&serde_json::from_str(line).unwrap());
    }
    fold
}

/// The session as it looks with no process, its parent saying `settled`.
fn gone(bodies: &[EventBody], settled: Option<&str>) -> (&'static str, Option<String>) {
    let dir = tempfile::tempdir().unwrap();
    let seen = Seen::new(fold(bodies), dir.path(), None, |_| {
        settled.map(str::to_string)
    });
    (seen.state(), seen.outcome().map(str::to_string))
}

#[test]
fn a_turn_opens_with_a_message_and_counts_its_steps() {
    let mut bodies = vec![
        started("a", None),
        error("before"),
        user("one\ntwo", "cli"),
        step(1),
    ];
    let now = fold(&bodies);
    let turn = now.turn.unwrap();
    assert_eq!((turn.n, turn.steps, turn.text.as_str()), (1, 1, "one two"));
    assert_eq!(turn.origin.as_deref(), Some("cli"));
    assert_eq!((now.model.as_str(), now.kind.as_str()), ("m2", "session"));
    assert_eq!(
        now.error, None,
        "an error from before the turn stays with it"
    );

    // A message inside the turn joins it.
    bodies.extend([user("more", "channel"), step(2), turn_ended("done", "yes")]);
    let now = fold(&bodies);
    assert!(now.turn.is_none());
    let last = now.last.unwrap();
    assert_eq!((last.n, last.outcome.as_str()), (1, "done"));
    assert_eq!(now.steps, 2);
    bodies.push(user("again", "cli"));
    let now = fold(&bodies);
    assert_eq!(now.turn.unwrap().n, 2);
    assert_eq!(now.task.as_deref(), Some("one two"));
}

#[test]
fn a_session_without_a_process_ended_or_crashed() {
    let (open, done) = (user("x", "cli"), turn_ended("done", "y"));
    let start = started("a", None);
    let some = |text: &str| Some(text.to_string());
    assert_eq!(gone(std::slice::from_ref(&start), None), (ENDED, None));
    assert_eq!(gone(&[start.clone(), open.clone()], None), (CRASHED, None));
    let closed = [start.clone(), open.clone(), done.clone()];
    assert_eq!(gone(&closed, None), (ENDED, some("done")));
    // Ended in the middle of a turn: the turn was stopped.
    let stopped = [start, open.clone(), session_ended()];
    assert_eq!(gone(&stopped, None), (ENDED, some("stopped")));
    // A killed child wrote nothing; its parent did.
    let child = [started("c", Some("a")), open];
    assert_eq!(gone(&child, Some("killed")), (ENDED, some("killed")));
    // One that finished is `done` once its parent has the answer, not before.
    let finished = [started("c", Some("a")), user("x", "parent"), done];
    assert_eq!(gone(&finished, None), (ENDED, None));
    assert_eq!(gone(&finished, Some("done")), (ENDED, some("done")));
}

#[test]
fn a_session_with_a_process_runs_or_idles() {
    let dir = tempfile::tempdir().unwrap();
    crate::features::names::write_owner(dir.path());
    let see = |bodies: &[EventBody]| {
        let seen = Seen::new(fold(bodies), dir.path(), Some("n".into()), |_| None);
        assert_eq!(seen.pid, Some(std::process::id()));
        (seen.line(dir.path()), seen.alive())
    };
    let mut bodies = vec![started("a", None), user("x", "cli")];
    let (line, alive) = see(&bodies);
    assert!(alive);
    assert_eq!(line["state"], RUNNING);
    assert_eq!(line["outcome"], Value::Null);
    assert_eq!(line["turn"]["n"], 1);
    bodies.push(turn_ended("done", "the answer"));
    let (line, _) = see(&bodies);
    assert_eq!(line["state"], IDLE);
    assert_eq!(line["outcome"], "done");
    assert_eq!(line["last"]["final_text"], "the answer");
    assert_eq!((&line["v"], &line["name"]), (&json!(VERSION), &json!("n")));
}

#[test]
fn a_child_is_known_by_its_parent_and_its_end_by_the_parents_log() {
    let info = CallInfo {
        session: Some("c".into()),
        ..CallInfo::default()
    };
    let parent = fold(&[
        started("a", None),
        call_start("k1", "child", info),
        call_settle("k1", "child", "killed", CallSettle::default()),
    ]);
    assert_eq!(parent.settled["c"], "killed");
    let child = fold(&[started("c", Some("a")), user("do it", "parent")]);
    assert_eq!((child.kind.as_str(), child.depth), ("child", 1));
}

#[test]
fn a_job_is_listed_only_while_its_status_says_it_runs() {
    let dir = tempfile::tempdir().unwrap();
    let mut bodies = vec![
        started("a", None),
        call_start("b1", "bg", CallInfo::bg("sleep 9".into())),
    ];
    let now = fold(&bodies);
    assert_eq!(now.jobs["b1"].cmd, "sleep 9");
    assert!(Seen::new(now, dir.path(), None, |_| None).jobs.is_empty());
    bodies.push(call_settle("b1", "bg", "exited", CallSettle::default()));
    assert!(fold(&bodies).jobs.is_empty());
}

#[test]
fn a_listing_knows_the_same_as_a_reading() {
    let dir = tempfile::tempdir().unwrap();
    let info = CallInfo {
        session: Some("c".into()),
        ..CallInfo::default()
    };
    let bodies = [
        started("a", Some("p")),
        call_start("k1", "child", info),
        call_settle("k1", "child", "killed", CallSettle::default()),
    ];
    append(dir.path(), &lines(1, &bodies));
    // The first reads the log and the second what the first stored.
    for _ in 0..2 {
        let head = Head::load(dir.path()).unwrap();
        assert_eq!((head.id.as_str(), head.parent.as_deref()), ("a", Some("p")));
        assert_eq!(head.settled["c"], "killed");
        let whole = |fold: Fold| serde_json::to_value(fold).unwrap();
        assert_eq!(
            whole(head.fold().unwrap()),
            whole(load(dir.path()).unwrap())
        );
    }
}

#[test]
fn a_log_that_grew_is_read_on_from_where_the_last_reading_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let all = [
        started("a", None),
        user("x", "cli"),
        step(1),
        turn_ended("done", "y"),
        user("z", "cli"),
    ];
    let whole = |fold: &Fold| serde_json::to_value(fold).unwrap();
    let text = lines(1, &all);
    let ends: Vec<usize> = text.match_indices('\n').map(|(at, _)| at + 1).collect();
    append(dir, &text[..ends[1] + 7]);
    let first = load(dir).unwrap();
    assert_eq!(first.steps, 0);
    assert!(first.turn.is_some());
    // The first part is made unreadable, so only a reading that continues can still know it.
    let log = dir.join("events.jsonl");
    let blank = " ".repeat(ends[1] - 1) + "\n" + &text[ends[1]..];
    std::fs::write(&log, blank).unwrap();
    let grown = load(dir).unwrap();
    assert_eq!(whole(&grown), {
        let mut fold = Fold::default();
        for line in text.lines() {
            fold.take(&serde_json::from_str(line).unwrap());
        }
        whole(&fold)
    });

    // Unchanged: the stored one is the answer.
    let stored = dir.join(FILE);
    let edited = std::fs::read_to_string(&stored)
        .unwrap()
        .replace("\"m2\"", "\"stored\"");
    std::fs::write(&stored, edited).unwrap();
    assert_eq!(load(dir).unwrap().model, "stored");
    // Damaged, or another layout: read the log again.
    for bad in ["{", "{\"layout\":0}"] {
        std::fs::write(&log, &text).unwrap();
        std::fs::write(&stored, bad).unwrap();
        assert_eq!(whole(&load(dir).unwrap()), whole(&grown));
    }
    // Shorter: another log.
    std::fs::write(&log, lines(1, &[started("b", None)])).unwrap();
    assert_eq!(load(dir).unwrap().id, "b");
    std::fs::write(&log, "").unwrap();
    assert!(load(dir).is_none());
}

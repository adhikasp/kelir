//! `kelir peer ls|send`: two live sessions find each other and exchange a
//! named message, resolved by id and by Herdr pane address.

use std::path::Path;
use std::process::Stdio;

use serde_json::Value;

use crate::support::*;

struct PeerCli {
    code: i32,
    stdout: String,
    stderr: String,
}

async fn peer(state: &Path, sender: Option<&str>, args: &[&str]) -> PeerCli {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_kelir"));
    scrub_tokio(&mut command);
    command
        .arg("peer")
        .args(args)
        .env("KELIR_STATE_DIR", state)
        .env("KELIR_HOME", state.join("home"))
        .env("KELIR_CONFIG_DIR", state.join("no-config"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(id) = sender {
        command.env("KELIR_PARENT", id);
    }
    let output = tokio::time::timeout(CEILING, command.output())
        .await
        .expect("kelir peer timed out")
        .expect("run kelir peer");
    PeerCli {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

#[tokio::test]
async fn peer_ls_and_send_coordinate_two_live_sessions() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn("a ready", 0))),
        Reply::Sse(sse(&text_turn("b ready", 0))),
        Reply::Sse(sse(&text_turn("b answered a", 0))),
        Reply::Sse(sse(&text_turn("a answered b", 0))),
    ])
    .await;
    let mut a = LiveSession::start(&mock, &["run", "--keep", "--json", "task a"], "").await;
    let ended = a.wait_for("turn_ended").await;
    assert_eq!(ended["outcome"], "done", "{ended}");
    let mut b = LiveSession::start_reusing(
        a.state.clone(),
        &mock,
        &["run", "--keep", "--json", "task b"],
        "",
    )
    .await;
    let ended = b.wait_for("turn_ended").await;
    assert_eq!(ended["outcome"], "done", "{ended}");
    std::fs::write(a.session_dir.join("pane"), "tTestA").unwrap();
    std::fs::write(b.session_dir.join("pane"), "tTestB").unwrap();

    // From inside A: both sessions are listed, only A is `me`.
    let out = peer(&a.state, Some(&a.id), &["ls", "--json"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let rows: Vec<Value> = serde_json::from_str(out.stdout.trim()).expect("peer ls --json array");
    let row_a = rows
        .iter()
        .find(|row| row["id"] == a.id.as_str())
        .unwrap_or_else(|| panic!("A missing from {rows:?}"));
    let row_b = rows
        .iter()
        .find(|row| row["id"] == b.id.as_str())
        .unwrap_or_else(|| panic!("B missing from {rows:?}"));
    assert_eq!(row_a["me"], true);
    assert_eq!(row_a["state"], "done");
    assert_eq!(row_a["kind"], "session");
    assert!(
        row_a["task"].as_str().unwrap_or("").contains("task a"),
        "{row_a}"
    );
    assert_eq!(row_a["pane"]["address"], "tTestA");
    assert_eq!(row_b["me"], false);
    assert_eq!(row_b["task"], "task b");
    assert_eq!(row_b["pane"]["address"], "tTestB");

    // Outside a session: no row is `me`.
    let out = peer(&a.state, None, &["ls", "--json"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let rows: Vec<Value> = serde_json::from_str(out.stdout.trim()).unwrap();
    assert!(rows.iter().all(|row| row["me"] == false), "{rows:?}");

    // A sends to B by id: the message arrives attributed, with the reply command.
    let sent = peer(&a.state, Some(&a.id), &["send", &b.id, "ping from A"]).await;
    assert_eq!(sent.code, 0, "{}{}", sent.stdout, sent.stderr);
    let answer: Value = serde_json::from_str(sent.stdout.trim()).expect("answer line");
    assert_eq!(answer["ok"], true, "{answer}");
    let user = b.wait_for("user").await;
    let reply = format!(
        "[peer message from {}]\nping from A\n\nreply with: kelir peer send {} \"<your reply>\"",
        a.id, a.id
    );
    assert_eq!(user["text"], reply.as_str(), "{user}");
    assert_eq!(user["from"], format!("peer:{}", a.id));
    let ended = b.wait_for("turn_ended").await;
    assert_eq!(ended["outcome"], "done", "{ended}");

    // B replies by Herdr pane address; A gets it with B's id as the sender.
    let sent = peer(&a.state, Some(&b.id), &["send", "tTestA", "pong from B"]).await;
    assert_eq!(sent.code, 0, "{}{}", sent.stdout, sent.stderr);
    let user = a.wait_for("user").await;
    assert!(
        user["text"]
            .as_str()
            .unwrap_or("")
            .starts_with(&format!("[peer message from {}]\npong from B", b.id)),
        "{user}"
    );
    assert_eq!(user["from"], format!("peer:{}", b.id));
    let ended = a.wait_for("turn_ended").await;
    assert_eq!(ended["outcome"], "done", "{ended}");
    assert_eq!(mock.request_count(), 4);

    // Refusals: self-send, an unknown target, and empty text.
    let refused = peer(&a.state, Some(&a.id), &["send", &a.id, "hi"]).await;
    assert_eq!(refused.code, 1, "{}", refused.stdout);
    assert!(refused.stderr.contains("itself"), "{}", refused.stderr);
    let missing = peer(&a.state, Some(&a.id), &["send", "ses_nope", "hi"]).await;
    assert_eq!(missing.code, 1, "{}", missing.stdout);
    let empty = peer(&a.state, Some(&a.id), &["send", &b.id]).await;
    assert_eq!(empty.code, 2, "{}", empty.stdout);

    // B does not own the temp dir holding the shared state; end it first.
    let (code, stderr) = b.end().await;
    assert_eq!(code, 0, "{stderr}");
    let (code, stderr) = a.end().await;
    assert_eq!(code, 0, "{stderr}");
}

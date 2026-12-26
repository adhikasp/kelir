//! `kelir state`: the published state of sessions, once and followed.

use std::io::{BufRead as _, BufReader};
use std::process::Stdio;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use serde_json::Value;

use crate::support::{LiveSession, Mock, Reply, Sandbox, eventually_within, sse, text_turn};

/// The lines `kelir state --follow` prints, as they come.
struct Follow {
    child: std::process::Child,
    lines: mpsc::Receiver<Value>,
}

impl Follow {
    fn start(sandbox: &Sandbox, args: &[&str]) -> Self {
        let mut command = sandbox.kelir_command("http://127.0.0.1:9/v1");
        command
            .args(["state", "--follow"])
            .args(args)
            .stdout(Stdio::piped());
        let mut child = sandbox.guard.spawn_sync(&mut command).expect("spawn");
        let out = BufReader::new(child.stdout.take().unwrap());
        let (send, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in out.lines().map_while(Result::ok) {
                if send.send(serde_json::from_str(&line).unwrap()).is_err() {
                    return;
                }
            }
        });
        Self { child, lines }
    }

    /// The next line for which `wanted` holds.
    fn until(&self, wanted: impl Fn(&Value) -> bool) -> Value {
        let mut seen = Vec::new();
        while let Ok(line) = self.lines.recv_timeout(Duration::from_secs(20)) {
            if wanted(&line) {
                return line;
            }
            seen.push(line);
        }
        panic!("no such line, only {seen:#?}");
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn following_a_session_shows_its_turn_start_and_end_and_then_the_session_end() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn("first", 0))),
        Reply::Gated(gate.clone(), sse(&text_turn("second", 0))),
    ])
    .await;
    let mut live = LiveSession::start(&mock, &["run", "--keep", "--json", "one"], "").await;
    live.wait_for("turn_ended").await;
    let sandbox = Sandbox::from_live(&live);
    let follow = Follow::start(&sandbox, &[]);

    let idle = follow.until(|line| line["state"] == "idle");
    assert_eq!(idle["id"], live.id.as_str());
    assert_eq!((&idle["v"], &idle["last"]["n"]), (&1.into(), &1.into()));
    assert_eq!(idle["last"]["final_text"], "first");
    assert!(idle["pid"].is_u64() && idle["turn"].is_null());

    assert_eq!(live.ctl(&["say", "two"]).await.code, 0);
    let running = follow.until(|line| line["state"] == "running");
    assert_eq!(running["turn"]["n"], 2);
    assert_eq!(running["turn"]["text"], "two");
    assert!(running["outcome"].is_null());

    gate.notify_one();
    let idle = follow.until(|line| line["state"] == "idle");
    assert_eq!(idle["last"]["n"], 2);
    assert_eq!(idle["last"]["final_text"], "second");

    assert_eq!(live.ctl(&["end"]).await.code, 0);
    let ended = follow.until(|line| line["state"] == "ended");
    assert_eq!(
        (&ended["outcome"], &ended["pid"]),
        (&"done".into(), &Value::Null)
    );

    // Without --follow a session that is over is given only when asked for.
    let none = sandbox.kelir(&mock.base_url(), &["state"], &[]).await;
    assert_eq!((none.code, none.stdout.as_str()), (0, ""));
    for args in [["state", "--all"], ["state", &live.id]] {
        let one = sandbox.kelir(&mock.base_url(), &args, &[]).await;
        assert_eq!(serde_json::from_str::<Value>(&one.stdout).unwrap(), ended);
    }
    let unknown = sandbox
        .kelir(&mock.base_url(), &["state", "nope"], &[])
        .await;
    assert_eq!(unknown.code, 1);
}

/// It has nothing to write, so only looking at the pipe can tell it.
#[tokio::test(flavor = "multi_thread")]
async fn following_ends_when_nobody_reads_it() {
    let sandbox = Sandbox::new("");
    let mut command = sandbox.kelir_command("http://127.0.0.1:9/v1");
    command.args(["state", "--follow"]).stdout(Stdio::piped());
    let mut child = sandbox.guard.spawn_sync(&mut command).expect("spawn");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(child.try_wait().unwrap().is_none(), "it follows");
    drop(child.stdout.take());
    let gone = eventually_within(Duration::from_secs(20), || {
        child.try_wait().unwrap().is_some()
    })
    .await;
    assert!(gone, "still following with nobody reading");
}

/// A killed session cannot say so; its missing process does.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_dies_in_a_turn_is_shown_as_crashed() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let mock = Mock::start(vec![Reply::Gated(gate, sse(&text_turn("never", 0)))]).await;
    let mut live = LiveSession::start(&mock, &["run", "--json", "one"], "").await;
    live.wait_for("step_started").await;
    let sandbox = Sandbox::from_live(&live);
    let follow = Follow::start(&sandbox, &[&live.id]);
    follow.until(|line| line["state"] == "running");
    live.kill().await;
    let dead = follow.until(|line| line["state"] == "crashed");
    assert!(dead["pid"].is_null() && dead["outcome"].is_null());
    assert_eq!(dead["turn"]["text"], "one");
}

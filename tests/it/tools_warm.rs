//! The processes a bash call finds ready: they are used, they show nothing they should not, and none
//! outlives the turn or the session that started it. Linux with a user systemd manager only.

// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

use std::sync::Arc;

use crate::support::*;
use serde_json::json;

fn supported() -> bool {
    cfg!(target_os = "linux") && kelir::sys::scope::available()
}

/// Processes below `parent`, at any depth, with their command lines.
fn below(parent: u32) -> Vec<(u32, String)> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let parent = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1)?.parse::<u32>().ok());
        let line = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
        let line = String::from_utf8_lossy(&line).replace('\0', " ");
        all.push((pid, parent.unwrap_or(0), line));
    }
    let mut found = Vec::new();
    let mut parents = vec![parent];
    while let Some(parent) = parents.pop() {
        for (pid, _, line) in all.iter().filter(|(_, above, _)| *above == parent) {
            parents.push(*pid);
            found.push((*pid, line.clone()));
        }
    }
    found
}

/// The start of a response that calls `bash`, and the rest of it.
fn split_call(command: &str) -> (String, String) {
    let body = sse(&tool_turn("call_1", "bash", &json!({"command": command})));
    let cut = body.find("\n\n").unwrap() + 2;
    (body[..cut].to_string(), body[cut..].to_string())
}

/// A session whose model has named `bash` but not yet said what to run, with its two waiting processes.
async fn waiting(command: &str) -> (Mock, LiveSession, Arc<tokio::sync::Notify>, Vec<u32>) {
    let (first, rest) = split_call(command);
    let gate = Arc::new(tokio::sync::Notify::new());
    let mock = Mock::start(vec![
        Reply::Paused(first, gate.clone(), rest),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let live = LiveSession::start(&mock, &["run", "--keep", "--json", "go"], "").await;
    let pid = live.pid();
    let ready = || {
        let lines = below(pid);
        lines.iter().any(|(_, line)| line.contains("bg-warm"))
            && lines
                .iter()
                .any(|(_, line)| line.contains("bg-exec") && !line.contains("--scope"))
    };
    eventually("the waiting processes", ready, || {
        format!("{:?}", below(pid))
    })
    .await;
    let pids = below(pid).into_iter().map(|(pid, _)| pid).collect();
    (mock, live, gate, pids)
}

#[tokio::test]
async fn a_bash_call_runs_in_the_process_that_was_waiting_for_it() {
    if !supported() {
        return;
    }
    // Its own pid, what its parent was started as, and what it can see of the keys and the call.
    let command = "echo pid=$$; tr '\\0' ' ' < /proc/$PPID/cmdline; echo; \
                   echo key=${OPENROUTER_API_KEY:-none} call=$KELIR_CALL_ID; pwd; exit 3";
    let (_mock, mut live, gate, pids) = waiting(command).await;
    gate.notify_one();
    let settled = live.wait_for("call_settled").await;
    let result = settled["result"].as_str().unwrap_or_default().to_string();
    let pid = result
        .lines()
        .find_map(|line| line.strip_prefix("pid=")?.parse::<u32>().ok())
        .unwrap_or_else(|| panic!("{settled}"));
    assert!(
        pids.contains(&pid),
        "{pid} was not waiting ({pids:?}): {settled}"
    );
    // The waiting shim was started before the call was known, so nothing about it is on its command line.
    assert!(
        result
            .lines()
            .any(|line| line.trim_end().ends_with(" bg-warm")),
        "{settled}"
    );
    assert!(result.contains("key=none call=call_1"), "{settled}");
    assert!(
        result.contains(live.cwd.canonicalize().unwrap().to_str().unwrap()),
        "{settled}"
    );
    assert_eq!(settled["exit_code"], 3, "{settled}");
    live.kill().await;
}

#[tokio::test]
async fn processes_waiting_for_a_call_leave_when_the_session_is_killed() {
    if !supported() {
        return;
    }
    let (_mock, mut live, _gate, pids) = waiting("true").await;
    live.kill().await;
    let left = settle_to_zero(|| pids.iter().filter(|pid| pid_alive(**pid)).count()).await;
    assert_eq!(left, 0, "still running: {pids:?}");
}

#[tokio::test]
async fn processes_waiting_for_a_call_that_never_comes_leave_with_the_turn() {
    if !supported() {
        return;
    }
    let (_mock, mut live, _gate, pids) = waiting("touch ran").await;
    let answer = live.ctl(&["stop"]).await;
    assert_eq!(answer.code, 0, "{}", answer.stderr);
    live.wait_for("turn_ended").await;
    let left = settle_to_zero(|| pids.iter().filter(|pid| pid_alive(**pid)).count()).await;
    assert_eq!(left, 0, "still running: {pids:?}");
    assert!(!live.cwd.join("ran").exists());
    live.kill().await;
}

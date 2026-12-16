//! Linux per-command memory containment: a bash call that exceeds its scope's
//! memory limit dies, and the shim and session survive to run the next call.

// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

use crate::support::*;
use serde_json::json;

/// On Linux with a user systemd manager and python3, a 128 MiB allocation
/// under a 64 MiB scope limit is killed. The first call settles as an error
/// and a second bash call in the same session still runs.
#[tokio::test]
async fn a_bash_call_over_its_scope_limit_dies_and_the_session_continues() {
    if !cfg!(target_os = "linux") || !kelir::sys::scope::available() {
        return;
    }
    let has_python = std::process::Command::new("python3")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false);
    if !has_python {
        return;
    }
    let hog = "python3 -c 'data = b\"x\" * (128 * 1024 * 1024); print(len(data))'";
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_hog",
            "bash",
            &json!({"command": hog, "description": "allocate past the scope limit"}),
        ))),
        Reply::Sse(sse(&tool_turn(
            "call_alive",
            "bash",
            &json!({"command": "printf 'session alive\\n'", "description": "prove the session survived"}),
        ))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let run = run_task(
        &mock,
        &["run", "go"],
        &[
            ("KELIR_TOOL_MEMORY_HIGH", "off"),
            ("KELIR_TOOL_MEMORY_MAX", "64M"),
            ("KELIR_TOOL_MEMORY_SWAP_MAX", "0"),
        ],
        None,
        "",
    )
    .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let settled = run.events_of("call_settled");
    let first = settled
        .iter()
        .find(|event| event["id"] == "call_hog")
        .unwrap_or_else(|| panic!("no call_hog settlement in {:?}", run.events));
    assert_eq!(
        first["outcome"], "error",
        "the over-limit call must fail: {first}\nevents={:?}\nstdout={}\nstderr={}",
        run.events, run.stdout, run.stderr
    );
    let second = settled
        .iter()
        .find(|event| event["id"] == "call_alive")
        .unwrap_or_else(|| panic!("no call_alive settlement in {:?}", run.events));
    assert_eq!(second["outcome"], "ok", "{second}");
    assert_eq!(second["result"], "session alive\n", "{second}");
}

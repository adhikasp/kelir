//! Reviewer-added adversarial tests for M4 (see docs/reviews/M4-review.md).
//!
//! These try to break background jobs rather than mirror the implementation: real
//! processes, real shims, no mocks of the OS. A failing test here is a real bug;
//! each names its finding.

// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

use std::path::Path;
use std::time::{Duration, Instant};

use crate::support::*;
use serde_json::{Value, json};

pub(super) const NO_PROVIDER: &str = "http://127.0.0.1:9/v1";

pub(super) fn pid_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let tasklist = Path::new(&system_root)
            .join("System32")
            .join("tasklist.exe");
        std::process::Command::new(tasklist)
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).contains(&format!("\"{pid}\"")))
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("ps")
            .args(["-p", &pid.to_string()])
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }
}

pub(super) fn force_kill(pid: u32) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .output();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .output();
    }
}

pub(super) fn bytes_len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

pub(super) async fn wait_until(what: &str, timeout: Duration, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    loop {
        if check() {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `bg run` prints the id first.
pub(super) fn id_of(output: &Output) -> String {
    output
        .stdout
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string()
}

pub(super) fn status_of(sandbox: &Sandbox, id: &str) -> Value {
    let path = global_job_root(&sandbox.state)
        .join(id)
        .join(format!("{id}.status"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_default())
        .unwrap_or_else(|_| panic!("no readable status at {}", path.display()))
}

/// The first `calls/*/out` of the only session in the sandbox.
pub(super) fn first_command_out(sandbox: &Sandbox) -> String {
    let session = sandbox.session_dir(&sandbox.only_session());
    let mut dirs: Vec<_> = std::fs::read_dir(session.join("calls"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    std::fs::read_to_string(dirs[0].join("out")).unwrap_or_default()
}

// --------------------------------------------------------------------------

// Closing the reader before the child starts guarantees even a one-line list
// writes into a closed pipe, instead of racing the child against `head`.
#[test]
fn bg_ls_accepts_a_closed_stdout_pipe() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let home = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_kelir"))
        .args(["bg", "ls"])
        .env_remove("KELIR_SESSION_DIR")
        .env_remove("KELIR_SOCK")
        .env("KELIR_HOME", home.path())
        .stdout(writer)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{:?}", output.stderr);
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
}

/// R2 (F2): `kelir bg run` joins its words with spaces, so any argument that
/// contains a space or a quote loses its boundary. A model writes
/// `kelir bg run npm test -- --grep "a b"` the way it would write any command.
#[tokio::test]
async fn r2_bg_run_keeps_argument_boundaries() {
    let sandbox = Sandbox::new("");
    let started = sandbox
        .kelir(
            NO_PROVIDER,
            &["bg", "run", "printf", "[%s]", "a b", "c"],
            &[],
        )
        .await;
    assert_eq!(started.code, 0, "{}", started.stderr);
    let id = id_of(&started);
    let waited = sandbox
        .kelir(NO_PROVIDER, &["bg", "wait", &id, "--timeout", "20"], &[])
        .await;
    assert_eq!(waited.code, 0, "{}", waited.stderr);
    let out = sandbox.kelir(NO_PROVIDER, &["bg", "out", &id], &[]).await;
    assert_eq!(
        out.stdout, "[a b][c]",
        "argument boundaries were lost: {:?}",
        out.stdout
    );
}

/// R3 (F3): a shim killed from outside (`taskkill /F /IM kelir.exe`, an OOM
/// kill, a reboot) leaves `state: running` for ever. `bg wait` hangs, `bg ls`
/// lies, `resume` never settles the job.
#[tokio::test]
async fn r3_a_dead_shim_does_not_leave_the_job_running_for_ever() {
    let sandbox = Sandbox::new("");
    let started = sandbox
        .kelir(NO_PROVIDER, &["bg", "run", "sleep 20"], &[])
        .await;
    assert_eq!(started.code, 0, "{}", started.stderr);
    let id = id_of(&started);
    let status = status_of(&sandbox, &id);
    let shim = status["shim"].as_u64().expect("shim pid") as u32;
    let command = status["pid"].as_u64().expect("command pid") as u32;

    force_kill(shim);
    wait_until("the shim to die", CEILING, || !pid_alive(shim)).await;
    let waited = sandbox
        .kelir(NO_PROVIDER, &["bg", "wait", &id, "--timeout", "4"], &[])
        .await;
    let listed = sandbox.kelir(NO_PROVIDER, &["bg", "ls"], &[]).await;
    // Clean up whatever survived before asserting.
    force_kill(command);
    assert_eq!(
        waited.code, 0,
        "bg wait on a job whose shim is dead: code {} stderr {:?}; bg ls says {:?}",
        waited.code, waited.stderr, listed.stdout
    );
}

/// R6: a hundred quick jobs, started concurrently: all settle, none is left
/// `running`, every id is unique, no temp file is left behind.
#[tokio::test]
async fn r6_a_hundred_quick_jobs() {
    let sandbox = std::sync::Arc::new(Sandbox::new(""));
    let mut handles = Vec::new();
    for batch in 0..5 {
        let mut group = Vec::new();
        for n in 0..20 {
            let sandbox = sandbox.clone();
            group.push(tokio::spawn(async move {
                let output = sandbox
                    .kelir(
                        NO_PROVIDER,
                        &["bg", "run", &format!("echo job-{batch}-{n}")],
                        &[],
                    )
                    .await;
                assert_eq!(output.code, 0, "{}", output.stderr);
                id_of(&output)
            }));
        }
        for handle in group {
            handles.push(handle.await.unwrap());
        }
    }
    let mut unique = handles.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 100, "ids collided");
    let bg = global_job_root(&sandbox.state);
    wait_until("every job to settle", Duration::from_secs(60), || {
        handles.iter().all(|id| {
            std::fs::read_to_string(bg.join(id).join(format!("{id}.status")))
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .map(|status| status["state"] == "exited" && status["exit_code"] == 0)
                .unwrap_or(false)
        })
    })
    .await;
    let leftovers: Vec<String> = std::fs::read_dir(&bg)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    let listed = sandbox.kelir(NO_PROVIDER, &["bg", "ls"], &[]).await;
    assert_eq!(listed.stdout.lines().count(), 100, "{}", listed.stdout);
}

/// R7: a job writing a lot: the status settles, the output is complete, and
/// `bg out --follow` on the finished file stays quick.
#[tokio::test]
async fn r7_a_job_writing_a_lot_of_output() {
    let sandbox = Sandbox::new("");
    let started = sandbox
        .kelir(
            NO_PROVIDER,
            &[
                "bg",
                "run",
                "yes abcdefghijklmnopqrstuvwxyz | head -c 120000000",
            ],
            &[],
        )
        .await;
    let id = id_of(&started);
    let waited = sandbox
        .kelir(NO_PROVIDER, &["bg", "wait", &id, "--timeout", "120"], &[])
        .await;
    assert_eq!(waited.code, 0, "{}", waited.stderr);
    let out_file = global_job_root(&sandbox.state)
        .join(&id)
        .join(format!("{id}.out"));
    assert_eq!(bytes_len(&out_file), 120_000_000);
    let began = Instant::now();
    let mut follow = tokio::process::Command::new(env!("CARGO_BIN_EXE_kelir"));
    // Never the session that runs the suite: the helper removes every
    // `KELIR_*` (M5-A fixes N2), before this test's own environment goes on.
    crate::support::scrub_tokio(&mut follow);
    follow
        .args(["bg", "out", &id, "--follow"])
        .env("KELIR_STATE_DIR", &sandbox.state)
        .env("KELIR_CONFIG", &sandbox.config)
        .stdout(std::process::Stdio::null());
    let followed = follow.status().await.unwrap();
    assert!(followed.success());
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "bg out --follow of a finished 120 MB job took {:?}",
        began.elapsed()
    );
}

/// R8: a command that cannot run, and a shell that does not exist.
#[tokio::test]
async fn r8_invalid_command_and_missing_shell() {
    let sandbox = Sandbox::new("");
    let started = sandbox
        .kelir(
            NO_PROVIDER,
            &["bg", "run", "definitely_not_a_command_zz"],
            &[],
        )
        .await;
    assert_eq!(started.code, 0, "{}", started.stderr);
    let id = id_of(&started);
    let waited = sandbox
        .kelir(NO_PROVIDER, &["bg", "wait", &id, "--timeout", "20"], &[])
        .await;
    assert_eq!(waited.code, 0, "{}", waited.stderr);
    assert_eq!(status_of(&sandbox, &id)["exit_code"], 127);

    let broken = Sandbox::new("shell = [\"C:/definitely/not/here/bash.exe\", \"-c\"]\n");
    let started = broken.kelir(NO_PROVIDER, &["bg", "run", "true"], &[]).await;
    assert_ne!(started.code, 0, "a job with no shell reported success");
    assert!(
        started.stdout.contains("error:") || started.stderr.contains("shell"),
        "{} / {}",
        started.stdout,
        started.stderr
    );

    // The same through a real bash call: the model must be told it did not run.
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_x",
            "bash",
            &json!({"command": "echo hi"}),
        ))),
        Reply::Sse(sse(&text_turn("ok", 0))),
    ])
    .await;
    let run = broken
        .kelir(&mock.base_url(), &["run", "--json", "go"], &[])
        .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let settled = run
        .json_lines()
        .into_iter()
        .find(|event| event["type"] == "call_settled")
        .expect("call_settled");
    assert_eq!(settled["outcome"], "error", "{settled}");
    assert!(
        settled["result"]
            .as_str()
            .unwrap_or("")
            .contains("did not run"),
        "{settled}"
    );
}

/// R9: quoting. Every command goes through two Windows command lines (session
/// -> shim -> shell); each must come out byte for byte.
#[tokio::test]
async fn r9_shell_quoting_survives_the_shim() {
    let cases: Vec<(&str, String)> = vec![
        (r#"printf '%s' "he said \"hi\"""#, r#"he said "hi""#.into()),
        (r"echo hi\\", String::from("hi\\\n")),
        (
            "printf '%s' 'h\u{e9}llo \u{2713} \u{65e5}\u{672c}\u{8a9e}'",
            "h\u{e9}llo \u{2713} \u{65e5}\u{672c}\u{8a9e}".into(),
        ),
        (
            "cat <<'EOF'\nline1\nline \"two\" 'three'\nEOF",
            "line1\nline \"two\" 'three'\n".into(),
        ),
        ("printf '%s' '%PATH% ^& | > <'", "%PATH% ^& | > <".into()),
        ("printf '%s' \"$((6*7))\"", "42".into()),
    ];
    for (command, expected) in cases {
        let mock = Mock::start(vec![
            Reply::Sse(sse(&tool_turn(
                "call_q",
                "bash",
                &json!({"command": command}),
            ))),
            Reply::Sse(sse(&text_turn("ok", 0))),
        ])
        .await;
        let sandbox = Sandbox::new("");
        let run = sandbox
            .kelir(&mock.base_url(), &["run", "--json", "go"], &[])
            .await;
        assert_eq!(run.code, 0, "{command:?}: {}", run.stderr);
        assert_eq!(first_command_out(&sandbox), expected, "command {command:?}");
    }
}

/// R10 (F4): a command near the Windows command-line ceiling (32,767 UTF-16
/// units) ran in M0..M3 because `bash.exe -c <command>` is short. The shim's
/// command line repeats the command plus six paths and flags.
#[tokio::test]
async fn r10_a_very_long_command_still_runs() {
    let payload = "x".repeat(32_000);
    let command = format!("echo {payload} | wc -c");
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_l",
            "bash",
            &json!({"command": command}),
        ))),
        Reply::Sse(sse(&text_turn("ok", 0))),
    ])
    .await;
    let sandbox = Sandbox::new("");
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "go"], &[])
        .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let settled = run
        .json_lines()
        .into_iter()
        .find(|event| event["type"] == "call_settled")
        .expect("call_settled");
    assert_eq!(settled["outcome"], "ok", "{settled}");
}
/// R13 (F6): a batch of two parallel calls where the first is promoted and its
/// job settles before the batch's results are written. The wake message is a
/// `user` message; written between two `tool` results it makes the next request
/// invalid for any provider that wants a call's results contiguous. Try a range
/// of durations around the promotion edge and check every request.
#[tokio::test]
async fn r13_a_wake_never_lands_between_the_results_of_one_batch() {
    let mut probes = tokio::task::JoinSet::new();
    for millis in [
        1000u64, 1010, 1020, 1030, 1040, 1050, 1060, 1080, 1100, 1130,
    ] {
        probes.spawn(async move {
            let command = format!("sleep {}.{:03}", millis / 1000, millis % 1000);
            let mock = Mock::start(vec![
                Reply::Sse(sse(&two_tool_turn(
                    ("call_a", "bash", json!({"command": command})),
                    ("call_b", "bash", json!({"command": "echo second"})),
                ))),
                Reply::Sse(sse(&text_turn("done", 0))),
            ])
            .await;
            let sandbox = Sandbox::new("promote_after = 1\n");
            let run = sandbox
                .kelir(&mock.base_url(), &["run", "--json", "go"], &[])
                .await;
            assert_eq!(run.code, 0, "{}", run.stderr);
            let requests = mock.requests();
            let last = requests.last().expect("a second request");
            let roles = last.roles();
            // After the assistant's tool_calls message, the next two must be tool.
            if let Some(position) = roles.iter().position(|role| *role == "assistant") {
                let next: Vec<&str> = roles.iter().skip(position + 1).take(2).copied().collect();
                if next != ["tool", "tool"] {
                    return Some(format!("sleep {millis} ms: roles {roles:?}"));
                }
            }
            None
        });
    }
    let mut worst: Option<String> = None;
    while let Some(probe) = probes.join_next().await {
        if let Some(found) = probe.expect("wake probe") {
            worst = Some(found);
            break;
        }
    }
    assert!(worst.is_none(), "{}", worst.unwrap_or_default());
}
/// Pids of processes whose command line contains `marker` (the test's own
/// process and the lister are excluded by construction: the marker is built
/// from parts, so the lister's command line does not contain it whole).
pub(super) fn pids_with(marker: &str) -> Vec<u32> {
    #[cfg(windows)]
    {
        crate::support::winproc::pids_with(marker, "powershell.exe")
    }
    #[cfg(not(windows))]
    {
        let output = std::process::Command::new("pgrep")
            .args(["-f", marker])
            .output()
            .expect("pgrep");
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }
}

pub(super) fn reap(marker: &str) {
    for pid in pids_with(marker) {
        force_kill(pid);
    }
}

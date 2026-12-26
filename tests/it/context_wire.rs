//! Adversarial tests for the Herdr line, memory, media notes, and the log as
//! the only source of the request body.

// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::gates::gates_core::Probe;
use crate::support::*;
use serde_json::{Value, json};

// ------------------------------------------------------------------ helpers

pub(super) fn of_type<'a>(log: &'a [Value], event_type: &str) -> Vec<&'a Value> {
    log.iter()
        .filter(|event| event["type"] == event_type)
        .collect()
}

pub(super) fn toml_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub(super) fn text_of(value: &Value) -> String {
    value
        .as_str()
        .or_else(|| value["preview"].as_str())
        .unwrap_or_default()
        .to_string()
}

/// A directory holding a fake `hc` of the given flavour, and the PATH that finds it first.
pub(super) struct FakeHc {
    pub(super) _dir: tempfile::TempDir,
    pub(super) path_value: String,
}

pub(super) enum Hc<'a> {
    Print(&'a str),
    PrintFile(PathBuf),
    Hang(u32),
}

pub(super) fn fake_hc(kind: Hc<'_>) -> FakeHc {
    let dir = tempfile::tempdir().unwrap();
    match &kind {
        Hc::Print(json) => std::fs::write(dir.path().join("hc.json"), json).unwrap(),
        Hc::PrintFile(path) => {
            std::fs::copy(path, dir.path().join("hc.json")).unwrap();
        }
        Hc::Hang(_) => {}
    }
    #[cfg(windows)]
    {
        let body = match &kind {
            Hc::Hang(marker) => format!("@echo off\r\nping -n {marker} 127.0.0.1 >nul\r\n"),
            _ => "@echo off\r\ntype \"%~dp0hc.json\"\r\n".to_string(),
        };
        std::fs::write(dir.path().join("hc.cmd"), body).unwrap();
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let body = match &kind {
            Hc::Hang(marker) => format!("#!/bin/sh\nsleep {marker}\n"),
            _ => "#!/bin/sh\ncat \"$(dirname \"$0\")/hc.json\"\n".to_string(),
        };
        let file = dir.path().join("hc");
        std::fs::write(&file, body).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![dir.path().to_path_buf()];
    paths.extend(std::env::split_paths(&existing));
    let path_value = std::env::join_paths(paths)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    FakeHc {
        _dir: dir,
        path_value,
    }
}

pub(super) async fn run_in_pane(hc: &FakeHc) -> (Run, Duration) {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("ok", 0)))]).await;
    let started = Instant::now();
    let run = run_task(
        &mock,
        &["run", "--json", "hello"],
        &[("PATH", hc.path_value.as_str()), ("HC_TERMINAL_ID", "t9")],
        None,
        "",
    )
    .await;
    (run, started.elapsed())
}

pub(super) fn system_of_run(run: &Run) -> String {
    text_of(&run.one_event("session_started")["system"]["text"])
}

/// How many processes have a command line containing `needle` (a unique marker such as `-n 37`).
pub(super) fn processes_with(needle: &str) -> usize {
    #[cfg(windows)]
    {
        crate::support::winproc::processes()
            .into_iter()
            .filter(|proc| {
                proc.command_line.contains(needle)
                    && (proc.name.eq_ignore_ascii_case("ping.exe")
                        || proc.name.eq_ignore_ascii_case("cmd.exe"))
            })
            .count()
    }
    #[cfg(not(windows))]
    {
        let out = std::process::Command::new("pgrep")
            .args(["-f", needle])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).lines().count()
    }
}

// ------------------------------------------------------------- (1) Herdr line
// --------------------------------------------------------------- (2) the hint

// ------------------------------------------------------------------ (3) memory
// --------------------------------------------------------------- (4) attachments
// ------------------------------------------- (5) the log rebuilds the wire body

/// The bytes of a request body's `messages` array, without the closing bracket.
fn message_bytes(body: &str) -> &str {
    let start = body.find("\"messages\":").expect("a messages field") + "\"messages\":".len();
    let mut values = serde_json::Deserializer::from_str(&body[start..]).into_iter::<Value>();
    values.next().expect("an array").expect("valid JSON");
    &body[start..start + values.byte_offset() - 1]
}

/// A new process that rebuilds the finished session from its log sends, byte for byte, the
/// messages request `index` carried, and only adds to them.
async fn resume_extends_the_wire(
    mock: &Mock,
    sandbox: &Sandbox,
    id: &str,
    index: usize,
    config_args: &[&str],
    label: &str,
) {
    let before = mock.request_count();
    let mut args = vec!["run", "--json", "--resume", id];
    args.extend_from_slice(config_args);
    args.push("resumed");
    let out = sandbox.kelir(&mock.base_url(), &args, &[]).await;
    assert_eq!(out.code, 0, "{label}: {}", out.stderr);
    let requests = mock.requests();
    assert!(requests.len() > before, "{label}: the resume sent nothing");
    let resumed = &requests[requests.len() - 1].raw_body;
    let wire = message_bytes(&requests[index].raw_body);
    assert!(
        message_bytes(resumed).starts_with(wire),
        "{label}: the resumed request does not extend request {index}\nwire: {wire}\nresumed: {resumed}"
    );
}

#[tokio::test]
async fn the_log_rebuilds_the_wire_after_a_source_change() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn("first", 0))),
        Reply::Sse(sse(&text_turn("second", 0))),
        Reply::Sse(sse(&text_turn("resumed", 0))),
    ])
    .await;
    let mut live = LiveSession::start(&mock, &["run", "--keep", "--json", "go"], "").await;
    std::fs::write(live.cwd.join("AGENTS.md"), "RULES v1").unwrap();
    live.wait_for("turn_ended").await;
    std::fs::write(live.cwd.join("AGENTS.md"), "RULES v2 changed").unwrap();
    let sandbox = Sandbox::from_live(&live);
    let id = live.id.clone();
    live.ctl(&["say", "again"]).await;
    live.wait_for("turn_ended").await;
    let (code, stderr) = live.end().await;
    assert_eq!(code, 0, "{stderr}");
    resume_extends_the_wire(&mock, &sandbox, &id, 1, &[], "source change").await;
}

#[tokio::test]
async fn the_log_rebuilds_the_wire_after_a_gates_context() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn("first", 0))),
        Reply::Sse(sse(&text_turn("second", 0))),
        Reply::Sse(sse(&text_turn("resumed", 0))),
    ])
    .await;
    let probe = Probe::new(json!({}));
    let config = probe.config(&[("prompt_submit", None)]);
    let mut live = LiveSession::start(&mock, &["run", "--keep", "--json", "go"], &config).await;
    live.wait_for("turn_ended").await;
    probe.plan(json!({"prompt_submit": {"mode": "context", "text": "read the sift skill"}}));
    let sandbox = Sandbox::from_live(&live);
    let id = live.id.clone();
    live.ctl(&["say", "this log is too long"]).await;
    live.wait_for("turn_ended").await;
    probe.plan(json!({}));
    let requests = mock.requests();
    assert!(requests[1].raw_body.contains("read the sift skill"));
    assert!(
        message_bytes(&requests[1].raw_body).starts_with(message_bytes(&requests[0].raw_body)),
        "a gate's context changed the prefix"
    );
    let (code, stderr) = live.end().await;
    assert_eq!(code, 0, "{stderr}");
    resume_extends_the_wire(&mock, &sandbox, &id, 1, &[], "gate context").await;
}

#[tokio::test]
async fn the_log_rebuilds_the_wire_after_a_model_swap() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn("first", 0))),
        Reply::Sse(sse(&text_turn("second", 0))),
        Reply::Sse(sse(&text_turn("resumed", 0))),
    ])
    .await;
    let mut live = LiveSession::start(&mock, &["run", "--keep", "--json", "go"], "").await;
    live.wait_for("turn_ended").await;
    let swap = live.ctl(&["model", "anthropic/claude-sonnet-4.5"]).await;
    assert_eq!(swap.code, 0, "{}{}", swap.stdout, swap.stderr);
    let sandbox = Sandbox::from_live(&live);
    let id = live.id.clone();
    live.ctl(&["say", "again"]).await;
    live.wait_for("turn_ended").await;
    assert_eq!(
        mock.requests()[1].body["model"],
        "anthropic/claude-sonnet-4.5"
    );
    let (code, stderr) = live.end().await;
    assert_eq!(code, 0, "{stderr}");
    resume_extends_the_wire(&mock, &sandbox, &id, 1, &[], "model swap").await;
}

#[tokio::test]
async fn the_log_rebuilds_the_wire_on_a_retry() {
    let mock = Mock::start(vec![
        Reply::Http(503, "{\"error\":\"busy\"}".into()),
        Reply::Sse(sse(&text_turn("second", 0))),
        Reply::Sse(sse(&text_turn("resumed", 0))),
    ])
    .await;
    let mut live = LiveSession::start(&mock, &["run", "--keep", "--json", "go"], "").await;
    let sandbox = Sandbox::from_live(&live);
    let id = live.id.clone();
    live.wait_for("turn_ended").await;
    assert_eq!(
        mock.requests()[0].raw_body,
        mock.requests()[1].raw_body,
        "a retry re-sends the identical body"
    );
    let (code, stderr) = live.end().await;
    assert_eq!(code, 0, "{stderr}");
    resume_extends_the_wire(&mock, &sandbox, &id, 1, &[], "retry").await;
}

#[tokio::test]
async fn the_log_rebuilds_the_wire_after_a_compaction() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn(&"a long answer ".repeat(400), 0))),
        Reply::Sse(sse(&text_turn("SUMMARY OF EARLIER WORK", 0))),
        Reply::Sse(sse(&text_turn("after", 0))),
        Reply::Sse(sse(&text_turn("resumed", 0))),
    ])
    .await;
    let mut live = LiveSession::start(
        &mock,
        &["run", "--keep", "--json", "go"],
        "compact_keep = 0
",
    )
    .await;
    live.wait_for("turn_ended").await;
    let compacted = live.ctl(&["compact"]).await;
    assert_eq!(
        compacted.code, 0,
        "{}{}",
        compacted.stdout, compacted.stderr
    );
    let sandbox = Sandbox::from_live(&live);
    let id = live.id.clone();
    live.ctl(&["say", "continue"]).await;
    live.wait_for("turn_ended").await;
    let (code, stderr) = live.end().await;
    assert_eq!(code, 0, "{stderr}");
    resume_extends_the_wire(&mock, &sandbox, &id, 2, &[], "compaction").await;
}

/// A viewed image (TUI v2 pointer path) and a media note together: the log rebuilds both,
/// and the image is sent once.
#[tokio::test]
async fn the_log_rebuilds_the_wire_with_an_image_and_a_media_note() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn("first", 0))),
        Reply::Sse(sse(&text_turn("second", 0))),
        Reply::Sse(sse(&text_turn("resumed", 0))),
    ])
    .await;
    let mut live = LiveSession::start(&mock, &["run", "--keep", "--json", "go"], "").await;
    live.wait_for("turn_ended").await;
    // A 1x1 PNG.
    let png: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44, 0x52, 0,
        0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1f, 0x15, 0xc4, 0x89, 0, 0, 0, 0x0d, 0x49, 0x44,
        0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0, 5, 0, 1, 0xff, 0x89, 0x99,
        0x3d, 0x1d, 0, 0, 0, 0, 0x49, 0x45, 0x4e,
    ];
    let image = live.cwd.join("pic.png");
    std::fs::write(&image, png).unwrap();
    let audio = live.cwd.join("memo.wav");
    std::fs::write(&audio, b"RIFFxxxx").unwrap();
    for path in [&image, &audio] {
        let answer = live.ctl(&["view", "--path", &path.to_string_lossy()]).await;
        assert_eq!(answer.code, 0, "{}{}", answer.stdout, answer.stderr);
    }
    let sandbox = Sandbox::from_live(&live);
    let id = live.id.clone();
    live.ctl(&["say", "look"]).await;
    live.wait_for("turn_ended").await;
    let body = mock.requests()[1].body.to_string();
    assert_eq!(
        body.matches("data:image").count(),
        1,
        "the image is sent once"
    );
    let (code, stderr) = live.end().await;
    assert_eq!(code, 0, "{stderr}");
    resume_extends_the_wire(&mock, &sandbox, &id, 1, &[], "image + media note").await;
}

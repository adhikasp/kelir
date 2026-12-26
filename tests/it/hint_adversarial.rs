//! Adversarial tests for the Herdr line, the pushed hint, memory, media notes, and the log as
//! the only source of the request body.

// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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

pub(super) fn write_skill(root: &Path) {
    let skill = root.join(".claude").join("skills").join("sift");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: sift\ndescription: use when a log is too long to read\n---\n\nBODY-SECRET\n",
    )
    .unwrap();
}

pub(super) fn scorer_reply(names: &[&str]) -> Reply {
    let content = serde_json::to_string(names).unwrap();
    Reply::Sse(
        json!({"choices": [{"message": {"role": "assistant", "content": content}}],
               "usage": {"prompt_tokens": 50, "completion_tokens": 7}})
        .to_string(),
    )
}

const HINT: &str = "[gates.hint]\nbuiltin = 'hint'\nmodel = 'scorer/model'\n";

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

/// Hint call: a slow scorer is cut at the 2 s default, one error note, the turn still runs.
#[tokio::test]
async fn a_slow_scorer_costs_about_two_seconds_and_no_hint() {
    let sandbox_cwd = tempfile::tempdir().unwrap();
    write_skill(sandbox_cwd.path());
    let mock = Mock::start(vec![
        Reply::SseAfter(
            Duration::from_secs(8),
            json!({"choices": [{"message": {"content": "[\"sift\"]"}}]}).to_string(),
        ),
        Reply::Sse(sse(&text_turn("ok", 0))),
    ])
    .await;
    let started = Instant::now();
    let run = run_task(
        &mock,
        &[
            "run",
            "--json",
            "--cwd",
            &sandbox_cwd.path().to_string_lossy(),
            "this log is too long",
        ],
        &[],
        None,
        HINT,
    )
    .await;
    let took = started.elapsed();
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(
        took < Duration::from_secs(7),
        "waited for the scorer: {took:?}"
    );
    assert!(
        took >= Duration::from_millis(1800),
        "gave up early: {took:?}"
    );
    assert!(run.events_of("source").is_empty());
    let notes: Vec<_> = run
        .events_of("error")
        .into_iter()
        .filter(|e| e["where"] == "gate")
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
}

/// The configured `endpoint` is a different host from the provider: the session provider's key must
/// not be sent to it (a leak of the OpenRouter key to whatever URL `[hint] endpoint` names).
#[tokio::test]
async fn the_session_key_is_not_sent_to_a_different_hint_endpoint() {
    let cwd = tempfile::tempdir().unwrap();
    write_skill(cwd.path());
    let other = Mock::start(vec![scorer_reply(&["sift"])]).await;
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("ok", 0)))]).await;
    let config = format!(
        "[gates.hint]\nbuiltin = 'hint'\nmodel = 'scorer/model'\nendpoint = \"{}\"\n",
        other.base_url()
    );
    let run = run_task(
        &mock,
        &[
            "run",
            "--json",
            "--cwd",
            &cwd.path().to_string_lossy(),
            "this log is too long",
        ],
        &[],
        None,
        &config,
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let seen = other.requests();
    assert_eq!(seen.len(), 1, "the other endpoint was called once");
    assert_eq!(
        seen[0].header("authorization"),
        None,
        "the session's OpenRouter key was sent to a different host: {:?}",
        seen[0].header("authorization")
    );
}

/// One scoring call per human prompt, however many steps the turn takes; a resumed process does not
/// re-score the prompts already in the log.
#[tokio::test]
async fn one_scoring_call_per_prompt_across_steps_and_none_on_resume() {
    let cwd = tempfile::tempdir().unwrap();
    write_skill(cwd.path());
    let mock = Mock::start(vec![
        scorer_reply(&["sift"]),
        Reply::Sse(sse(&tool_turn(
            "c1",
            "bash",
            &json!({"command": "echo hi"}),
        ))),
        Reply::Sse(sse(&tool_turn(
            "c2",
            "bash",
            &json!({"command": "echo hi"}),
        ))),
        Reply::Sse(sse(&text_turn("done", 0))),
        // The resume + one new prompt: a second scoring call, then its step.
        scorer_reply(&["sift"]),
        Reply::Sse(sse(&text_turn("again", 0))),
    ])
    .await;
    let mut live = LiveSession::start(
        &mock,
        &[
            "run",
            "--keep",
            "--json",
            "--cwd",
            &cwd.path().to_string_lossy(),
            "this log is too long",
        ],
        HINT,
    )
    .await;
    live.wait_for("turn_ended").await;
    let requests = mock.requests();
    let scoring = requests
        .iter()
        .filter(|r| r.body["stream"] == false)
        .count();
    assert_eq!(scoring, 1, "3 steps, 1 prompt: one scoring call");
    let hints: Vec<_> = live
        .log()
        .into_iter()
        .filter(|e| e["type"] == "source" && e["kind"] == "hint")
        .collect();
    assert_eq!(hints.len(), 1);
    let (code, stderr) = live.end().await;
    assert_eq!(code, 0, "{stderr}");
}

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
async fn the_log_rebuilds_the_wire_after_a_hint() {
    let mock = Mock::start(vec![
        scorer_reply(&[]),
        Reply::Sse(sse(&text_turn("first", 0))),
        scorer_reply(&["sift"]),
        Reply::Sse(sse(&text_turn("second", 0))),
        Reply::Sse(sse(&text_turn("resumed", 0))),
    ])
    .await;
    let mut live = LiveSession::start(&mock, &["run", "--keep", "--json", "go"], HINT).await;
    live.wait_for("turn_ended").await;
    write_skill(&live.cwd);
    let sandbox = Sandbox::from_live(&live);
    let id = live.id.clone();
    live.ctl(&["say", "this log is too long"]).await;
    live.wait_for("turn_ended").await;
    let body = mock.requests()[3].body.to_string();
    assert!(body.contains("might be relevant: sift"), "{body}");
    let (code, stderr) = live.end().await;
    assert_eq!(code, 0, "{stderr}");
    resume_extends_the_wire(&mock, &sandbox, &id, 3, &[], "hint").await;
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

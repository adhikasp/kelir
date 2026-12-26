//! The Herdr line, memory and media notes against the mock provider (and a
//! fake `hc` on PATH).

// Test crates target behaviour, not pedantic style (#23).
#![allow(clippy::pedantic, clippy::nursery)]

use std::path::{Path, PathBuf};

use crate::support::*;
use serde_json::{Value, json};

pub(super) fn system_of(request: &Recorded) -> String {
    request.messages()[0]["content"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn of_type<'a>(log: &'a [Value], event_type: &str) -> Vec<&'a Value> {
    log.iter()
        .filter(|event| event["type"] == event_type)
        .collect()
}

/// A project with one skill `sift` (and an optional memory directory).
pub(super) struct Project {
    _temp: tempfile::TempDir,
    cwd: PathBuf,
}

const SKILL: &str = "---\nname: sift\ndescription: use when a log is too long to read\n---\n\n\
Read the tail first. BODY-SECRET\n";

impl Project {
    pub(super) fn new() -> Project {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().join("project");
        let skill = cwd.join(".claude").join("skills").join("sift");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), SKILL).unwrap();
        Project { _temp: temp, cwd }
    }

    pub(super) fn path(&self) -> String {
        self.cwd.to_string_lossy().to_string()
    }

    /// Let a call held by [`HOLD`] finish: it runs in the project directory.
    fn release(&self) {
        std::fs::write(self.cwd.join("kelir-release"), "go").unwrap();
    }

    fn memory(&self) -> PathBuf {
        let dir = self.cwd.join("notes");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}

pub(super) fn toml_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

// ------------------------------------------------------------------ fake hc

/// A directory holding a fake `hc` that prints `json` or fails,
/// and the PATH that finds it first.
pub(super) struct FakeHc {
    _dir: tempfile::TempDir,
    path_value: String,
}

#[derive(Clone, Copy)]
pub(super) enum HcMode {
    Print,
    Fail,
}

pub(super) fn fake_hc(json: &str, mode: HcMode) -> FakeHc {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hc.json"), json).unwrap();
    #[cfg(windows)]
    {
        let body = match mode {
            HcMode::Print => "@echo off\r\ntype \"%~dp0hc.json\"\r\n",
            HcMode::Fail => "@echo off\r\necho boom 1>&2\r\nexit /b 3\r\n",
        };
        std::fs::write(dir.path().join("hc.cmd"), body).unwrap();
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let body = match mode {
            HcMode::Print => "#!/bin/sh\ncat \"$(dirname \"$0\")/hc.json\"\n",
            HcMode::Fail => "#!/bin/sh\necho boom >&2\nexit 3\n",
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

pub(super) const PANE_JSON: &str = r#"{"address":"t9","labels":{"herdr.space":"spcA","herdr.tab":"tbB","where":"home / build"},"state":"live"}"#;

pub(super) async fn run_with_pane(hc: Option<&FakeHc>, id: Option<&str>) -> Run {
    let mock = Mock::start(vec![Reply::Sse(sse(&text_turn("ok", 0)))]).await;
    let mut env: Vec<(&str, &str)> = Vec::new();
    if let Some(hc) = hc {
        env.push(("PATH", hc.path_value.as_str()));
    }
    if let Some(id) = id {
        env.push(("HC_TERMINAL_ID", id));
    }
    run_task(&mock, &["run", "--json", "hello"], &env, None, "").await
}

pub(super) fn system_text(run: &Run) -> String {
    let started = run.one_event("session_started");
    started["system"]["text"]
        .as_str()
        .or_else(|| started["system"]["text"]["preview"].as_str())
        .unwrap_or_default()
        .to_string()
}
// ------------------------------------------------------------------ memory

#[tokio::test]
async fn memory_is_frozen_into_the_system_and_changes_arrive_at_the_tail() {
    let project = Project::new();
    let notes = project.memory();
    std::fs::write(notes.join("a.md"), "NOTE-A-ORIGINAL").unwrap();
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_wait",
            "bash",
            &json!({"command": HOLD}),
        ))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let config = format!("memory_dir = \"{}\"\n", toml_path(&notes));
    let mut live = LiveSession::start(
        &mock,
        &["run", "--keep", "--json", "--cwd", &project.path(), "go"],
        &config,
    )
    .await;
    live.wait_for("call_started").await;
    std::fs::write(notes.join("a.md"), "NOTE-A-EDITED").unwrap();
    std::fs::write(notes.join("b.md"), "NOTE-B-NEW").unwrap();
    project.release();
    live.wait_for("turn_ended").await;
    let log = live.log();
    let started = of_type(&log, "session_started")[0];
    let system = started["system"]["text"]
        .as_str()
        .or_else(|| started["system"]["text"]["preview"].as_str())
        .unwrap()
        .to_string();
    assert!(
        system.contains("# Memory") && system.contains("NOTE-A-ORIGINAL"),
        "{system}"
    );
    assert!(
        started["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|source| source["name"] == "a.md" && source["kind"] == "memory"),
        "{started}"
    );
    let sources: Vec<&Value> = of_type(&log, "source");
    let texts: Vec<String> = sources
        .iter()
        .filter(|event| event["kind"] == "memory")
        .map(|event| event["text"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(texts.contains(&"NOTE-A-EDITED".to_string()), "{texts:?}");
    assert!(texts.contains(&"NOTE-B-NEW".to_string()), "{texts:?}");
    let requests = mock.requests();
    assert_eq!(system_of(&requests[1]), system_of(&requests[0]));
    let first = requests[0].messages().to_vec();
    let second = requests[1].messages().to_vec();
    assert_eq!(&second[..first.len()], &first[..], "the prefix changed");
    let (code, stderr) = live.end().await;
    assert_eq!(code, 0, "{stderr}");
}

/// m5bfix N2: a deleted memory note is one tail message, said once.
#[tokio::test]
async fn a_deleted_memory_note_is_told_to_the_model_once() {
    let project = Project::new();
    let notes = project.memory();
    std::fs::write(notes.join("a.md"), "NOTE-A-ORIGINAL").unwrap();
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_wait",
            "bash",
            &json!({"command": HOLD}),
        ))),
        Reply::Sse(sse(&tool_turn(
            "call_wait2",
            "bash",
            &json!({"command": HOLD}),
        ))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let config = format!(
        "memory_dir = \"{}\"
",
        toml_path(&notes)
    );
    let mut live = LiveSession::start(
        &mock,
        &["run", "--keep", "--json", "--cwd", &project.path(), "go"],
        &config,
    )
    .await;
    live.wait_for("call_started").await;
    std::fs::remove_file(notes.join("a.md")).unwrap();
    project.release();
    live.wait_for("turn_ended").await;
    let log = live.log();
    let deleted: Vec<&Value> = of_type(&log, "source")
        .into_iter()
        .filter(|e| {
            e["kind"] == "memory" && e["text"].as_str().unwrap_or("").contains("was deleted")
        })
        .collect();
    assert_eq!(deleted.len(), 1, "{log:?}");
    let requests = mock.requests();
    let last = requests.last().unwrap().body.to_string();
    assert!(last.contains("was deleted"), "{last}");
    let (code, stderr) = live.end().await;
    assert_eq!(code, 0, "{stderr}");
}

// ------------------------------------------------------------------- media

#[tokio::test]
async fn audio_and_video_are_stored_with_a_note_and_not_sent() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&text_turn("first", 0))),
        Reply::Sse(sse(&text_turn("second", 0))),
    ])
    .await;
    let mut live = LiveSession::start(&mock, &["run", "--keep", "--json", "hello"], "").await;
    live.wait_for("turn_ended").await;
    let media = live.cwd.join("memo.mp3");
    std::fs::write(&media, b"ID3-not-really-audio").unwrap();
    let answer = live
        .ctl(&["view", "--path", &media.to_string_lossy()])
        .await;
    assert_eq!(answer.code, 0, "{}{}", answer.stdout, answer.stderr);
    let answer = live.ctl(&["say", "what is in the memo?"]).await;
    assert_eq!(answer.code, 0, "{}{}", answer.stdout, answer.stderr);
    live.wait_for("turn_ended").await;
    let log = live.log();
    let notes: Vec<&Value> = of_type(&log, "source")
        .into_iter()
        .filter(|event| event["kind"] == "attachment-note")
        .collect();
    assert_eq!(notes.len(), 1, "{log:?}");
    let rel = notes[0]["path"].as_str().unwrap().to_string();
    assert!(
        rel.starts_with("attachments/") && rel.ends_with(".mp3"),
        "{rel}"
    );
    assert_eq!(
        std::fs::read(live.session_dir.join(&rel)).unwrap(),
        b"ID3-not-really-audio"
    );
    let requests = mock.requests();
    let body = requests[1].body.to_string();
    assert!(body.contains("audio file stored at"), "{body}");
    assert!(!body.contains("ID3-not-really-audio"));
    assert!(!body.contains("image_url"));
    let (code, stderr) = live.end().await;
    assert_eq!(code, 0, "{stderr}");
}

use serde_json::json;

use super::*;

const STARTED: &str = r#"{"v":1,"seq":1,"ts":"2026-01-01T00:00:00.000Z","type":"session_started","id":"ses_01","format":1,"parent":null,"depth":0,"cwd":"/tmp","os":"linux","kelir_version":"0.1.0","provider":"p","model":"m","system":{"text":"you are kelir","hash":"abc"},"sources":[],"tools":["bash"]}"#;

fn user(text: &str) -> EventBody {
    EventBody::User {
        text: text.into(),
        from: "cli".into(),
        delivery: "now".into(),
        attachments: vec![],
    }
}

fn text_of(event: &LogEvent) -> &Payload {
    let EventBody::User { text, .. } = &event.body else {
        panic!("{event:?}");
    };
    text
}

/// What the event holds, wherever it holds it.
fn whole(event: &LogEvent) -> serde_json::Value {
    serde_json::to_value(event).unwrap()
}

/// Text with everything JSON escapes, `len` characters of it.
fn text(len: usize) -> String {
    "tab\t quote\" slash\\ é \u{1F600} \u{1} line\n"
        .chars()
        .cycle()
        .take(len)
        .collect()
}

/// A log of one user event per text, and those texts as they were written.
fn written(dir: &Path, texts: &[String]) -> PathBuf {
    let path = dir.join("events.jsonl");
    let mut lines = format!("{STARTED}\n");
    for (at, text) in texts.iter().enumerate() {
        let event = LogEvent::new(at as u64 + 2, user(text));
        lines.push_str(&serde_json::to_string(&event).unwrap());
        lines.push('\n');
    }
    std::fs::write(&path, lines).unwrap();
    path
}

#[test]
fn records_are_read_whole_wherever_a_chunk_ends() {
    let dir = tempfile::tempdir().unwrap();
    // Lines of many lengths over several chunks, then one longer than two chunks, then short ones.
    let mut texts: Vec<String> = (0..600).map(|at| text(at * 7 % 3000)).collect();
    texts.push(text(CHUNK * 2 + 17));
    texts.extend((0..5).map(text));
    let path = written(dir.path(), &texts);
    assert!(std::fs::metadata(&path).unwrap().len() > 4 * CHUNK as u64);

    let read = read_events(&path).unwrap();
    assert!(read.bad_lines.is_empty() && read.torn_last.is_none());
    assert_eq!(read.events.len(), texts.len() + 1);
    let mut sliced = 0;
    for (event, text) in read.events[1..].iter().zip(&texts) {
        sliced += usize::from(matches!(text_of(event), Payload::Logged(_)));
        assert_eq!(whole(event)["text"], json!(text), "event {}", event.seq);
    }
    assert!(sliced > 400, "{sliced} long texts stay in the file");
}

/// The end of a line at every offset around the end of the buffer.
#[test]
fn a_line_may_end_at_any_byte_around_a_chunk_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let empty = serde_json::to_string(&LogEvent::new(2, user(""))).unwrap();
    let fits = CHUNK - (STARTED.len() + 1 + empty.len() + 1);
    for len in fits - 3..=fits + 3 {
        let texts = ["x".repeat(len), "after".to_string()];
        let path = written(dir.path(), &texts);
        let read = read_events(&path).unwrap();
        assert_eq!(read.events.len(), 3, "a text of {len}");
        for (event, text) in read.events[1..].iter().zip(&texts) {
            assert_eq!(whole(event)["text"], json!(text));
        }
    }
}

#[test]
fn a_torn_long_line_is_cut_and_the_log_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let path = written(dir.path(), &[text(900), text(CHUNK + 5)]);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::write(&path, &bytes[..bytes.len() - 40]).unwrap();
    assert!(read_events(&path).unwrap().torn_last.is_some());

    let mut log = EventLog::open(&path).unwrap();
    assert_eq!(log.next_seq().unwrap(), 3);
    log.append(user("next")).unwrap();
    let events = read_events(&path).unwrap().events;
    assert_eq!(events.len(), 3);
    assert_eq!(whole(&events[2])["text"], json!("next"));
}

#[test]
fn an_appended_event_is_the_one_a_resume_reads() {
    let dir = tempfile::tempdir().unwrap();
    let path = written(dir.path(), &[]);
    let mut log = EventLog::open(&path).unwrap();
    let texts = [text(10), text(5000), text(CHUNK + 1), text(600)];
    let live: Vec<LogEvent> = texts
        .iter()
        .map(|text| log.append(user(text)).unwrap())
        .collect();
    log.sync().unwrap();

    let resumed = read_events(&path).unwrap().events;
    assert_eq!(live, resumed[1..]);
    for (event, text) in live.iter().zip(&texts) {
        assert_eq!(whole(event)["text"], json!(text));
        let in_file = matches!(text_of(event), Payload::Logged(_));
        assert_eq!(in_file, text.len() > 512, "{} bytes", text.len());
    }
}

#[test]
fn the_envelope_may_stand_anywhere_in_a_line() {
    let long = serde_json::to_string(&text(2000)).unwrap();
    let ts = r#""ts":"2026-01-01T00:00:00.000Z""#;
    let body = format!(r#""text":{long},"from":"cli","delivery":"now","attachments":[]"#);
    let usual = format!(r#"{{"v":1,"seq":7,{ts},"tok":3,"ctx":9,"type":"user",{body}}}"#);
    let usual: LogEvent = serde_json::from_str(&usual).unwrap();
    assert_eq!((usual.seq, usual.tok, usual.ctx), (7, Some(3), Some(9)));
    for line in [
        format!(r#"{{{body},"type":"user","ctx":9,"tok":3,{ts},"seq":7,"v":1}}"#),
        format!(r#"{{"tok":3,"type":"user",{ts},{body},"v":1,"ctx":9,"seq":7}}"#),
        format!(r#"{{"v":1,"seq":7,{ts},"type":"user",{body},"unknown":[1],"tok":3,"ctx":9}}"#),
    ] {
        let event: LogEvent = serde_json::from_str(&line).unwrap();
        assert_eq!(whole(&event), whole(&usual), "{line}");
    }
    let without = format!(r#"{{"v":1,{ts},"type":"user",{body}}}"#);
    assert!(
        serde_json::from_str::<LogEvent>(&without).is_err(),
        "no seq"
    );
}

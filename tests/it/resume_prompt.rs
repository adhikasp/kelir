//! Resume and compaction prompt tests.
#![allow(clippy::pedantic, clippy::nursery)]

use super::resume_crash::{all_contents, events_of};
use crate::support::*;
use serde_json::json;

#[tokio::test]
async fn the_compact_tool_is_queued_and_applies_at_the_next_step() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_c",
            "compact",
            &json!({"focus": "the api shape"}),
        ))),
        Reply::Sse(sse(&text_turn("SUMMARY: wrote the parser", 0))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let sandbox = Sandbox::new("compact_keep = 0\n");
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);

    let id = sandbox.only_session();
    let log = sandbox.log(&id);
    let compacted = events_of(&log, "compacted");
    assert_eq!(compacted.len(), 1, "{log:?}");
    assert_eq!(compacted[0]["by"], "agent");
    assert!(compacted[0]["through_seq"].as_u64().unwrap() > 0);
    // The call itself answered that the compaction is queued.
    let settled = events_of(&log, "call_settled");
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0]["outcome"], "ok");
    assert!(
        settled[0]["result"]
            .as_str()
            .unwrap()
            .contains("compaction queued"),
        "{}",
        settled[0]["result"]
    );

    let requests = mock.requests();
    assert_requests_snapshot("compaction", &requests);
    assert_eq!(requests.len(), 3);
    assert!(requests[1].body["tool_choice"] == "none");
    assert!(
        requests[1].messages().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("Focus for this summary: the api shape")
    );
    let contents = all_contents(&requests[2]);
    assert!(
        contents.iter().any(|text| text == "the task"),
        "{contents:?}"
    );
    assert!(
        contents
            .iter()
            .any(|text| text.contains("SUMMARY: wrote the parser")),
        "{contents:?}"
    );
    assert!(
        !contents
            .iter()
            .any(|text| text.contains("compaction queued")),
        "the compact call should be inside the compacted range: {contents:?}"
    );
}

#[tokio::test]
async fn the_auto_trigger_compacts_at_eighty_percent_of_the_window() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_1",
            "bash",
            &json!({"command": "printf 'ran\\n'"}),
        ))),
        Reply::Sse(sse(&text_turn("SUMMARY: ran one command", 0))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    // The window is 100 tokens and the mock reports 100 prompt tokens after the
    // first step: the next boundary is past 80 %.
    let sandbox = Sandbox::new("window = 100\ncompact_keep = 0\n");
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);

    let id = sandbox.only_session();
    let log = sandbox.log(&id);
    let compacted = events_of(&log, "compacted");
    assert_eq!(compacted.len(), 1, "{log:?}");
    assert_eq!(compacted[0]["by"], "auto");
    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        all_contents(&requests[2])
            .iter()
            .any(|text| text.contains("SUMMARY: ran one command")),
        "the summary is not in the request after the auto compaction"
    );
}

/// N1: an automatic compaction that cannot shrink the context is not worth a
/// provider call. Here the cut only reaches the task, which is pinned anyway:
/// the summary could only add. The trigger declines, the log says so, and the
/// session finishes without a `compacted` event.
#[tokio::test]
async fn a_compaction_that_cannot_shrink_is_skipped() {
    let bash = |id: &str, n: u32| {
        Reply::Sse(sse(&tool_turn(
            id,
            "bash",
            &json!({"command": format!("printf 'step{n}\\n'")}),
        )))
    };
    let mock = Mock::start(vec![
        bash("call_1", 1),
        bash("call_2", 2),
        Reply::Sse(sse(&text_turn("finished", 0))),
    ])
    .await;
    // The window makes the trigger fire after the first step; `compact_keep`
    // is the default 4, which here leaves the task as the whole range.
    let sandbox = Sandbox::new("window = 100\n");
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let log = sandbox.log(&sandbox.only_session());
    assert!(
        events_of(&log, "compacted").is_empty(),
        "a compaction that grows the context was recorded: {log:?}"
    );
    let skipped = events_of(&log, "error")
        .into_iter()
        .find(|event| event["where"] == "compact")
        .unwrap_or_else(|| panic!("the skip is not in the log: {log:?}"));
    assert!(
        skipped["message"]
            .as_str()
            .unwrap()
            .contains("would not be smaller"),
        "{skipped}"
    );
    // No summarising request was paid for: every request carried the tool list.
    assert!(
        mock.requests()
            .iter()
            .all(|request| request.body.get("tools").is_some()),
        "a summary was requested for a compaction that could not shrink"
    );
}

/// N2: an agent-called `compact` is only a queued request in memory. A kill
/// between the tool's `compaction queued` result and the boundary that would
/// summarise must not lose it: the resume re-queues it.
#[tokio::test]
async fn a_queued_compaction_survives_a_crash_and_is_applied_on_resume() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_c",
            "compact",
            &json!({"focus": "the parser"}),
        ))),
        Reply::Sse(sse(&text_turn("SUMMARY: wrote the parser", 0))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let sandbox = Sandbox::new("compact_keep = 0\n");
    let first = sandbox
        .kelir(
            &mock.base_url(),
            &["run", "--json", "the task"],
            &[("KELIR_TEST_CRASH_AT", "tool_settled")],
        )
        .await;
    assert_ne!(first.code, 0);
    assert!(
        first.stderr.contains("KELIR_TEST_CRASH_AT="),
        "stderr: {}",
        first.stderr
    );
    let id = sandbox.only_session();
    let second = sandbox
        .kelir(
            &mock.base_url(),
            &["run", "--json", "--resume", id.as_str()],
            &[],
        )
        .await;
    assert_eq!(second.code, 0, "stderr: {}", second.stderr);

    let log = sandbox.log(&id);
    let compacted = events_of(&log, "compacted");
    assert_eq!(
        compacted.len(),
        1,
        "the queued compaction was lost: {log:?}"
    );
    assert_eq!(compacted[0]["by"], "agent");
    // N4: the summarising request's own tokens are in the log, marked so a
    // reader can tell it is not a step of the turn.
    let summary_usage = events_of(&log, "step_usage")
        .into_iter()
        .find(|event| event["kind"] == "compact")
        .unwrap_or_else(|| panic!("the summary's usage is not logged: {log:?}"));
    assert_eq!(summary_usage["prompt_tokens"], 200);
    let requests = mock.requests();
    let summarising = requests
        .iter()
        .find(|request| request.body["tool_choice"] == "none")
        .expect("no summarising request after the resume");
    assert!(
        summarising.messages().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("Focus for this summary: the parser"),
        "the focus was lost"
    );
}

#[tokio::test]
async fn a_compaction_asked_for_while_a_tool_runs_waits_for_the_boundary() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_1",
            "bash",
            &json!({"command": hold_then("printf 'ran\\n'")}),
        ))),
        Reply::Sse(sse(&text_turn("SUMMARY: one long command", 0))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let mut live = LiveSession::start(
        &mock,
        &["run", "--keep", "--json", "the task"],
        "compact_keep = 0\n",
    )
    .await;
    live.wait_for("call_started").await;
    let answer = live.ctl(&["compact"]).await;
    assert_eq!(answer.code, 0, "{}{}", answer.stdout, answer.stderr);
    live.release();
    live.wait_for("call_settled").await;
    live.wait_for("compacted").await;
    live.wait_for("turn_ended").await;
    let log = live.log();
    live.end().await;

    let index = |event_type: &str| {
        log.iter()
            .position(|event| event["type"] == event_type)
            .unwrap_or_else(|| panic!("no {event_type} in {log:?}"))
    };
    assert!(
        index("call_started") < index("verb"),
        "the verb was not taken while the tool ran"
    );
    assert!(
        index("verb") < index("call_settled"),
        "the verb was taken between the call and its result"
    );
    assert!(
        index("call_settled") < index("compacted"),
        "the compaction landed before the batch settled: {log:?}"
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 3, "{requests:?}");
    assert!(requests[1].body["tool_choice"] == "none");
}

/// The summarising request is the live request up to the cut with one more user message: its system
/// message, tools and leading messages are byte-identical to the request the step before it sent, so
/// a provider that caches a prefix serves it from the cache.
#[tokio::test]
async fn the_summarising_request_shares_the_live_prefix() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_a",
            "bash",
            &json!({"command": "echo hi", "description": "say hi"}),
        ))),
        Reply::Sse(sse(&tool_turn(
            "call_c",
            "compact",
            &json!({"focus": "the api shape"}),
        ))),
        Reply::Sse(sse(&text_turn("SUMMARY: said hi", 0))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let sandbox = Sandbox::new("compact_keep = 0\n");
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let requests = mock.requests();
    assert_eq!(requests.len(), 4, "{requests:?}");
    let live = &requests[1];
    let summarising = &requests[2];
    assert_eq!(summarising.body["tool_choice"], "none");
    assert_eq!(summarising.body["tools"], live.body["tools"]);
    let live_messages = live.messages();
    let summary_messages = summarising.messages();
    // The cut covers the whole log here (`compact_keep = 0`), so the live request is a prefix of
    // the summarising one; the last message is the instruction and nothing else is new.
    assert_eq!(
        &summary_messages[..live_messages.len()],
        live_messages,
        "the summarising request does not start with the live request"
    );
    // The compact call and its "queued" result sit between the live request and the instruction.
    assert_eq!(summary_messages.len(), live_messages.len() + 3);
    let instruction = summary_messages.last().unwrap();
    assert_eq!(instruction["role"], "user");
    let text = instruction["content"].as_str().unwrap();
    assert!(text.contains("compacting the conversation above"), "{text}");
    assert!(text.contains("Focus for this summary: the api shape"));
}

/// A host that rejects `tool_choice` costs one 400: the field is dropped, remembered, and the
/// summary is still written.
#[tokio::test]
async fn a_host_that_rejects_tool_choice_still_gets_a_summary() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn("call_c", "compact", &json!({})))),
        Reply::Http(
            400,
            r#"{"error":{"message":"unknown parameter: tool_choice"}}"#.to_string(),
        ),
        Reply::Sse(sse(&text_turn("SUMMARY: ok", 0))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let sandbox = Sandbox::new("compact_keep = 0\n");
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let log = sandbox.log(&sandbox.only_session());
    assert_eq!(events_of(&log, "compacted").len(), 1, "{log:?}");
    let requests = mock.requests();
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert!(requests[1].body.get("tool_choice").is_some());
    assert!(requests[2].body.get("tool_choice").is_none());
}

/// A reply that is only a tool call (the host ignored `tool_choice`) is not a summary: it is asked
/// for once more, and the second reply is used.
#[tokio::test]
async fn a_tool_call_reply_to_the_summary_request_is_asked_again() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn("call_c", "compact", &json!({})))),
        Reply::Sse(sse(&tool_turn(
            "call_x",
            "bash",
            &json!({"command": "ls", "description": "list"}),
        ))),
        Reply::Sse(sse(&text_turn("SUMMARY: second try", 0))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let sandbox = Sandbox::new("compact_keep = 0\n");
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let log = sandbox.log(&sandbox.only_session());
    let compacted = events_of(&log, "compacted");
    assert_eq!(compacted.len(), 1, "{log:?}");
    let requests = mock.requests();
    assert!(
        all_contents(&requests[3])
            .iter()
            .any(|text| text.contains("SUMMARY: second try")),
        "the second reply was not the summary"
    );
}

/// A provider that refuses the request body for its size (a long session of screenshots: the
/// decoded body passed 48 MiB while the token count was ordinary) used to end the turn with the
/// body unchanged, so the next message met the same refusal and a chat user saw only "try again".
/// The refusal now compacts once and sends the request again, and the turn finishes.
#[tokio::test]
async fn a_body_size_refusal_compacts_and_sends_the_request_once_more() {
    let mock = Mock::start(vec![
        // Step 1 runs a tool, so there is something old enough to summarise.
        Reply::Sse(sse(&tool_turn(
            "call_1",
            "bash",
            &json!({"command": "printf 'ran\\n'"}),
        ))),
        // The step after it is refused: the body is too big to decode.
        Reply::Http(
            400,
            "{\"error\":{\"type\":\"invalid_request_error\",\"code\":\"invalid_request_error\",\
             \"message\":\"Upstream request failed: [invalid_request_error] decoded body exceeds \
             50331648 bytes (request_id: gw-1)\"}}"
                .to_string(),
        ),
        // The summary the retry asks for.
        Reply::Sse(sse(&text_turn("SUMMARY: ran one command", 0))),
        // The re-sent step, now over the compacted fold.
        Reply::Sse(sse(&text_turn("finished without the big body", 0))),
    ])
    .await;
    // A byte trigger far below the body the refusal describes, so the size trigger itself fires
    // on the body the session builds; `compact_keep = 0` keeps the refused step summarisable.
    let sandbox = Sandbox::new("compact_keep = 0\n[compaction]\nat_bytes = 0\n");
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);

    let log = sandbox.log(&sandbox.only_session());
    let compacted = events_of(&log, "compacted");
    assert_eq!(compacted.len(), 1, "{log:?}");
    assert_eq!(compacted[0]["by"], "size");
    // The turn is a done turn, not an error one.
    let turns = events_of(&log, "turn_ended");
    assert_eq!(turns.last().unwrap()["outcome"], "done", "{log:?}");
    // One refusal is in the log, said as a compaction and a retry.
    let refusal = events_of(&log, "error")
        .into_iter()
        .find(|event| event["where"] == "provider")
        .unwrap_or_else(|| panic!("the refusal is not in the log: {log:?}"));
    assert!(
        refusal["message"]
            .as_str()
            .unwrap()
            .contains("compacting and sending it once more"),
        "{refusal}"
    );

    // Four requests: the step, the refused retry, the summary, the step over the summary.
    let requests = mock.requests();
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert!(
        all_contents(&requests[3])
            .iter()
            .any(|text| text.contains("SUMMARY: ran one command")),
        "the re-sent request does not carry the summary"
    );
}

/// A second refusal in the same request is the answer, not another summary: the loop compacts
/// once per request, so a body that is too big for a reason a summary cannot fix still fails.
#[tokio::test]
async fn a_second_size_refusal_is_not_summarised_again() {
    let too_big = "{\"error\":{\"type\":\"invalid_request_error\",\"message\":\"Request bodies must \
                   be at most 64 MiB. Please reduce the length of the messages or attachments, or \
                   run compaction.\"}}";
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_1",
            "bash",
            &json!({"command": "printf 'ran\\n'"}),
        ))),
        Reply::Http(400, too_big.to_string()),
        Reply::Sse(sse(&text_turn("SUMMARY: ran one command", 0))),
        Reply::Http(400, too_big.to_string()),
    ])
    .await;
    let sandbox = Sandbox::new("compact_keep = 0\n[compaction]\nat_bytes = 0\n");
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    // A failed turn in a one-shot run still exits 1: the refusal survived the compaction.
    assert_ne!(run.code, 0);
    let log = sandbox.log(&sandbox.only_session());
    assert_eq!(
        events_of(&log, "compacted").len(),
        1,
        "a second summary was paid for: {log:?}"
    );
    assert_eq!(
        events_of(&log, "turn_ended").last().unwrap()["outcome"],
        "error"
    );
}

/// The byte trigger compacts a request the token count says is small. A huge window and an
/// `at_bytes` just above the first body: the token trigger never fires, the byte one does.
#[tokio::test]
async fn the_byte_trigger_compacts_a_body_whose_token_count_is_low() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_1",
            "bash",
            &json!({"command": "printf 'ran\\n'"}),
        ))),
        Reply::Sse(sse(&text_turn("SUMMARY: ran one command", 0))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    // 4000 bytes is a handful of tokens, so only the byte trigger can fire; the window is huge
    // and the token soft target is off.
    let sandbox = Sandbox::new(
        "window = 1000000\ncompact_keep = 0\n[compaction]\nat_tokens = 0\nat_bytes = 4000\n",
    );
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let log = sandbox.log(&sandbox.only_session());
    let compacted = events_of(&log, "compacted");
    assert_eq!(compacted.len(), 1, "{log:?}");
    assert_eq!(compacted[0]["by"], "auto");
    assert!(
        all_contents(&mock.requests()[2])
            .iter()
            .any(|text| text.contains("SUMMARY: ran one command")),
        "the summary is not in the request after the byte-triggered compaction"
    );
}

/// A resume clears the provider's own count, so the first boundary after one judges size by the
/// estimate alone. That estimate used to price an image by its base64 length, so one screenshot read
/// as ~350k tokens and an image-heavy session compacted the moment it resumed — in the field one
/// compacted with the provider reporting 52k. An image costs a flat [`IMAGE_TOKENS`] now, so the
/// same log resumes without paying for a summary it does not need.
///
/// The request really does carry the image (it is asserted below), so the test cannot pass by the
/// image having dropped out of the context.
#[tokio::test]
async fn a_resumed_session_does_not_compact_because_its_images_look_big() {
    // A 1 MiB PNG: signature and IHDR for the sniffer, then payload. Base64 is ~1.4 MiB, which
    // bytes/4 reads as ~350k tokens — past the 150k soft target — while a provider bills ~1k.
    let mut png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&1920u32.to_be_bytes());
    png.extend_from_slice(&1080u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]);
    png.resize(1024 * 1024, 0);
    let temp = tempfile::tempdir().unwrap();
    let shot = temp.path().join("shot.png");
    std::fs::write(&shot, png).unwrap();

    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_view",
            "bash",
            &json!({"command": format!("\"$KELIR_BIN\" view \"{}\"", shot.display())}),
        ))),
        Reply::Sse(sse(&text_turn("looked at the screenshot", 0))),
        // The resume's only step. A compaction would take this reply for its summary request and
        // leave the step with nothing scripted, which is one more way the old behaviour shows.
        Reply::Sse(sse(&text_turn("second answer", 0))),
    ])
    .await;
    let sandbox = Sandbox::new("compact_keep = 0\n");
    let first = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "look at it"], &[])
        .await;
    assert_eq!(first.code, 0, "stderr: {}", first.stderr);
    let id = sandbox.only_session();
    assert_eq!(
        events_of(&sandbox.log(&id), "source")
            .iter()
            .filter(|event| event["kind"] == "attachment")
            .count(),
        1,
        "the first run did not queue the image"
    );

    let second = sandbox
        .kelir(
            &mock.base_url(),
            &["run", "--json", "--resume", id.as_str(), "and now the rest"],
            &[],
        )
        .await;
    assert_eq!(second.code, 0, "stderr: {}", second.stderr);
    let log = sandbox.log(&id);
    assert!(
        events_of(&log, "compacted").is_empty(),
        "a resumed image-heavy session compacted for no reason: {log:?}"
    );

    // The image is in the resumed request: ~1.4 MiB of base64, which is the size the old estimate
    // measured. Its absence would make the assertion above meaningless.
    let resumed = mock
        .requests()
        .into_iter()
        .rfind(|request| request.path.ends_with("/chat/completions"))
        .expect("the resumed request");
    let carries_image = resumed
        .messages()
        .iter()
        .any(|message| message["content"].is_array());
    assert!(carries_image, "the resumed request lost the image");
    assert!(
        resumed.raw_body.len() > 1024 * 1024,
        "the resumed body is {} bytes, too small to be the case under test",
        resumed.raw_body.len()
    );
}

/// `at_bytes = 0` turns the byte trigger off: the same context is left alone.
#[tokio::test]
async fn at_bytes_zero_turns_the_byte_trigger_off() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_1",
            "bash",
            &json!({"command": "printf 'ran\\n'"}),
        ))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let sandbox = Sandbox::new(
        "window = 1000000\ncompact_keep = 0\n[compaction]\nat_tokens = 0\nat_bytes = 0\n",
    );
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let log = sandbox.log(&sandbox.only_session());
    assert!(
        events_of(&log, "compacted").is_empty(),
        "a disabled byte trigger compacted: {log:?}"
    );
}

/// The `compact` tool's `provider`/`model` handoff: the summary is written by
/// the current model, then the next step runs on the target provider/model and
/// the `compacted` event records what the session moved to.
#[tokio::test]
async fn compact_tool_handoff_switches_provider_and_model_after_summarising() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_c",
            "compact",
            &json!({
                "focus": "the api shape",
                "provider": "opencode-go",
                "model": "go/model"
            }),
        ))),
        Reply::Sse(sse(&text_turn("SUMMARY: wrote the parser", 0))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let sandbox = Sandbox::new("compact_keep = 0\n");
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);

    let id = sandbox.only_session();
    let log = sandbox.log(&id);
    let compacted = events_of(&log, "compacted");
    assert_eq!(compacted.len(), 1, "{log:?}");
    assert_eq!(compacted[0]["provider"], "opencode-go");
    assert_eq!(compacted[0]["model"], "go/model");

    let settled = events_of(&log, "call_settled");
    assert_eq!(settled.len(), 1, "{log:?}");
    assert_eq!(settled[0]["outcome"], "ok");
    let result = settled[0]["result"].as_str().unwrap();
    assert!(
        result.contains("switches to opencode-go/go/model"),
        "{result}"
    );

    let steps = events_of(&log, "step_started");
    assert_eq!(steps.len(), 2, "{steps:?}");
    assert_eq!(steps[0]["provider"], "openrouter");
    assert_eq!(steps[0]["model"], "test/model");
    assert_eq!(steps[1]["provider"], "opencode-go");
    assert_eq!(steps[1]["model"], "go/model");

    let requests = mock.requests();
    assert_eq!(requests.len(), 3, "the model list call is not recorded");
    assert_eq!(requests[0].body["model"], "test/model");
    assert_eq!(
        requests[1].body["model"], "test/model",
        "the summary uses the current model"
    );
    assert_eq!(
        requests[2].body["model"], "go/model",
        "the next step uses the handoff target"
    );
    assert!(
        all_contents(&requests[2])
            .iter()
            .any(|text| text.contains("SUMMARY: wrote the parser")),
        "the summary is not in the request after the handoff"
    );
}

/// A bad handoff target is an error on the tool call and leaves the session on
/// its current provider/model; no compaction is queued.
#[tokio::test]
async fn compact_tool_handoff_rejects_a_bad_target_and_keeps_the_model() {
    let mock = Mock::start(vec![
        Reply::Sse(sse(&tool_turn(
            "call_1",
            "compact",
            &json!({"provider": "nope", "model": "x"}),
        ))),
        Reply::Sse(sse(&tool_turn(
            "call_2",
            "compact",
            &json!({"provider": "opencode-go"}),
        ))),
        Reply::Sse(sse(&text_turn("done", 0))),
    ])
    .await;
    let sandbox = Sandbox::new("compact_keep = 0\n");
    let run = sandbox
        .kelir(&mock.base_url(), &["run", "--json", "the task"], &[])
        .await;
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);

    let log = sandbox.log(&sandbox.only_session());
    assert!(events_of(&log, "compacted").is_empty(), "{log:?}");
    let settled = events_of(&log, "call_settled");
    assert_eq!(settled.len(), 2, "{log:?}");
    assert_eq!(settled[0]["outcome"], "error");
    assert!(
        settled[0]["result"]
            .as_str()
            .unwrap()
            .contains("unknown provider `nope`"),
        "{}",
        settled[0]["result"]
    );
    assert_eq!(settled[1]["outcome"], "error");
    assert!(
        settled[1]["result"]
            .as_str()
            .unwrap()
            .contains("`provider` needs `model`"),
        "{}",
        settled[1]["result"]
    );
    let steps = events_of(&log, "step_started");
    assert_eq!(steps.len(), 3, "{steps:?}");
    for step in steps {
        assert_eq!(step["provider"], "openrouter");
        assert_eq!(step["model"], "test/model");
    }
    for request in mock.requests() {
        assert_eq!(request.body["model"], "test/model");
    }
}

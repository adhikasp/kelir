//! Multiple full UI workflows through the same dispatcher a terminal uses.
use crate::support::{ApplyEv as _, Ev};
use kelir::ipc::Incoming;
use kelir::tui::{App, Press, editor::Key, render};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use tokio::sync::mpsc;

fn workspace() -> (App, mpsc::UnboundedReceiver<Incoming>) {
    let (to_ui, _events) = mpsc::unbounded_channel();
    let (verbs, incoming) = mpsc::unbounded_channel();
    (App::new(80, 16, to_ui, verbs, String::new()), incoming)
}

fn snap(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render(app, frame)).unwrap();
    terminal.backend().to_string()
}

fn key(app: &mut App, key: Key) {
    app.press(Press::Edit(key));
}

fn busy(app: &mut App) {
    app.push(Ev::TurnStarted {
        turn: 1,
        provider: "local".into(),
        model: "demo".into(),
        limit: None,
    });
}

#[test]
fn find_visits_matches_without_sending_or_editing_the_draft() {
    let (mut app, mut incoming) = workspace();
    app.paste("Original draft");
    app.push_text("first match: Ångström");
    for row in 1..25 {
        app.push_text(&format!("transcript row {row}"));
    }
    app.push(Ev::Assistant {
        text: "second match: **ångström**".into(),
    });
    app.press(Press::Find);
    app.paste("ÅNGSTRÖM");
    let screen = snap(&mut app, 80, 16);
    assert!(screen.contains("2 of 2 matches"), "{screen}");
    assert!(screen.contains("second match:"), "{screen}");
    key(&mut app, Key::Up);
    let screen = snap(&mut app, 48, 14);
    assert!(
        screen.contains("1/2") && screen.contains("Up/Down"),
        "{screen}"
    );
    assert!(screen.contains("first match:"), "{screen}");
    // Enter moves the transcript, not the original draft.
    key(&mut app, Key::Enter);
    assert_eq!(app.editor.text(), "Original draft");
    assert_eq!(app.scroll_position(), Some(0));
    assert!(incoming.try_recv().is_err());
}

#[test]
fn closing_find_does_not_move_a_scrolled_view_or_stop_the_turn() {
    let (mut app, mut incoming) = workspace();
    for row in 0..70 {
        app.push_text(&format!("document line {row}"));
    }
    app.press(Press::PageUp);
    let scroll = app.scroll_position();
    busy(&mut app);
    app.press(Press::Find);
    app.paste("bogus");
    let screen = snap(&mut app, 38, 10);
    assert!(screen.contains("No matching rows"), "{screen}");
    key(&mut app, Key::Enter);
    assert!(snap(&mut app, 38, 10).contains("No matching rows"));
    app.press(Press::Stop);
    assert!(app.scroll_position().is_some());
    // A change in pane height can change viewport bounds, not this anchor.
    assert_eq!(app.scroll_position(), scroll);
    assert!(incoming.try_recv().is_err());
}

#[tokio::test]
async fn send_options_use_existing_verbs_and_require_an_explicit_choice() {
    for (presses, verb, now) in [(0, "say", false), (1, "later", false), (2, "say", true)] {
        let (mut app, mut incoming) = workspace();
        busy(&mut app);
        app.paste("Keep the current draft\nwith a second line");
        app.press(Press::Delivery);
        app.paste("must never become part of the draft");
        for _ in 0..presses {
            key(&mut app, Key::Down);
        }
        assert!(incoming.try_recv().is_err());
        key(&mut app, Key::Enter);
        let req = incoming.try_recv().unwrap().request;
        assert_eq!(req.verb, verb);
        assert_eq!(
            req.args["text"],
            "Keep the current draft\nwith a second line"
        );
        assert_eq!(req.args["now"].as_bool().unwrap_or_default(), now);
        assert!(app.editor.is_empty());
    }
}

#[tokio::test]
async fn choosing_send_after_a_run_ends_keeps_the_draft_and_resume_keeps_it_too() {
    let (mut app, mut incoming) = workspace();
    busy(&mut app);
    app.paste("This draft is for later");
    app.press(Press::Delivery);
    key(&mut app, Key::Up);
    app.push(Ev::TurnEnded {
        outcome: "done".into(),
        final_text: String::new(),
    });
    key(&mut app, Key::Enter);
    assert_eq!(app.editor.text(), "This draft is for later");
    assert!(incoming.try_recv().is_err());
    assert!(app.note().contains("draft was kept"));
    app.push(Ev::Paused { steps: 10 });
    app.press(Press::Delivery);
    assert!(snap(&mut app, 48, 14).contains("Continue the paused run"));
    key(&mut app, Key::Enter);
    assert_eq!(
        incoming.try_recv().unwrap().request.args["text"],
        "continue"
    );
    assert_eq!(app.editor.text(), "This draft is for later");
}

fn settle(app: &mut App, name: &str, tail: String) {
    app.push(Ev::ToolSettled {
        name: "bash".into(),
        input: json!({ "description": name }),
        outcome: "ok".into(),
        exit_code: Some(0),
        elapsed_ms: 1,
        bytes: tail.len() as u64,
        lines: tail.lines().count() as u64,
        spilled: false,
        out_path: String::new(),
        tail,
    });
}

#[test]
fn inspect_earlier_calls_scroll_their_output_and_return_to_the_draft() {
    let (mut app, mut incoming) = workspace();
    settle(
        &mut app,
        "Earlier read",
        (1..=30).map(|i| format!("Earlier row {i:02}\n")).collect(),
    );
    settle(&mut app, "Latest read", "last result".into());
    app.paste("Untouched");
    app.press(Press::ToggleTail);
    assert!(snap(&mut app, 62, 12).contains("Call #2"));
    assert!(snap(&mut app, 62, 12).contains("last result"));
    key(&mut app, Key::Left);
    let screen = snap(&mut app, 62, 12);
    assert!(screen.contains("Call #1"), "{screen}");
    assert!(screen.contains("Earlier row 30"), "{screen}");
    app.press(Press::Top);
    let screen = snap(&mut app, 62, 12);
    assert!(screen.contains("Earlier row 01"), "{screen}");
    assert!(!screen.contains("Earlier row 30"), "{screen}");
    app.press(Press::Stop);
    assert_eq!(app.editor.text(), "Untouched");
    assert!(incoming.try_recv().is_err());
}

#[tokio::test]
async fn after_an_error_review_the_last_prompt_without_sending_it_again() {
    let (mut app, mut incoming) = workspace();
    app.paste("The original question");
    key(&mut app, Key::Enter);
    assert_eq!(incoming.try_recv().unwrap().request.verb, "say");
    app.push(Ev::Error("Provider did not respond".into()));
    app.press(Press::Delivery);
    assert_eq!(app.editor.text(), "The original question");
    assert!(incoming.try_recv().is_err());
    app.paste(" with more context");
    app.press(Press::Delivery);
    assert!(app.editor.text().contains("with more context"));
    assert!(incoming.try_recv().is_err());
}

#[test]
fn copy_reads_the_complete_last_answer_not_just_the_final_markdown_block() {
    let (mut app, _incoming) = workspace();
    app.push(Ev::TurnEnded {
        outcome: "done".into(),
        final_text: "Heading\n\nParagraph\n\nLast line".into(),
    });
    app.push(Ev::Assistant {
        text: "Answer to an in-flight follow-up.".into(),
    });
    assert_eq!(app.last_answer(), "Heading\n\nParagraph\n\nLast line");
}

#[test]
fn the_welcome_is_quiet_and_disappears_when_work_begins() {
    let (mut app, _incoming) = workspace();
    let screen = snap(&mut app, 80, 16);
    assert!(screen.contains("What are we working on?"), "{screen}");
    assert!(!app.transcript_text().contains("What are we working on?"));
    busy(&mut app);
    assert!(!snap(&mut app, 80, 16).contains("What are we working on?"));
}

#[test]
fn a_streaming_reply_keeps_a_message_that_arrives_after_its_open_block() {
    let (mut app, _incoming) = workspace();
    busy(&mut app);
    app.push(Ev::Delta("The report is taking".into()));
    app.push_user("Meanwhile, check this other thing.");
    app.push(Ev::Delta(" shape.".into()));
    let text = app.transcript_text();
    assert!(
        text.contains("Meanwhile, check this other thing."),
        "{text}"
    );
    assert_eq!(text.matches("The report is taking").count(), 1, "{text}");
    assert!(text.contains("The report is taking shape."), "{text}");
}

#[test]
fn a_long_answer_uses_one_speaker_label_not_one_per_markdown_block() {
    let (mut app, _incoming) = workspace();
    app.push_user("Can you check the composer?");
    busy(&mut app);
    app.push(Ev::Delta(
        "First paragraph.\n\nSecond paragraph.\n\n".into(),
    ));
    app.push(Ev::Assistant {
        text: "First paragraph.\n\nSecond paragraph.".into(),
    });
    let text = app.transcript_text();
    assert_eq!(
        text.lines().filter(|line| *line == "Kelir").count(),
        1,
        "{text}"
    );
    assert_eq!(
        text.lines().filter(|line| *line == "You").count(),
        1,
        "{text}"
    );
}

#[test]
fn kelir_owns_tool_work_before_prose_and_after_a_follow_up() {
    let (mut app, _incoming) = workspace();
    app.push_user("Check the workspace.");
    busy(&mut app);
    settle(&mut app, "Check the workspace", "Clean".into());
    settle(&mut app, "Read the report", "Ready".into());
    app.push_user("Check the tests too.");
    settle(&mut app, "Run the tests", "Passed".into());
    app.push(Ev::Assistant {
        text: "Everything passed.".into(),
    });
    let text = super::tui_output::render_into(&mut app, 80, 25);
    let rows: Vec<_> = text
        .lines()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .collect();
    assert!(
        rows.windows(9).any(|rows| rows
            == [
                "You",
                "› Check the workspace.",
                "Kelir",
                "Check the workspace",
                "Read the report",
                "You",
                "› Check the tests too.",
                "Kelir",
                "Run the tests",
            ]),
        "{text}"
    );
    assert_eq!(
        rows.iter().filter(|&&row| row == "Kelir").count(),
        2,
        "{text}"
    );
    assert!(text.contains("Everything passed."), "{text}");
}

#[test]
fn narrow_and_resized_views_keep_the_speaker_in_sight_without_exporting_it() {
    let (mut app, _incoming) = workspace();
    app.push_user("Read me the long report.");
    let report = format!(
        "Report starts here. {}",
        "A little more context. ".repeat(70)
    );
    app.push(Ev::Assistant { text: report });
    for (width, height) in [(48, 14), (33, 10), (90, 18)] {
        let screen = super::tui_output::render_into(&mut app, width, height);
        assert!(
            screen.lines().next().unwrap().contains("Kelir · continued"),
            "{screen}"
        );
    }
    assert!(!app.transcript_text().contains("continued"));
    app.press(Press::Top);
    let screen = super::tui_output::render_into(&mut app, 90, 18);
    assert!(
        !screen.lines().next().unwrap().contains("continued"),
        "{screen}"
    );
}

#[tokio::test]
async fn a_queued_follow_up_is_a_user_message_and_is_not_echoed_twice() {
    use kelir::log::event::{EventBody, LogEvent, Payload};
    let (mut app, _incoming) = workspace();
    busy(&mut app);
    settle(&mut app, "Check the build", "Ready".into());
    app.paste("Check the docs when ready.");
    app.press(Press::Delivery);
    key(&mut app, Key::Down);
    key(&mut app, Key::Enter);
    app.apply(kelir::tui::View::Log(LogEvent::new(
        1,
        EventBody::User {
            text: Payload::text("Check the docs when ready."),
            from: "tui".into(),
            delivery: "later".into(),
            attachments: Vec::new(),
        },
    )));
    let text = app.transcript_text();
    assert!(
        text.contains("You\n› Check the docs when ready.  (queued)"),
        "{text}"
    );
    assert_eq!(
        text.matches("Check the docs when ready.").count(),
        1,
        "{text}"
    );
}

#[test]
fn provider_usage_replay_does_not_overflow_the_tui() {
    use kelir::log::event::{EventBody, LogEvent, Usage};
    use kelir::provider::usage::{Tally, Warn};
    use kelir::tui::View;

    let (mut app, _) = workspace();
    let events: Vec<_> = [u64::MAX - 1, 4]
        .into_iter()
        .enumerate()
        .map(|(index, count)| {
            LogEvent::new(
                index as u64 + 1,
                EventBody::StepUsage(Usage {
                    prompt_tokens: count,
                    completion_tokens: count,
                    cached_tokens: count,
                    cache_write_tokens: count,
                    cost_usd: None,
                    allowance: None,
                    kind: None,
                }),
            )
        })
        .collect();
    for event in &events {
        app.apply(View::Log(event.clone()));
    }
    let replayed = Tally::from_events(&events, Warn::default());
    assert_eq!(app.status.prompt_tokens, u64::MAX);
    assert_eq!(app.status.prompt_tokens, replayed.prompt);
    assert_eq!(app.status.completion_tokens, replayed.completion);
    assert_eq!(app.status.cached_tokens, replayed.cached);
    assert_eq!(replayed.cache_write, u64::MAX);
    assert_eq!(app.status.last_prompt_tokens, 4);
}

#[test]
fn auxiliary_usage_does_not_replace_the_primary_prompt_in_tui_state() {
    use kelir::log::event::{EventBody, LogEvent, Usage};
    use kelir::provider::usage::{Tally, Warn};
    use kelir::tui::View;

    let (mut app, _) = workspace();
    let events: Vec<_> = [
        (80_000, None),
        (12_000, Some("compact")),
        (800, Some("gate")),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (prompt, kind))| {
        LogEvent::new(
            index as u64 + 1,
            EventBody::StepUsage(Usage {
                prompt_tokens: prompt,
                completion_tokens: 10,
                cached_tokens: 0,
                cache_write_tokens: 0,
                cost_usd: None,
                allowance: None,
                kind: kind.map(String::from),
            }),
        )
    })
    .collect();
    for event in &events {
        app.apply(View::Log(event.clone()));
    }
    let replayed = Tally::from_events(&events, Warn::default());
    assert_eq!(app.status.prompt_tokens, 92_800);
    assert_eq!(app.status.prompt_tokens, replayed.prompt);
    assert_eq!(app.status.last_prompt_tokens, replayed.last.unwrap().prompt);
}

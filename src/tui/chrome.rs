//! Persistent orientation, context-sensitive keys, and the read-only help panel.
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::{App, commands, scrollback, theme::Theme, view};

pub(super) fn bar(theme: Theme, frame: &mut Frame, area: Rect, label: &str, detail: &str) {
    if area.is_empty() {
        return;
    }
    let width = area.width as usize;
    let label = view::fit(&format!(" {label} "), width);
    let rest = width.saturating_sub(scrollback::display_width(&label));
    let detail = view::fit(detail, rest.saturating_sub(2));
    let padding = rest.saturating_sub(scrollback::display_width(&detail) + 1);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(label, theme.user().patch(theme.strong())),
            Span::raw(" ".repeat(padding)),
            Span::styled(detail, theme.dim()),
        ])),
        area,
    );
}

pub(super) fn header(app: &App, frame: &mut Frame, area: Rect, top: usize, viewport: usize) {
    let scope = if app.help_top.is_some() {
        "Shortcuts"
    } else if app.find.is_some() {
        "Find"
    } else if app.delivery.is_some() {
        "Send options"
    } else if app.show_tail {
        "Tool output"
    } else {
        "Session"
    };
    if scope == "Session"
        && let Some(speaker) = app.continued_speaker(top, viewport)
    {
        bar(
            app.theme,
            frame,
            area,
            &format!("{} · continued", speaker.label()),
            if area.width >= 45 { "Ctrl+F find" } else { "" },
        );
        return;
    }
    bar(
        app.theme,
        frame,
        area,
        &format!("kelir / {scope}"),
        if scope == "Session" {
            if area.width >= 39 {
                "Ctrl+F find   F1 help"
            } else {
                "F1 help"
            }
        } else {
            ""
        },
    );
}

pub(super) fn guide(app: &App, frame: &mut Frame, area: Rect) {
    let width = area.width;
    let (label, keys) = if let Some(completion) = app.completion() {
        let label = format!("{} of {}", completion.selected + 1, completion.rows.len());
        (
            label,
            if completion.context.argument == super::complete::Argument::Model && width >= 43 {
                if completion.enter_picks_model() {
                    "Up/Down   Tab fill   Enter choose"
                } else {
                    "Up/Down   Tab fill   Enter apply"
                }
            } else if width >= 52 {
                "Up/Down browse   Tab fill   Esc close"
            } else {
                "Tab fill  Esc close"
            },
        )
    } else if app.scroll_position().is_some() {
        ("Reading history".to_string(), "End follows   Ctrl+F find")
    } else if app.activity.kind.working() {
        (
            "Follow-up".to_string(),
            if width >= 67 {
                "Enter next step   F2 send options   Esc stop"
            } else if width >= 44 {
                "F2 send options   Esc stop"
            } else {
                "F2 options   Esc stop"
            },
        )
    } else if app.activity.kind == super::activity::Kind::Paused {
        ("Paused".into(), "F2 continue   F1 help")
    } else if app.activity.kind == super::activity::Kind::Error {
        (
            "After an error".into(),
            if width >= 53 {
                "F2 edit last input   Enter send"
            } else {
                "F2 edit input"
            },
        )
    } else {
        (
            String::new(),
            if width >= 73 {
                "Enter send   Shift+Enter newline   / commands   F1 help"
            } else if width >= 40 {
                "Enter send   / commands   F1 help"
            } else {
                "/ commands  F1"
            },
        )
    };
    bar(app.theme, frame, area, &label, keys);
}

/// A quiet invitation on an unused session. It is presentation, not a
/// synthetic turn: it disappears when the conversation starts.
pub(super) fn welcome(app: &App, frame: &mut Frame, area: Rect, used: usize) {
    if !app.fresh() || area.width < 28 || (area.height as usize).saturating_sub(used) < 4 {
        return;
    }
    let room = area.height.saturating_sub(used as u16);
    let y = area.y + used as u16 + (room.saturating_sub(4) / 3);
    let title = if area.width >= 43 {
        "What are we working on?"
    } else {
        "Ready when you are."
    };
    let detail = if area.width >= 55 {
        "Start with a question, a change, or a failing test."
    } else {
        "Write a message below to begin."
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(Span::styled(title, app.theme.strong())),
            Line::default(),
            Line::from(Span::styled(detail, app.theme.dim())),
        ])
        .centered(),
        Rect::new(area.x, y, area.width, 3),
    );
}

pub(super) fn help_lines(theme: Theme, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut group = |heading: &'static str, rows: &[(&str, &str)]| {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            format!(" {heading}"),
            theme.strong(),
        )));
        for (key, detail) in rows {
            if width >= 54 {
                let display = format!("  {key:<22} {detail}");
                for (i, row) in scrollback::wrap(&display, width).into_iter().enumerate() {
                    lines.push(Line::from(Span::styled(
                        row,
                        if i == 0 { theme.prose() } else { theme.dim() },
                    )));
                }
            } else {
                for row in scrollback::wrap(&format!(" {key}: {detail}"), width) {
                    lines.push(Line::from(row));
                }
            }
        }
    };
    group(
        "Write & steer",
        &[
            ("Enter", "Send the message (next step during a run)"),
            (
                "F2",
                "Choose when to send a follow-up, or recover a paused run",
            ),
            ("Shift+Enter / Ctrl+J", "Insert a newline"),
            (
                "Ctrl+A / Ctrl+E",
                "Move to the start / end of the current row",
            ),
            (
                "Up / Down",
                "Recall earlier drafts; browse when commands are open",
            ),
            ("/ and Tab", "Browse commands and fill the selected entry"),
            ("Esc", "Close a panel or stop the current turn"),
        ],
    );
    group(
        "Read & copy",
        &[
            ("PageUp / PageDown", "Move through the transcript"),
            ("Home / End", "Jump to the beginning or follow new output"),
            (
                "Ctrl+F",
                "Find text in this session; Enter jumps to the match",
            ),
            (
                "Ctrl+O",
                "Browse completed tool output; Left/Right switch calls",
            ),
            ("Ctrl+Y", "Copy the last answer"),
            ("Ctrl+Shift+Y", "Save the transcript to a file"),
        ],
    );
    group("Session commands", commands::COMMANDS);
    lines
}

pub(super) fn help(app: &App, frame: &mut Frame, screen: Rect, header: u16, top: usize) {
    let body = screen.height.saturating_sub(header + 1);
    let all = help_lines(app.theme, screen.width as usize);
    let top = top.min(all.len().saturating_sub(body as usize));
    let visible: Vec<_> = all.iter().skip(top).take(body as usize).cloned().collect();
    frame.render_widget(
        Paragraph::new(visible),
        Rect::new(screen.x, screen.y + header, screen.width, body),
    );
    if screen.height > header {
        let detail = if screen.width >= 54 {
            "Up/Down scroll   Esc closes"
        } else {
            "Esc closes"
        };
        bar(
            app.theme,
            frame,
            Rect::new(screen.x, screen.y + header + body, screen.width, 1),
            &crate::util::bounds::visible_range(all.len(), top, body as usize).map_or_else(
                || format!("0 / {}", all.len()),
                |(first, last)| format!("{first}–{last} / {}", all.len()),
            ),
            detail,
        );
    }
}

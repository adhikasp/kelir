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
            Span::styled(label, theme.strong()),
            Span::raw(" ".repeat(padding)),
            Span::raw(detail),
        ]))
        .style(theme.rail()),
        area,
    );
}

pub(super) fn header(app: &App, frame: &mut Frame, area: Rect) {
    let scope = if app.help_top.is_some() {
        "Shortcuts"
    } else if app.show_tail {
        "Tool output"
    } else {
        "Session"
    };
    bar(
        app.theme,
        frame,
        area,
        &format!("kelir / {scope}"),
        "F1 help",
    );
}

pub(super) fn guide(app: &App, frame: &mut Frame, area: Rect) {
    let width = area.width;
    let (label, keys) = if let Some(completion) = app.completion() {
        let label = format!("{} of {}", completion.selected + 1, completion.rows.len());
        (
            label,
            if width >= 52 {
                "Up/Down browse   Tab fill   Esc close"
            } else {
                "Tab fill  Esc close"
            },
        )
    } else if app.scroll_position().is_some() {
        ("Reading history".to_string(), "End follows   F1 help")
    } else if app.activity.kind.working() {
        (
            "Working".to_string(),
            if width >= 73 {
                "Enter send   Shift+Enter newline   Esc stop   F1 help"
            } else {
                "Esc stop  F1 help"
            },
        )
    } else {
        (
            "Message".to_string(),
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
            ("Enter", "Send the message"),
            ("Shift+Enter / Ctrl+J", "Insert a newline"),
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
            ("Ctrl+O", "Preview the last tool output"),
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
            &format!(
                "{}–{} / {}",
                top + 1,
                top + body.min(all.len() as u16) as usize,
                all.len()
            ),
            detail,
        );
    }
}

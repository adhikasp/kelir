//! The full-screen view: status/format helpers, the fixed layout and painting.
//! The transcript is owned by [`super::app::App`]; nothing here writes to the
//! terminal's own scrollback.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::Value;

use crate::tui::markdown::{Layout, NoHighlight};
use crate::tui::scrollback;
use crate::tui::theme::Theme;
use crate::tui::tools_view;

use super::Status;
use super::app::{App, Entry, Speaker};

/// The editor prompt's width (`› `), which the cursor's column includes.
pub const PROMPT_WIDTH: usize = 2;
/// A second Ctrl-C within this window quits instead of stopping.
pub const DOUBLE_CTRL_C: Duration = Duration::from_millis(1000);
pub const RETRY_COUNTDOWN_MAX: Duration = Duration::from_secs(6 * 60 * 60);
pub const TAIL_BYTES: usize = 2048;
/// The spinner changes this often while working; the elapsed text once a
/// second. Nothing ticks while idle.
pub const SPINNER_TICK: Duration = Duration::from_millis(100);
/// Frames are coalesced to at most one per this interval.
pub const FRAME_MIN: Duration = Duration::from_millis(33);
/// Editor rows never exceed this, even for a pasted paragraph.
pub const MAX_EDITOR_ROWS: u16 = 12;

pub fn status_text(status: &Status) -> String {
    let word = status_word(status);
    if let Some((line, until)) = &status.retrying {
        let left = until.saturating_duration_since(Instant::now());
        // A slot wait has no deadline a person should read as a number; only a
        // real countdown is shown.
        if left < RETRY_COUNTDOWN_MAX {
            return format!(
                "kelir {word} · {line} · {} left",
                crate::provider::retry::seconds_text(left)
            );
        }
        return format!("kelir {word} · {line}");
    }
    facts_text(status)
}

/// One state, one word: `done` reads as `idle` here (the state row's kind for it
/// is idle too, so the two rows cannot disagree), while `paused` and `error`
/// keep their own word because they are not idle.
fn status_word(status: &Status) -> &'static str {
    match status.phase {
        super::Phase::Done => super::Phase::Idle.word(),
        other => other.word(),
    }
}

/// Identity, not telemetry. Show the full model when there's room, but
/// keep the session title in view when the two don't fit side by side.
fn facts_text(status: &Status) -> String {
    [status.title.as_str(), status.model.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

pub fn facts_for_width(status: &Status, width: usize) -> String {
    let full = status_text(status);
    if status.retrying.is_none()
        && !status.title.is_empty()
        && scrollback::display_width(&full) > width
    {
        return fit(&status.title, width);
    }
    fit(&full, width)
}

/// The wait line as the pane shows it: typing `stop` into this prompt sends a
/// message to the model, so the pane names the key that actually stops it.
pub fn tui_wait_line(line: &str) -> String {
    line.replace("say stop to cancel", "esc stops")
        .replace(", say stop", ", esc stops")
}

/// Clip to `width` columns, with an ellipsis when something was cut.
pub fn fit(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if scrollback::display_width(text) <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for c in text.chars() {
        let w = scrollback::char_width(c);
        if used + w > width.saturating_sub(1) {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// `$ cargo test` / `edit src/a.rs`: the compact one-line identity of a call.
pub fn call_head(name: &str, input: &Value) -> String {
    if let Some(label) = tools_view::description(input) {
        return label;
    }
    match name {
        "bash" => match input.get("command").and_then(Value::as_str) {
            Some(command) => format!("$ {}", crate::util::one_line_visible(command, 60)),
            None => "$ bash".to_string(),
        },
        "edit" => match input.get("path").and_then(Value::as_str) {
            Some(path) => format!("edit {path}"),
            None => "edit".to_string(),
        },
        other => format!(
            "{other} {}",
            crate::util::one_line_visible(&input.to_string(), 60)
        ),
    }
}

/// The reason out of a pause message, for the state row's detail.
pub fn pause_reason(message: &str) -> Option<String> {
    let reason = message.split("; say continue").next().unwrap_or("");
    let reason = reason.trim();
    (!reason.is_empty()).then(|| reason.to_string())
}

/// `1 step`, `2 steps`: the count and its noun, never `1 steps`.
/// The one-line label for a running call in the state row.
pub fn call_label(name: &str, input: &Value) -> String {
    if let Some(label) = tools_view::description(input) {
        return label;
    }
    let detail = input
        .get("command")
        .and_then(Value::as_str)
        .or_else(|| input.get("path").and_then(Value::as_str))
        .or_else(|| input.get("focus").and_then(Value::as_str))
        .map(|text| text.lines().next().unwrap_or("").trim().to_string())
        .unwrap_or_default();
    if detail.is_empty() {
        name.to_string()
    } else {
        format!("{name}: {}", crate::util::truncate_chars(&detail, 60))
    }
}

/// The last `max` bytes of a call's output, as whole text lines.
pub fn tail_of(bytes: &[u8], max: usize) -> String {
    let start = crate::util::bounds::tail_start(bytes, max);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

/// Read only the end of a call's output file: a 200 MB log costs one `seek`
/// and `max` bytes, not a 200 MB allocation.
pub fn read_tail(path: &std::path::Path, max: usize) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let window = (max as u64).saturating_add(1);
    let start = len.saturating_sub(window);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity((len - start) as usize);
    file.take(window).read_to_end(&mut bytes)?;
    Ok(tail_of(&bytes, max))
}

pub fn last_line(text: &str) -> String {
    text.lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| crate::util::truncate_chars(line.trim(), 200))
        .unwrap_or_default()
}

/// The colour a transcript entry's plain text gets.
pub fn entry_style(app: &App, entry: &Entry) -> ratatui::style::Style {
    match entry {
        Entry::User(_) => app.theme.prose(),
        Entry::Speaker(_) => app.theme.strong(),
        Entry::Dim(_) => app.theme.dim(),
        Entry::Error(_) => app.theme.error(),
        Entry::Plain(_) | Entry::Markdown(_) | Entry::Settled { .. } | Entry::Call(_) => {
            app.theme.prose()
        }
    }
}

/// Markdown text as styled lines at a given width.
pub fn markdown_rows(text: &str, width: usize, theme: Theme) -> Vec<Line<'static>> {
    let layout = Layout::with_glyphs(width, theme.glyphs);
    crate::tui::markdown::render(text, layout)
        .iter()
        .map(|row| row.line(theme, &NoHighlight))
        .collect()
}

/// One transcript entry, rendered at `width`.
pub fn entry_lines(app: &App, entry: &Entry, width: usize) -> Vec<Line<'static>> {
    match entry {
        Entry::Speaker(speaker) => vec![Line::from(Span::styled(
            speaker.label(),
            if *speaker == Speaker::You {
                app.theme.user().patch(app.theme.strong())
            } else {
                app.theme.strong()
            },
        ))],
        Entry::Settled {
            width: at, lines, ..
        } if *at == width => lines.clone(),
        Entry::Settled { text, .. } => markdown_rows(text, width, app.theme),
        Entry::Markdown(text) => markdown_rows(text, width, app.theme),
        Entry::Call(call) => {
            let mut lines = vec![call.line(app.theme, width)];
            if call.failed()
                && let Some(tail) = call.tail_line(app.theme, width)
            {
                lines.push(tail);
            }
            lines
        }
        Entry::Plain(text) | Entry::User(text) | Entry::Dim(text) | Entry::Error(text) => {
            let style = entry_style(app, entry);
            scrollback::wrap(text, width)
                .into_iter()
                .map(|row| Line::from(Span::styled(row, style)))
                .collect()
        }
    }
}

// ------------------------------------------------------------------ layout

/// The full screen's areas: transcript, state, editor, facts, and the
/// completion popup (empty when none is open).
#[derive(Debug, Clone, Copy)]
pub struct Areas {
    pub header: Rect,
    pub transcript: Rect,
    pub state: Rect,
    pub editor: Rect,
    pub facts: Rect,
    pub guide: Rect,
    pub popup: Rect,
}

/// The most rows the completion popup takes. Eight fit a narrow pane and are
/// enough to see the best rows of a query without covering the answer above.
pub const POPUP_ROWS: u16 = 8;

/// The marker on the highlighted completion row, first on the line so a long
/// description cut at the right edge cannot hide it.
pub const COMPLETION_MARK: &str = "▸ ";

/// The layout: a transcript viewport that takes all the space above the fixed
/// rows; the editor grows with its wrapped content up to [`MAX_EDITOR_ROWS`].
/// A `popup` of zero is the plain layout; with rows, the completion list takes
/// them from the transcript, directly above the editor, so the fixed rows keep
/// their height and the line never moves under the cursor.
pub fn layout_with(area: Rect, editor_rows: u16, popup: u16) -> Areas {
    let chrome = u16::from(area.height >= 8);
    let facts_h = u16::from(area.height >= 4);
    let state_h = u16::from(area.height >= 3);
    let guide_h = chrome;
    // Retain room for the composer and at least a sliver of transcript on
    // small panes; a large paste can't take over the whole viewport.
    let reserved = chrome + facts_h + state_h + guide_h;
    let max_editor = area.height.saturating_sub(reserved).div_ceil(2);
    let editor_h = editor_rows.clamp(1, MAX_EDITOR_ROWS).min(max_editor);
    let available = area.height.saturating_sub(reserved + editor_h);
    let popup_h = popup.min(available.saturating_sub(2));
    let transcript_h = available - popup_h;
    let mut y = area.y;
    let mut take = |height| {
        let rect = Rect::new(area.x, y, area.width, height);
        y += height;
        rect
    };
    let header = take(chrome);
    let transcript = take(transcript_h);
    let popup = take(popup_h);
    let state = take(state_h);
    let editor = take(editor_h);
    let facts = take(facts_h);
    let guide = take(guide_h);
    Areas {
        header,
        transcript,
        state,
        editor,
        facts,
        guide,
        popup,
    }
}

/// Paint one frame. Everything on screen comes from `App`; the terminal's own
/// scrollback is never touched, and the mouse is never captured.
pub fn render(app: &mut App, frame: &mut Frame) {
    let full = frame.area();
    // Keep paragraphs comfortable at ultrawide terminal sizes. Center the
    // workspace, not the prose; prompts and responses share a left edge.
    let width = full.width.min(112);
    let area = Rect::new(
        full.x + (full.width - width) / 2,
        full.y,
        width,
        full.height,
    );
    app.set_size(area.width as usize, area.height as usize);
    let editor_rows = app.editor.visual_rows().len().min(MAX_EDITOR_ROWS as usize) as u16;
    let areas = layout_with(area, editor_rows, popup_rows(app));
    let count = app.cached_rows.len();
    let top = app.scroll_top(count, areas.transcript.height as usize);
    super::chrome::header(
        app,
        frame,
        areas.header,
        top,
        areas.transcript.height as usize,
    );
    if let Some(top) = app.help_top {
        super::chrome::help(app, frame, area, areas.header.height, top);
    } else if let Some(find) = &app.find {
        super::panels::render_find(app, frame, area, areas.header.height, find);
    } else if let Some(delivery) = app.delivery {
        super::panels::render_delivery(app, frame, area, areas.header.height, delivery);
    } else if app.show_tail {
        super::panels::render_output(app, frame, area, areas.header.height);
    } else {
        let end = (top + areas.transcript.height as usize).min(count);
        frame.render_widget(
            Paragraph::new(app.cached_rows[top..end].to_vec()),
            areas.transcript,
        );
        super::chrome::welcome(app, frame, areas.transcript, end.saturating_sub(top));
        render_editor(app, frame, areas.editor);
        render_state(app, frame, areas.state);
        render_facts(app, frame, areas.facts);
        render_completion(app, frame, areas.popup);
        super::chrome::guide(app, frame, areas.guide);
    }
}

/// How many rows the popup takes: its rows, capped, and never more than the
/// room above the fixed rows leaves. A narrow pane with a short list shows the
/// list; an empty one takes no space at all.
pub(super) fn popup_rows(app: &App) -> u16 {
    match app.completion() {
        Some(completion) if !completion.rows.is_empty() => {
            completion.rows.len().min(POPUP_ROWS as usize) as u16
        }
        _ => 0,
    }
}

/// The completion popup: one row per candidate, the label, the kind and the
/// description, with the highlighted row reversed. The list is windowed around
/// the highlight, so a long skill list never scrolls the first row out from
/// under the query.
fn render_completion(app: &App, frame: &mut Frame, area: Rect) {
    if area.height == 0 {
        return;
    }
    let Some(completion) = app.completion() else {
        return;
    };
    let theme = app.theme;
    let rows = app.completion_rows();
    if rows.is_empty() {
        return;
    }
    let height = area.height as usize;
    // Keep the highlight visible: shift the window so it sits inside it.
    let first = completion.selected.saturating_sub(height.saturating_sub(1));
    let width = area.width as usize;
    // One description column for the whole list, so they line up.
    let label_width = rows
        .iter()
        .map(|(label, _, _)| scrollback::display_width(label))
        .max()
        .unwrap_or(0)
        .min(width.saturating_sub(2) / 2);
    let mut lines = Vec::new();
    for (offset, (label, about, kind)) in rows.iter().enumerate().skip(first).take(height) {
        let chosen = offset == completion.selected;
        let style = if chosen {
            theme.chip()
        } else if *kind == "skill" || *kind == "model" {
            theme.dim()
        } else {
            theme.prose()
        };
        // The mark goes first: a long description is cut at the right edge, so
        // a hint appended after it would be the first thing lost.
        let mark = match (chosen, theme.glyphs.ascii) {
            (true, true) => "> ",
            (true, false) => COMPLETION_MARK,
            _ => "  ",
        };
        let text = if *kind == "model" {
            let current = label.split_once('/').is_some_and(|(provider, model)| {
                provider == app.status.provider && model == app.status.model
            });
            model_row(mark, label, about, current, width)
        } else if width < 40 {
            format!("{mark}{label}")
        } else {
            let label = fit(label, label_width);
            let padding = " ".repeat(label_width.saturating_sub(scrollback::display_width(&label)));
            format!("{mark}{label}{padding}  {about}")
        };
        lines.push(Line::from(Span::styled(fit(&text, width), style)));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn model_row(mark: &str, target: &str, about: &str, active: bool, width: usize) -> String {
    // At split-pane widths, let the name spend the full row instead of
    // cutting every name in half to reserve a metadata column.
    let marker = if active { "[active] " } else { "" };
    let budget = width.saturating_sub(scrollback::display_width(mark) + marker.len());
    let target = if scrollback::display_width(target) > budget {
        let (provider, _) = target.split_once('/').unwrap_or(("", target));
        let leaf = target.rsplit('/').next().unwrap_or(target);
        format!("{leaf} · {provider}")
    } else {
        target.into()
    };
    let mut row = format!("{mark}{marker}{}", fit(&target, budget));
    // Keep metadata that fits as complete phrases; a clipped model name or
    // half a capability is worse than showing one fewer fact.
    for part in about.split(" · ").filter(|part| !part.is_empty()) {
        if scrollback::display_width(&row) + scrollback::display_width(part) + 3 <= width {
            row.push_str(" · ");
            row.push_str(part);
        }
    }
    row
}

/// The editor: the window of rows that keeps the cursor visible, the prompt
/// dimmed while the agent works, the image chips reversed, and the cursor
/// itself counted in display columns.
fn render_editor(app: &mut App, frame: &mut Frame, area: Rect) {
    if area.height == 0 {
        return;
    }
    let theme = app.theme;
    let prompt_style = theme.user().patch(theme.strong());
    app.editor.set_width(area.width as usize);
    let (first, visible) = app.editor.display_window(area.height as usize);
    let visual = app.editor.visual_rows();
    let mut text: Vec<Line<'static>> = Vec::new();
    for row in visual.iter().skip(first).take(visible) {
        let prefix = if row.first {
            theme.glyphs.prompt()
        } else {
            theme.glyphs.prompt_pad()
        };
        let mut spans = vec![Span::styled(prefix.to_string(), prompt_style)];
        let line: String = app.editor.lines()[row.logical]
            .chars()
            .skip(row.start)
            .take(row.end - row.start)
            .collect();
        if row.first && app.editor.is_empty() && area.width >= 28 {
            let hint = if app.activity.kind.working() {
                "Write a follow-up"
            } else {
                "Message Kelir"
            };
            spans.push(Span::styled(hint, theme.dim()));
        } else {
            spans.extend(chip_spans(app, &line, theme));
        }
        text.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(text), area);
    let (row, column) = app.editor.cursor_display();
    let x = (area.x as usize + column).min(frame.area().width.saturating_sub(1) as usize) as u16;
    let local = row
        .saturating_sub(first)
        .min(area.height.saturating_sub(1) as usize);
    frame.set_cursor_position(Position::new(x, area.y + local as u16));
}

/// One editor row's spans, with every chip label painted reversed.
fn chip_spans(app: &App, line: &str, theme: Theme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut rest = line;
    while !rest.is_empty() {
        let mut earliest: Option<(usize, &crate::tui::editor::Chip)> = None;
        for chip in app.editor.chips() {
            if let Some(at) = rest.find(&chip.label)
                && earliest.is_none_or(|(best, _)| at < best)
            {
                earliest = Some((at, chip));
            }
        }
        match earliest {
            Some((at, chip)) => {
                if at > 0 {
                    spans.push(Span::styled(rest[..at].to_string(), theme.prose()));
                }
                spans.push(Span::styled(chip.label.clone(), theme.chip()));
                rest = &rest[at + chip.label.len()..];
            }
            None => {
                spans.push(Span::styled(rest.to_string(), theme.prose()));
                break;
            }
        }
    }
    spans
}

/// The state row: glyph, word, elapsed, detail — dim while idle, cyan while
/// working, yellow while paused, red on an error. A scroll pause adds the
/// count of new rows the viewport has not followed yet.
fn render_state(app: &App, frame: &mut Frame, area: Rect) {
    if area.height == 0 {
        return;
    }
    let theme = app.theme;
    let mut line =
        if app.note.is_empty() && app.completion().is_none() && app.editor.text() == "/model " {
            Line::from(Span::styled(
                fit(
                    " Type a provider/model ID, then press Enter",
                    area.width as usize,
                ),
                theme.dim(),
            ))
        } else if app.note.is_empty() {
            app.activity
                .line(theme, app.frame, Instant::now(), area.width as usize)
        } else {
            let text = fit(
                &format!(" {} · {}", app.activity.kind.word(), app.note),
                area.width as usize,
            );
            Line::from(Span::styled(text, theme.dim()))
        };
    if app.pending_new > 0 {
        let unit = if app.pending_new == 1 {
            "line"
        } else {
            "lines"
        };
        let marker = fit(
            &format!(
                " {} new {unit} · End follows · {}",
                app.pending_new,
                line_text(&line)
            ),
            area.width as usize,
        );
        line = Line::from(Span::styled(marker, theme.waiting()));
    }
    frame.render_widget(Paragraph::new(line), area);
}

pub(super) fn line_text(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

fn render_facts(app: &App, frame: &mut Frame, area: Rect) {
    if area.height == 0 {
        return;
    }
    let theme = app.theme;
    let text = facts_for_width(&app.status, area.width as usize);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(text, theme.dim()))),
        area,
    );
}

/// The plain text of every rendered row, for copy/export.
pub fn plain_text(rows: &[Line<'static>]) -> String {
    let mut out = String::new();
    for row in rows {
        out.push_str(&line_text(row));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod verification_regressions {
    #[test]
    fn verus_hunt_tail_keeps_a_whole_first_line_at_the_boundary() {
        assert_eq!(super::tail_of(b"skip\none\ntwo", 7), "one\ntwo");
    }
}

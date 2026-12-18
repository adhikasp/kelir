//! Read and steer without changing the draft. Panels share the session's keyboard
//! rails, but do not send composer input underneath them.
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthChar;

use super::{App, chrome, scrollback, view};

#[derive(Default)]
pub(super) struct Find {
    pub query: String,
    pub cursor: usize,
    hits: Vec<usize>,
    selected: usize,
}

impl Find {
    pub const MAX_LEN: usize = 256;

    pub fn insert(&mut self, text: &str) {
        let left = Self::MAX_LEN.saturating_sub(self.query.chars().count());
        let text: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(left)
            .collect();
        self.query.insert_str(self.cursor, &text);
        self.cursor += text.len();
    }

    pub fn prev(&self) -> usize {
        self.query[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    pub fn next(&self) -> usize {
        self.cursor
            + self.query[self.cursor..]
                .chars()
                .next()
                .map_or(0, char::len_utf8)
    }

    /// Match visible text, including text broken into several styled spans.
    /// Use one result per display row, and never change a match under the reader
    /// while they are choosing it. Next/previous re-index a growing transcript.
    pub fn scan(&mut self, rows: &[Line<'_>], preserve: bool) {
        let previous = preserve.then(|| self.current()).flatten();
        let needle = self.query.trim().to_lowercase();
        self.hits.clear();
        if !needle.is_empty() {
            let mut text = String::new();
            for (row, line) in rows.iter().enumerate() {
                text.clear();
                for span in &line.spans {
                    text.push_str(&span.content);
                }
                if text.to_lowercase().contains(&needle) {
                    self.hits.push(row);
                }
            }
        }
        self.selected = if let Some(previous) = previous {
            self.hits
                .partition_point(|&row| row < previous)
                .min(self.hits.len().saturating_sub(1))
        } else {
            self.hits.len().saturating_sub(1)
        };
    }

    pub fn advance(&mut self, direction: isize) {
        if !self.hits.is_empty() {
            self.selected =
                (self.selected as isize + direction).rem_euclid(self.hits.len() as isize) as usize;
        }
    }

    pub fn current(&self) -> Option<usize> {
        self.hits.get(self.selected).copied()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Route {
    Next,
    After,
    Interrupt,
}

impl Route {
    const CHOICES: [(Self, &'static str, &'static str); 3] = [
        (
            Self::Next,
            "Send at next step",
            "Let the current step finish, then deliver this message.",
        ),
        (
            Self::After,
            "Send after this run",
            "Queue this message to start the next turn.",
        ),
        (
            Self::Interrupt,
            "Interrupt and send",
            "Stop running calls before delivering this message.",
        ),
    ];
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Delivery {
    Pick(Route),
    Resume,
}

impl Delivery {
    pub fn advance(self, direction: isize) -> Self {
        match self {
            Self::Pick(route) => {
                let i = Self::route_index(route);
                let at = (i as isize + direction).rem_euclid(Route::CHOICES.len() as isize);
                Self::Pick(Route::CHOICES[at as usize].0)
            }
            Self::Resume => self,
        }
    }

    fn route_index(route: Route) -> usize {
        Route::CHOICES
            .iter()
            .position(|&(r, _, _)| r == route)
            .unwrap_or(0)
    }
}

pub(super) fn panel_body(height: usize) -> usize {
    height.saturating_sub(1 + usize::from(height >= 8))
}

fn body_rect(screen: Rect, header: u16) -> Rect {
    Rect::new(
        screen.x,
        screen.y + header,
        screen.width,
        panel_body(screen.height as usize) as u16,
    )
}

fn foot(body: Rect, screen: Rect) -> Rect {
    Rect::new(
        body.x,
        body.y + body.height,
        body.width,
        u16::from(screen.height > 0),
    )
}

pub(super) fn render_find(app: &App, frame: &mut Frame, screen: Rect, header: u16, find: &Find) {
    let body = body_rect(screen, header);
    if body.is_empty() {
        return;
    }
    let theme = app.theme;
    let width = body.width as usize;
    let prefix = if width >= 28 { " Find: " } else { "/" };
    let mut remaining = width.saturating_sub(prefix.len() + 1);
    let start = find.query[..find.cursor]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| {
            let cells = c.width().unwrap_or(0);
            if remaining < cells {
                return false;
            }
            remaining -= cells;
            true
        })
        .last()
        .map_or(find.cursor, |(i, _)| i);
    let visible = &find.query[start..];
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(prefix, theme.strong()),
            Span::styled(visible, theme.user()),
        ])),
        Rect { height: 1, ..body },
    );
    let column = (prefix.len() + scrollback::display_width(&find.query[start..find.cursor]))
        .min(width - 1) as u16;
    frame.set_cursor_position(Position::new(body.x + column, body.y));

    let inner = Rect {
        y: body.y + 1,
        height: body.height - 1,
        ..body
    };
    if let Some(row) = find.current() {
        let height = inner.height as usize;
        let top = row
            .saturating_sub(height / 2)
            .min(app.cached_rows.len().saturating_sub(height));
        let lines: Vec<_> = app
            .cached_rows
            .iter()
            .enumerate()
            .skip(top)
            .take(height)
            .map(|(i, line)| {
                if i == row {
                    Line::from(Span::styled(view::line_text(line), theme.chip()))
                } else {
                    line.clone()
                }
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
    } else {
        let message = if find.query.trim().is_empty() {
            "Type to find text in this session."
        } else {
            "No matching rows. Try a shorter phrase."
        };
        frame.render_widget(
            Paragraph::new(scrollback::wrap(message, width).join("\n")).style(theme.dim()),
            inner,
        );
    }

    let (label, detail) = if find.hits.is_empty() {
        (String::new(), "Esc closes")
    } else if width >= 62 {
        (
            format!("{} of {} matches", find.selected + 1, find.hits.len()),
            "Up/Down matches   Enter jumps   Esc closes",
        )
    } else if width >= 36 {
        (
            format!("{}/{}", find.selected + 1, find.hits.len()),
            "Up/Down   Enter jumps   Esc",
        )
    } else {
        (
            format!("{}/{}", find.selected + 1, find.hits.len()),
            "Enter jumps   Esc",
        )
    };
    chrome::bar(theme, frame, foot(body, screen), &label, detail);
}

pub(super) fn render_delivery(
    app: &App,
    frame: &mut Frame,
    screen: Rect,
    header: u16,
    delivery: Delivery,
) {
    let body = body_rect(screen, header);
    if body.is_empty() {
        return;
    }
    let width = screen.width as usize;
    let theme = app.theme;
    let mut lines = Vec::new();
    match delivery {
        Delivery::Resume => {
            lines.push(Line::from(Span::styled(
                " Continue the paused run",
                theme.chip(),
            )));
            for row in scrollback::wrap(
                "Enter sends “continue”. The draft stays in your composer.",
                width,
            ) {
                lines.push(Line::from(row));
            }
        }
        Delivery::Pick(route) => {
            // Choices come before the preview. The selected row is still the
            // first item shown in a pane too short to fit all three.
            let mark = if theme.glyphs.ascii { "> " } else { "› " };
            let first = Delivery::route_index(route)
                .saturating_sub((body.height as usize).saturating_sub(1));
            for &(choice, title, _) in &Route::CHOICES[first..] {
                let active = choice == route;
                let label = view::fit(
                    &format!("{}{title}", if active { mark } else { "  " }),
                    width,
                );
                lines.push(Line::from(Span::styled(
                    label,
                    if active { theme.chip() } else { theme.prose() },
                )));
            }
            let (_, _, detail) = Route::CHOICES[Delivery::route_index(route)];
            lines.push(Line::default());
            for row in scrollback::wrap(detail, width) {
                lines.push(Line::from(row));
            }
            lines.push(Line::default());
            let text = app.editor.text();
            if text.trim().is_empty() {
                lines.push(Line::from(Span::styled(
                    "Write a draft first, then use F2.",
                    theme.waiting(),
                )));
            } else {
                let draft = text.split_whitespace().collect::<Vec<_>>().join(" ");
                lines.push(Line::from(Span::styled(
                    view::fit(&format!("Draft: {draft}"), width),
                    theme.dim(),
                )));
            }
        }
    }
    frame.render_widget(Paragraph::new(lines), body);
    let can_send = match delivery {
        Delivery::Resume => app.activity.kind == super::activity::Kind::Paused,
        Delivery::Pick(_) => {
            let draft = app.editor.text();
            app.activity.kind.working() && !draft.trim().is_empty() && !draft.starts_with('/')
        }
    };
    let detail = match (delivery, width, can_send) {
        (_, _, false) => "Esc back to message",
        (Delivery::Pick(_), 55.., true) => "Up/Down choose   Enter confirms   Esc cancels",
        (Delivery::Pick(_), 34.., true) => "Up/Down   Enter confirms   Esc",
        (_, 32.., true) => "Enter confirms   Esc cancels",
        _ => "Enter   Esc",
    };
    chrome::bar(theme, frame, foot(body, screen), "", detail);
}

pub(super) fn render_output(app: &App, frame: &mut Frame, screen: Rect, header: u16) {
    let body = body_rect(screen, header);
    if body.is_empty() {
        return;
    }
    let width = screen.width as usize;
    let label = if let Some(call) = app.output_call() {
        format!(" Call #{}  {}", call.ordinal, call.head)
    } else {
        " No completed calls".into()
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            view::fit(&label, width),
            app.theme.strong(),
        ))),
        Rect { height: 1, ..body },
    );
    let inner = Rect {
        y: body.y + 1,
        height: body.height - 1,
        ..body
    };
    let rows = app.output_rows();
    let last = rows.len().saturating_sub(inner.height as usize);
    let top = app.tail_scroll.unwrap_or(last).min(last);
    let lines = rows
        .iter()
        .skip(top)
        .take(inner.height as usize)
        .map(|text| Line::from(text.as_str()))
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines), inner);
    let detail = if app.output_call().is_none() {
        "Esc closes"
    } else if width >= 64 {
        "Left/Right calls   Up/Down scroll   Esc closes"
    } else if width >= 56 {
        "Left/Right calls   Up/Down   Esc closes"
    } else if width >= 48 {
        "Left/Right calls   Up/Down scroll   Esc"
    } else if width >= 33 {
        "Left/Right calls   Up/Down scroll"
    } else {
        "Esc closes"
    };
    let label = if app.output_call().is_some() && inner.height > 0 && width >= 60 {
        crate::util::bounds::visible_range(rows.len(), top, inner.height as usize).map_or_else(
            || format!("0 / {}", rows.len()),
            |(first, last)| format!("{first}–{last} / {}", rows.len()),
        )
    } else {
        String::new()
    };
    chrome::bar(app.theme, frame, foot(body, screen), &label, detail);
}

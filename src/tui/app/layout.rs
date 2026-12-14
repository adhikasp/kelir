//! App methods: layout.
use crate::tui::app::*;

impl App {
    /// A height change does not move the reading anchor. On width changes,
    /// anchor to the same transcript entry, not a fraction of the whole log.
    pub fn set_size(&mut self, width: usize, height: usize) {
        let width = width.max(1);
        self.height = height;
        if self.width == width {
            return;
        }
        let anchor = self.scroll.and_then(|top| {
            let mut offset = top;
            for (index, entry) in self.entries.iter().enumerate() {
                let rows = view::entry_lines(self, entry, self.width).len();
                if offset < rows {
                    return Some((index, offset));
                }
                offset -= rows;
            }
            None
        });
        self.width = width;
        self.editor.set_width(width);
        if let Some(row) = self.reflow(anchor) {
            self.scroll = Some(row);
        }
        if let Some(find) = &mut self.find {
            find.scan(&self.cached_rows, true);
        }
    }

    /// Rebuild every rendered row at the current width. The source entries are
    /// untouched, so this can be called on every resize without drift.
    pub fn rewrap(&mut self) {
        self.reflow(None);
    }

    fn reflow(&mut self, anchor: Option<(usize, usize)>) -> Option<usize> {
        let mut rows = Vec::new();
        let mut top = None;
        self.speaker_rows.clear();
        for (index, entry) in self.entries.iter().enumerate() {
            let lines = view::entry_lines(self, entry, self.width);
            if let Entry::Speaker(speaker) = entry {
                self.speaker_rows.push((rows.len(), *speaker));
            }
            if let Some((want, offset)) = anchor
                && want == index
            {
                top = Some(rows.len() + offset.min(lines.len().saturating_sub(1)));
            }
            if self.draft_entry == Some(index) {
                self.draft_rows = rows.len()..rows.len() + lines.len();
            }
            rows.extend(lines);
        }
        self.cached_rows = rows;
        self.taken_rows = self.taken_rows.min(self.cached_rows.len());
        top
    }

    pub(super) fn append(&mut self, entry: Entry) {
        let was_scrolled_away =
            self.scroll.is_some() && !self.at_bottom(usize::MAX, self.viewport_height());
        let lines = view::entry_lines(self, &entry, self.width);
        if !was_scrolled_away {
            self.scroll = None;
            self.pending_new = 0;
        } else {
            self.pending_new += lines.len();
        }
        if let Entry::Speaker(speaker) = &entry {
            self.speaker_rows.push((self.cached_rows.len(), *speaker));
        }
        self.entries.push(entry);
        self.cached_rows.extend(lines);
    }

    /// The speaker for content that starts mid-turn in the viewport. A
    /// heading on the first row (or directly after a separator) speaks for
    /// itself. This cue lives outside the transcript and never exports.
    pub(in crate::tui) fn continued_speaker(&self, top: usize, height: usize) -> Option<Speaker> {
        let top = top
            + self
                .cached_rows
                .get(top..)?
                .iter()
                .take(height)
                .position(|line| {
                    line.spans
                        .iter()
                        .any(|span| !span.content.trim().is_empty())
                })?;
        let earlier = self.speaker_rows.partition_point(|&(row, _)| row <= top);
        let (row, speaker) = *self.speaker_rows.get(earlier.checked_sub(1)?)?;
        (row < top).then_some(speaker)
    }

    /// Is the viewport showing its bottom row? `rows` may be `usize::MAX` to
    /// ask about the underlying transcript without a concrete viewport.
    pub fn at_bottom(&self, rows: usize, viewport: usize) -> bool {
        match self.scroll {
            None => true,
            Some(top) => {
                let rows = if rows == usize::MAX {
                    self.cached_rows.len()
                } else {
                    rows
                };
                top + viewport >= rows
            }
        }
    }

    /// The transcript's top row; only visible rows need to be copied to ratatui.
    pub fn scroll_top(&self, rows: usize, viewport: usize) -> usize {
        let max = rows.saturating_sub(viewport);
        self.scroll.unwrap_or(max).min(max)
    }

    /// The current logical scroll position, for tests and key handling.
    pub fn scroll_position(&self) -> Option<usize> {
        self.scroll
    }

    pub(super) fn scroll_by(&mut self, delta: isize, viewport: usize) {
        let rows = self.cached_rows.len();
        let max = rows.saturating_sub(viewport);
        let current = self.scroll_top(rows, viewport);
        let next = (current as isize + delta).clamp(0, max as isize) as usize;
        self.scroll = (next < max).then_some(next);
        if next >= max {
            self.scroll = None;
            self.pending_new = 0;
        }
    }

    pub(super) fn scroll_to(&mut self, top: usize, viewport: usize) {
        let max = self.cached_rows.len().saturating_sub(viewport);
        if top >= max {
            self.scroll = None;
            self.pending_new = 0;
        } else {
            self.scroll = Some(top);
        }
    }

    pub fn viewport_height(&self) -> usize {
        view::layout_with(
            ratatui::layout::Rect::new(0, 0, self.width as u16, self.height as u16),
            self.editor
                .visual_rows()
                .len()
                .min(view::MAX_EDITOR_ROWS as usize) as u16,
            view::popup_rows(self),
        )
        .transcript
        .height as usize
    }

    /// Compatible with `attach` and the row-level tests: the fresh rows since
    /// the last take, not a destructive read of the whole transcript.
    pub fn take_scroll(&mut self) -> Vec<Line<'static>> {
        let start = self.taken_rows.min(self.cached_rows.len());
        self.taken_rows = self.cached_rows.len();
        self.cached_rows[start..].to_vec()
    }

    /// The whole transcript as plain text, for export.
    pub fn transcript_text(&self) -> String {
        view::plain_text(&self.cached_rows)
    }

    /// The text of the last answer, for Ctrl-Y's OSC 52 copy.
    pub fn last_answer(&self) -> String {
        if let Some(answer) = &self.finished_answer {
            return answer.clone();
        }
        self.entries
            .iter()
            .rev()
            .find_map(|entry| match entry {
                Entry::Markdown(text) if !text.trim().is_empty() => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Dump the transcript to a file in the session dir, returning its path.
    pub fn dump_transcript(&mut self) -> Option<PathBuf> {
        let dir = self.session_dir.clone()?;
        let path = dir.join("transcript.txt");
        std::fs::write(&path, self.transcript_text()).ok()?;
        self.note = format!("transcript saved: {}", path.display());
        Some(path)
    }

    /// The rows of the block still streaming, rendered from the draft text.
    pub fn live_view(&self) -> Vec<crate::tui::markdown::Row> {
        if self.draft.trim().is_empty() {
            return Vec::new();
        }
        let layout = crate::tui::markdown::Layout::with_glyphs(self.width, self.theme.glyphs);
        let mut rows = crate::tui::markdown::open_rows(&self.draft, None, self.draft.len(), layout);
        if rows.is_empty() {
            rows = crate::tui::markdown::render(&self.draft, layout);
        }
        rows
    }

    pub fn live_lines(&self) -> Vec<Line<'static>> {
        self.live_view()
            .iter()
            .map(|row| row.line(self.theme, &crate::tui::markdown::NoHighlight))
            .collect()
    }

    pub fn wanted_live_rows(&self) -> u16 {
        self.live_view().len().min(3) as u16
    }
}

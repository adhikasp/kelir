//! App methods: events.
use crate::tui::app::*;

impl App {
    pub(super) fn add_usage(&mut self, usage: &crate::log::event::Usage) {
        self.status.prompt_tokens += usage.prompt_tokens;
        self.status.last_prompt_tokens = usage.prompt_tokens;
        self.status.completion_tokens += usage.completion_tokens;
        self.status.cached_tokens += usage.cached_tokens;
        self.turn_tokens += usage.prompt_tokens + usage.completion_tokens;
    }

    /// The one line for turns that need a human: nothing after a `done` turn.
    pub(super) fn turn_summary(&mut self, outcome: &str) {
        if outcome != "done" {
            self.separate();
            let steps = self.turn_steps.max(self.status.turn_steps);
            let summary = activity::summary_line(self.theme, outcome, steps, self.turn_tokens);
            let text: String = summary
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            self.append(Entry::Dim(text));
            self.summary_entry = Some(self.entries.len().saturating_sub(1));
        }
        self.turn_steps = 0;
        self.turn_tokens = 0;
    }

    pub(super) fn clear_draft(&mut self) {
        if let Some(index) = self.draft_entry.take()
            && index < self.entries.len()
        {
            self.entries.remove(index);
            // Another message or tool can land after the live block. Remove
            // that block's rows, not the last rows in the whole transcript.
            let start = self.draft_rows.start.min(self.cached_rows.len());
            let end = self.draft_rows.end.min(self.cached_rows.len());
            self.cached_rows.drain(start..end);
            self.taken_rows = self
                .taken_rows
                .saturating_sub(self.taken_rows.min(end).saturating_sub(start));
        }
        self.draft.clear();
    }

    pub(super) fn set_draft(&mut self, text: String) {
        if self.draft == text && self.draft_entry.is_some() {
            return;
        }
        self.clear_draft();
        if !text.trim().is_empty() {
            self.begin_reply();
            let entry = Entry::Markdown(text.clone());
            let rows = view::entry_lines(self, &entry, self.width);
            let start = self.cached_rows.len();
            self.draft_rows = start..start + rows.len();
            self.draft_entry = Some(self.entries.len());
            self.entries.push(entry);
            self.cached_rows.extend(rows);
        }
        self.draft = text;
    }
}

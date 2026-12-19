//! App methods: events.
use crate::tui::app::*;
use crate::util::bounds::{TokenCounts, account_usage};

impl App {
    pub(super) fn add_usage(&mut self, usage: &crate::log::event::Usage) {
        let before = TokenCounts {
            prompt: self.status.prompt_tokens,
            completion: self.status.completion_tokens,
            cached: self.status.cached_tokens,
            written: 0,
        };
        let (total, primary) = account_usage(before, usage.into(), usage.kind.is_none());
        self.status.prompt_tokens = total.prompt;
        self.status.completion_tokens = total.completion;
        self.status.cached_tokens = total.cached;
        if let Some(primary) = primary {
            self.status.last_prompt_tokens = primary.prompt;
        }
    }

    /// The one line for turns that need a human: nothing after a `done` turn.
    pub(super) fn turn_summary(&mut self, outcome: &str) {
        if outcome != "done" {
            self.separate();
            let summary = activity::summary_line(self.theme, outcome);
            let text: String = summary
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            self.append(Entry::Dim(text));
            self.summary_entry = Some(self.entries.len().saturating_sub(1));
        }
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
            let later = self.speaker_rows.partition_point(|&(row, _)| row < end);
            for (row, _) in &mut self.speaker_rows[later..] {
                *row -= end - start;
            }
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

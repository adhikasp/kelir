//! Input scoped to the transcript, delivery chooser, and tool output.
use super::*;
use crate::tui::panels::{Delivery, Route, panel_body};
use crate::tui::{Press, WHEEL_ROWS};

impl App {
    pub(super) fn press_find(&mut self, press: Press) {
        let Some(mut find) = self.find.take() else {
            return;
        };
        match press {
            Press::Find | Press::Stop | Press::CtrlC => return,
            Press::Help => {
                self.help_top = Some(0);
                return;
            }
            Press::Edit(Key::Enter) => {
                find.scan(&self.cached_rows, true);
                if let Some(row) = find.current() {
                    let viewport = self.viewport_height();
                    self.scroll_to(row.saturating_sub(viewport / 2), viewport);
                    return;
                }
            }
            Press::Edit(Key::Down) => {
                find.scan(&self.cached_rows, true);
                find.advance(1);
            }
            Press::Edit(Key::Up) => {
                find.scan(&self.cached_rows, true);
                find.advance(-1);
            }
            Press::Edit(Key::Char(c)) if !c.is_control() => {
                find.insert(c.encode_utf8(&mut [0; 4]));
                find.scan(&self.cached_rows, false);
            }
            Press::Edit(Key::Paste(text)) => {
                find.insert(&text);
                find.scan(&self.cached_rows, false);
            }
            Press::Backspace => {
                let previous = find.prev();
                find.query.replace_range(previous..find.cursor, "");
                find.cursor = previous;
                find.scan(&self.cached_rows, false);
            }
            Press::Edit(Key::Delete) => {
                find.query.replace_range(find.cursor..find.next(), "");
                find.scan(&self.cached_rows, false);
            }
            Press::Edit(Key::Left) => find.cursor = find.prev(),
            Press::Edit(Key::Right) => find.cursor = find.next(),
            Press::Top | Press::Edit(Key::Home) => find.cursor = 0,
            Press::Bottom | Press::Edit(Key::End) => find.cursor = find.query.len(),
            Press::Edit(Key::Clear) => {
                find.query.clear();
                find.cursor = 0;
                find.scan(&self.cached_rows, false);
            }
            _ => {}
        }
        self.find = Some(find);
    }

    pub(super) fn open_delivery(&mut self) {
        if self.activity.kind == Kind::Paused {
            self.delivery = Some(Delivery::Resume);
        } else if self.activity.kind.working() {
            self.delivery = Some(Delivery::Pick(Route::Next));
        } else if self.activity.kind == Kind::Error {
            if self.editor.is_empty()
                && let Some(previous) = self
                    .editor
                    .history()
                    .iter()
                    .rfind(|line| !line.starts_with('/') && !line.contains("[image "))
                    .cloned()
            {
                self.editor.handle(Key::Paste(previous));
                self.refresh_completion();
            }
            self.note = if self.editor.is_empty() {
                "Write a new message, then press Enter to send"
            } else {
                "Review the draft, then press Enter to send"
            }
            .into();
        } else {
            self.note = "F2 chooses how to send a draft during a run".into();
        }
    }

    pub(super) fn press_delivery(&mut self, press: Press) {
        let Some(delivery) = self.delivery.take() else {
            return;
        };
        match press {
            Press::Delivery | Press::Stop | Press::CtrlC => return,
            Press::Help => {
                self.help_top = Some(0);
                return;
            }
            Press::Edit(Key::Enter) => {
                match delivery {
                    Delivery::Resume if self.activity.kind == Kind::Paused => {
                        // Use the same continuation the TUI already advertises. Do not
                        // consume an unrelated draft or its attached files.
                        self.separate();
                        self.push_user("continue");
                        self.dispatch(&Action::Submit("continue".into()));
                    }
                    Delivery::Pick(route) if self.activity.kind.working() => {
                        let draft = self.editor.text();
                        if draft.trim().is_empty() || draft.starts_with('/') {
                            self.note = "Write a message before choosing how to send it".into();
                            return;
                        }
                        if let Outcome::Submitted(text) = self.editor.handle(Key::Enter) {
                            let text = self.submitted_text(text.trim_end());
                            let action = match route {
                                Route::Next => Action::Submit(text),
                                Route::After => Action::Later(text),
                                Route::Interrupt => Action::SayNow(text),
                            };
                            self.separate();
                            match &action {
                                Action::Submit(text) => self.push_user(text),
                                Action::SayNow(text) => self.push_user_now(text),
                                Action::Later(text) => self.push_user_queued(text),
                                _ => {}
                            }
                            self.note.clear();
                            self.dispatch(&action);
                            self.refresh_completion();
                        }
                    }
                    _ => self.note = "The run already changed. Your draft was kept.".into(),
                }
                return;
            }
            Press::Edit(Key::Down) | Press::Complete => {
                self.delivery = Some(delivery.advance(1));
                return;
            }
            Press::Edit(Key::Up) => {
                self.delivery = Some(delivery.advance(-1));
                return;
            }
            _ => {}
        }
        self.delivery = Some(delivery);
    }

    pub(super) fn select_output(&mut self, ordinal: Option<u64>) {
        self.tail_call = ordinal;
        self.tail_scroll = None;
        self.tail = match self.output_call() {
            Some(call) if !call.out_path.is_empty() => {
                crate::core::ui::read_tail(std::path::Path::new(&call.out_path), view::TAIL_BYTES)
                    .unwrap_or_else(|error| format!("Could not read the saved output: {error}"))
            }
            Some(call) => call.tail.clone(),
            None => "No tool output yet. Completed calls will appear here.".into(),
        };
        if self.tail.trim().is_empty() {
            self.tail = "This call did not produce output.".into();
        }
    }

    pub(in crate::tui) fn output_call(&self) -> Option<&CallLine> {
        self.calls.get(&self.tail_call?)
    }

    pub(in crate::tui) fn output_rows(&self) -> Vec<String> {
        crate::tui::scrollback::wrap(&self.tail, self.width)
    }

    pub(super) fn press_output(&mut self, press: Press) {
        let height = panel_body(self.height).saturating_sub(1);
        match press {
            Press::Stop | Press::ToggleTail | Press::CtrlC => self.show_tail = false,
            Press::Help => {
                self.show_tail = false;
                self.help_top = Some(0);
            }
            Press::Edit(Key::Left | Key::Right) => {
                let current = self.tail_call.unwrap_or(0);
                let next = if matches!(press, Press::Edit(Key::Left)) {
                    self.calls.keys().copied().filter(|&id| id < current).max()
                } else {
                    self.calls.keys().copied().filter(|&id| id > current).min()
                };
                if next.is_some() {
                    self.select_output(next);
                }
            }
            Press::Top => self.tail_scroll = Some(0),
            Press::Bottom => self.tail_scroll = None,
            Press::Edit(Key::Up | Key::Down)
            | Press::PageUp
            | Press::PageDown
            | Press::ScrollUp
            | Press::ScrollDown => {
                let last = self.output_rows().len().saturating_sub(height);
                let top = self.tail_scroll.unwrap_or(last).min(last);
                let next = match press {
                    Press::PageUp => top.saturating_sub(height.max(1)),
                    Press::PageDown => top.saturating_add(height.max(1)),
                    Press::ScrollUp => top.saturating_sub(WHEEL_ROWS),
                    Press::ScrollDown => top.saturating_add(WHEEL_ROWS),
                    Press::Edit(Key::Up) => top.saturating_sub(1),
                    _ => top.saturating_add(1),
                };
                self.tail_scroll = (next < last).then_some(next);
            }
            _ => {}
        }
    }
}

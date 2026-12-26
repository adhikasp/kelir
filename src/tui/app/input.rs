//! App methods: input.
use crate::tui::app::*;
use crate::tui::*;

impl App {
    pub fn press(&mut self, press: Press) {
        if self.find.is_some() {
            self.press_find(press);
            return;
        }
        if self.delivery.is_some() {
            self.press_delivery(press);
            return;
        }
        if let Some(top) = self.help_top {
            let page = self.height.saturating_sub(3).max(1);
            let last = super::super::chrome::help_lines(self.theme, self.width)
                .len()
                .saturating_sub(page);
            self.help_top = match press {
                Press::Stop | Press::Help | Press::CtrlC => None,
                Press::Top => Some(0),
                Press::Bottom => Some(last),
                Press::PageUp => Some(top.saturating_sub(page)),
                Press::PageDown => Some(top.saturating_add(page).min(last)),
                Press::ScrollUp | Press::Edit(Key::Up) => Some(top.saturating_sub(1)),
                Press::ScrollDown | Press::Edit(Key::Down) => Some(top.saturating_add(1).min(last)),
                _ => Some(top.min(last)),
            };
            return;
        }
        if self.show_tail {
            self.press_output(press);
            return;
        }
        match press {
            Press::Help => self.help_top = Some(0),
            Press::Find => self.find = Some(super::super::panels::Find::default()),
            Press::Delivery => self.open_delivery(),
            _ => self.press_composer(press),
        }
    }

    fn press_composer(&mut self, press: Press) {
        // Tab fills, arrows browse instead of walking history, and Esc closes
        // the popup. Enter in the model picker can submit a browsed row.
        match press {
            Press::Complete => {
                self.accept_completion();
                return;
            }
            Press::Stop if self.completion.is_some() => {
                // Closed until the line changes: Esc means "not now", and an
                // edit is the next thing that asks again.
                self.completion = None;
                self.completion_off = Some(self.editor.text());
                return;
            }
            Press::Edit(Key::Up) if self.completion.is_some() => {
                if let Some(completion) = &mut self.completion {
                    completion.move_by(-1);
                }
                return;
            }
            Press::Edit(Key::Down) if self.completion.is_some() => {
                if let Some(completion) = &mut self.completion {
                    completion.move_by(1);
                }
                return;
            }
            _ => {}
        }
        if matches!(press, Press::Edit(Key::Enter))
            && self
                .completion
                .as_ref()
                .is_some_and(Completion::enter_picks_model)
        {
            self.accept_completion();
        }
        self.press_editor(press);
        self.refresh_completion();
    }

    fn press_editor(&mut self, press: Press) {
        match press {
            Press::Edit(key) => {
                if key == Key::Enter {
                    let draft = self.editor.text();
                    if draft.starts_with('/')
                        && let Err(message) = commands::parse(&draft)
                    {
                        // Don't make the user retype a command to correct its arguments.
                        self.note = message;
                        return;
                    }
                    self.note.clear();
                } else if matches!(key, Key::Char(_) | Key::Paste(_) | Key::Clear) {
                    self.note.clear();
                }
                if key == Key::Clear {
                    for chip in self.editor.take_chips() {
                        self.discard_chip(&chip);
                    }
                }
                let typed = matches!(key, Key::Char(c) if !c.is_control());
                match self.editor.handle(key) {
                    Outcome::Submitted(text) => self.submit(&text),
                    Outcome::ChipRemoved(chip) => self.discard_chip(&chip),
                    Outcome::Edited | Outcome::Ignored => {
                        if typed {
                            self.adopt_typed_image();
                        }
                    }
                }
            }
            Press::Backspace => match self.editor.handle(Key::RemoveChip) {
                Outcome::ChipRemoved(chip) => self.discard_chip(&chip),
                _ => match self.editor.handle(Key::Backspace) {
                    Outcome::ChipRemoved(chip) => self.discard_chip(&chip),
                    Outcome::Submitted(text) => self.submit(&text),
                    Outcome::Edited | Outcome::Ignored => {}
                },
            },
            // Handled above: Tab never reaches the editor.
            Press::Complete | Press::Help | Press::Find | Press::Delivery => {}
            Press::CtrlC => self.ctrl_c(),
            Press::ToggleTail => self.toggle_tail(),
            Press::Stop => {
                if self.activity.kind.working() {
                    self.push_text("» stop (Esc)");
                    self.dispatch(&Action::Stop(None));
                }
            }
            Press::Redraw => {}
            Press::PageUp => {
                let viewport = self.viewport_height();
                self.scroll_by(-(viewport.max(1) as isize), viewport);
            }
            Press::PageDown => {
                let viewport = self.viewport_height();
                self.scroll_by(viewport.max(1) as isize, viewport);
            }
            Press::ScrollUp => {
                let viewport = self.viewport_height();
                self.scroll_by(-(keys::WHEEL_ROWS as isize), viewport);
            }
            Press::ScrollDown => {
                let viewport = self.viewport_height();
                self.scroll_by(keys::WHEEL_ROWS as isize, viewport);
            }
            Press::Top => self.scroll_to(0, self.viewport_height()),
            Press::Bottom => {
                self.scroll = None;
                self.pending_new = 0;
            }
            Press::CopyLast => {
                let answer = self.last_answer();
                if !answer.is_empty() {
                    let encoded = osc52(&answer);
                    self.status_records.push(encoded);
                    self.note = "last answer copied".to_string();
                } else {
                    self.note = "no answer yet".to_string();
                }
            }
            Press::DumpTranscript => {
                if self.dump_transcript().is_none() {
                    self.note = "no session dir to save the transcript".to_string();
                }
            }
            Press::PasteImage => self.paste_clipboard_image(),
        }
    }

    /// Ctrl-V: read the clipboard's image off the UI thread and chip it when it
    /// lands. The key is used even when the clipboard holds text: the terminal
    /// sends an ordinary bracketed paste for text, and this reads bytes only.
    fn paste_clipboard_image(&mut self) {
        if self.session_dir.is_none() {
            self.note = "the session has not started yet".to_string();
            return;
        }
        if self.editor.chips().len() >= attachments::MAX_PER_PROMPT {
            self.note = format!("at most {} images per prompt", attachments::MAX_PER_PROMPT);
            return;
        }
        self.note = "reading the clipboard…".to_string();
        let to_tui = self.to_tui.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(attachments::clipboard_image)
                .await
                .unwrap_or_else(|_| Err(attachments::no_clipboard_image().to_string()));
            let _ = to_tui.send(View::Live(Live::Clipboard(result)));
        });
    }

    /// A clipboard image read has landed: save it into the session and put the
    /// chip at the cursor, the same element a dragged path makes.
    pub(super) fn clipboard_landed(&mut self, result: Result<Vec<u8>, String>) {
        self.note.clear();
        match result {
            Err(message) => self.note = crate::util::one_line_visible(&message, 60),
            Ok(bytes) => {
                if let Some(saved) = self.save_clipboard(&bytes) {
                    self.editor
                        .insert_chip(Chip::new(saved.seq, &saved.rel, &saved.pointer));
                    self.refresh_completion();
                }
            }
        }
    }

    /// Re-rank the popup for the line as it is now, or close it: it follows
    /// the word under the cursor, so every edit is a re-query.
    pub(super) fn refresh_completion(&mut self) {
        let previous = self.chosen_completion_label();
        self.refresh_completion_preserving(previous);
    }

    pub(super) fn chosen_completion_label(&self) -> Option<String> {
        self.completion
            .as_ref()
            .and_then(Completion::chosen)
            .and_then(|index| self.catalogue.entries().get(index))
            .map(|entry| entry.label.clone())
    }

    pub(super) fn refresh_completion_preserving(&mut self, previous: Option<String>) {
        // An Esc holds while the line is untouched: the reader dismissed this
        // word, and neither a scroll nor a history walk is a new query.
        let text = self.editor.text();
        if self
            .completion_off
            .as_deref()
            .is_some_and(|off| off == text)
        {
            self.completion = None;
            return;
        }
        self.completion_off = None;
        let next = {
            let (buffer, cursor) = self.editor.completion_point();
            crate::tui::complete::context(&buffer, cursor)
                .map(|context| Completion::new(&self.catalogue, context))
        };
        let prior = self.completion.as_ref();
        self.completion = next.and_then(|mut completion| {
            // Nothing matches: no popup. An empty box would still eat Tab,
            // Up and Esc, and say nothing.
            if completion.rows.is_empty() {
                return None;
            }
            let same_query = prior.is_some_and(|prior| prior.context == completion.context);
            if (completion.context.argument != super::super::complete::Argument::Model
                || same_query)
                && let Some(label) = previous
                && let Some(at) = completion.rows.iter().position(|index| {
                    self.catalogue
                        .entries()
                        .get(*index)
                        .is_some_and(|entry| entry.label == label)
                })
            {
                completion.selected = at;
                completion.browsed = same_query && prior.is_some_and(|prior| prior.browsed);
            }
            Some(completion)
        });
    }

    /// Tab: type the highlighted row over the word being completed. The
    /// catalogue row carries what to insert, so the accepted line always parses
    /// (a command) or names a real skill (`/skill <name>`).
    pub(super) fn accept_completion(&mut self) {
        let Some(completion) = self.completion.as_ref() else {
            return;
        };
        let Some(entry) = completion
            .chosen()
            .and_then(|index| self.catalogue.entries().get(index))
        else {
            return;
        };
        let text = entry.accept(completion.context.argument);
        let start = completion.context.start;
        self.editor.replace_before_cursor(start, &text);
        self.completion = None;
        self.refresh_completion();
    }

    /// Take the image path that was just typed at the cursor and turn it into
    /// a chip: the file is saved into the session, the path text removed.
    pub(super) fn adopt_typed_image(&mut self) {
        if self.session_dir.is_none() {
            return;
        }
        let Some(line) = self.editor.lines().get(self.editor.cursor().0) else {
            return;
        };
        let col = self.editor.cursor().1;
        let typed: String = line.chars().take(col).collect();
        let Some(candidate) = attachments::path_tail(typed.trim_end()) else {
            return;
        };
        let Some(paste) = attachments::pasted_image(&candidate) else {
            return;
        };
        if self.absorbed.contains(&candidate) {
            return;
        }
        let Some(saved) = self.save_image(&paste.path) else {
            return;
        };
        if self.editor.take_word_before_cursor().is_none() {
            return;
        }
        self.absorbed.insert(candidate);
        let chip = Chip::new(saved.seq, &saved.rel, &saved.pointer);
        self.press(Press::Edit(Key::Chip(chip)));
    }

    pub fn paste(&mut self, text: &str) {
        if self.find.is_some() {
            self.press_find(Press::Edit(Key::Paste(text.to_string())));
            return;
        }
        if self.help_top.is_some() || self.show_tail || self.delivery.is_some() {
            return;
        }
        if let Some(paste) = attachments::pasted_image(text)
            && let Some(saved) = self.save_image(&paste.path)
        {
            self.press(Press::Edit(Key::Chip(Chip::new(
                saved.seq,
                &saved.rel,
                &saved.pointer,
            ))));
            return;
        }
        self.press(Press::Edit(Key::Paste(text.to_string())));
    }

    pub(super) fn save_image(&mut self, path: &std::path::Path) -> Option<attachments::Saved> {
        let dir = self.session_dir.clone()?;
        let seq = self.next_image_seq()?;
        match attachments::save(&dir, seq, path, &mut self.seen_images) {
            Ok(saved) => Some(saved),
            Err(message) => {
                self.note = crate::util::one_line_visible(&message, 60);
                None
            }
        }
    }

    /// The clipboard's image bytes, saved the same way a path is.
    pub(super) fn save_clipboard(&mut self, bytes: &[u8]) -> Option<attachments::Saved> {
        let dir = self.session_dir.clone()?;
        let seq = self.next_image_seq()?;
        match attachments::save_clipboard(&dir, seq, bytes, &mut self.seen_images) {
            Ok(saved) => Some(saved),
            Err(message) => {
                self.note = crate::util::one_line_visible(&message, 60);
                None
            }
        }
    }

    /// The chip number for the next image, or `None` (with the state row
    /// saying why) when the prompt already holds the limit.
    fn next_image_seq(&mut self) -> Option<u32> {
        if self.editor.chips().len() >= attachments::MAX_PER_PROMPT {
            self.note = format!("at most {} images per prompt", attachments::MAX_PER_PROMPT);
            return None;
        }
        Some((self.editor.chips().len() as u32 + 1).max(1))
    }

    pub(super) fn discard_chip(&mut self, chip: &Chip) {
        if self
            .editor
            .chips()
            .iter()
            .any(|other| other.rel == chip.rel)
        {
            return;
        }
        if let Some(dir) = &self.session_dir {
            let path = dir.join(&chip.rel);
            let _ = std::fs::remove_file(path);
            self.seen_images.retain(|_, rel| rel != &chip.rel);
            let stem = chip
                .rel
                .rsplit('/')
                .next()
                .and_then(|name| name.split_once('-'))
                .map(|(_, rest)| rest.to_string())
                .unwrap_or_default();
            self.absorbed.retain(|text| {
                !text.contains(&chip.rel) && (stem.is_empty() || !text.contains(&stem))
            });
        }
    }

    pub fn submit(&mut self, line: &str) {
        let text = self.submitted_text(line);
        match commands::parse(&text) {
            Ok(Parsed::Action(action)) => {
                // A skill the session discovered is known here by name only:
                // the catalogue holds the path the list showed. The verb has
                // no discovery of its own, so without it a name that discovery
                // did find would come back as a usage error and the keystroke
                // would be lost.
                let action = match action {
                    Action::Skill { name, path } if path.is_empty() => Action::Skill {
                        path: self
                            .catalogue
                            .skill(&name)
                            .map(|entry| entry.path.clone())
                            .unwrap_or_default(),
                        name,
                    },
                    other => other,
                };
                self.separate();
                match &action {
                    // The echo remembers the raw text: `EventBody::User` carries
                    // that, and a rendered row would never match it.
                    Action::Submit(text) => self.push_user(text),
                    Action::SayNow(text) => self.push_user_now(text),
                    Action::Later(text) => self.push_user_queued(text),
                    Action::New => {
                        // The old id is the only thing worth keeping: the new
                        // session is a new process with no memory of this one.
                        if let Some(id) = &self.session_id {
                            self.push_text(&format!(
                                "» new session (this one: kelir tui --resume {id})"
                            ));
                        } else {
                            self.push_text(&action.line());
                        }
                    }
                    _ => self.push_text(&action.line()),
                }
                self.dispatch(&action);
            }
            Ok(Parsed::Note(note)) => self.push_text(&note),
            Ok(Parsed::View(view)) => match view {
                commands::View::Expand(ordinal) => self.expand(ordinal),
                commands::View::Help => self.help_top = Some(0),
            },
            Err(message) => {
                if !message.is_empty() {
                    self.push_text(&format!("kelir: {message}"));
                }
            }
        }
    }

    pub(super) fn submitted_text(&mut self, line: &str) -> String {
        let chips = self.editor.take_chips();
        let mut text = line.to_string();
        for chip in &chips {
            text = text.replace(&chip.label, &chip.pointer);
        }
        self.absorb_image_paths(&text)
    }

    pub fn absorb_image_paths(&mut self, text: &str) -> String {
        if self.session_dir.is_none() {
            return text.to_string();
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text.to_string();
        while let Some((start, matched)) = next_path(&rest) {
            out.push_str(&rest[..start]);
            let reusable = self.absorbed.contains(&matched);
            match attachments::pasted_image(&matched) {
                Some(paste) if !reusable => match self.save_image(&paste.path) {
                    Some(saved) => {
                        self.absorbed.insert(matched.clone());
                        out.push_str(&saved.pointer);
                    }
                    None => out.push_str(&matched),
                },
                _ => out.push_str(&matched),
            }
            rest = rest[start + matched.len()..].to_string();
        }
        out.push_str(&rest);
        out
    }

    pub fn dispatch(&mut self, action: &Action) {
        let request =
            Request::new(action.verb(), action.args(), "tui").with_token(Some(self.token.clone()));
        let (reply, answer) = oneshot::channel();
        if self
            .verbs
            .send(Incoming {
                request,
                reply,
                action: None,
            })
            .is_err()
        {
            self.quit = true;
            return;
        }
        // `/new` is the `end` verb plus one more thing: when the UI leaves, the
        // process starts a fresh session instead of returning to the shell. The
        // flag is set here so the reply and the shutdown race cannot lose it.
        if matches!(action, Action::New) {
            self.restart = true;
            self.quit = true;
            return;
        }
        let to_tui = self.to_tui.clone();
        tokio::spawn(async move {
            if let Ok(response) = answer.await {
                let _ = to_tui.send(View::Live(Live::Reply(response)));
            }
        });
    }

    pub(super) fn ctrl_c(&mut self) {
        let now = Instant::now();
        let twice = self
            .last_ctrl_c
            .map(|last| now.duration_since(last) <= view::DOUBLE_CTRL_C)
            .unwrap_or(false);
        if twice {
            self.last_ctrl_c = None;
            self.push_text("» quit (second Ctrl-C)");
            self.dispatch(&Action::Quit);
        } else {
            self.last_ctrl_c = Some(now);
            self.push_text("» stop (Ctrl-C again within a second to quit)");
            self.dispatch(&Action::Stop(None));
        }
    }

    pub fn toggle_tail(&mut self) {
        self.show_tail = !self.show_tail;
        if self.show_tail {
            self.select_output(self.calls.keys().max().copied());
        }
    }

    pub fn last_call(&self) -> Option<&CallLine> {
        self.calls.values().max_by_key(|call| call.ordinal)
    }

    pub(super) fn read_output(&self, call: &CallLine) -> String {
        if call.out_path.is_empty() {
            return String::new();
        }
        crate::core::ui::read_tail(std::path::Path::new(&call.out_path), view::TAIL_BYTES)
            .unwrap_or_default()
    }

    pub fn expand(&mut self, which: Option<u64>) {
        let ordinal = match which {
            Some(ordinal) => ordinal,
            None => match self.calls.keys().max() {
                Some(ordinal) => *ordinal,
                None => {
                    self.push_text("kelir: no tool call to expand yet");
                    return;
                }
            },
        };
        let Some(call) = self.calls.get(&ordinal).cloned() else {
            self.push_text(&format!("kelir: no call #{ordinal}"));
            return;
        };
        let text = self.read_output(&call);
        let lines = call.expanded(self.theme, self.width, &text, tools_view::EXPAND_ROWS);
        self.push_lines(lines);
        self.push_text("  (a committed line cannot unfold: /expand appends the output instead)");
    }

    /// Advance the spinner while a working state lasts.
    pub fn tick(&mut self, now: Instant) -> bool {
        if !self.activity.kind.working() {
            return false;
        }
        self.frame = self.frame.wrapping_add(1);
        if self.activity.kind == Kind::RateLimited
            && let Some(deadline) = self.retry_deadline
        {
            self.activity
                .tick_retry(deadline.saturating_duration_since(now));
        }
        true
    }
}

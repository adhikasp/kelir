//! Standard output as a queue: the session never waits for whoever reads its NDJSON.
//!
//! A pipe holds 64 KiB, and only one page once the user has many pipes open. A session that
//! writes to it directly stops at the first full pipe, and with it every verb: `ctl stop` and
//! `ctl status` go unanswered because a reader somewhere paused. One thread writes instead.

use std::io::Write as _;
use std::sync::mpsc::{Receiver, Sender, channel};

/// The writing end. [`Lines::finish`] hands over what is still queued before the process leaves.
pub struct Lines {
    queue: Sender<String>,
    writer: std::thread::JoinHandle<()>,
}

impl Lines {
    pub fn stdout() -> std::io::Result<Lines> {
        let (queue, lines) = channel();
        let writer = std::thread::Builder::new()
            .name("kelir-stdout".into())
            .stack_size(64 * 1024)
            .spawn(move || write_all(&lines))?;
        Ok(Lines { queue, writer })
    }

    /// Queue one line. A reader that has gone away is not an error: the log is the record.
    pub fn send(&self, line: String) {
        let _ = self.queue.send(line);
    }

    /// Wait until every queued line is written, or the reader has closed its end.
    pub fn finish(self) {
        drop(self.queue);
        let _ = self.writer.join();
    }
}

fn write_all(lines: &Receiver<String>) {
    let mut open = true;
    for mut line in lines {
        line.push('\n');
        // Whole lines go out one by one: a reader acts on an event as soon as it happens.
        let mut stdout = std::io::stdout().lock();
        open = open && stdout.write_all(line.as_bytes()).is_ok() && stdout.flush().is_ok();
    }
}

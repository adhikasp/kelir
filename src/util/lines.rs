//! Standard output as a queue: the session never waits for whoever reads its NDJSON.
//!
//! A pipe holds 64 KiB, and only one page once the user has many pipes open. A session that
//! writes to it directly stops at the first full pipe, and with it every verb: `ctl stop` and
//! `ctl status` go unanswered because a reader somewhere paused. One thread writes instead.

use std::future::Future;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use tokio::sync::oneshot;

/// How long a session that was told to end waits for a reader that takes nothing.
pub const PATIENCE: Duration = Duration::from_secs(3);

/// The writing end. [`Lines::finish`] hands over what is still queued before the process leaves.
pub struct Lines {
    queue: Sender<String>,
    written: Arc<AtomicU64>,
    done: oneshot::Receiver<()>,
}

impl Lines {
    pub fn stdout() -> std::io::Result<Lines> {
        Lines::to(std::io::stdout())
    }

    fn to(out: impl Write + Send + 'static) -> std::io::Result<Lines> {
        let (queue, lines) = channel();
        let (finished, done) = oneshot::channel();
        let written = Arc::new(AtomicU64::new(0));
        let count = written.clone();
        std::thread::Builder::new()
            .name("kelir-stdout".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                write_all(&lines, out, &count);
                let _ = finished.send(());
            })?;
        Ok(Lines {
            queue,
            written,
            done,
        })
    }

    /// Queue one line. A reader that has gone away is not an error: the log is the record.
    pub fn send(&self, line: String) {
        let _ = self.queue.send(line);
    }

    /// Wait until every queued line is written, or the reader has closed its end.
    ///
    /// A run that finished by itself waits as long as its reader needs (`kelir run --json | less`).
    /// One that was `told_to_end`, or is once `interrupted` resolves, leaves when the reader has
    /// taken nothing for `patience`: a reader that never comes back must not keep a process alive.
    /// Returns whether everything was handed over.
    pub async fn finish(
        self,
        told_to_end: bool,
        patience: Duration,
        interrupted: impl Future<Output = ()>,
    ) -> bool {
        let Lines {
            queue,
            written,
            mut done,
        } = self;
        drop(queue);
        if !told_to_end {
            tokio::select! {
                biased;
                _ = &mut done => return true,
                _ = interrupted => {}
            }
        }
        loop {
            let before = written.load(Ordering::Relaxed);
            if tokio::time::timeout(patience, &mut done).await.is_ok() {
                return true;
            }
            if written.load(Ordering::Relaxed) == before {
                return false;
            }
        }
    }
}

fn write_all(lines: &Receiver<String>, mut out: impl Write, written: &AtomicU64) {
    let mut open = true;
    for mut line in lines {
        line.push('\n');
        // Whole lines go out one by one: a reader acts on an event as soon as it happens.
        open = open && out.write_all(line.as_bytes()).is_ok() && out.flush().is_ok();
        written.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use std::future::{pending, ready};
    use std::sync::mpsc::{SyncSender, sync_channel};

    use super::*;

    const SHORT: Duration = Duration::from_millis(100);

    /// A pipe with room for `n` lines whose reader the test plays.
    struct Pipe(SyncSender<Vec<u8>>);

    impl Write for Pipe {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            match self.0.send(bytes.to_vec()) {
                Ok(()) => Ok(bytes.len()),
                Err(_) => Err(std::io::ErrorKind::BrokenPipe.into()),
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn ten_lines(room: usize) -> (Lines, Receiver<Vec<u8>>) {
        let (pipe, reader) = sync_channel(room);
        let lines = Lines::to(Pipe(pipe)).unwrap();
        for n in 0..10 {
            lines.send(n.to_string());
        }
        (lines, reader)
    }

    #[tokio::test]
    async fn a_reader_that_never_reads_does_not_hold_an_ended_session() {
        let (lines, _reader) = ten_lines(2);
        assert!(!lines.finish(true, SHORT, pending()).await);
    }

    #[tokio::test]
    async fn a_finished_run_waits_for_its_reader_until_a_signal_comes() {
        let (lines, _reader) = ten_lines(2);
        let mut waiting = Box::pin(lines.finish(false, SHORT, pending()));
        assert!(
            tokio::time::timeout(4 * SHORT, &mut waiting).await.is_err(),
            "a run nobody told to end must not drop lines"
        );

        let (lines, _reader) = ten_lines(2);
        assert!(!lines.finish(false, SHORT, ready(())).await);
    }

    #[tokio::test]
    async fn a_slow_reader_still_gets_every_line() {
        let (lines, reader) = ten_lines(0);
        let slow = std::thread::spawn(move || {
            let mut got = Vec::new();
            while let Ok(line) = reader.recv() {
                got.extend(line);
                std::thread::sleep(SHORT / 5);
            }
            got
        });
        // Much longer than one line takes, also on a machine that is busy.
        assert!(lines.finish(true, SHORT * 50, pending()).await);
        assert_eq!(slow.join().unwrap(), b"0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n");
    }

    #[tokio::test]
    async fn a_reader_that_left_ends_the_wait() {
        let (lines, reader) = ten_lines(2);
        drop(reader);
        assert!(lines.finish(false, SHORT, pending()).await);
    }
}

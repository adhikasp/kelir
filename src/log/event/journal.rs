//! When a log's bytes reach the disk: at once, or a moment later on a thread of its own.
//!
//! A write already survives the death of the process: the kernel has it. The fsync is for a power
//! cut, and it costs about 3 ms on an SSD, which is longer than everything else a step does. So
//! only the points where something outside the log depends on it wait for one ([`Journal::sync`]:
//! before a tool starts, before a turn is announced as ended, before a verb is acknowledged); the
//! other batches are synced in the background ([`Journal::sync_soon`]).
use std::fs::File;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How long a background sync waits for more: a batch that is followed at once by a [`Journal::sync`]
/// is then covered by that one, and the disk is asked once instead of twice. Two fsyncs of one file
/// run one after the other, so a background one that starts just before a barrier doubles its wait.
const GATHER: Duration = Duration::from_millis(20);

pub(super) struct Journal(Arc<Shared>);

struct Shared {
    file: File,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Writes so far, and how many of them a finished fsync covers.
    written: u64,
    synced: u64,
    /// A background thread is running: it will see every write made until it says it stopped.
    running: bool,
    /// What a background fsync failed with, until a [`Journal::sync`] reports it.
    failed: Option<io::Error>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// fsync everything written until now, unless an earlier one covers it already.
    fn flush(&self) -> io::Result<()> {
        let target = {
            let state = self.state();
            if state.synced >= state.written {
                return Ok(());
            }
            state.written
        };
        self.file.sync_all()?;
        let mut state = self.state();
        state.synced = state.synced.max(target);
        Ok(())
    }

    fn run(&self) {
        loop {
            std::thread::sleep(GATHER);
            let result = self.flush();
            let mut state = self.state();
            if result.is_err() || state.synced >= state.written {
                state.failed = result.err();
                state.running = false;
                return;
            }
        }
    }
}

impl Journal {
    /// The journal of `file`. What the file held before counts as not synced.
    pub(super) fn new(file: File) -> Self {
        Self(Arc::new(Shared {
            file,
            state: Mutex::new(State {
                written: 1,
                ..State::default()
            }),
        }))
    }

    /// Append `line`, handing it to the kernel.
    pub(super) fn write(&self, line: &[u8]) -> io::Result<()> {
        let result = io::Write::write_all(&mut &self.0.file, line);
        self.0.state().written += 1;
        result
    }

    /// Return once everything written is on the disk. Also reports a background sync that failed.
    pub(super) fn sync(&self) -> io::Result<()> {
        let failed = self.0.state().failed.take();
        self.0.flush()?;
        failed.map_or(Ok(()), Err)
    }

    /// Have everything written on the disk a few milliseconds from now, without waiting for it.
    pub(super) fn sync_soon(&self) {
        {
            let mut state = self.0.state();
            if state.running || state.synced >= state.written {
                return;
            }
            state.running = true;
        }
        let shared = Arc::clone(&self.0);
        let spawned = std::thread::Builder::new()
            .name("kelir-fsync".into())
            .stack_size(64 * 1024)
            .spawn(move || shared.run());
        if spawned.is_err() {
            // No thread to be had: do it here, as slow as it is.
            let failed = self.0.flush().err();
            let mut state = self.0.state();
            state.failed = failed;
            state.running = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn journal() -> (tempfile::TempDir, Journal) {
        let dir = tempfile::tempdir().unwrap();
        let file = File::create(dir.path().join("log")).unwrap();
        (dir, Journal::new(file))
    }

    fn pending(journal: &Journal) -> bool {
        let state = journal.0.state();
        state.running || state.synced < state.written
    }

    #[test]
    fn a_background_sync_covers_every_write_made_while_it_runs() {
        let (_dir, journal) = journal();
        for _ in 0..50 {
            journal.write(b"line\n").unwrap();
            journal.sync_soon();
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while pending(&journal) {
            assert!(std::time::Instant::now() < deadline, "never synced");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_sync_leaves_nothing_for_the_background_and_costs_nothing_twice() {
        let (_dir, journal) = journal();
        journal.write(b"line\n").unwrap();
        journal.sync().unwrap();
        journal.sync_soon();
        assert!(!pending(&journal));
    }

    #[test]
    fn a_failed_background_sync_is_reported_by_the_next_one_that_waits() {
        let (_dir, journal) = journal();
        journal.0.state().failed = Some(io::Error::other("disk gone"));
        assert_eq!(journal.sync().unwrap_err().to_string(), "disk gone");
        journal.sync().unwrap();
    }
}

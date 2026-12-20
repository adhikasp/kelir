//! A terminal that goes away under a running TUI: the session ends instead of spinning.
//!
//! When kelir is not the terminal's session leader (a pane started it with its stdio on the pty
//! but no controlling terminal, or the leader was a wrapper), closing the pty's master sends no
//! `SIGHUP`. The tty then reads end-of-file for ever, crossterm's reader loops on it, and the old
//! TUI held a core at 100% with the session still up. These tests open the pty themselves so that
//! no `SIGHUP` can end the process and the hang-up is the only thing that does.
#![cfg(unix)]
#![allow(clippy::pedantic, clippy::nursery)]

use std::os::fd::{FromRawFd as _, OwnedFd};
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::support::{Mock, scrub_std};

/// Kills the kelir under test if an assertion fails first, so a regression costs one failed test
/// and not a process left spinning on the box.
struct KillOnDrop(Option<std::process::Child>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn openpty() -> (OwnedFd, OwnedFd) {
    let (mut master, mut slave) = (-1, -1);
    let mut size = libc::winsize {
        ws_row: 30,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: two out-pointers to ints, no name buffer, no termios, one valid winsize.
    let rc = unsafe {
        libc::openpty(
            &raw mut master,
            &raw mut slave,
            std::ptr::null_mut(),
            // `*mut` on macOS, `*const` on Linux: a null `*mut` coerces to either.
            std::ptr::null_mut(),
            &raw mut size,
        )
    };
    assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
    // `openpty` does not set close-on-exec: a child that inherits the master keeps the pty alive,
    // and the hang-up this test is about never happens.
    for fd in [master, slave] {
        // SAFETY: setting a descriptor flag on a descriptor this function owns.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // SAFETY: `openpty` returned two fresh descriptors that nothing else owns.
    unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) }
}

/// Read the master until `needle` shows (the TUI has taken the terminal) or the limit passes.
fn read_until(master: &OwnedFd, needle: &[u8], limit: Duration) -> bool {
    use std::os::fd::AsRawFd as _;
    let deadline = Instant::now() + limit;
    let mut seen = Vec::new();
    let mut chunk = [0u8; 4096];
    while Instant::now() < deadline {
        let mut fd = libc::pollfd {
            fd: master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd, 50 ms.
        if unsafe { libc::poll(&raw mut fd, 1, 50) } <= 0 {
            continue;
        }
        // SAFETY: reading into a stack buffer of its own length.
        let n = unsafe { libc::read(master.as_raw_fd(), chunk.as_mut_ptr().cast(), chunk.len()) };
        if n <= 0 {
            return false;
        }
        seen.extend_from_slice(&chunk[..n as usize]);
        if seen.windows(needle.len()).any(|window| window == needle) {
            return true;
        }
    }
    false
}

/// CPU seconds the process has used, from `/proc` (Linux only; `None` elsewhere or once it is gone).
fn cpu_seconds(pid: u32) -> Option<f64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let ticks: f64 = fields.get(11)?.parse::<f64>().ok()? + fields.get(12)?.parse::<f64>().ok()?;
    // SAFETY: a plain sysconf query.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    Some(ticks / hz)
}

/// Start `kelir tui` on a pty it does not control, close the master once the TUI owns the screen,
/// and say how the process ended and how much CPU it burned while doing so.
async fn hang_up_under(
    stderr_on_tty: bool,
) -> (
    Option<std::process::ExitStatus>,
    Option<f64>,
    std::path::PathBuf,
) {
    let mock = Mock::start(Vec::new()).await;
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "provider = \"openrouter\"\nmodel = \"test/model\"\n",
    )
    .unwrap();
    let state = temp.path().join("state");
    let base_url = mock.base_url();
    // The waits below block, and the mock answers on this runtime: they run on their own thread.
    let (status, burned) = tokio::task::spawn_blocking(move || {
        drive(
            &cwd,
            &config,
            &state_for(&temp),
            &base_url,
            stderr_on_tty,
            temp,
        )
    })
    .await
    .unwrap();
    (status, burned, state)
}

fn state_for(temp: &tempfile::TempDir) -> std::path::PathBuf {
    temp.path().join("state")
}

fn drive(
    cwd: &std::path::Path,
    config: &std::path::Path,
    state: &std::path::Path,
    base_url: &str,
    stderr_on_tty: bool,
    temp: tempfile::TempDir,
) -> (Option<std::process::ExitStatus>, Option<f64>) {
    let (master, slave) = openpty();

    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_kelir"));
    scrub_std(&mut command);
    command
        .arg("tui")
        .current_dir(cwd)
        .env("KELIR_CONFIG", config)
        .env("KELIR_CONFIG_DIR", state.join("no-config"))
        .env("KELIR_STATE_DIR", state)
        .env("KELIR_HOME", state.join("home"))
        .env("KELIR_BASE_URL", base_url)
        .env("OPENROUTER_API_KEY", "test-openrouter-key")
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()));
    if stderr_on_tty {
        command.stderr(Stdio::from(slave.try_clone().unwrap()));
    } else {
        command.stderr(Stdio::null());
    }
    // A new session that never claims the pty as its controlling terminal (no `TIOCSCTTY`), so
    // closing the master sends it no `SIGHUP`.
    // SAFETY: `setsid` is async-signal-safe and touches nothing in the parent.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, || {
            libc::setsid();
            Ok(())
        });
    }
    let child = command.spawn().expect("spawn kelir tui");
    drop(slave);
    let pid = child.id();
    let mut guard = KillOnDrop(Some(child));

    // Bracketed paste on is the last thing the TUI does when it takes the terminal.
    assert!(
        read_until(&master, b"\x1b[?2004h", crate::support::CEILING),
        "the TUI never took the terminal"
    );
    // The input thread opens crossterm's reader at its first poll; a hang-up before that makes the
    // reader fail to open, which ends the TUI on any build. The case that spun is a reader already
    // running, so give it time to start.
    std::thread::sleep(Duration::from_secs(1));
    let before = cpu_seconds(pid);
    drop(master);

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut status = None;
    while Instant::now() < deadline {
        if let Some(done) = guard.0.as_mut().unwrap().try_wait().unwrap() {
            status = Some(done);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let burned = match (before, cpu_seconds(pid)) {
        (Some(before), Some(after)) => Some(after - before),
        _ => None,
    };
    if status.is_some() {
        guard.0 = None;
    }
    drop(guard);
    // The caller reads the log after this returns: keep the directory.
    let _ = temp.keep();
    (status, burned)
}

fn last_event_type(state: &std::path::Path) -> Option<String> {
    let sessions = state.join("sessions");
    let entry = std::fs::read_dir(sessions).ok()?.flatten().next()?;
    let log = std::fs::read_to_string(entry.path().join("events.jsonl")).ok()?;
    let last = log.lines().rfind(|line| !line.trim().is_empty())?;
    let value: serde_json::Value = serde_json::from_str(last).ok()?;
    value["type"].as_str().map(str::to_owned)
}

#[tokio::test]
async fn a_hung_up_terminal_ends_the_session_instead_of_spinning() {
    let (status, burned, state) = hang_up_under(false).await;
    let status = status.unwrap_or_else(|| {
        panic!("kelir was still running 10 s after its terminal hung up (CPU burned: {burned:?} s)")
    });
    assert!(status.success(), "kelir exited with {status:?}");
    assert_eq!(
        last_event_type(&state).as_deref(),
        Some("session_ended"),
        "the log does not end the session"
    );
}

/// The same with stderr on the hung-up tty too, as a pane leaves it: ratatui's own teardown
/// `eprintln!`s a failed cursor restore there, which panicked and aborted the process.
#[tokio::test]
async fn a_hung_up_terminal_with_stderr_on_it_still_exits_cleanly() {
    let (status, burned, state) = hang_up_under(true).await;
    let status = status.unwrap_or_else(|| {
        panic!("kelir was still running 10 s after its terminal hung up (CPU burned: {burned:?} s)")
    });
    assert!(status.success(), "kelir exited with {status:?}");
    assert_eq!(last_event_type(&state).as_deref(), Some("session_ended"));
}

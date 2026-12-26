//! Leaves nothing of a finished run behind, even what left its process group, and cleans up when this
//! process is killed in the middle of one. Unix only: a Windows job object already holds the whole tree.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The env var that marks every process of one swept run.
pub const RUN_ENV: &str = "KELIR_GATE_RUN";

/// A token no other run shares: this process, a counter and the clock.
pub fn token() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{n}-{nanos:x}", std::process::id())
}

/// How long the guard process watches a run that has no timeout of its own.
pub const GUARD: Duration = Duration::from_secs(3600);

/// How much longer than the run's own timeout the guard process stays.
pub const GRACE: Duration = Duration::from_secs(15);

/// Kill the gate's descendants (by parent links), every process in its process group and every
/// process that carries the run's token in its environment, until none is left.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn kill_run(root: u32, token: &str) {
    let me = std::process::id();
    let needle = format!("{RUN_ENV}={token}");
    let mut quiet = 0;
    for _ in 0..20 {
        #[cfg(target_os = "macos")]
        let table = crate::sys::proc::mac::process_table();
        #[cfg(not(target_os = "macos"))]
        let table = process_table();
        let mut victims: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
        let mut frontier = vec![root];
        while let Some(parent) = frontier.pop() {
            for (pid, ppid, _) in &table {
                if *ppid == parent && *pid != me && victims.insert(*pid) {
                    frontier.push(*pid);
                }
            }
        }
        // A child forked just as the group was signalled can outlive `killpg` and be
        // reparented away from the gate before the next sweep. It still carries the gate's
        // process group, so kill by group id too, on every pass.
        for (pid, _, pgid) in &table {
            if *pgid == root && *pid != me && *pid != root {
                victims.insert(*pid);
            }
        }
        for pid in marked_pids(&table, &needle) {
            if pid != me {
                victims.insert(pid);
            }
        }
        // Both Linux `/proc` and macOS libproc/sysctl are live kernel views; a
        // descendant that lost its parent link is still found by its process
        // group or run token in the very same snapshot.
        if victims.is_empty() {
            quiet += 1;
            if quiet >= 1 {
                return;
            }
        } else {
            quiet = 0;
            for pid in victims {
                // Safe: SIGKILL to a pid read from /proc or ps a moment ago.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            }
            // A process that was mid-fork during the sweep may only appear in the next one.
            // Pause only after a kill, so a clean gate pays nothing.
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn kill_run(_root: u32, _token: &str) {}

/// `(pid, ppid, pgid)` of every process, read from `/proc` on Linux.
#[cfg(target_os = "linux")]
fn process_table() -> Vec<(u32, u32, u32)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            // `pid (comm) S ppid pgrp …`: comm may hold spaces and parentheses.
            let rest = &stat[stat.rfind(')')? + 1..];
            let mut fields = rest.split_whitespace();
            let ppid: u32 = fields.nth(1)?.parse().ok()?;
            let pgid: u32 = fields.next()?.parse().ok()?;
            Some((pid, ppid, pgid))
        })
        .collect()
}

/// The `kern.procargs2` bytes for one pid (argc, exec path, argv, env).
#[cfg(target_os = "macos")]
fn proc_args(pid: u32) -> Option<Vec<u8>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    let mut size = 0usize;
    // Safe: a size query with no old buffer.
    let queried = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if queried != 0 || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size];
    // Safe: buf is size bytes and the kernel writes at most size.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    buf.truncate(size);
    Some(buf)
}

/// Pure parser for `kern.procargs2`: a native int argc, the exec path,
/// zero padding, `argc` argv strings, then the NUL-separated environment.
/// Only a whole environment entry counts.
#[cfg(target_os = "macos")]
pub(crate) fn procargs_has_env(buf: &[u8], needle: &str) -> bool {
    let Some(head) = buf.get(..4) else {
        return false;
    };
    let argc = i32::from_ne_bytes([head[0], head[1], head[2], head[3]]);
    if argc < 0 {
        return false;
    }
    let mut offset = 4;
    let Some(end) = buf[offset..].iter().position(|&b| b == 0) else {
        return false;
    };
    offset += end + 1;
    while offset < buf.len() && buf[offset] == 0 {
        offset += 1;
    }
    for _ in 0..argc {
        let Some(end) = buf[offset..].iter().position(|&b| b == 0) else {
            return false;
        };
        offset += end + 1;
    }
    buf[offset..]
        .split(|&b| b == 0)
        .any(|entry| entry == needle.as_bytes())
}

#[cfg(target_os = "macos")]
fn marked_pids(table: &[(u32, u32, u32)], needle: &str) -> std::collections::BTreeSet<u32> {
    table
        .iter()
        .filter_map(|(pid, _, _)| {
            proc_args(*pid)
                .is_some_and(|buf| procargs_has_env(&buf, needle))
                .then_some(*pid)
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn marked_pids(table: &[(u32, u32, u32)], needle: &str) -> std::collections::BTreeSet<u32> {
    table
        .iter()
        .filter_map(|(pid, _, _)| {
            std::fs::read(format!("/proc/{pid}/environ"))
                .map(|bytes| bytes.split(|b| *b == 0).any(|e| e == needle.as_bytes()))
                .unwrap_or(false)
                .then_some(*pid)
        })
        .collect()
}

/// Owns the cleanup of one run: a guard process that outlives a killed
/// session, and the final sweep. Dropping it sweeps too (a cancelled run).
#[cfg(unix)]
pub struct Sweeper {
    pid: u32,
    token: String,
    guard: Option<std::process::Child>,
    done: bool,
}

#[cfg(unix)]
impl Sweeper {
    /// `pid` is the gate shell (also its process group).
    pub fn start(pid: u32, token: &str, ttl: Duration) -> Self {
        let guard = crate::sys::runner::start_guard(&[
            "gate-guard".into(),
            "--parent".into(),
            std::process::id().to_string(),
            "--group".into(),
            pid.to_string(),
            "--token".into(),
            token.to_string(),
            "--ttl".into(),
            ttl.as_secs().to_string(),
        ]);
        Self {
            pid,
            token: token.to_string(),
            guard,
            done: false,
        }
    }

    /// The sweep. `group` also signals the gate's process group (a run that
    /// was cancelled rather than finished).
    pub fn sweep(&mut self, group: bool) {
        if self.done {
            return;
        }
        self.done = true;
        if group {
            // Safe: the group this run created.
            unsafe {
                libc::killpg(self.pid as libc::pid_t, libc::SIGKILL);
            }
        }
        kill_run(self.pid, &self.token);
        if let Some(mut guard) = self.guard.take() {
            let _ = guard.kill();
            let _ = guard.wait();
        }
    }
}

#[cfg(unix)]
impl Drop for Sweeper {
    fn drop(&mut self) {
        self.sweep(true);
    }
}

/// `kelir gate-guard`: wait for the session (the parent) to disappear, then
/// kill the gate's tree. Gives up after `ttl` seconds either way.
#[cfg(unix)]
pub fn guard_main(parent: u32, group: u32, token: &str, ttl: u64) -> u8 {
    let started = std::time::Instant::now();
    while started.elapsed().as_secs() < ttl {
        std::thread::sleep(Duration::from_millis(200));
        // Safe: signal 0 only probes; getppid has no preconditions.
        let alive = unsafe { libc::kill(parent as libc::pid_t, 0) } == 0
            && unsafe { libc::getppid() } as u32 == parent;
        if !alive {
            // Safe: the gate's own group.
            unsafe {
                libc::killpg(group as libc::pid_t, libc::SIGKILL);
            }
            kill_run(group, token);
            return 0;
        }
    }
    0
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// The `kern.procargs2` parser reads the environment after `argc` argv
    /// strings and matches whole entries only: the token in argv or as a prefix
    /// of another variable must never identify a victim.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_macos_procargs_parser_matches_only_whole_env_entries() {
        fn procargs(argc: i32, argv: &[&str], env: &[&str]) -> Vec<u8> {
            let mut buf = Vec::new();
            buf.extend_from_slice(&argc.to_ne_bytes());
            buf.extend_from_slice(b"/bin/sh\0\0\0");
            for arg in argv {
                buf.extend_from_slice(arg.as_bytes());
                buf.push(0);
            }
            for entry in env {
                buf.extend_from_slice(entry.as_bytes());
                buf.push(0);
            }
            buf
        }
        let token = "KELIR_GATE_RUN=token123";
        let buf = procargs(
            2,
            &["sh", token],
            &[
                "HOME=/x",
                token,
                "KELIR_GATE_RUN=token1234",
                "PREFIX=KELIR_GATE_RUN=token123",
            ],
        );
        assert!(procargs_has_env(&buf, token));
        assert!(!procargs_has_env(&buf, "KELIR_GATE_RUN=zzz"));
        let argv_only = procargs(2, &["sh", token], &["HOME=/x"]);
        assert!(!procargs_has_env(&argv_only, token));
    }

    /// Linux and macOS: the sweep finds a process that left the group by its token.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_sweep_kills_a_setsid_process_that_carries_the_token() {
        use std::os::unix::process::CommandExt as _;
        let token = token();
        let mut child = crate::sys::runner::test_command_name("sleep")
            .arg("30")
            .env(RUN_ENV, &token)
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        // Not a descendant of the (unrelated) root, not in any group we signal.
        kill_run(1_000_000, &token);
        let status = child.wait().unwrap();
        assert!(
            !status.success(),
            "the marked process survived the sweep ({pid})"
        );
    }

    /// A process that outlived its group leader and lost its parent link is
    /// still found by its process group id, even without the run token.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_sweep_kills_an_orphan_by_its_process_group() {
        use std::io::BufRead as _;
        use std::os::unix::process::CommandExt as _;
        let mut leader = crate::sys::runner::test_command_name("sh")
            .args(["-c", "sleep 30 >/dev/null 2>&1 & echo $!"])
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let root = leader.id();
        let mut line = String::new();
        std::io::BufReader::new(leader.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        leader.wait().unwrap();
        let orphan: u32 = line.trim().parse().unwrap();
        // The leader is gone; the sleep is reparented to init/launchd but still
        // carries the leader's process group. No process has this token.
        kill_run(root, "no-process-carries-this");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while crate::sys::proc::alive(orphan) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if crate::sys::proc::alive(orphan) {
            // Safe: a test orphan we just checked is alive.
            unsafe {
                libc::kill(orphan as libc::pid_t, libc::SIGKILL);
            }
        }
        assert!(
            !crate::sys::proc::alive(orphan),
            "the orphan {orphan} survived the group sweep"
        );
    }
}

use std::sync::atomic::{AtomicU64, Ordering};

/// Windows job names handed out by this process.
#[cfg(windows)]
pub(super) static JOBS: AtomicU64 = AtomicU64::new(0);

/// Gate runs started by this process (part of each run's `KELIR_GATE_RUN` token).
static RUNS: AtomicU64 = AtomicU64::new(0);

/// At most this many gate processes are alive in one process at any moment.
pub const MAX_LIVE: usize = 8;

/// A child session (a descendant of the root) may have at most this many gate processes alive.
pub const MAX_LIVE_CHILD: usize = 2;

/// The most gate processes one root and all its live descendants can have alive.
pub const fn root_bound(max_live_children: usize) -> usize {
    MAX_LIVE + max_live_children * MAX_LIVE_CHILD
}

/// The cap that applies to this process (set once by a child session).
static CAP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(MAX_LIVE);

/// A session that is a child lowers its cap to [`MAX_LIVE_CHILD`].
pub fn limit_for_child() {
    CAP.store(MAX_LIVE_CHILD, std::sync::atomic::Ordering::SeqCst);
}

static LIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn live() -> usize {
    LIVE.load(std::sync::atomic::Ordering::SeqCst)
}

/// One of the [`MAX_LIVE`] slots; released on drop, whatever happened.
pub(crate) struct Slot;

impl Slot {
    pub(crate) fn take() -> Result<Slot, String> {
        use std::sync::atomic::Ordering::SeqCst;
        let mut now = LIVE.load(SeqCst);
        loop {
            let cap = CAP.load(SeqCst);
            if now >= cap {
                return Err(format!(
                    "{cap} gates are already running; this run was skipped"
                ));
            }
            match LIVE.compare_exchange(now, now + 1, SeqCst, SeqCst) {
                Ok(_) => return Ok(Slot),
                Err(seen) => now = seen,
            }
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The env var that marks every process of one gate run.
pub const RUN_ENV: &str = "KELIR_GATE_RUN";

/// A token no other run shares: this process, a counter and the clock.
pub(crate) fn run_token() -> String {
    let n = RUNS.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{n}-{nanos:x}", std::process::id())
}

/// Unix: after a gate run, nothing of it is left, even what left its process
/// group, and a killed session cannot orphan it.
#[cfg(unix)]
pub mod reap {
    use super::RUN_ENV;

    /// Kill the gate's descendants (by parent links), every process in its process group and every
    /// process that carries the run's token in its environment, until none is left.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn kill_run(root: u32, token: &str) {
        let me = std::process::id();
        let needle = format!("{RUN_ENV}={token}");
        let mut quiet = 0;
        for _ in 0..20 {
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
                std::thread::sleep(std::time::Duration::from_millis(10));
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

    /// macOS has no `/proc`: libproc lists every pid and `proc_pidinfo` gives
    /// its parent and process group without spawning `ps` (a gate-heavy run
    /// paid a process spawn per sweep, seconds each on a loaded runner).
    #[cfg(target_os = "macos")]
    fn process_table() -> Vec<(u32, u32, u32)> {
        // Safe: a null buffer with size 0 asks only for the pid count.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if count <= 0 {
            return Vec::new();
        }
        let capacity = count as usize + 64;
        let mut pids = vec![0 as libc::c_int; capacity];
        // Safe: pids has capacity slots and buffersize is in bytes.
        let count = unsafe {
            libc::proc_listallpids(
                pids.as_mut_ptr() as *mut libc::c_void,
                (capacity * std::mem::size_of::<libc::c_int>()) as libc::c_int,
            )
        };
        if count <= 0 {
            return Vec::new();
        }
        pids.truncate((count as usize).min(capacity));
        let me_uid = unsafe { libc::geteuid() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let mut table = Vec::with_capacity(pids.len());
        for pid in pids {
            if pid <= 0 {
                continue;
            }
            let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
            // Safe: info is a zeroed, correctly sized proc_bsdinfo.
            let got = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTBSDINFO,
                    0,
                    &mut info as *mut libc::proc_bsdinfo as *mut libc::c_void,
                    size,
                )
            };
            if got == size && (info.pbi_uid == me_uid || info.pbi_ruid == me_uid) {
                table.push((info.pbi_pid, info.pbi_ppid, info.pbi_pgid));
            }
        }
        table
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
    pub struct Reaper {
        pid: u32,
        token: String,
        guard: Option<std::process::Child>,
        done: bool,
    }

    impl Reaper {
        /// `pid` is the gate shell (also its process group).
        pub fn start(pid: u32, token: &str, ttl: std::time::Duration) -> Self {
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
        pub fn reap(&mut self, group: bool) {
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

    impl Drop for Reaper {
        fn drop(&mut self) {
            self.reap(true);
        }
    }

    /// `kelir gate-guard`: wait for the session (the parent) to disappear, then
    /// kill the gate's tree. Gives up after `ttl` seconds either way.
    pub fn guard_main(parent: u32, group: u32, token: &str, ttl: u64) -> u8 {
        let started = std::time::Instant::now();
        while started.elapsed().as_secs() < ttl {
            std::thread::sleep(std::time::Duration::from_millis(200));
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
}

/// A kelir started by a gate (`KELIR_GATE_EVENT` is in its environment) runs
/// no gates of its own: a gate never triggers gates.
pub fn started_by_a_gate(marker: Option<&str>) -> bool {
    marker.is_some_and(|value| !value.trim().is_empty())
}

#[cfg(test)]
mod tests {
    #[allow(unused_imports)]
    use super::*;
    use crate::features::gates::*;
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::time::Duration;

    fn def(event: Event, command: &str) -> GateDef {
        GateDef {
            name: name_from_command(command),
            event,
            command: command.to_string(),
            builtin: None,
            options: toml::Table::new(),
            tools: Vec::new(),
            env: BTreeMap::new(),
            origin: "test".into(),
        }
    }

    #[allow(dead_code)]
    fn runner(dir: &Path, defs: Vec<GateDef>) -> Runner {
        std::fs::create_dir_all(dir).unwrap();
        Runner::new(
            defs,
            crate::config::default_shell(),
            dir.to_path_buf(),
            "ses_test".into(),
            dir.to_path_buf(),
        )
        .with_timeout(Duration::from_secs(20))
    }
    // ------------------------------------------------ process sweep

    /// under a POSIX shell on Windows the `/C` of `cmd /C` must survive MSYS.
    #[test]
    fn a_cmd_line_is_adapted_to_a_posix_shell_on_windows_only() {
        let line = script_command(Path::new("C:/g/turn_end.cmd"));
        assert_eq!(line, "cmd /C \"C:/g/turn_end.cmd\"");
        let bash = adapt_for_shell(&line, "C:/Program Files/Git/bin/bash.exe");
        if cfg!(windows) {
            assert_eq!(bash, "cmd //C \"C:/g/turn_end.cmd\"");
            assert_eq!(
                adapt_for_shell("CMD.EXE /c x.bat", "sh"),
                "CMD.EXE //C x.bat"
            );
        } else {
            assert_eq!(bash, line);
        }
        // cmd and PowerShell take `/C` as is; other commands are never touched.
        assert_eq!(adapt_for_shell(&line, "C:/Windows/System32/cmd.exe"), line);
        assert_eq!(adapt_for_shell(&line, "pwsh"), line);
        assert_eq!(adapt_for_shell("python x.py /C", "bash"), "python x.py /C");
    }

    #[test]
    fn project_gates_are_recognised_and_dropped_when_untrusted() {
        let mut project = def(Event::TurnEnd, "echo a");
        project.origin = "project config".into();
        let mut skill = def(Event::TurnEnd, "echo b");
        skill.origin = "project skill watch".into();
        let machine = def(Event::TurnEnd, "echo c");
        assert!(is_project_gate(&project) && is_project_gate(&skill) && !is_project_gate(&machine));
        let all = vec![project, skill, machine];
        let mut notes = Vec::new();
        let kept = apply_trust(all.clone(), false, &mut notes);
        assert_eq!(kept.len(), 1);
        assert_eq!(notes.len(), 2, "{notes:?}");
        let mut none = Vec::new();
        assert_eq!(apply_trust(all, true, &mut none).len(), 3);
        assert!(none.is_empty());
    }

    #[test]
    fn a_trusted_directory_covers_what_is_under_it_and_nothing_beside_it() {
        let root = tempfile::tempdir().unwrap();
        let inside = root.path().join("a").join("b");
        std::fs::create_dir_all(&inside).unwrap();
        let beside = root.path().join("a-other");
        std::fs::create_dir_all(&beside).unwrap();
        let trusted = vec![root.path().join("a")];
        assert!(project_trusted(&inside, &trusted));
        assert!(project_trusted(&root.path().join("a"), &trusted));
        assert!(!project_trusted(&beside, &trusted));
        assert!(!project_trusted(&inside, &[]));
    }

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
        assert!(reap::procargs_has_env(&buf, token));
        assert!(!reap::procargs_has_env(&buf, "KELIR_GATE_RUN=zzz"));
        let argv_only = procargs(2, &["sh", token], &["HOME=/x"]);
        assert!(!reap::procargs_has_env(&argv_only, token));
    }

    /// Linux and macOS: the sweep finds a process that left the group by its token.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_sweep_kills_a_setsid_process_that_carries_the_token() {
        use std::os::unix::process::CommandExt as _;
        let token = run_token();
        let mut child = crate::sys::runner::test_command_name("sleep")
            .arg("30")
            .env(RUN_ENV, &token)
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        // Not a descendant of the (unrelated) root, not in any group we signal.
        reap::kill_run(1_000_000, &token);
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
        reap::kill_run(root, "no-process-carries-this");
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

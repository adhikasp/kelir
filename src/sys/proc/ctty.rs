//! A tool child gets its own session, so it cannot reach the terminal that started kelir.
//!
//! `setsid`, not `process_group(0)`: the child still leads its own group (so `killpg` works), and
//! it also has no controlling terminal. Otherwise a tool that opens `/dev/tty` (spring a host-key
//! or password prompt, `sudo`, `git`) is stopped by SIGTTIN as a background group and the call
//! hangs forever; with no terminal the open fails and the tool exits with an error.

/// Drop the child's controlling terminal as it execs. Call from `pre_exec`, after any other setup.
#[cfg(unix)]
pub fn detach(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: `setsid` is async-signal-safe and the closure touches nothing else.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

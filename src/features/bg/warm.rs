//! A bash call's processes, started ahead of the call.
//!
//! A call needs a shim, a systemd scope and a shell, one after the other: about 20 ms before the
//! command runs. The model names the tool it calls before it writes the arguments, so the session
//! starts the first two as soon as it sees `bash`, and hands them the command once it is there.
//!
//! ```text
//! session ── stdin: the shim's arguments ──> kelir bg-warm ── stdin: the program ──> kelir bg-exec
//! ```
//!
//! `bg-warm` then *is* the call's shim, and `bg-exec`, already in its scope, replaces itself with the
//! shell. Both wait on a pipe and leave when it closes, so a spare nobody needs costs nothing and a
//! killed session leaves none behind. A spare that is not usable for any reason is dropped, and the call
//! starts its processes the ordinary way. Linux only: a scope is what takes the time.

use std::sync::{Arc, Mutex};

use tokio::process::Child;

use super::Launch;
use crate::sys::proc::ProcessGroup;

/// Spares kept at once. A response with more bash calls starts the rest itself.
#[cfg(target_os = "linux")]
const MAX_SPARES: usize = 4;

/// The spares of one session.
#[derive(Clone, Default)]
pub struct Warm(Arc<Mutex<Vec<Spare>>>);

/// A `bg-warm` process in its own group, waiting for a call.
pub struct Spare {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    child: Child,
    pub group: ProcessGroup,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    cwd: Option<std::path::PathBuf>,
}

impl std::fmt::Debug for Warm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Warm")
    }
}

impl Warm {
    /// Let every spare go: its stdin closes, and it exits.
    pub fn clear(&self) {
        if let Ok(mut spares) = self.0.lock() {
            spares.clear();
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl Warm {
    pub fn prepare(&self, _ctx: &crate::tools::Ctx, _calls: usize) {}

    pub fn take(&self, _launch: &Launch) -> Option<Spare> {
        None
    }
}

/// `kelir bg-warm`, which nothing starts here.
#[cfg(not(target_os = "linux"))]
pub async fn warm_main() -> u8 {
    1
}

/// `kelir bg-exec`, which nothing starts here.
#[cfg(not(target_os = "linux"))]
pub fn exec_main() -> u8 {
    1
}

#[cfg(not(target_os = "linux"))]
impl Spare {
    pub async fn start(self, _launch: &Launch<'_>) -> Option<Child> {
        None
    }
}

#[cfg(target_os = "linux")]
pub use linux::{exec_main, warm_main};

#[cfg(target_os = "linux")]
mod linux {
    use std::io::{Read as _, Write as _};
    use std::os::unix::process::CommandExt as _;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;

    use serde::{Deserialize, Serialize};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::process::Child;

    use super::{Launch, MAX_SPARES, Spare, Warm};
    use crate::main_cli::{Cli, Command};
    use crate::sys::proc::ProcessGroup;

    impl Warm {
        /// Have a spare ready for each of `calls` bash calls, as far as the limit goes.
        pub fn prepare(&self, ctx: &crate::tools::Ctx, calls: usize) {
            // Without a scope there is little to win, and nothing to keep warm.
            if ctx.shell.is_empty() || !crate::sys::scope::wanted() {
                return;
            }
            let Ok(mut spares) = self.0.lock() else {
                return;
            };
            while spares.len() < calls.min(MAX_SPARES) {
                match Spare::spawn(ctx) {
                    Some(spare) => spares.push(spare),
                    None => return,
                }
            }
        }

        /// A spare for this call, when there is one that fits it.
        pub fn take(&self, launch: &Launch) -> Option<Spare> {
            // A client's own environment is not the session's: such a job never uses a spare.
            if launch.env.is_some() {
                return None;
            }
            let mut spares = self.0.lock().ok()?;
            while !spares.is_empty() {
                let mut spare = spares.remove(0);
                if spare.cwd == launch.cwd && matches!(spare.child.try_wait(), Ok(None)) {
                    return Some(spare);
                }
            }
            None
        }
    }

    impl Spare {
        fn spawn(ctx: &crate::tools::Ctx) -> Option<Self> {
            let cwd = Some(ctx.cwd.clone());
            let token = Some(ctx.token.as_str()).filter(|token| !token.is_empty());
            let mut command = super::super::kelir_command(None, token, cwd.as_deref()).ok()?;
            command
                .arg("bg-warm")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped());
            let group = ProcessGroup::new();
            group.configure(&mut command);
            let child = command.spawn().ok()?;
            group.spawned(child.id()?).ok()?;
            Some(Self { child, group, cwd })
        }

        /// Make this spare the shim of `launch`. `None` when it could not be told: then it has started
        /// nothing and never will, because half a message is not one.
        pub async fn start(mut self, launch: &Launch<'_>) -> Option<Child> {
            let args = super::super::shim_args(launch)
                .into_iter()
                .map(|arg| arg.into_string().ok())
                .collect::<Option<Vec<String>>>()?;
            let message = serde_json::to_vec(&args).ok()?;
            let mut stdin = self.child.stdin.take()?;
            stdin.write_all(&message).await.ok()?;
            drop(stdin);
            Some(self.child)
        }
    }

    /// What `bg-exec` turns into. The working directory and the rest of the environment are its own.
    #[derive(Serialize, Deserialize)]
    struct Program {
        program: String,
        args: Vec<String>,
        /// Variables to set, or with no value to remove.
        env: Vec<(String, Option<String>)>,
        out: PathBuf,
    }

    /// A `bg-exec` in its scope, waiting for a program.
    pub struct Ready(Child);

    impl Ready {
        fn spawn() -> Option<Self> {
            let binary = crate::util::self_binary().ok()?.to_str()?.to_string();
            let (program, args) = crate::sys::scope::wrap(binary, vec!["bg-exec".into()]);
            let mut command = crate::sys::runner::tokio_command(program);
            command
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            // Unlike the shim, this process can be read by its siblings while it waits.
            for name in crate::provider::keys::PROVIDER_KEY_ENVS {
                command.env_remove(name);
            }
            Some(Self(command.spawn().ok()?))
        }

        /// Run `command` in the waiting process, its output going to `out`. `None` when that process never
        /// got as far as waiting (systemd refused the scope) or the command cannot be described.
        pub async fn start(mut self, command: &std::process::Command, out: &Path) -> Option<Child> {
            let text = |value: &std::ffi::OsStr| value.to_str().map(str::to_string);
            let program = Program {
                program: text(command.get_program())?,
                args: command.get_args().map(text).collect::<Option<_>>()?,
                env: command
                    .get_envs()
                    .map(|(name, value)| {
                        Some((
                            text(name)?,
                            match value {
                                Some(value) => Some(text(value)?),
                                None => None,
                            },
                        ))
                    })
                    .collect::<Option<_>>()?,
                out: out.to_path_buf(),
            };
            // A missing shell is the shim's to report, with the error the system gives for it.
            if !crate::sys::scope::program_resolvable(&program.program) {
                return None;
            }
            let message = serde_json::to_vec(&program).ok()?;
            let mut ready = [0u8; 1];
            self.0.stdout.take()?.read_exact(&mut ready).await.ok()?;
            let mut stdin = self.0.stdin.take()?;
            stdin.write_all(&message).await.ok()?;
            drop(stdin);
            Some(self.0)
        }
    }

    fn read_stdin() -> Vec<u8> {
        let mut message = Vec::new();
        let read = std::io::stdin().lock().read_to_end(&mut message);
        if read.is_err() {
            message.clear();
        }
        message
    }

    /// `kelir bg-warm`: wait for a call, then be its shim.
    pub async fn warm_main() -> u8 {
        // It has the session's token in its environment, like any shim.
        if let Err(error) = super::super::harden_process() {
            eprintln!("kelir bg-warm: {error}");
        }
        let ready = Ready::spawn();
        let Ok(args) = serde_json::from_slice::<Vec<String>>(&read_stdin()) else {
            // No call came. `bg-exec` sees its own pipe close and leaves too.
            if let Some(Ready(mut child)) = ready {
                drop(child.stdin.take());
                let _ = child.wait().await;
            }
            return 0;
        };
        let words = ["kelir", "bg-shim"].into_iter().map(str::to_string);
        match <Cli as clap::Parser>::try_parse_from(words.chain(args)) {
            Ok(Cli {
                command: Some(Command::BgShim(args)),
                ..
            }) => super::super::run_shim(args, ready).await,
            _ => 1,
        }
    }

    /// `kelir bg-exec`: say it is there, wait for a program, and become it. The process id, the group and
    /// the scope stay the same.
    pub fn exec_main() -> u8 {
        let mut stdout = std::io::stdout();
        if stdout
            .write_all(b"\n")
            .and_then(|()| stdout.flush())
            .is_err()
        {
            return 1;
        }
        let Ok(program) = serde_json::from_slice::<Program>(&read_stdin()) else {
            return 0;
        };
        let append = || std::fs::OpenOptions::new().append(true).open(&program.out);
        let (Ok(out), Ok(err)) = (append(), append()) else {
            return 127;
        };
        let mut command = crate::sys::runner::std_command_name(&program.program);
        command
            .args(&program.args)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err);
        for (name, value) in &program.env {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        // Only returns when the program could not be started.
        let error = command.exec();
        if let Ok(mut out) = append() {
            let _ = writeln!(out, "kelir: cannot start {}: {error}", program.program);
        }
        127
    }
}

#[cfg(target_os = "linux")]
pub use linux::Ready;

/// Elsewhere there is no such process.
#[cfg(not(target_os = "linux"))]
pub struct Ready(std::convert::Infallible);

#[cfg(not(target_os = "linux"))]
impl Ready {
    pub async fn start(
        self,
        _command: &std::process::Command,
        _out: &std::path::Path,
    ) -> Option<Child> {
        match self.0 {}
    }
}

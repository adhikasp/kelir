//! Background jobs: the shim, the status files, and the `kelir bg` CLI.
//! A job is one `kelir bg-shim` process (the same binary) that spawns the command, hands it the
//! output file directly and writes `bg/<id>.status` whenever its state changes.
//! The shim owns the command's process tree: on Unix both are in the shim's process group
//! (`setsid` for a job), on Windows the command is assigned to a named Job Object the shim keeps

use std::path::Path;
use std::time::Duration;

use crate::util::path_string;

use super::*;

/// The stdout and stderr handles handed to the child. Truncate once, then open
/// two *independent* handles: a shared offset loses writes on macOS, where
/// stderr reused stdout's position without an append flag.
///
/// On Windows a handle opened with only FILE_APPEND_DATA is rejected as a
/// child's stdout/stderr: the child exits 1 without writing a byte (the bash
/// tool's shim lost its script and the job settled `lost`). A duplicated handle
/// carries FILE_WRITE_DATA, and the child always writes at EOF on Windows, so
/// both streams still append in order there.
#[cfg(windows)]
fn output_handles(path: &Path) -> std::io::Result<(std::fs::File, std::fs::File)> {
    let out = std::fs::File::create(path)?;
    Ok((out.try_clone()?, out))
}

#[cfg(not(windows))]
fn output_handles(path: &Path) -> std::io::Result<(std::fs::File, std::fs::File)> {
    use std::io::Write as _;
    let mut truncate = std::fs::File::create(path)?;
    truncate.flush()?;
    drop(truncate);
    Ok((
        std::fs::OpenOptions::new().append(true).open(path)?,
        std::fs::OpenOptions::new().append(true).open(path)?,
    ))
}

// ------------------------------------------------------------------ the shim

/// `kelir bg-shim`: spawn the command, write the status file, and stay alive
/// until the command exits (or the tree is killed).
pub async fn shim_main(args: BgShimArgs) -> u8 {
    // The shim holds the session token for as long as the job lives: close the process to its own
    // user's ordinary memory reads (Windows; on Unix `/proc/<pid>/mem` is closed to a sibling).
    if let Err(error) = harden_process() {
        eprintln!("kelir bg-shim: {error}");
    }
    run_shim(args, None).await
}

/// The shim's work. `ready` is a process that already waits in its scope to run the command.
pub(super) async fn run_shim(args: BgShimArgs, ready: Option<Ready>) -> u8 {
    // `--dir` is the root (`calls/` or the global `bg/`); this job owns exactly one
    // directory below it. All of this shim's files go there and nowhere else.
    let job_dir = job_dir(&args.dir, &args.id);
    if let Err(error) = std::fs::create_dir_all(&job_dir) {
        eprintln!(
            "kelir bg-shim: cannot create {}: {error}",
            job_dir.display()
        );
        return 1;
    }
    // A command that came as a file (it is too long for an argument list) is
    // read here, in the shim's own memory, and never put on a command line.
    let script = args.cmd_file.clone();
    let args = match script
        .as_ref()
        .map(|path| (path, std::fs::read_to_string(path)))
    {
        Some((_, Ok(cmd))) => BgShimArgs { cmd, ..args },
        Some((path, Err(error))) => {
            eprintln!("kelir bg-shim: cannot read {}: {error}", path.display());
            return 1;
        }
        None => args,
    };
    let mut shim = Shim::new(args);
    let started = match shim.prepare(script.as_deref(), &job_dir) {
        Ok(prepared) => shim.start(prepared, ready).await,
        Err(error) => Err(error),
    };
    match started {
        Ok(child) => shim.watch(child).await,
        Err(error) => {
            fail(&shim.args.dir, &shim.status, &error);
            1
        }
    }
}

/// One job: what was asked, what its status file says, and the handle that holds its tree.
struct Shim {
    args: BgShimArgs,
    status: Status,
    /// For a call the session created the job object and the shim only opens it (so the tree is in the
    /// call's job before the command runs); for a `kelir bg run` job the shim creates it. The handle
    /// has one owner: this.
    #[cfg(windows)]
    job: Option<crate::sys::proc::win::Job>,
}

/// A command that is ready to start.
struct Prepared {
    argv0: String,
    args: Vec<String>,
    stdout: std::fs::File,
    stderr: std::fs::File,
}

impl Shim {
    fn new(args: BgShimArgs) -> Self {
        let mut status = Status::new(&args.id, &args.kind, &args.cmd, &args.out);
        status.call = args.call.clone();
        status.job = args.job.clone();
        // The shim reads *its own* start time from the OS, in this process: a reader in another process
        // compares that exact value with what the OS says about the pid before it signals anything.
        status.shim_started = crate::sys::proc::start_time_text(std::process::id());
        Self {
            args,
            status,
            #[cfg(windows)]
            job: None,
        }
    }

    /// Everything that can fail before a process exists: the job object, the output file, the script.
    fn prepare(&mut self, script: Option<&Path>, job_dir: &Path) -> Result<Prepared, String> {
        let args = &self.args;
        #[cfg(windows)]
        {
            use crate::sys::proc::win::Job;
            let name = args.job.as_deref().ok_or("no job object name was given")?;
            // A job the shim creates must outlive everything: no kill-on-close.
            let job = Job::open(name).or_else(|| Job::create_named(name, false));
            self.job = Some(job.ok_or("cannot create or open the call's job object")?);
        }
        let (stdout, stderr) = output_handles(&args.out)
            .map_err(|error| format!("cannot create the output file: {error}"))?;
        if args.shell.is_empty() {
            return Err("no shell was given".into());
        }
        // A long command is written to a file and handed to the shell by name: a command line past ~8 KB
        // is silently cut on Windows (`shellcmd`), and the cut looks like success. A caller that already
        // wrote the script (the bash call, which had to keep the shim's own argv short) decided it.
        let input = match script {
            Some(path) => crate::sys::shell::script_input(path, &args.shell_args)?,
            None => {
                let dir = args.out.parent().unwrap_or(job_dir);
                crate::sys::shell::input(&args.cmd, &args.shell_args, dir, "")?
            }
        };
        let shell_args = match &input {
            crate::sys::shell::ShellInput::Argument(cmd) => {
                let mut shell_args = args.shell_args.clone();
                shell_args.push(cmd.clone());
                shell_args
            }
            crate::sys::shell::ShellInput::Script { path, keep_switch } => {
                // A reader of the status file (and the model, in a `bg` report) gets a reference, never
                // a 40 KB command; `cmd.sh` has the bytes.
                self.status.cmd = crate::util::truncate_chars(args.cmd.trim(), 300);
                self.status.cmd_path = Some(path_string(path));
                // The switch is kept for a shell that needs one even with a file (`cmd.exe /C <script>`,
                // `pwsh -File <script>`): dropping `/C` starts an interactive cmd.exe, which runs nothing
                // and exits 0.
                crate::sys::shell::script_args(&args.shell_args, keep_switch.as_deref(), path)
            }
        };
        Ok(Prepared {
            argv0: args.shell.clone(),
            args: shell_args,
            stdout,
            stderr,
        })
    }

    /// A bash call's children must find `kelir bg` and their own call id. `KELIR_TOKEN` is not copied
    /// here: the command inherits it from the shim's own environment, so the token is never in an argv
    /// and never written to a status file.
    fn environment(&self, command: &mut tokio::process::Command) {
        let args = &self.args;
        // A session job's root is `<session>/calls/`; a session-less job gets the dir from its launcher.
        if let Some(session_dir) = args.session_dir.as_deref().or_else(|| args.dir.parent()) {
            command.env("KELIR_SESSION_DIR", session_dir);
        }
        if let Ok(binary) = crate::util::self_binary() {
            // The same binary this shim is: `kelir bg run` inside a call works even
            // when kelir is not on PATH.
            command.env("KELIR_BIN", binary);
        }
        // The model's tools do not get the provider's keys: the shim and the
        // session keep them, a command that needs one says so in its own command.
        for name in crate::provider::keys::PROVIDER_KEY_ENVS {
            command.env_remove(name);
        }
        if let Some(call) = &args.call {
            command.env("KELIR_CALL_ID", call);
        }
        if let Some(sock) = &args.sock {
            command.env("KELIR_SOCK", sock);
        }
    }

    /// Start the command, take hold of its tree, and write the first status.
    async fn start(
        &mut self,
        prepared: Prepared,
        ready: Option<Ready>,
    ) -> Result<tokio::process::Child, String> {
        let Prepared {
            argv0,
            args,
            stdout,
            stderr,
        } = prepared;
        // A process already waiting in its scope only has to be told what to run.
        let started = match ready {
            Some(ready) => {
                let mut command = crate::sys::runner::tokio_command(&argv0);
                command.args(&args);
                self.environment(&mut command);
                ready.start(command.as_std(), &self.args.out).await
            }
            None => None,
        };
        let child = match started {
            Some(child) => child,
            None => {
                // On Linux with a user systemd manager this puts just the command tree in a
                // transient memory-limited scope; systemd-oomd then kills that scope and not
                // the whole `app.slice`, while the shim stays alive to write the status.
                let (program, args) = crate::sys::scope::wrap(argv0.clone(), args);
                let mut command = crate::sys::runner::tokio_command(&program);
                command
                    .args(&args)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::from(stdout))
                    .stderr(std::process::Stdio::from(stderr));
                self.environment(&mut command);
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt as _;
                    command.as_std_mut().creation_flags(
                        crate::sys::proc::win::CREATE_SUSPENDED
                            | crate::sys::proc::win::CREATE_NEW_PROCESS_GROUP,
                    );
                }
                command
                    .spawn()
                    .map_err(|error| format!("cannot start {argv0}: {error}"))?
            }
        };
        let pid = child.id().ok_or("the command started without a pid")?;
        #[cfg(windows)]
        self.hold(pid)?;
        self.status.pid = Some(pid);
        // The command's own start time, read here once: `cancel` uses it to prove that the pid it walks a
        // lost job's tree from is the command, not its recycled pid.
        self.status.pid_started = crate::sys::proc::start_time_text(pid);
        self.write_status();
        // Tell the session about a new job instead of letting it notice the file on its next poll. The
        // token comes from the environment, as for every child.
        if let Some(sock) = self.args.sock.as_deref()
            && self.args.kind == KIND_JOB
        {
            let _ = tokio::time::timeout(Duration::from_secs(3), notify(&self.status, sock)).await;
        }
        Ok(child)
    }

    /// Put the suspended command in its job object, then let it run.
    #[cfg(windows)]
    fn hold(&self, pid: u32) -> Result<(), String> {
        let Some(job) = &self.job else {
            return Err("the job object is gone".into());
        };
        job.assign(pid)
            .and_then(|()| crate::sys::proc::win::resume(pid).map_err(|error| error.to_string()))
            .map_err(|error| {
                // A call outside its job cannot be stopped: refuse to run it.
                crate::sys::proc::win::terminate(pid);
                format!("cannot control the command's tree: {error}")
            })?;
        if self.args.kind == KIND_JOB {
            self.lend(pid);
        }
        Ok(())
    }

    /// Let the command hold the job handle too, so the job's name survives this shim: a job whose shim
    /// was killed is only reachable by name, and the name dies with its last handle.
    #[cfg(windows)]
    fn lend(&self, pid: u32) {
        if let Some(job) = &self.job
            && let Err(error) = job.lend_to(pid)
        {
            eprintln!("kelir bg-shim: {error}");
        }
    }

    fn write_status(&self) {
        if let Err(error) = self
            .status
            .write(&status_path(&self.args.dir, &self.args.id))
        {
            eprintln!("kelir bg-shim: cannot write the status file: {error}");
        }
    }

    /// Stay until the command exits. A session that dies without promoting this call must not leave the
    /// tree behind; promotion sets the marker and the shim keeps running on its own.
    async fn watch(&mut self, mut child: tokio::process::Child) -> u8 {
        let owner = Owner::new(self.args.owner);
        let marker = promote_path(&self.args.dir, &self.args.id);
        loop {
            if let Ok(Some(exit)) = child.try_wait() {
                self.status.state = STATE_EXITED.into();
                self.status.exit_code = exit_code(&exit);
                self.status.finished = Some(crate::log::event::now_ts());
                self.write_status();
                // The session waits for this pipe to close: it need not look at the file on a timer.
                #[cfg(unix)]
                close_stdout();
                if !self.status.promoted {
                    // The command is gone, but it may have left a child behind (`cmd &`).
                    linger(&owner);
                }
                return 0;
            }
            if !self.status.promoted && marker.exists() {
                // The marker is only meaningful before the session dies; recording
                // it in the status is the acknowledgement promotion waits for.
                self.status.promoted = true;
                self.write_status();
                #[cfg(windows)]
                if let Some(pid) = self.status.pid {
                    self.lend(pid);
                }
            }
            if !self.status.promoted && owner.gone() {
                // The session that owns this call is gone and never promoted it: take the tree down, as
                // the session would have. The status goes first, because on Unix the kill includes this
                // process.
                self.status.state = STATE_CANCELLED.into();
                self.status.finished = Some(crate::log::event::now_ts());
                self.status.error = Some("the session exited".into());
                self.write_status();
                kill_tree(std::process::id(), &self.args.job);
                return 1;
            }
            // Wake on exit without waiting a full poll. Tokio caches the exit
            // status for try_wait above. Keep polling for promotion and owner death.
            tokio::select! {
                Ok(_) = child.wait() => {}
                _ = tokio::time::sleep(POLL) => {}
            }
        }
    }
}

/// Let go of the pipe the session holds the other end of. The descriptor stays in use, so that nothing
/// opened later can take its number.
#[cfg(unix)]
fn close_stdout() {
    use std::os::fd::AsRawFd as _;
    if let Ok(null) = std::fs::OpenOptions::new().write(true).open("/dev/null") {
        // SAFETY: both descriptors are open, and nothing in this process holds a Rust owner of 1.
        unsafe { libc::dup2(null.as_raw_fd(), 1) };
    }
}

/// Make this process's memory unreadable to other processes of the same user, as far as the platform
/// allows.
pub fn harden_process() -> Result<(), String> {
    #[cfg(windows)]
    {
        crate::sys::proc::win::deny_same_user_memory_access()
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: prctl(PR_SET_DUMPABLE, 0) only changes this process's flag.
        if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
            return Err(format!(
                "cannot make this process non-dumpable: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Ok(())
    }
}

/// The command has exited; stay as the tree's owner while the tree still has a process in it, so the
/// owner's death can take those leftovers down with one `killpg`.
#[cfg(unix)]
fn linger(owner: &Owner) {
    // A `kelir bg run` job has no owner to watch: nothing to protect it from,
    // so the shim exits with the command.
    if owner.pid.is_none() {
        return;
    }
    let mut interval = POLL;
    let mut scan_at = std::time::Instant::now();
    loop {
        if owner.gone() {
            kill_tree(std::process::id(), &None);
            return;
        }
        if std::time::Instant::now() >= scan_at {
            match crate::sys::proc::group_others(std::process::id()) {
                // Nothing but this shim is left in the group: done.
                Some(0) => return,
                Some(_) => {
                    interval = (interval * 2).min(LINGER_MAX);
                    scan_at = std::time::Instant::now() + interval;
                }
                // The platform cannot say: do not hold a process for nothing.
                None => return,
            }
        }
        let wait = scan_at
            .saturating_duration_since(std::time::Instant::now())
            .min(POLL);
        std::thread::sleep(wait);
    }
}

#[cfg(unix)]
pub const LINGER_MAX: Duration = Duration::from_secs(1);

#[cfg(not(unix))]
fn linger(_owner: &Owner) {}

struct Owner {
    pid: Option<u32>,
    #[cfg(windows)]
    watch: Option<crate::sys::proc::win::OwnerWatch>,
}

impl Owner {
    fn new(pid: Option<u32>) -> Self {
        #[cfg(windows)]
        let watch = pid.and_then(crate::sys::proc::win::OwnerWatch::open);
        Self {
            pid,
            #[cfg(windows)]
            watch,
        }
    }

    fn gone(&self) -> bool {
        let Some(pid) = self.pid else {
            return false;
        };
        #[cfg(unix)]
        {
            // The kernel reparents an orphan immediately, so the parent pid is
            // the honest answer.
            unsafe { libc::getppid() != pid as libc::pid_t }
        }
        #[cfg(windows)]
        {
            let _ = pid;
            match &self.watch {
                Some(watch) => watch.gone(),
                // The handle could not be opened: the process is already gone.
                None => true,
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = pid;
            false
        }
    }
}

/// Record a failure the model can read, and give up.
fn fail(dir: &Path, status: &Status, message: &str) {
    let mut status = status.clone();
    status.state = STATE_EXITED.into();
    status.exit_code = None;
    status.finished = Some(crate::log::event::now_ts());
    status.error = Some(message.to_string());
    let _ = status.write(&status_path(dir, &status.id));
    eprintln!("kelir bg-shim: {message}");
}

/// Take a tree down from inside the shim (the session died) or from `cancel`.
pub(crate) fn kill_tree(pid: u32, job: &Option<String>) {
    cfg_select! {
        unix => {
            let _ = job;
            // The shim leads the group; the command inherited it, so this is the whole tree — including
            // the shim itself. Never signal group 0: that would include the agents running the tests.
            if pid == 0 {
                return;
            }
            unsafe {
                libc::killpg(pid as libc::pid_t, libc::SIGKILL);
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        windows => {
            if let Some(name) = job
                && let Some(job) = crate::sys::proc::win::Job::open(name)
            {
                job.terminate_job();
                return;
            }
            if pid != 0 {
                crate::sys::proc::win::terminate(pid);
            }
        }
        _ => {
            let _ = (pid, job);
        }
    }
}

/// The command's exit code as a shell reports it: a process killed by a
/// signal is 128 + the signal, never `None` (which the bash tool cannot tell
/// from a missing status and would otherwise mask with the shim's own 0).
fn exit_code(status: &std::process::ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        status
            .code()
            .or_else(|| status.signal().map(|signal| 128 + signal))
    }
    #[cfg(not(unix))]
    {
        status.code()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[cfg(unix)]
    #[test]
    fn a_signaled_exit_is_the_shell_code_not_a_missing_status() {
        use std::os::unix::process::ExitStatusExt as _;
        let signaled = std::process::ExitStatus::from_raw(9);
        assert_eq!(exit_code(&signaled), Some(137));
    }

    #[test]
    fn output_handles_are_writable_by_both_streams() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out");
        let (mut stdout, mut stderr) = output_handles(&path).unwrap();
        stdout.write_all(b"out\n").unwrap();
        stderr.write_all(b"err\n").unwrap();
        drop((stdout, stderr));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "out\nerr\n");
    }
}

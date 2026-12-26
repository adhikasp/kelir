//! The one child-process runner for gates, hooks, credential helpers and MCP servers.
//! A Spec says what to start, what it may inherit, how long it may run and how much output is
//! kept; the tree is always grouped (Unix process group, Windows job object) and killed on
//! timeout, drop or `kill`. [`run`] is the only one-shot path; [`run_blocking`] is `run` for a
//! caller without a runtime.
//! The bg shim keeps its own launch (it must outlive the session), documented in `sys/mod.rs`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::sys::proc::ProcessGroup;
use crate::sys::sweep;

/// Variables a scrubbed child inherits, matched without regard to case (Windows has none).
/// Nothing here is a provider key, `KELIR_TOKEN`, `KELIR_SOCK` or a `key_env` name.
const INHERITED: &[&str] = &[
    "PATH",
    "PATHEXT",
    "HOME",
    "USER",
    "USERNAME",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LANGUAGE",
    "TERM",
    "TMPDIR",
    "TMP",
    "TEMP",
    "TZ",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "HOMEDRIVE",
    "HOMEPATH",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "SSH_AUTH_SOCK",
];

/// The one environment allow-list. `LC_*` is allowed for locale; anything else outside the
/// list is withheld. Callers add their own variables through `Spec::env` / [`scrubbed_env`].
pub fn allowed_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.starts_with("LC_") || INHERITED.contains(&upper.as_str())
}

/// On Windows the environment is case-insensitive and a runner may expose `Path`; normalise
/// inherited keys to the allow-list spelling there. Unix names are case sensitive, so `lc_all`
/// and `LC_ALL` are different variables and must be kept as given.
fn inherited_key(name: std::borrow::Cow<'_, str>) -> String {
    if cfg!(windows) {
        name.to_ascii_uppercase()
    } else {
        name.into_owned()
    }
}

/// The allow-listed parent environment plus the caller's own variables. Gates, hooks, credential
/// helpers and MCP servers all get exactly this, never the whole parent environment.
pub fn scrubbed_env(extra: impl IntoIterator<Item = (String, String)>) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = crate::envs::all_os()
        .filter(|(key, _)| allowed_env(&key.to_string_lossy()))
        .map(|(key, value)| {
            (
                // Windows env names are case-insensitive and a runner may set `Path`
                // instead of `PATH`. Normalise to the allow-list spelling there so callers
                // (and tests) can find a variable by its documented name. Unix names are
                // case sensitive: `lc_all` is not `LC_ALL`, so leave them as the OS gave them.
                inherited_key(key.to_string_lossy()),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect();
    env.extend(extra);
    env
}

/// A child's stdin: nothing, a buffer written once, or a pipe the caller holds.
#[derive(Debug, Clone)]
pub enum Stdin {
    Null,
    Bytes(Vec<u8>),
    Piped,
}

/// One child process, described without naming a caller.
#[derive(Debug, Clone)]
pub struct Spec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Added to the allow-listed variables every child gets; nothing else is inherited.
    pub env: BTreeMap<String, String>,
    pub stdin: Stdin,
    pub timeout: Option<Duration>,
    pub output_cap: usize,
    pub stderr_cap: usize,
    /// Stop the child as soon as its output passes the cap, instead of reading and dropping the rest.
    pub stop_over: bool,
    /// Also kill what left the process group, now and if this process is killed (see [`sweep`]).
    pub sweep: bool,
}

impl Spec {
    /// A short-lived command: no timeout by default, 1 MiB of stdout, 8 KiB of stderr.
    pub fn new(program: impl Into<String>, args: impl IntoIterator<Item = String>) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().collect(),
            cwd: None,
            env: BTreeMap::new(),
            stdin: Stdin::Null,
            timeout: None,
            output_cap: 1024 * 1024,
            stderr_cap: 8 * 1024,
            stop_over: false,
            sweep: false,
        }
    }
}

/// A finished one-shot run. Output is capped: the rest was counted, not stored.
#[derive(Debug, Default)]
pub struct Finished {
    /// `None` when the child was stopped: it timed out, or `stop_over` ended it.
    pub status: Option<std::process::ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_over: bool,
    pub timed_out: bool,
}

impl Finished {
    /// Why the child failed, for a message: `exited with 3: <the end of its stderr>`.
    pub fn failure(&self, tail_chars: usize) -> Option<String> {
        let code = match self.status {
            Some(status) if status.success() => return None,
            Some(status) => status.code().map(|code| code.to_string()),
            None => None,
        }
        .unwrap_or_else(|| "a signal".into());
        let tail = String::from_utf8_lossy(&self.stderr);
        let tail = tail.trim().replace(['\r', '\n'], " ");
        Some(if tail.is_empty() {
            format!("exited with {code}")
        } else {
            format!(
                "exited with {code}: {}",
                crate::util::truncate_chars(&tail, tail_chars)
            )
        })
    }
}

/// Build a command from a Spec.
fn command(spec: &Spec) -> Result<(Command, ProcessGroup), String> {
    let mut command = Command::from(std_command(std::path::Path::new(&spec.program)));
    command
        .args(&spec.args)
        .env_clear()
        .envs(scrubbed_env(
            spec.env.iter().map(|(k, v)| (k.clone(), v.clone())),
        ))
        .stdin(match spec.stdin {
            Stdin::Null => Stdio::null(),
            Stdin::Bytes(_) | Stdin::Piped => Stdio::piped(),
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = &spec.cwd {
        command.current_dir(cwd);
    }
    let group = job()?;
    group.configure(&mut command);
    Ok((command, group))
}

/// Spawn a grouped child and bind the group to it. Every caller starts its tree here.
pub fn start(command: &mut Command, group: &ProcessGroup) -> Result<tokio::process::Child, String> {
    let mut child = command
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("cannot start the process: {error}"))?;
    let pid = child
        .id()
        .ok_or_else(|| "the process exited at once".to_string())?;
    if let Err(error) = group.spawned(pid) {
        let _ = child.start_kill();
        return Err(error);
    }
    Ok(child)
}

/// Read to the end, keeping at most `max` bytes; the rest is read and thrown away so a chatty
/// child never blocks on a full pipe. The flag says it ran over; `stop` is told at once and ends the read.
async fn read_capped<R: AsyncRead + Unpin>(
    mut reader: R,
    max: usize,
    mut stop: Option<tokio::sync::oneshot::Sender<()>>,
) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut over = false;
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if kept.len() < max {
                    let room = (max - kept.len()).min(n);
                    kept.extend_from_slice(&chunk[..room]);
                    over |= room < n;
                } else {
                    over = true;
                }
                if over && let Some(stop) = stop.take() {
                    let _ = stop.send(());
                    break;
                }
            }
        }
    }
    (kept, over)
}

/// Write a Spec's `Stdin::Bytes` to a started child in its own task; a child that never reads
/// stdin must not block the write.
fn feed_stdin(stdin: Stdin, child: &mut tokio::process::Child) {
    if let Stdin::Bytes(bytes) = stdin
        && let Some(mut pipe) = child.stdin.take()
    {
        tokio::spawn(async move {
            let _ = pipe.write_all(&bytes).await;
            let _ = pipe.shutdown().await;
        });
    }
}

/// How long a killed child may take to be reaped.
const REAP: Duration = Duration::from_secs(2);

/// Run one short-lived child, cap its output, and kill its tree when it ends, times out or is dropped.
pub async fn run(mut spec: Spec) -> Result<Finished, String> {
    let (mut command, group) = command(&spec)?;
    let token = spec.sweep.then(sweep::token);
    if let Some(token) = &token {
        command.env(sweep::RUN_ENV, token);
    }
    let mut child = start(&mut command, &group)?;
    feed_stdin(std::mem::replace(&mut spec.stdin, Stdin::Null), &mut child);
    #[cfg(unix)]
    let mut sweeper = match (&token, child.id()) {
        (Some(token), Some(pid)) => Some(sweep::Sweeper::start(
            pid,
            token,
            spec.timeout.unwrap_or(sweep::GUARD) + sweep::GRACE,
        )),
        _ => None,
    };
    let stdout = child.stdout.take().ok_or("no stdout pipe")?;
    let stderr = child.stderr.take().ok_or("no stderr pipe")?;
    let (over_tx, over_rx) = tokio::sync::oneshot::channel();
    let over_tx = spec.stop_over.then_some(over_tx);
    let out_task = tokio::spawn(read_capped(stdout, spec.output_cap, over_tx));
    let err_task = tokio::spawn(read_capped(stderr, spec.stderr_cap, None));
    let overran = async {
        if over_rx.await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    let expired = async {
        match spec.timeout {
            Some(limit) => tokio::time::sleep(limit).await,
            None => std::future::pending().await,
        }
    };
    let mut timed_out = false;
    let waited = tokio::select! {
        biased;
        waited = child.wait() => Some(waited),
        () = overran => None,
        () = expired => {
            timed_out = true;
            None
        }
    };
    // The tree dies with the child whatever happened: a child that left a background process
    // behind leaves nothing.
    group.kill();
    // Whatever left the group (setsid, a double fork) goes too.
    #[cfg(unix)]
    if let Some(sweeper) = &mut sweeper {
        sweeper.sweep(false);
    }
    let status = match waited {
        Some(waited) => {
            Some(waited.map_err(|error| format!("cannot wait for the process: {error}"))?)
        }
        None => {
            let _ = tokio::time::timeout(REAP, child.wait()).await;
            None
        }
    };
    if timed_out {
        out_task.abort();
        err_task.abort();
        return Ok(Finished {
            timed_out,
            ..Finished::default()
        });
    }
    let (stdout, stdout_over) = out_task.await.unwrap_or_default();
    let (stderr, _) = err_task.await.unwrap_or_default();
    Ok(Finished {
        status,
        stdout,
        stderr,
        stdout_over,
        timed_out,
    })
}

/// [`run`] for a caller with no runtime, or one that must not await: it blocks the calling thread.
pub fn run_blocking(spec: Spec) -> Result<Finished, String> {
    // A thread of its own: a runtime cannot be entered from inside another one.
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("cannot start a runtime: {error}"))?
            .block_on(run(spec))
    })
    .join()
    .map_err(|_| "the process runner panicked".to_string())?
}

/// A long-lived child with piped stdio. The tree is killed when the client drops it.
#[derive(Debug)]
pub struct Running {
    pub child: tokio::process::Child,
    pub stdin: tokio::process::ChildStdin,
    pub stdout: tokio::process::ChildStdout,
    pub stderr: tokio::process::ChildStderr,
    pub group: ProcessGroup,
}

impl Running {
    pub fn kill(&self) {
        self.group.kill();
    }
}

/// Spawn a long-lived child (an MCP server): stdin/stdout/stderr stay piped.
pub fn spawn(spec: Spec) -> Result<Running, String> {
    let (mut command, group) = command(&spec)?;
    let mut child = start(&mut command, &group)?;
    let stdin = child.stdin.take().ok_or("no stdin pipe")?;
    let stdout = child.stdout.take().ok_or("no stdout pipe")?;
    let stderr = child.stderr.take().ok_or("no stderr pipe")?;
    Ok(Running {
        child,
        stdin,
        stdout,
        stderr,
        group,
    })
}

/// A synchronous `Command` for a program: `.cmd`/`.bat` shims on Windows run through `cmd.exe /C`;
/// everything else starts directly. Only this module builds a process command in `src/`.
pub fn std_command(path: &std::path::Path) -> std::process::Command {
    #[cfg(windows)]
    {
        let extension = path
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if extension == "cmd" || extension == "bat" {
            use std::os::windows::process::CommandExt as _;
            let shell = crate::envs::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into());
            let mut command = std::process::Command::new(shell);
            command.arg("/C");
            // `raw_arg` so the program's own quoting survives.
            command.raw_arg(format!("\"{}\"", path.display()));
            return command;
        }
    }
    std::process::Command::new(path)
}

/// A synchronous command by program name (identity probes).
pub fn std_command_name(program: &str) -> std::process::Command {
    std::process::Command::new(program)
}

/// A `ps` command for the macOS process-group probe. Keeps command construction
/// in this module; the probe only reads the output.
#[cfg(target_os = "macos")]
pub fn ps_command() -> std::process::Command {
    std::process::Command::new("ps")
}

/// A command for a test that only checks shell spellings. Keeps every
/// `Command::new` in one module, so the shape gate can enforce it.
#[cfg(test)]
pub fn test_command_name(program: &str) -> std::process::Command {
    std::process::Command::new(program)
}
/// A `tokio` command from a program name. The only place a tokio child command is built.
pub fn tokio_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    Command::new(program)
}

/// The variables a helper needs to reach the person's desktop: a clipboard reader is useless
/// without the display it should read, and those names are the one thing an allow-list cannot
/// guess. Deliberately not in `INHERITED`: a gate or an MCP server has no business on the display.
pub fn display_env() -> BTreeMap<String, String> {
    const NAMES: &[&str] = &["DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY"];
    crate::envs::all_os()
        .filter(|(key, _)| NAMES.contains(&key.to_string_lossy().as_ref()))
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

/// A group for one child tree. On Windows that is a fresh job object, which dies with its handle.
pub fn job() -> Result<ProcessGroup, String> {
    let group = ProcessGroup::new();
    #[cfg(windows)]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let name = format!("kelir-run-{}-{n}", std::process::id());
        let handle = crate::sys::proc::win::Job::create_named(&name, true)
            .ok_or_else(|| "cannot create a job object".to_string())?;
        Ok(group.with_job(handle))
    }
    #[cfg(not(windows))]
    Ok(group)
}

/// Configure a caller-built command with the tree discipline and start it.
pub fn start_with_group(
    command: &mut Command,
    group: &ProcessGroup,
) -> Result<tokio::process::Child, String> {
    group.configure(command);
    start(command, group)
}

/// Start a detached gate guard: a short-lived `kelir gate-guard` that outlives a killed session.
#[cfg(unix)]
pub fn start_guard(args: &[String]) -> Option<std::process::Child> {
    let exe = crate::util::self_binary().ok()?;
    let mut command = std::process::Command::new(exe);
    command
        .args(args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    use std::os::unix::process::CommandExt as _;
    command.process_group(0);
    command.spawn().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn one_allow_list_keeps_provider_keys_and_tokens_out() {
        for secret in [
            "OPENROUTER_API_KEY",
            "KELIR_GO_API_KEY",
            "KELIR_TOKEN",
            "KELIR_SOCK",
            "MY_CUSTOM_KEY_ENV",
            "AWS_SECRET_ACCESS_KEY",
            "GITHUB_TOKEN",
        ] {
            assert!(!allowed_env(secret), "{secret} must not reach a child");
        }
        for ordinary in [
            "PATH",
            "HOME",
            "TEMP",
            "SystemRoot",
            "SSH_AUTH_SOCK",
            "LC_ALL",
        ] {
            assert!(allowed_env(ordinary), "{ordinary}");
        }
        let env = scrubbed_env([("KELIR_GATE_EVENT".into(), "before_tool".into())]);
        assert_eq!(
            env.get("KELIR_GATE_EVENT").map(String::as_str),
            Some("before_tool")
        );
        for secret in ["KELIR_TOKEN", "KELIR_SOCK", "OPENROUTER_API_KEY"] {
            assert!(
                !env.contains_key(secret),
                "{secret} reached a scrubbed child"
            );
        }
    }

    /// `run_blocking` is the same runner as `run` without a runtime: it keeps output under the cap,
    /// refuses to hold an over-cap read, and kills a tree on timeout.
    #[test]
    fn the_blocking_runner_keeps_its_bounds() {
        #[cfg(unix)]
        let (program, args, slow, over) = (
            "sh",
            vec!["-c".to_string(), "printf hello".to_string()],
            "sleep 30",
            "head -c 5000 /dev/zero",
        );
        #[cfg(windows)]
        let (program, args, slow, over) = (
            "cmd",
            vec!["/C".to_string(), "echo hello".to_string()],
            "ping -n 30 127.0.0.1 > NUL",
            // No quotes inside: `cmd /C` strips one outer pair and runs the rest.
            // (The old powershell pipeline had a bare `%`, which cmd rejected
            // as a command, so the run produced no output and passed vacuously.)
            "for /L %i in (1,1,200) do @echo 12345678901234567890",
        );
        let spec = Spec::new(program, args);
        let finished = run_blocking(spec).unwrap();
        assert!(finished.status.unwrap().success());
        assert!(String::from_utf8_lossy(&finished.stdout).contains("hello"));
        assert!(!finished.stdout_over);

        // Over the cap: refused by the flag, not buffered to the end.
        #[cfg(unix)]
        let over_spec = Spec::new(program, vec!["-c".to_string(), over.to_string()]);
        #[cfg(windows)]
        let over_spec = Spec {
            ..Spec::new(program, vec!["/C".to_string(), over.to_string()])
        };
        let capped = Spec {
            output_cap: 64,
            ..over_spec
        };
        let finished = run_blocking(capped).unwrap();
        assert!(finished.stdout_over, "an over-cap read was not flagged");
        assert_eq!(finished.stdout.len(), 64);

        // A timeout kills the tree and says so.
        #[cfg(unix)]
        let slow_spec = Spec::new(program, vec!["-c".to_string(), slow.to_string()]);
        #[cfg(windows)]
        let slow_spec = Spec {
            ..Spec::new(program, vec!["/C".to_string(), slow.to_string()])
        };
        let finished = run_blocking(Spec {
            timeout: Some(Duration::from_millis(200)),
            ..slow_spec
        })
        .unwrap();
        assert!(finished.timed_out, "the child did not time out");
    }

    /// The display variables are handed to a helper explicitly, never inherited by every child:
    /// a gate or an MCP server has no business on the person's desktop.
    #[test]
    fn only_the_clipboard_reader_sees_the_display() {
        let env = display_env();
        assert!(
            env.keys()
                .all(|name| matches!(name.as_str(), "DISPLAY" | "WAYLAND_DISPLAY" | "XAUTHORITY")),
            "a display helper only ever gets the display variables: {env:?}"
        );
        for name in env.keys() {
            assert!(!allowed_env(name), "{name} must not be in the allow-list");
        }
    }

    /// Uppercasing inherited keys is a Windows-only fix for runners that set `Path`. On Unix a
    /// lowercase `lc_all` is a different variable from `LC_ALL`; changing it would be wrong.
    #[test]
    fn inherited_key_is_uppercased_only_on_windows() {
        assert!(allowed_env("LC_ALL"));
        assert!(allowed_env("lc_all"));
        assert_eq!(
            inherited_key("Path".into()),
            if cfg!(windows) { "PATH" } else { "Path" }
        );
        assert_eq!(
            inherited_key("lc_all".into()),
            if cfg!(windows) { "LC_ALL" } else { "lc_all" }
        );
    }

    #[tokio::test]
    async fn a_timed_out_child_leaves_no_tree_and_reports_it() {
        let dir = tempfile::tempdir().unwrap();
        let flag = dir.path().join("flag");
        #[cfg(windows)]
        let script = "ping -n 30 127.0.0.1 > NUL & echo alive > flag".to_string();
        #[cfg(unix)]
        let script = format!("(sleep 2; touch '{}') & sleep 30", flag.to_string_lossy());
        // On Windows every child must be in a named Job or `run` refuses to start it (an
        // unowned tree could not be killed on timeout); cfg-shaped so neither OS needs `mut`.
        #[cfg(unix)]
        let spec = Spec {
            timeout: Some(Duration::from_millis(400)),
            ..Spec::new("sh", vec!["-c".into(), script])
        };
        #[cfg(windows)]
        let spec = Spec {
            timeout: Some(Duration::from_millis(400)),
            // Relative `flag` avoids quoting a path through `cmd /C`.
            cwd: Some(dir.path().to_path_buf()),
            ..Spec::new("cmd", vec!["/C".into(), script])
        };
        let started = Instant::now();
        let finished = run(spec).await.unwrap();
        assert!(finished.timed_out, "the child did not time out");
        assert!(started.elapsed() < Duration::from_secs(10));
        // Killed at 0.4 s; a survivor would write 2 s after the start.
        tokio::time::sleep(Duration::from_millis(2200)).await;
        assert!(!flag.exists(), "the child's tree outlived its timeout");
    }
}

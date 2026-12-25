//! `bash`: run a command in the configured shell.
//! Every call runs under `kelir bg-shim` (this same binary,).
//! The shim is the call's process owner: it spawns the shell, hands it the output file directly,
//! and writes `calls/<dir>/<dir>.status` (running, then exited).
//! This module only tails that file for the inline result and waits for the shim.

use std::path::{Path, PathBuf};

use tokio::fs::File;
use tokio::io::AsyncReadExt;
use tokio::time::Instant;

use crate::features::bg;
use crate::log::spill::Capture;
use crate::sys::proc::ProcessGroup;
use crate::sys::shell;
use crate::tools::{Ctx, ToolOutcome};

pub async fn run(command: &str, ctx: &Ctx, dir: &str, call_id: &str) -> ToolOutcome {
    let call_dir = ctx.call_dir(dir);
    if let Err(error) = tokio::fs::create_dir_all(&call_dir).await {
        return ToolOutcome::error(format!("cannot create {}: {error}", call_dir.display()));
    }
    let out_path = call_dir.join("out");
    if ctx.shell.is_empty() {
        return ToolOutcome::error("no shell configured");
    }

    // All of this call's bg files live in its own directory below the session's `calls/`.
    let bg_dir = crate::paths::calls_dir(&ctx.session_dir);
    // The command goes to a file *here*, before the shim exists (on Windows always, on Unix when it is
    // long): the file is what the shell runs (`cmd.sh`), it keeps a 40 KB command off the shim's own
    let shell_args: Vec<String> = ctx.shell.iter().skip(1).cloned().collect();
    let cmd_file = match shell::input(command, &shell_args, &call_dir, "") {
        Ok(shell::ShellInput::Argument(_)) => None,
        Ok(shell::ShellInput::Script { path, .. }) => Some(path),
        Err(error) => return ToolOutcome::error(error),
    };
    let launch = bg::Launch {
        dir: bg_dir.clone(),
        id: dir.to_string(),
        out: out_path.clone(),
        cmd: command.to_string(),
        cmd_file,
        shell: ctx.shell.clone(),
        kind: bg::KIND_CALL,
        owner: Some(std::process::id()),
        call: Some(call_id.to_string()),
        job: Some(bg::job_name(&ctx.session_id, dir)),
        sock: Some(ctx.sock.clone()),
        session_dir: None,
        token: Some(ctx.token.clone()).filter(|token| !token.is_empty()),
        env: None,
        // The call runs where the session (or `--cwd`, or a resumed session's log) says, not in
        // whatever directory the session process happens to have.
        cwd: Some(ctx.cwd.clone()),
    };
    let (mut child, mut guard) = match start_warm(ctx, dir, &launch).await {
        Ok(started) => started,
        Err(unused) => match start_cold(ctx, dir, &launch, unused).await {
            Ok(started) => started,
            Err(outcome) => return outcome,
        },
    };
    let group = guard.group.clone();
    // Closes when the shim has written the command's end to the status file.
    #[cfg(unix)]
    let mut settled_pipe = child.stdout.take();

    let mut capture = Capture::new(ctx.spill_limit);
    let mut tail = Tail::new(&out_path);
    let started = Instant::now();
    let mut promotion_tried = false;
    // The shim's own exit, when it got there first: on Unix an unpromoted call whose tree still holds a
    // child (`cmd &`) leaves the shim behind as the tree's owner, so settlement is what the *status file*
    let mut shim_exit = None;
    loop {
        tail.drain_into(&mut capture).await;
        if bg::Status::read(&bg::status_path(&bg_dir, dir))
            .map(|status| status.settled())
            .unwrap_or(false)
        {
            break;
        }
        match child.try_wait() {
            Ok(None) => {}
            Ok(Some(status)) => {
                shim_exit = Some(status);
                break;
            }
            Err(error) => {
                guard.armed = false;
                ctx.running.remove(dir);
                return ToolOutcome::error(format!("cannot read the shim's exit status: {error}"));
            }
        }
        if !promotion_tried && bg::promotion_due(ctx.promote_after, started.elapsed()) {
            promotion_tried = true;
            if let Err(error) = bg::mark_promoted(&bg_dir, dir) {
                guard.armed = false;
                ctx.running.remove(dir);
                return ToolOutcome::error(format!("cannot promote the call: {error}"));
            }
            if wait_for_promotion(&bg_dir, dir, &mut tail, &mut capture, &mut child).await {
                // The shim has the tree; the session must not kill it, now or
                // at exit. The output keeps growing in the same file.
                guard.armed = false;
                group.detach();
                ctx.running.remove(dir);
                let (bytes, lines) = (capture.bytes(), capture.lines());
                let tail_text = capture.tail_text();
                return ToolOutcome {
                    outcome: "promoted".into(),
                    exit_code: None,
                    bytes,
                    lines,
                    out_path: crate::util::path_string(&out_path),
                    spilled: false,
                    result: bg::promoted_text(
                        dir,
                        ctx.promote_after,
                        &out_path,
                        bytes,
                        lines,
                        &tail_text,
                    ),
                };
            }
            // It finished, or the shim never acknowledged: the session still owns the tree, so the call settles
            // normally — and the marker goes, so a shim that looks later cannot promote a call the model has
            let _ = std::fs::remove_file(bg::promote_path(&bg_dir, dir));
        }
        // Wake on exit without waiting a full poll. Tokio caches the exit
        // status for try_wait above. Keep polling for a lingering shim.
        #[cfg(unix)]
        let closed = closed(&mut settled_pipe);
        #[cfg(not(unix))]
        let closed = std::future::pending::<()>();
        tokio::select! {
            Ok(_) = child.wait() => {}
            () = closed => {}
            _ = tokio::time::sleep(bg::POLL) => {}
        }
    }
    tail.drain_into(&mut capture).await;

    // The command's own exit code and output are in the status file the shim wrote before it exited (or
    // before it stayed behind as the tree's owner); the shim's own exit code is only a fallback.
    let status = bg::Status::read(&bg::status_path(&bg_dir, dir));
    let settled = status
        .as_ref()
        .map(|status| status.settled())
        .unwrap_or(false);
    if let Some(error) = status.as_ref().and_then(|status| status.error.clone()) {
        guard.armed = false;
        ctx.running.remove(dir);
        return ToolOutcome::error(format!("the command did not run: {error}"));
    }
    if !settled && shim_exit.is_some() {
        // The shim died (a `taskkill /F`, an OOM kill) before the command settled: nothing will ever write
        // this call's result.
        let out = crate::util::path_string(&out_path);
        let (bytes, lines) = (capture.bytes(), capture.lines());
        let mut result = "the call's shim exited before the command settled: no result was \
                          recorded and the outcome is unknown. Its process tree was stopped."
            .to_string();
        if bytes > 0 {
            result.push_str(&format!(
                "\npartial output: {bytes} bytes, {lines} lines; full output at {out}"
            ));
            let tail_text = capture.tail_text();
            if !tail_text.is_empty() {
                result.push_str("\n--- tail ---\n");
                result.push_str(&tail_text);
            }
        }
        // `guard` is still armed: returning kills the group.
        ctx.running.remove(dir);
        return ToolOutcome {
            outcome: "unknown".into(),
            exit_code: None,
            bytes,
            lines,
            out_path: out,
            spilled: false,
            result,
        };
    }
    // The call is over: a child the command deliberately left running (`cmd &`)
    // belongs to the session now, not to this task.
    guard.armed = false;
    ctx.running.remove(dir);

    let exit_code = status
        .as_ref()
        .and_then(|status| status.exit_code)
        .or_else(|| {
            child
                .try_wait()
                .ok()
                .flatten()
                .and_then(|status| status.code())
        });
    let (result, spilled) = capture.render(exit_code, &out_path);
    ToolOutcome {
        outcome: if exit_code == Some(0) { "ok" } else { "error" }.into(),
        exit_code,
        bytes: capture.bytes(),
        lines: capture.lines(),
        out_path: crate::util::path_string(&out_path),
        spilled,
        result,
    }
}

/// Hand the call to a shim that was started ahead of it. An error when there is none, or, with its guard,
/// when it turned out to be of no use: the call then starts its own.
async fn start_warm(
    ctx: &Ctx,
    dir: &str,
    launch: &bg::Launch<'_>,
) -> Result<(tokio::process::Child, TreeGuard), Option<TreeGuard>> {
    let spare = ctx.warm.take(launch).ok_or(None)?;
    let group = spare.group.clone();
    ctx.running.insert(dir, group.clone());
    ctx.keep_group(group.clone());
    // Armed before the shim hears of the command: from there on a cancelled call must take it down.
    let guard = TreeGuard { group, armed: true };
    match spare.start(launch).await {
        Some(child) => Ok((child, guard)),
        None => Err(Some(guard)),
    }
}

/// Start a shim for this call. `unused` is the one started ahead that could not take it.
async fn start_cold(
    ctx: &Ctx,
    dir: &str,
    launch: &bg::Launch<'_>,
    unused: Option<TreeGuard>,
) -> Result<(tokio::process::Child, TreeGuard), ToolOutcome> {
    let mut process = match bg::shim_command(launch) {
        Ok(process) => process,
        Err(error) => return Err(ToolOutcome::error(error)),
    };

    let group = ProcessGroup::new();
    #[cfg(windows)]
    let group = {
        use crate::sys::proc::win::Job;
        // Kill-on-close: a session that is killed outright still takes this
        // call's tree with it, including a child the command left behind. Promotion clears the flag before the session lets go.
        match Job::create_named(launch.job.as_deref().unwrap_or_default(), true) {
            Some(job) => group.with_job(job),
            // A call whose tree is not in a Job Object could not be stopped
            // : refuse it instead of running it unreachable.
            None => {
                return Err(ToolOutcome::error(format!(
                    "cannot create a job object for the call's tree ({})",
                    launch.job.as_deref().unwrap_or_default()
                )));
            }
        }
    };
    #[cfg(unix)]
    process.stdout(std::process::Stdio::piped());
    group.configure(&mut process);
    // Registered *before* the process exists, so a `stop` that arrives while
    // the shim is being created still finds (and kills) it.
    ctx.running.insert(dir, group.clone());
    // A `stop` that hit the unused one was meant for the call.
    if unused.is_some_and(|unused| unused.group.is_killed()) {
        group.kill();
    }

    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(error) => {
            ctx.running.remove(dir);
            return Err(ToolOutcome::error(format!(
                "cannot start {}: {error}",
                ctx.shell[0]
            )));
        }
    };
    match child.id() {
        Some(pid) => {
            if let Err(error) = group.spawned(pid) {
                let _ = child.kill().await;
                ctx.running.remove(dir);
                return Err(ToolOutcome::error(error));
            }
        }
        None => {
            let _ = child.kill().await;
            ctx.running.remove(dir);
            return Err(ToolOutcome::error("the shim started without a pid"));
        }
    }
    // The group outlives the call: closing it here would kill a child the
    // command deliberately left running, and the session owns it anyway.
    ctx.keep_group(group.clone());
    // If this task is cancelled (a stop, a settling batch) the tree must not
    // outlive it: `armed` turns the group kill into a `Drop` guarantee.
    let guard = TreeGuard { group, armed: true };
    Ok((child, guard))
}

/// Resolves once, when the other end of `pipe` closes.
#[cfg(unix)]
async fn closed(pipe: &mut Option<tokio::process::ChildStdout>) {
    use tokio::io::AsyncReadExt as _;
    let Some(open) = pipe else {
        return std::future::pending().await;
    };
    while !matches!(open.read(&mut [0u8; 64]).await, Ok(0) | Err(_)) {}
    *pipe = None;
}

/// Wait for the shim to acknowledge the promotion in its status file, keeping the inline capture up to
/// date meanwhile.
async fn wait_for_promotion(
    bg_dir: &Path,
    id: &str,
    tail: &mut Tail,
    capture: &mut Capture,
    child: &mut tokio::process::Child,
) -> bool {
    let deadline = Instant::now() + bg::PROMOTE_ACK;
    loop {
        let status = bg::Status::read(&bg::status_path(bg_dir, id));
        // The acknowledgement is the flag in the status file.
        if status
            .as_ref()
            .map(|status| status.promoted)
            .unwrap_or(false)
        {
            return true;
        }
        // The command finished while we waited: there is nothing to hand over.
        if status
            .as_ref()
            .map(|status| status.settled())
            .unwrap_or(false)
        {
            return false;
        }
        if Instant::now() >= deadline {
            // One last look, so a shim that acknowledged at the edge of the
            // window is honoured instead of being demoted.
            return bg::Status::read(&bg::status_path(bg_dir, id))
                .map(|status| status.promoted)
                .unwrap_or(false);
        }
        if let Ok(Some(_)) = child.try_wait() {
            return bg::Status::read(&bg::status_path(bg_dir, id))
                .map(|status| status.promoted)
                .unwrap_or(false);
        }
        tail.drain_into(capture).await;
        tokio::time::sleep(bg::POLL).await;
    }
}

/// A group kill that happens even when the call's task is cancelled.
struct TreeGuard {
    group: ProcessGroup,
    armed: bool,
}

impl Drop for TreeGuard {
    fn drop(&mut self) {
        if self.armed {
            self.group.kill();
        }
    }
}

/// Reads the output file as it grows. The command holds the file directly, so this only has
/// to follow the offset — and a session that stops reading never blocks the command.
struct Tail {
    path: PathBuf,
    file: Option<File>,
}

impl Tail {
    fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            file: None,
        }
    }

    async fn drain_into(&mut self, capture: &mut Capture) {
        if self.file.is_none() {
            match File::open(&self.path).await {
                Ok(file) => self.file = Some(file),
                // The shim creates the file; a poll before that is not an error.
                Err(_) => return,
            }
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let mut buffer = [0u8; 8192];
        loop {
            match file.read(&mut buffer).await {
                Ok(0) => break,
                Ok(read) => capture.push(&buffer[..read]),
                // A truncated or replaced file is not the call's failure.
                Err(_) => break,
            }
        }
    }
}

//! `kelir bg`: run, list, read, wait for and cancel background jobs.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cli::args::{BgCommand, BgOutArgs, BgRunArgs, BgWaitArgs};
use crate::util::path_string;

use crate::features::bg::*;

// --------------------------------------------------------------------- the CLI

pub async fn cli(command: BgCommand) -> u8 {
    match command {
        BgCommand::Run(args) => run(args).await,
        BgCommand::Ls => ls(),
        BgCommand::Out(args) => out(args),
        BgCommand::Wait(args) => wait(args).await,
        BgCommand::Cancel(args) => cancel(&args.id).await,
    }
}

async fn run(args: BgRunArgs) -> u8 {
    let command = command_line(&args.command);
    if command.trim().is_empty() {
        eprintln!("kelir: bg run: no command");
        return 2;
    }
    // The same shell the session uses, from the same config.
    let shell = match crate::config::load(None) {
        Ok(cfg) => cfg.shell,
        Err(error) => {
            eprintln!("kelir: bg run: {error}");
            return 2;
        }
    };
    let dir = root();
    // With a session, the session starts the shim and mints everything the job is trusted with (id,
    // socket and token): none of it is ever returned to this process, which is a tool child.
    let id = if let Some(sock) = session_socket() {
        let spawn = SpawnRequest {
            dir: path_string(&dir),
            id: None,
            out: String::new(),
            cmd: command.clone(),
            shell,
            kind: KIND_JOB.to_string(),
            call: crate::envs::var("KELIR_CALL_ID")
                .map(|call| call.trim().to_string())
                .filter(|call| !call.is_empty()),
            job: None,
            sock: Some(sock.clone()),
            token: crate::ipc::trust::token_from_env(),
            cwd: std::env::current_dir().ok().map(|cwd| path_string(&cwd)),
            env: crate::envs::all(),
        };
        match spawned_by_session(&sock, &spawn).await {
            Ok(id) => id,
            Err(error) => {
                eprintln!("kelir: bg run: {error}");
                return 1;
            }
        }
    } else {
        let id = new_id();
        let out = out_path(&dir, &id);
        let shell_args: Vec<String> = shell.iter().skip(1).cloned().collect();
        let script_dir = job_dir(&dir, &id);
        let cmd_file = match crate::sys::shell::input(&command, &shell_args, &script_dir, &id) {
            Ok(crate::sys::shell::ShellInput::Argument(_)) => None,
            Ok(crate::sys::shell::ShellInput::Script { path, .. }) => Some(path),
            Err(error) => {
                eprintln!("kelir: bg run: {error}");
                return 1;
            }
        };
        let launch = Launch {
            dir: dir.clone(),
            id: id.clone(),
            out,
            cmd: command.clone(),
            cmd_file,
            shell,
            kind: KIND_JOB,
            // A job belongs to nobody: it outlives whatever started it.
            owner: None,
            call: None,
            job: Some(job_name("job", &id)),
            sock: None,
            // No session: the global `bg/` is not under one, so pass any session dir explicitly.
            session_dir: crate::envs::var_os("KELIR_SESSION_DIR")
                .map(PathBuf::from)
                .filter(|dir| !dir.as_os_str().is_empty()),
            token: None,
            env: None,
            cwd: std::env::current_dir().ok(),
        };
        if let Err(error) = start_shim(&launch).await {
            eprintln!("kelir: bg run: {error}");
            return 1;
        }
        id
    };

    // Wait for the shim to say the command is running (or already failed), so
    // the id and the pid are real when the model reads them.
    let status = await_first(&dir, &id, Duration::from_secs(10)).await;
    match status {
        Some(status) => {
            println!(
                "{} {}{}{}",
                status.id,
                status.state,
                status
                    .pid
                    .map(|pid| format!(" pid {pid}"))
                    .unwrap_or_default(),
                status
                    .exit_code
                    .map(|code| format!(" exit {code}"))
                    .unwrap_or_default()
            );
            if let Some(error) = &status.error {
                println!("error: {error}");
            }
            println!("out: {}", status.out);
            println!(
                "read: kelir bg out {} | wait: kelir bg wait {} | cancel: kelir bg cancel {}",
                status.id, status.id, status.id
            );
            if status.error.is_some() { 1 } else { 0 }
        }
        None => {
            eprintln!("kelir: bg run: the job did not start (no status file)");
            1
        }
    }
}

/// Ask the session to start this job's shim. The answer is the job's id and nothing else.
async fn spawned_by_session(sock: &str, spawn: &SpawnRequest) -> Result<String, String> {
    let args = serde_json::to_value(spawn)
        .map_err(|error| format!("cannot serialise the spawn request: {error}"))?;
    let request = crate::ipc::Request::new("bg-spawn", args, "job");
    let answer = crate::ipc::request_value(sock.trim(), &request)
        .await
        .map_err(|error| format!("cannot reach the session: {error}"))?;
    if !answer.ok {
        return Err(answer.error.unwrap_or_else(|| "the session refused".into()));
    }
    answer
        .state
        .as_ref()
        .and_then(|state| state.get("id"))
        .and_then(|id| id.as_str())
        .map(str::to_string)
        .ok_or_else(|| "the session answered without a job id".to_string())
}

/// The session socket this process inherited, if any.
fn session_socket() -> Option<String> {
    crate::envs::var("KELIR_SOCK")
        .map(|sock| sock.trim().to_string())
        .filter(|sock| !sock.is_empty())
}

async fn await_first(dir: &Path, id: &str, timeout: Duration) -> Option<Status> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(status) = Status::read(&status_path(dir, id)) {
            return Some(status);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// The command line the shell is given, from the words on `kelir bg run`'s own command line.
pub fn command_line(words: &[String]) -> String {
    if words.len() == 1 {
        return words[0].clone();
    }
    words
        .iter()
        .map(|word| quote_word(word))
        .collect::<Vec<_>>()
        .join(" ")
}

/// One word for a POSIX shell: bare when that is unambiguous, single-quoted
/// otherwise (`'` becomes `'\''`).
fn quote_word(word: &str) -> String {
    let safe = !word.is_empty()
        && word.chars().all(|ch| {
            ch.is_ascii_alphanumeric()
                || matches!(
                    ch,
                    '_' | '-' | '.' | '/' | ':' | '@' | '%' | '+' | ',' | '='
                )
        });
    if safe {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

fn ls() -> u8 {
    match write_job_list(&mut io::stdout().lock()) {
        Ok(()) => 0,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            eprintln!("kelir: bg ls: {error}");
            1
        }
    }
}

fn write_job_list(out: &mut impl Write) -> io::Result<()> {
    let dir = root();
    let jobs: Vec<Status> = list(&dir)
        .into_iter()
        .filter(|status| status.is_job())
        .collect();
    if jobs.is_empty() {
        writeln!(out, "no background jobs in {}", path_string(&dir))?;
        return out.flush();
    }
    for status in jobs {
        writeln!(
            out,
            "{}  {}  pid {}{}  {}{}",
            status.id,
            status.state,
            status
                .pid
                .map(|pid| pid.to_string())
                .unwrap_or_else(|| "-".into()),
            status
                .exit_code
                .map(|code| format!(" exit {code}"))
                .unwrap_or_default(),
            crate::util::truncate_chars(status.cmd.trim(), 60),
            if status.settled() {
                format!("  {}", status.finished.clone().unwrap_or_default())
            } else {
                String::new()
            }
        )?;
    }
    out.flush()
}

fn out(args: BgOutArgs) -> u8 {
    let Some((dir, status)) = find(&args.id) else {
        eprintln!("kelir: no background job `{}`", args.id);
        return 2;
    };
    let path = PathBuf::from(&status.out);
    if !args.follow {
        match std::fs::read(&path) {
            Ok(bytes) => {
                print!("{}", String::from_utf8_lossy(&bytes));
                0
            }
            Err(_) => 0,
        }
    } else {
        follow(&path, &status_path(&dir, &status.id), &dir)
    }
}

/// `--follow`: print the file as it grows, and stop once the job settled and nothing new arrived.
fn follow(path: &Path, status_file: &Path, dir: &Path) -> u8 {
    use std::io::{Read as _, Seek as _, Write as _};
    let mut offset = 0u64;
    let mut quiet = 0u32;
    loop {
        let mut wrote = false;
        if let Ok(mut file) = std::fs::File::open(path) {
            // A file that shrank (a truncated or replaced output) starts over
            // instead of seeking past its end and printing nothing for ever.
            if std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0) < offset {
                offset = 0;
            }
            if file.seek(std::io::SeekFrom::Start(offset)).is_ok() {
                let mut bytes = Vec::new();
                if file.read_to_end(&mut bytes).is_ok() && !bytes.is_empty() {
                    let _ = std::io::stdout().write_all(&bytes);
                    let _ = std::io::stdout().flush();
                    offset += bytes.len() as u64;
                    wrote = true;
                }
            }
        }
        if wrote {
            quiet = 0;
        } else {
            // Once the job settled and the file stopped growing for a few
            // polls, `--follow` is done — like `tail -f` with an end.
            let settled = Status::read(status_file)
                .map(|status| observed_in(dir, &status).settled())
                .unwrap_or(true);
            if settled {
                quiet += 1;
                if quiet > 4 {
                    return 0;
                }
            } else {
                quiet = 0;
            }
        }
        std::thread::sleep(POLL);
    }
}

async fn wait(args: BgWaitArgs) -> u8 {
    let Some((dir, status)) = find(&args.id) else {
        eprintln!("kelir: no background job `{}`", args.id);
        return 2;
    };
    let deadline = args
        .timeout
        .map(|secs| std::time::Instant::now() + Duration::from_secs(secs));
    let mut status = observed_in(&dir, &status);
    loop {
        if status.settled() {
            println!(
                "{} {} exit {}{}{}",
                status.id,
                status.state,
                status
                    .exit_code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "-".into()),
                status
                    .elapsed_secs()
                    .map(|secs| format!(" after {secs:.1}s"))
                    .unwrap_or_default(),
                // Why it ended if it did not end on its own (`lost`, a command
                // that never started).
                match status.state.as_str() {
                    STATE_LOST => status
                        .error
                        .as_ref()
                        .map(|error| format!(" ({error})"))
                        .unwrap_or_default(),
                    _ => String::new(),
                }
            );
            return 0;
        }
        if let Some(deadline) = deadline
            && std::time::Instant::now() >= deadline
        {
            eprintln!("kelir: bg wait: {} is still {}", status.id, status.state);
            return 1;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        status = match Status::read(&status_path(&dir, &args.id)) {
            // A shim that died while we waited is not a job that runs for ever
            // — unless a `cancel` is in flight for it.
            Some(status) => observed_in(&dir, &status),
            None => {
                eprintln!("kelir: bg wait: the status file of {} vanished", args.id);
                return 1;
            }
        };
    }
}

/// `cancel`: take the job's whole tree down and record it.
pub async fn cancel(id: &str) -> u8 {
    let Some((dir, _status)) = find(id) else {
        eprintln!("kelir: no background job `{id}`");
        return 2;
    };
    match cancel::cancel(&dir, id).await {
        Ok(done) => {
            println!("{done}");
            0
        }
        Err(refused) => {
            eprintln!("kelir: bg cancel: {}", refused.why);
            if refused.missing { 2 } else { 1 }
        }
    }
}

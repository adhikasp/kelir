use clap::Parser;
use std::process::ExitCode;

use kelir::main_cli::{Cli, Command, LsArgs, LsCommand};

/// Windows: stop children (and their children) from inheriting this process's own
/// stdout/stderr handles.
#[cfg(windows)]
fn close_handle_inheritance() {
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            let handle = GetStdHandle(id);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

#[cfg(not(windows))]
fn close_handle_inheritance() {}

/// Unix: let the commands that only print a report die quietly of SIGPIPE when
/// the reader goes away (`kelir docs | head`), like any other filter. Rust
/// starts every process with SIGPIPE ignored, so the first write to a closed
/// pipe would otherwise panic ("failed printing to stdout") and abort with a
/// core dump. Sessions, bg jobs and channels keep it ignored: a dead child or
/// socket there is an error to handle, not a reason to exit.
#[cfg(unix)]
fn die_quietly_on_closed_stdout(command: Option<&Command>) {
    if matches!(
        command,
        Some(
            Command::Docs(_)
                | Command::Doctor(_)
                | Command::Models(_)
                | Command::Replay(_)
                | Command::Observe(_)
                | Command::Ls(_)
                | Command::Peer(_)
        )
    ) {
        // SAFETY: restoring the default disposition of a signal, before any
        // other thread has been started by this command.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
}

#[cfg(not(unix))]
fn die_quietly_on_closed_stdout(_command: Option<&Command>) {}

fn main() -> ExitCode {
    close_handle_inheritance();
    let cli = Cli::parse();
    die_quietly_on_closed_stdout(cli.command.as_ref());
    // Only the interactive session can ask for a fresh process. The sentinel
    // shares its number with `kelir run --single-flight`'s "skipped, another run
    // is in flight" (both are `EX_TEMPFAIL`), and a job that re-execed itself on
    // every skip would never finish: the check is on the command, not the code.
    let interactive = matches!(cli.command, None | Some(Command::Tui(_)));
    let code = match Threads::of(cli.command.as_ref()) {
        Threads::None => run_now(cli),
        Threads::One => block_on(
            tokio::runtime::Builder::new_current_thread().enable_all(),
            run(cli),
        ),
        Threads::Few => block_on(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(SESSION_WORKERS)
                .enable_all(),
            run(cli),
        ),
    };
    if interactive && code == kelir::core::session::EXIT_RESTART {
        return relaunch();
    }
    ExitCode::from(code)
}

/// Worker threads of a session: the turn on one, and one more, so that a write
/// to disk or a long render does not hold up the socket. A session waits for
/// the network and for its tools; more threads only cost memory and start time.
const SESSION_WORKERS: usize = 2;

/// What a command needs to run. Starting one thread per core takes longer than
/// most of these commands do.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Threads {
    /// Reads files and prints: no runtime at all.
    None,
    /// Waits for one thing at a time: a runtime on this thread.
    One,
    /// A session: the turn, its socket and its tools at the same time.
    Few,
}

impl Threads {
    const fn of(command: Option<&Command>) -> Self {
        match command {
            Some(
                Command::Observe(_)
                | Command::Doctor(_)
                | Command::Docs(_)
                | Command::Replay(_)
                | Command::GateGuard(_)
                | Command::BgExec
                | Command::Ls(LsArgs {
                    command: Some(_), ..
                }),
            ) => Self::None,
            Some(
                Command::Ctl(_)
                | Command::Peer(_)
                | Command::Attach(_)
                | Command::Bg(_)
                | Command::Mcp(_)
                | Command::Brief(_)
                | Command::Ls(_)
                | Command::Kill(_)
                | Command::Auth(_)
                | Command::Models(_)
                | Command::BgShim(_)
                | Command::BgWarm,
            ) => Self::One,
            _ => Self::Few,
        }
    }
}

fn block_on(
    builder: &mut tokio::runtime::Builder,
    command: impl std::future::Future<Output = u8>,
) -> u8 {
    match builder.build() {
        Ok(runtime) => runtime.block_on(command),
        Err(error) => {
            eprintln!("kelir: cannot start: {error}");
            1
        }
    }
}

/// Start a fresh `kelir` in this process's place, with the same arguments minus
/// `--resume`. The new process gets this terminal, this working directory and
/// this environment; nothing is kept in memory.
///
/// On Unix the new session takes this process over with `exec`: one process, one
/// owner of the terminal, so a `/new` leaves nothing behind and the terminal is
/// never held by a parent that is waiting. Windows has no `exec`, so there the
/// parent waits for the child and returns its code.
fn relaunch() -> ExitCode {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            eprintln!("kelir: cannot find this binary to start a new session: {error}");
            return ExitCode::FAILURE;
        }
    };
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let mut command = kelir::sys::runner::std_command(&exe);
    command.args(without_resume(&args));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let error = command.exec();
        eprintln!("kelir: cannot start a new session: {error}");
        ExitCode::FAILURE
    }
    #[cfg(not(unix))]
    match command.status() {
        Ok(status) => status.code().map_or(ExitCode::FAILURE, |code| {
            ExitCode::from((code & 0xff) as u8)
        }),
        Err(error) => {
            eprintln!("kelir: cannot start a new session: {error}");
            ExitCode::FAILURE
        }
    }
}

/// `args` without `--resume <id>` and `--resume=<id>`.
fn without_resume(args: &[std::ffi::OsString]) -> Vec<std::ffi::OsString> {
    let mut out = Vec::with_capacity(args.len());
    let mut skip = false;
    for arg in args {
        let text = arg.to_string_lossy();
        if skip {
            skip = false;
            continue;
        }
        if text == "--resume" || text == "-r" {
            skip = true;
            continue;
        }
        if text.starts_with("--resume=") {
            continue;
        }
        out.push(arg.clone());
    }
    out
}

/// The commands of [`Threads::None`].
fn run_now(cli: Cli) -> u8 {
    match cli.command {
        Some(Command::Observe(args)) => kelir::ipc::observe::cli(&args),
        Some(Command::Ls(LsArgs {
            command: Some(command),
            ..
        })) => match command {
            LsCommand::Sessions(a) => kelir::features::names::sessions_ls(&a),
            LsCommand::Rename(a) => kelir::features::names::sessions_rename(&a),
            LsCommand::Forget(a) => kelir::features::names::sessions_forget(&a),
        },
        Some(Command::BgExec) => kelir::features::bg::exec_main(),
        Some(Command::Doctor(args)) => kelir::ipc::doctor::doctor(args),
        Some(Command::Docs(args)) => kelir::docs::cli(&args),
        Some(Command::Replay(args)) => kelir::ipc::replay::replay(&args),
        #[cfg(unix)]
        Some(Command::GateGuard(args)) => {
            kelir::features::gates::reap::guard_main(args.parent, args.group, &args.token, args.ttl)
        }
        _ => misplaced(),
    }
}

/// A command that [`Threads::of`] and the two lists below do not agree on. It did nothing, so it must
/// not look like a success.
fn misplaced() -> u8 {
    eprintln!("kelir: this command has no implementation where it was sent (a bug in kelir)");
    1
}

/// Every other command.
async fn run(cli: Cli) -> u8 {
    match cli.command {
        Some(Command::Run(args)) => kelir::core::session::run(args).await,
        // Flags before the subcommand fill in what it did not set.
        Some(Command::Tui(args)) => kelir::core::session::tui(args.with_fallback(cli.tui)).await,
        Some(Command::Ctl(args)) => kelir::ipc::ctl::ctl(args).await,
        Some(Command::Peer(args)) => kelir::ipc::peer::peer(args).await,
        Some(Command::Attach(args)) => kelir::ipc::attach::run(args).await,
        Some(Command::View(args)) => kelir::core::session::view(args).await,
        Some(Command::Bg(args)) => kelir::features::bg::cli(args.command).await,
        Some(Command::Mcp(args)) => kelir::features::mcp::cli::run(args.words).await,
        Some(Command::Brief(args)) => kelir::features::children::cli::brief(args).await,
        Some(Command::Ls(args)) => kelir::features::children::cli::ls(args).await,
        Some(Command::Kill(args)) => kelir::features::children::cli::kill(args).await,
        Some(Command::Channel(args)) => kelir::features::channel::run(args).await,
        Some(Command::ChildHost) => kelir::core::session::child_host().await,
        Some(Command::Auth(args)) => {
            use kelir::{main_cli::AuthCommand, provider::siwc};
            let result = match args.command {
                AuthCommand::Login {
                    no_browser,
                    add,
                    account,
                } => siwc::login_account(!no_browser, account.as_deref(), add)
                    .await
                    .map(|()| String::new()),
                AuthCommand::Status => siwc::status(),
                AuthCommand::Logout => siwc::logout()
                    .await
                    .map(|()| "Signed out of ChatGPT in Kelir.".into()),
            };
            match result {
                Ok(message) => {
                    if !message.is_empty() {
                        println!("{message}");
                    }
                    0
                }
                Err(error) => {
                    eprintln!("kelir: {error}");
                    1
                }
            }
        }
        Some(Command::Models(args)) => kelir::ipc::models::models(args).await,
        Some(Command::BgShim(args)) => kelir::features::bg::shim_main(args).await,
        Some(Command::BgWarm) => kelir::features::bg::warm_main().await,
        // Taken by `run_now`.
        Some(
            Command::Observe(_)
            | Command::Doctor(_)
            | Command::Docs(_)
            | Command::Replay(_)
            | Command::GateGuard(_)
            | Command::BgExec,
        ) => misplaced(),
        // `kelir` with no subcommand is the interactive session.
        None => kelir::core::session::tui(cli.tui).await,
    }
}

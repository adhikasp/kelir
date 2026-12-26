//! The shim's command line. The session (or a warm spare) writes it and the shim reads it, so both
//! ends of that private protocol live here.

use std::path::PathBuf;

use clap::Args;

/// `kelir bg run`. Everything it needs is in its arguments, so a shim is a
/// self-contained, detachable process.
#[derive(Debug, Args, Clone)]
pub struct BgShimArgs {
    /// The root (`calls/` or the global `bg/`); this job owns one directory below it.
    #[arg(long, value_name = "DIR")]
    pub dir: PathBuf,
    /// The job id (also the status file's stem).
    #[arg(long, value_name = "ID")]
    pub id: String,
    /// The file the command's stdout and stderr go to.
    #[arg(long, value_name = "FILE")]
    pub out: PathBuf,
    /// The command, as one shell command line. Ignored when `cmd_file` is
    /// given: a command past the Windows command-line limit travels as a file
    /// and never on this process's own argv.
    #[arg(
        long,
        value_name = "CMD",
        allow_hyphen_values = true,
        default_value = ""
    )]
    pub cmd: String,
    /// A file holding the command (`--cmd` is then empty). The session writes
    /// it for a command too long to pass as an argument.
    #[arg(long, value_name = "FILE")]
    pub cmd_file: Option<PathBuf>,
    /// The shell program (`bash`).
    #[arg(long, value_name = "PROGRAM")]
    pub shell: String,
    /// An argument of the shell's argv, before the command (`-c`).
    #[arg(long = "shell-arg", value_name = "ARG", allow_hyphen_values = true)]
    pub shell_args: Vec<String>,
    /// `job` (`kelir bg run`) or `call` (a bash call's command).
    #[arg(long, value_name = "KIND", default_value = "job")]
    pub kind: String,
    /// The pid of the session that owns this call: if it dies without
    /// promoting the call, the shim takes the tree down.
    #[arg(long, value_name = "PID")]
    pub owner: Option<u32>,
    /// The provider call id of the bash call that started this job.
    #[arg(long, value_name = "CALL_ID")]
    pub call: Option<String>,
    /// The Windows job object the call's tree lives in.
    #[arg(long, value_name = "NAME")]
    pub job: Option<String>,
    /// The session socket, exported to the command as `KELIR_SOCK`.
    #[arg(long, value_name = "ADDRESS")]
    pub sock: Option<String>,
    /// The owning session dir, for a job whose root is not below a session.
    #[arg(long, value_name = "DIR")]
    pub session_dir: Option<std::path::PathBuf>,
}

/// Parse the words after `kelir bg-shim`, as a spare process gets them over its pipe.
pub fn parse(words: Vec<String>) -> Option<BgShimArgs> {
    #[derive(clap::Parser)]
    struct Shim {
        #[command(flatten)]
        args: BgShimArgs,
    }
    let argv = std::iter::once("bg-shim".to_string()).chain(words);
    <Shim as clap::Parser>::try_parse_from(argv)
        .ok()
        .map(|shim| shim.args)
}

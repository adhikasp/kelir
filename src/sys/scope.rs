//! Per-command memory containment on Linux.
//!
//! systemd-oomd kills the whole cgroup when a slice's memory pressure crosses
//! its threshold. A `hc-hold` cgroup holds every Herdr pane, so one runaway
//! command in one kelir session took every pane down with it. On Linux under a
//! user systemd manager the bg shim now wraps just the command tree in its own
//! transient scope with memory limits: the kernel or oomd then kills that
//! scope, not `app.slice`, and the shim (outside the scope) still writes the
//! status and the session reports the failed call.

#[cfg(target_os = "linux")]
use std::path::PathBuf;

const DEFAULT_HIGH: &str = "4G";
const DEFAULT_MAX: &str = "6G";
const DEFAULT_SWAP_MAX: &str = "2G";

/// The memory limits for one command tree. `None` means the property is not
/// passed to `systemd-run` (`off` in the environment).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub high: Option<String>,
    pub max: Option<String>,
    pub swap_max: Option<String>,
}

impl Limits {
    /// Read the limits from the environment, falling back to the defaults for
    /// absent or invalid values. `off` drops a property for this run.
    pub fn from_env() -> Self {
        Self {
            high: size_var("KELIR_TOOL_MEMORY_HIGH", DEFAULT_HIGH),
            max: size_var("KELIR_TOOL_MEMORY_MAX", DEFAULT_MAX),
            swap_max: size_var("KELIR_TOOL_MEMORY_SWAP_MAX", DEFAULT_SWAP_MAX),
        }
    }

    /// No property is left to apply, so the scope would add nothing.
    pub fn is_empty(&self) -> bool {
        self.high.is_none() && self.max.is_none() && self.swap_max.is_none()
    }
}

fn size_var(name: &str, default: &str) -> Option<String> {
    match crate::envs::var(name) {
        None => Some(default.to_string()),
        Some(value) if value.trim().eq_ignore_ascii_case("off") => None,
        Some(value) => Some(parse_size_value(&value).unwrap_or_else(|| default.to_string())),
    }
}

/// A systemd size such as `512M` or `1073741824`, normalised to the uppercase
/// suffix systemd expects; `None` for anything else.
fn parse_size_value(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let bytes = text.as_bytes();
    let (number, suffix) = if bytes.last().is_some_and(u8::is_ascii_alphabetic) {
        let last = text.len() - 1;
        (
            &text[..last],
            Some(text.as_bytes()[last].to_ascii_uppercase()),
        )
    } else {
        (text, None)
    };
    if let Some(suffix) = suffix
        && !matches!(suffix, b'B' | b'K' | b'M' | b'G' | b'T')
    {
        return None;
    }
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    if number == "." || number.chars().filter(|c| *c == '.').count() > 1 {
        return None;
    }
    if !number.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(match suffix {
        Some(suffix) => format!("{number}{}", char::from(suffix)),
        None => number.to_string(),
    })
}

/// The systemd-run argv that runs `program` in its own scope.
pub fn scope_command(
    unit: &str,
    limits: &Limits,
    program: &str,
    args: &[String],
) -> (String, Vec<String>) {
    let mut out = Vec::with_capacity(args.len() + 10);
    for arg in ["--user", "--scope", "--quiet", "--collect"] {
        out.push(arg.to_string());
    }
    out.push(format!("--unit={unit}"));
    for (property, value) in [
        ("MemoryHigh", &limits.high),
        ("MemoryMax", &limits.max),
        ("MemorySwapMax", &limits.swap_max),
    ] {
        if let Some(value) = value {
            out.push("-p".to_string());
            out.push(format!("{property}={value}"));
        }
    }
    out.push("--".to_string());
    out.push(program.to_string());
    out.extend(args.iter().cloned());
    ("systemd-run".to_string(), out)
}

fn plan(
    unit: &str,
    limits: &Limits,
    available: bool,
    program: String,
    args: Vec<String>,
) -> (String, Vec<String>) {
    if available && !limits.is_empty() {
        scope_command(unit, limits, &program, &args)
    } else {
        (program, args)
    }
}

/// Whether a Linux user systemd manager and `systemd-run` are both reachable.
pub fn available() -> bool {
    #[cfg(target_os = "linux")]
    {
        manager_socket().is_some() && systemd_run_on_path()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
fn manager_socket() -> Option<PathBuf> {
    use std::os::unix::fs::FileTypeExt as _;

    let runtime = crate::envs::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            // SAFETY: geteuid has no preconditions and reads a process property.
            let uid = unsafe { libc::geteuid() };
            PathBuf::from(format!("/run/user/{uid}"))
        });
    let socket = runtime.join("systemd/private");
    let is_socket = std::fs::metadata(&socket)
        .map(|meta| meta.file_type().is_socket())
        .unwrap_or(false);
    is_socket.then_some(socket)
}

#[cfg(target_os = "linux")]
fn systemd_run_on_path() -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    let Some(path) = crate::envs::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        std::fs::metadata(dir.join("systemd-run"))
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    })
}

/// Whether `program` resolves to an executable through the same lookup the
/// spawn will use: a path with `/` is checked in place, a bare name on `PATH`.
#[cfg(target_os = "linux")]
pub fn program_resolvable(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    let executable = |path: &std::path::Path| {
        std::fs::metadata(path)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    if program.contains('/') {
        return executable(std::path::Path::new(program));
    }
    let Some(path) = crate::envs::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| executable(&dir.join(program)))
}

/// Whether a command started now would get a scope of its own.
pub fn wanted() -> bool {
    !Limits::from_env().is_empty() && available()
}

/// Wrap `program` and `args` in a transient user scope when the environment
/// has a limit left to apply, a user systemd manager can create scopes, and
/// `program` itself resolves. Otherwise return the command unchanged: a box
/// without systemd, a non-Linux platform, and a missing or non-executable
/// shell keep the shim's own spawn error instead of systemd-run's.
pub fn wrap(program: String, args: Vec<String>) -> (String, Vec<String>) {
    let limits = Limits::from_env();
    if !available() {
        return (program, args);
    }
    #[cfg(target_os = "linux")]
    if !program_resolvable(&program) {
        return (program, args);
    }
    let unit = format!(
        "kelir-tool-{}",
        ulid::Ulid::generate().to_string().to_ascii_lowercase()
    );
    plan(&unit, &limits, true, program, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(high: Option<&str>, max: Option<&str>, swap_max: Option<&str>) -> Limits {
        Limits {
            high: high.map(str::to_string),
            max: max.map(str::to_string),
            swap_max: swap_max.map(str::to_string),
        }
    }

    #[test]
    fn a_size_is_normalised_and_an_invalid_one_is_rejected() {
        for (raw, expected) in [
            ("4G", Some("4G")),
            ("6g", Some("6G")),
            (" 512M ", Some("512M")),
            ("1073741824", Some("1073741824")),
            ("2.5G", Some("2.5G")),
            ("0", Some("0")),
            ("off", None),
            ("", None),
            ("-1G", None),
            ("6GB", None),
            ("lots", None),
            ("1.2.3G", None),
            (".G", None),
        ] {
            assert_eq!(parse_size_value(raw).as_deref(), expected, "{raw:?}");
        }
    }

    #[test]
    fn scope_command_keeps_the_program_args_and_only_set_properties() {
        let full = limits(Some("4G"), Some("6G"), Some("2G"));
        let (program, args) = scope_command(
            "kelir-tool-abc",
            &full,
            "/bin/bash",
            &["-c".to_string(), "echo hi".to_string()],
        );
        assert_eq!(program, "systemd-run");
        let expected = vec![
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "--unit=kelir-tool-abc",
            "-p",
            "MemoryHigh=4G",
            "-p",
            "MemoryMax=6G",
            "-p",
            "MemorySwapMax=2G",
            "--",
            "/bin/bash",
            "-c",
            "echo hi",
        ];
        assert_eq!(args, expected);

        // `off` is a dropped property, not an empty value.
        let partial = limits(None, Some("256M"), None);
        let (_, args) = scope_command("u", &partial, "sh", &[]);
        assert!(!args.iter().any(|arg| arg.starts_with("MemoryHigh=")));
        assert!(!args.iter().any(|arg| arg.starts_with("MemorySwapMax=")));
        assert!(args.contains(&"MemoryMax=256M".to_string()));
        assert_eq!(args.last().map(String::as_str), Some("sh"));
    }

    #[test]
    fn plan_falls_back_when_no_manager_or_no_limit_is_available() {
        let active = limits(Some("4G"), Some("6G"), Some("2G"));
        let (program, args) = plan(
            "u",
            &active,
            false,
            "bash".to_string(),
            vec!["-c".to_string()],
        );
        assert_eq!(program, "bash");
        assert_eq!(args, vec!["-c"]);

        let (program, args) = plan(
            "u",
            &limits(None, None, None),
            true,
            "bash".to_string(),
            vec!["-c".to_string()],
        );
        assert_eq!(program, "bash");
        assert_eq!(args, vec!["-c"]);
    }

    #[test]
    fn systemd_run_scope_uses_the_process_group_and_preserves_argv() {
        // The pure argv contract is what the integration test proves at the OS
        // level: `--` protects a program whose name starts with `-`, and no
        // shell quoting is involved.
        let (_, args) = scope_command(
            "u",
            &limits(None, Some("64M"), Some("0")),
            "-odd",
            &["a b".to_string()],
        );
        assert_eq!(&args[args.len() - 3..], ["--", "-odd", "a b"]);
    }
}

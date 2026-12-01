//! Per-OS state and config directories.
//! State: `%LOCALAPPDATA%\kelir` (Windows), `~/Library/Application Support/kelir` (macOS),
//! `$XDG_STATE_HOME/kelir` or `~/.local/state/kelir` (Linux).
//! Config: `%APPDATA%\kelir` (Windows), the same Application Support dir (macOS),
//! `$XDG_CONFIG_HOME/kelir` or `~/.config/kelir` (Linux).

use std::path::{Path, PathBuf};

fn env_path(var: &str) -> Option<PathBuf> {
    crate::envs::var_os(var)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

pub fn home() -> PathBuf {
    env_path("KELIR_HOME").unwrap_or_else(|| {
        // `std::env::home_dir` is un-deprecated (1.87) and has a Unix fallback (1.90): it is the OS's answer,
        // not a hand-rolled env lookup.
        std::env::home_dir().unwrap_or_else(|| PathBuf::from("."))
    })
}

/// Root of all kelir state (`sessions/<id>/…` lives below it).
pub fn state_dir() -> PathBuf {
    if let Some(p) = env_path("KELIR_STATE_DIR") {
        return p;
    }
    let home = home();
    if cfg!(windows) {
        env_path("LOCALAPPDATA")
            .unwrap_or_else(|| home.join("AppData").join("Local"))
            .join("kelir")
    } else if cfg!(target_os = "macos") {
        home.join("Library")
            .join("Application Support")
            .join("kelir")
    } else {
        env_path("XDG_STATE_HOME")
            .unwrap_or_else(|| home.join(".local").join("state"))
            .join("kelir")
    }
}

/// Directory holding the machine-level `config.toml` and `prompt.md`.
pub fn config_dir() -> PathBuf {
    if let Some(p) = env_path("KELIR_CONFIG_DIR") {
        return p;
    }
    let home = home();
    if cfg!(windows) {
        env_path("APPDATA")
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("kelir")
    } else if cfg!(target_os = "macos") {
        home.join("Library")
            .join("Application Support")
            .join("kelir")
    } else {
        env_path("XDG_CONFIG_HOME")
            .unwrap_or_else(|| home.join(".config"))
            .join("kelir")
    }
}

pub fn machine_config_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn sessions_dir() -> PathBuf {
    state_dir().join("sessions")
}

/// Directory for calls that have no session: `kelir bg run` from a plain shell and
/// one-shot `kelir mcp`. Session calls use [`calls_dir`] instead, so both kinds of
/// call have exactly one directory per call, with the same shape.
pub fn global_calls_dir() -> PathBuf {
    state_dir().join(CALLS)
}

/// The directory of one session-less call (`bg_<ulid>` or `mcp_<ulid>`).
pub fn global_call_dir(id: &str) -> PathBuf {
    global_calls_dir().join(id)
}

/// Where the running channel driver writes its live status snapshot: beside its
/// documented `spool/`, in the one channel directory. `kelir ctl status` reads it.
/// `spool/status.json`, or `spool/status@<key>.json` for a keyed driver.
pub fn channel_status_path_in(state: &Path, key: &str) -> PathBuf {
    state.join("spool").join(status_stem(key))
}

/// The status file name for a driver key: unkeyed keeps the documented name.
pub fn status_stem(key: &str) -> String {
    if key.is_empty() {
        "status.json".to_string()
    } else {
        format!("status@{key}.json")
    }
}

/// `<state>/sessions/<id>`.
pub fn session_dir(id: &str) -> PathBuf {
    sessions_dir().join(id)
}

const CALLS: &str = "calls";

/// All per-call artefacts: `<session>/calls/`. Every tool, MCP, background and child call
/// owns one directory below this, from `call_started` to the final `call_settled`.
pub fn calls_dir(session_dir: &Path) -> PathBuf {
    session_dir.join(CALLS)
}

/// A call's directory: `<session>/calls/<call-id>/` (bash, edit, MCP and bg alike).
pub fn call_dir(session_dir: &Path, id: &str) -> PathBuf {
    calls_dir(session_dir).join(id)
}

const SCRATCH: &str = "scratch";

/// The session's own scratch directory: `<session>/scratch/`, where a model puts
/// throwaway scripts and notes instead of the working tree. The system prompt
/// names it, so it is created with the session; nothing in kelir reads it.
pub fn scratch_dir(session_dir: &Path) -> PathBuf {
    session_dir.join(SCRATCH)
}

/// Create a directory only the user can reach: mode 0700 on Unix, where a umask like `002` would
/// otherwise make the session log and its socket group-readable.
pub fn create_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
        // `DirBuilder::mode` is filtered by the umask; an explicit chmod is not.
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(path)?;
    Ok(())
}

/// Session ids on disk, newest first. ULIDs sort by time, so the directory
/// names sort into creation order.
pub fn sessions_newest_first() -> Vec<String> {
    sessions_newest_first_in(&sessions_dir())
}

pub fn sessions_newest_first_in(base: &Path) -> Vec<String> {
    let mut ids: Vec<String> = std::fs::read_dir(base)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("ses_"))
        .collect();
    ids.sort();
    ids.reverse();
    ids
}

/// Resolve `kelir ctl <session>`: an exact id, a unique prefix, or `latest`.
pub fn session_candidates(spec: &str) -> Result<Vec<String>, String> {
    session_candidates_in(&sessions_dir(), spec)
}

pub fn session_candidates_in(base: &Path, spec: &str) -> Result<Vec<String>, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("no session given (an id, a unique prefix, or `latest`)".into());
    }
    let all = sessions_newest_first_in(base);
    if spec == "latest" {
        let Some(newest) = all.first() else {
            return Err(format!("no sessions yet in {}", base.display()));
        };
        // `latest` is the newest session and only that one: `latest end` on a
        // dead newest session reports it dead instead of killing an older one.
        return Ok(vec![newest.clone()]);
    }
    if all.iter().any(|id| id == spec) {
        return Ok(vec![spec.to_string()]);
    }
    let matches: Vec<String> = all
        .iter()
        .filter(|id| id.starts_with(spec))
        .cloned()
        .collect();
    match matches.len() {
        0 => Err(format!("no session matches `{spec}`")),
        _ => Ok(matches),
    }
}

/// Resolve `kelir run --resume <spec>`: an exact id, a unique prefix, or `latest`
/// (the newest session, dead or alive — resuming is how a dead one continues).
pub fn resolve_session(spec: &str) -> Result<String, String> {
    resolve_session_in(&sessions_dir(), spec)
}

pub fn resolve_session_in(base: &Path, spec: &str) -> Result<String, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("no session given (an id, a unique prefix, or `latest`)".into());
    }
    let all = sessions_newest_first_in(base);
    if spec == "latest" {
        return all
            .first()
            .cloned()
            .ok_or_else(|| format!("no sessions yet in {}", base.display()));
    }
    if all.iter().any(|id| id == spec) {
        return Ok(spec.to_string());
    }
    let matches: Vec<&String> = all.iter().filter(|id| id.starts_with(spec)).collect();
    match matches.len() {
        0 => Err(format!("no session matches `{spec}`")),
        1 => Ok(matches[0].clone()),
        count => Err(format!(
            "`{spec}` matches {count} sessions; give more of the id"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_sessions(name: &str, ids: &[&str]) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("kelir-paths-{}-{name}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        for id in ids {
            std::fs::create_dir_all(dir.join(id)).unwrap();
        }
        dir
    }

    #[test]
    fn state_dir_ends_with_kelir_or_override() {
        let dir = state_dir();
        assert!(dir.is_absolute() || dir.starts_with("."));
        if crate::envs::var_os("KELIR_STATE_DIR").is_none() {
            assert_eq!(dir.file_name().unwrap(), "kelir");
        }
    }

    #[test]
    fn resume_resolves_one_session_and_refuses_an_ambiguous_prefix() {
        let base = temp_sessions("resume", &["ses_aaa1", "ses_aaa2", "ses_bbb"]);
        assert_eq!(
            resolve_session_in(&base, "ses_bbb").unwrap(),
            "ses_bbb".to_string()
        );
        assert_eq!(
            resolve_session_in(&base, "ses_b").unwrap(),
            "ses_bbb".to_string()
        );
        assert_eq!(
            resolve_session_in(&base, "latest").unwrap(),
            "ses_bbb".to_string()
        );
        let error = resolve_session_in(&base, "ses_aaa").unwrap_err();
        assert!(error.contains("matches 2 sessions"), "{error}");
        assert!(resolve_session_in(&base, "ses_zzz").is_err());
        assert!(resolve_session_in(&base, " ").is_err());
        let empty = temp_sessions("resume-empty", &[]);
        assert!(resolve_session_in(&empty, "latest").is_err());

        // Exact ids win over a prefix; a prefix resolves newest first; `latest` takes only the
        // newest session; an unknown spec is an error.
        let order = temp_sessions("order", &["ses_01a", "ses_03c", "ses_02b"]);
        assert_eq!(
            sessions_newest_first_in(&order),
            vec![
                "ses_03c".to_string(),
                "ses_02b".to_string(),
                "ses_01a".to_string()
            ]
        );
        assert_eq!(
            session_candidates_in(&order, "ses_01a").unwrap(),
            vec!["ses_01a".to_string()]
        );
        let prefix = temp_sessions("prefix", &["ses_aaa1", "ses_aaa2", "ses_bbb"]);
        assert_eq!(
            session_candidates_in(&prefix, "ses_aaa").unwrap(),
            vec!["ses_aaa2".to_string(), "ses_aaa1".to_string()]
        );
        assert_eq!(
            session_candidates_in(&order, "latest").unwrap(),
            vec!["ses_03c".to_string()]
        );
        for bad in ["ses_zzz", "  "] {
            assert!(
                session_candidates_in(&order, bad).is_err(),
                "{bad} should not resolve"
            );
        }
        // Every session's files stay under the sessions tree.
        assert!(
            session_dir("ses_test").ends_with("sessions/ses_test")
                || session_dir("ses_test").ends_with("sessions\\ses_test")
        );
        let session = Path::new("state").join("sessions").join("ses_1");
        assert_eq!(calls_dir(&session), session.join("calls"));
        assert_eq!(call_dir(&session, "12-3-2"), session.join("calls/12-3-2"));
    }
}

/// At most this many gate processes are alive in one process at any moment.
pub const MAX_LIVE: usize = 8;

/// A child session (a descendant of the root) may have at most this many gate processes alive.
pub const MAX_LIVE_CHILD: usize = 2;

/// The most gate processes one root and all its live descendants can have alive.
pub const fn root_bound(max_live_children: usize) -> usize {
    MAX_LIVE + max_live_children * MAX_LIVE_CHILD
}

/// The cap that applies to this process (set once by a child session).
static CAP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(MAX_LIVE);

/// A session that is a child lowers its cap to [`MAX_LIVE_CHILD`].
pub fn limit_for_child() {
    CAP.store(MAX_LIVE_CHILD, std::sync::atomic::Ordering::SeqCst);
}

static LIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn live() -> usize {
    LIVE.load(std::sync::atomic::Ordering::SeqCst)
}

/// One of the [`MAX_LIVE`] slots; released on drop, whatever happened.
pub(crate) struct Slot;

impl Slot {
    pub(crate) fn take() -> Result<Slot, String> {
        use std::sync::atomic::Ordering::SeqCst;
        let mut now = LIVE.load(SeqCst);
        loop {
            let cap = CAP.load(SeqCst);
            if now >= cap {
                return Err(format!(
                    "{cap} gates are already running; this run was skipped"
                ));
            }
            match LIVE.compare_exchange(now, now + 1, SeqCst, SeqCst) {
                Ok(_) => return Ok(Slot),
                Err(seen) => now = seen,
            }
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A kelir started by a gate (`KELIR_GATE_EVENT` is in its environment) runs
/// no gates of its own: a gate never triggers gates.
pub fn started_by_a_gate(marker: Option<&str>) -> bool {
    marker.is_some_and(|value| !value.trim().is_empty())
}

#[cfg(test)]
mod tests {
    #[allow(unused_imports)]
    use super::*;
    use crate::features::gates::*;
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::time::Duration;

    fn def(event: Event, command: &str) -> GateDef {
        GateDef {
            name: name_from_command(command),
            event,
            command: command.to_string(),
            builtin: None,
            options: toml::Table::new(),
            tools: Vec::new(),
            env: BTreeMap::new(),
            origin: "test".into(),
        }
    }

    #[allow(dead_code)]
    fn runner(dir: &Path, defs: Vec<GateDef>) -> Runner {
        std::fs::create_dir_all(dir).unwrap();
        Runner::new(
            defs,
            crate::config::default_shell(),
            dir.to_path_buf(),
            "ses_test".into(),
            dir.to_path_buf(),
        )
        .with_timeout(Duration::from_secs(20))
    }
    // ------------------------------------------------ process sweep

    /// under a POSIX shell on Windows the `/C` of `cmd /C` must survive MSYS.
    #[test]
    fn a_cmd_line_is_adapted_to_a_posix_shell_on_windows_only() {
        let line = script_command(Path::new("C:/g/turn_end.cmd"));
        assert_eq!(line, "cmd /C \"C:/g/turn_end.cmd\"");
        let bash = adapt_for_shell(&line, "C:/Program Files/Git/bin/bash.exe");
        if cfg!(windows) {
            assert_eq!(bash, "cmd //C \"C:/g/turn_end.cmd\"");
            assert_eq!(
                adapt_for_shell("CMD.EXE /c x.bat", "sh"),
                "CMD.EXE //C x.bat"
            );
        } else {
            assert_eq!(bash, line);
        }
        // cmd and PowerShell take `/C` as is; other commands are never touched.
        assert_eq!(adapt_for_shell(&line, "C:/Windows/System32/cmd.exe"), line);
        assert_eq!(adapt_for_shell(&line, "pwsh"), line);
        assert_eq!(adapt_for_shell("python x.py /C", "bash"), "python x.py /C");
    }

    #[test]
    fn project_gates_are_recognised_and_dropped_when_untrusted() {
        let mut project = def(Event::TurnEnd, "echo a");
        project.origin = "project config".into();
        let mut skill = def(Event::TurnEnd, "echo b");
        skill.origin = "project skill watch".into();
        let machine = def(Event::TurnEnd, "echo c");
        assert!(is_project_gate(&project) && is_project_gate(&skill) && !is_project_gate(&machine));
        let all = vec![project, skill, machine];
        let mut notes = Vec::new();
        let kept = apply_trust(all.clone(), false, &mut notes);
        assert_eq!(kept.len(), 1);
        assert_eq!(notes.len(), 2, "{notes:?}");
        let mut none = Vec::new();
        assert_eq!(apply_trust(all, true, &mut none).len(), 3);
        assert!(none.is_empty());
    }

    #[test]
    fn a_trusted_directory_covers_what_is_under_it_and_nothing_beside_it() {
        let root = tempfile::tempdir().unwrap();
        let inside = root.path().join("a").join("b");
        std::fs::create_dir_all(&inside).unwrap();
        let beside = root.path().join("a-other");
        std::fs::create_dir_all(&beside).unwrap();
        let trusted = vec![root.path().join("a")];
        assert!(project_trusted(&inside, &trusted));
        assert!(project_trusted(&root.path().join("a"), &trusted));
        assert!(!project_trusted(&beside, &trusted));
        assert!(!project_trusted(&inside, &[]));
    }
}

//! Stopping a job: take its whole tree down, then record that it was cancelled. The answer is a
//! sentence, so `kelir bg cancel` and the session's `cancel` verb say the same thing.

use std::path::{Path, PathBuf};

use super::*;

/// Why a cancel did not go through; `missing` tells "no such job" from "could not stop it".
#[derive(Debug)]
pub struct Refused {
    pub missing: bool,
    pub why: String,
}

impl Refused {
    fn because(why: impl Into<String>) -> Self {
        Self {
            missing: false,
            why: why.into(),
        }
    }
}

/// Stop one job in one job root.
pub async fn cancel(dir: &Path, id: &str) -> Result<String, Refused> {
    let Some(status) = Status::read(&status_path(dir, id)) else {
        return Err(Refused {
            missing: true,
            why: format!("no background job `{id}`"),
        });
    };
    let status = observed_in(dir, &status);
    if status.settled() {
        if status.state == STATE_LOST {
            return stop_lost(&status).map_err(Refused::because);
        }
        return Ok(format!(
            "{} {} (nothing to cancel)",
            status.id, status.state
        ));
    }
    // Only a pid that is provably the shim is signalled.
    if shim_identity(&status) != ShimIdentity::Same {
        return Err(Refused::because(format!(
            "{}: this platform cannot report process start times, so pid {} cannot be proved to \
             be the job's shim; nothing was signalled",
            status.id,
            status.shim.map(|pid| pid.to_string()).unwrap_or_default()
        )));
    }
    // From here until the `cancelled` status is written the file still says `running` with a dead shim;
    // without the marker any reader in that window would call the job `lost`.
    let _marker = CancelMarker::write(dir, &status.id);
    kill_tree(status.shim.or(status.pid).unwrap_or(0), &status.job);
    #[cfg(windows)]
    if let Some(shim) = status.shim {
        crate::sys::proc::win::terminate(shim);
    }
    let deadline = std::time::Instant::now() + CANCEL_WAIT;
    while let Some(shim) = status.shim {
        if !crate::sys::proc::alive(shim) || std::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    let path = status_path(dir, &status.id);
    let mut settled = Status::read(&path).unwrap_or(status);
    if settled.settled() {
        // It finished on its own before the kill landed; that is the truth.
        return Ok(format!(
            "{} {} (it had already finished)",
            settled.id, settled.state
        ));
    }
    settled.state = STATE_CANCELLED.into();
    settled.finished = Some(crate::log::event::now_ts());
    settled
        .write(&path)
        .map(|()| format!("{} cancelled", settled.id))
        .map_err(|error| Refused::because(format!("cannot write the status file: {error}")))
}

/// The session's `cancel` verb: the same kill, in *this session's* job root.
pub async fn cancel_in(dir: &Path, id: &str) -> Result<String, String> {
    if !crate::ipc::trust::valid_job_id(id) {
        return Err(format!("`{id}` is not a job id"));
    }
    cancel(dir, id).await.map_err(|refused| {
        if refused.missing {
            format!("this session has no background job `{id}`")
        } else {
            refused.why
        }
    })
}

/// The `cancel` marker, removed when this value goes away: every path out of [`cancel`] clears it.
pub(crate) struct CancelMarker {
    path: PathBuf,
}

impl CancelMarker {
    pub(crate) fn write(dir: &Path, id: &str) -> Self {
        let path = cancel_path(dir, id);
        let _ = std::fs::create_dir_all(path.parent().expect("a job dir"));
        let _ = std::fs::write(&path, b"cancelling\n");
        Self { path }
    }
}

impl Drop for CancelMarker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A job whose shim is gone is `lost`: its status file will never be written again, but its tree may
/// still be running (the shim was killed with the job mid-flight).
#[cfg(unix)]
fn stop_lost(status: &Status) -> Result<String, String> {
    let id = &status.id;
    let Some(shim) = status.shim.filter(|pid| *pid != 0) else {
        return Err(format!(
            "{id} is lost and records no shim pid; there is nothing to reach its tree by"
        ));
    };
    // A live process with the shim's pid that is not the shim is a recycled pid: its group is
    // somebody else's.
    if crate::sys::proc::alive(shim) && shim_identity(status) != ShimIdentity::Same {
        return Err(format!(
            "{id} is lost and pid {shim} now belongs to another process; nothing was signalled"
        ));
    }
    match crate::sys::proc::group_members(shim) {
        Some(members) if !members.is_empty() => {
            // The group is led by the dead shim's pid; a pid number cannot be reused while a group with
            // that number still has a member, so this group is the job's tree and nothing else's.
            kill_tree(shim, &status.job);
            Ok(format!(
                "{id} lost (its shim is gone; stopped the {} process(es) still in its group)",
                members.len()
            ))
        }
        Some(_) => Ok(format!("{id} lost (nothing to cancel)")),
        None => Err(format!(
            "{id} is lost and this platform cannot list its process group; nothing was signalled"
        )),
    }
}

#[cfg(windows)]
fn stop_lost(status: &Status) -> Result<String, String> {
    let id = &status.id;
    // First the job object: a live handle somewhere (another process in the tree) keeps the name, and
    // terminating the job is exact.
    if let Some(name) = status.job.as_deref()
        && let Some(job) = crate::sys::proc::win::Job::open(name)
    {
        job.terminate_job();
        return Ok(format!(
            "{id} lost (its shim is gone; terminated the job object holding its tree)"
        ));
    }
    // Then the command's own pid, proved by the start time the shim recorded: the job object's name died
    // with its last handle, but the tree is still there and its parent links say which processes it holds.
    match crate::ipc::job::pid_identity(status) {
        ShimIdentity::Same => {
            let killed = crate::sys::proc::terminate_tree(status.pid.unwrap_or(0));
            Ok(format!(
                "{id} lost (its shim is gone; stopped {killed} process(es) from its recorded pid)"
            ))
        }
        ShimIdentity::Different => Err(format!(
            "{id} is lost and its command's pid {} now belongs to another process; nothing was \
             signalled",
            status.pid.map(|pid| pid.to_string()).unwrap_or_default()
        )),
        ShimIdentity::NoRecord => Err(format!(
            "{id} is lost and records no command pid and start time, so there is nothing to prove \
             its tree by; nothing was signalled"
        )),
        ShimIdentity::NoPlatform => Err(format!(
            "{id} is lost and this platform cannot report start times, so its tree cannot be \
             proved; nothing was signalled"
        )),
    }
}

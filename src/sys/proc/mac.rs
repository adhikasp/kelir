//! macOS process start time: one `proc_pidinfo` call, `ps` as the fallback.

/// macOS: `proc_pidinfo(PROC_PIDTBSDINFO)` reports the start time in one
/// syscall. The old `ps -o lstart=` + `date -j -f` pair spawned two processes
/// per liveness check, so reaping a tree of 16 children every second cost 32
/// spawns and could stall a busy session loop for seconds.
pub fn start_time(pid: u32) -> Option<std::time::SystemTime> {
    if let Some(time) = start_time_pidinfo(pid) {
        return Some(time);
    }
    start_time_ps(pid)
}

/// `proc_pidinfo` is fast and precise but can refuse a process owned by another
/// user (and does for pid 1 on the GitHub macOS runners); fall back to `ps`.
fn start_time_pidinfo(pid: u32) -> Option<std::time::SystemTime> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: info is a zeroed, correctly sized proc_bsdinfo for the flavor.
    let got = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            &mut info as *mut libc::proc_bsdinfo as *mut libc::c_void,
            size,
        )
    };
    if got != size {
        return None;
    }
    let micros = u32::try_from(info.pbi_start_tvusec).ok()?.min(999_999) * 1_000;
    Some(std::time::UNIX_EPOCH + std::time::Duration::new(info.pbi_start_tvsec, micros))
}

fn start_time_ps(pid: u32) -> Option<std::time::SystemTime> {
    let output = crate::sys::runner::std_command_name("ps")
        .args(["-p", &pid.to_string(), "-o", "lstart="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        return None;
    }
    let converted = crate::sys::runner::std_command_name("date")
        .args(["-j", "-f", "%a %b %e %T %Y", &text, "+%s"])
        .output()
        .ok()?;
    if !converted.status.success() {
        return None;
    }
    let seconds: u64 = String::from_utf8_lossy(&converted.stdout)
        .trim()
        .parse()
        .ok()?;
    Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
}

/// `(pid, ppid, pgid)` of every process owned by this user, via libproc.
/// macOS has no `/proc`: `proc_listallpids` lists every pid and
/// `proc_pidinfo` gives its parent and process group without spawning `ps`.
pub fn process_table() -> Vec<(u32, u32, u32)> {
    // Safe: a null buffer with size 0 asks only for the pid count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Vec::new();
    }
    let capacity = count as usize + 64;
    let mut pids = vec![0 as libc::c_int; capacity];
    // Safe: pids has capacity slots and buffersize is in bytes.
    let count = unsafe {
        libc::proc_listallpids(
            pids.as_mut_ptr() as *mut libc::c_void,
            (capacity * std::mem::size_of::<libc::c_int>()) as libc::c_int,
        )
    };
    if count <= 0 {
        return Vec::new();
    }
    pids.truncate((count as usize).min(capacity));
    let me_uid = unsafe { libc::geteuid() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let mut table = Vec::with_capacity(pids.len());
    for pid in pids {
        if pid <= 0 {
            continue;
        }
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        // Safe: info is a zeroed, correctly sized proc_bsdinfo.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                &mut info as *mut libc::proc_bsdinfo as *mut libc::c_void,
                size,
            )
        };
        if got == size && (info.pbi_uid == me_uid || info.pbi_ruid == me_uid) {
            table.push((info.pbi_pid, info.pbi_ppid, info.pbi_pgid));
        }
    }
    table
}

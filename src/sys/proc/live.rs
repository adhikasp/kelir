//! Whether a process recorded by pid and start time is still that process.

use super::*;

/// Milliseconds since the epoch for a process start time.
pub fn millis(time: std::time::SystemTime) -> u64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// The start time of `pid` in ms, when the platform can say.
pub fn start_ms(pid: u32) -> Option<u64> {
    start_time(pid).map(millis)
}

/// Is `pid` the process that started at `started_ms`, and still running? A
/// recycled pid (a different start time) and a zombie both read as gone.
pub fn process_alive(pid: u32, started_ms: Option<u64>) -> bool {
    if pid == 0 {
        return false;
    }
    if !alive(pid) {
        return false;
    }
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        && let Some(after) = stat.rsplit_once(')').map(|(_, rest)| rest)
        && after.trim_start().starts_with('Z')
    {
        return false;
    }
    match (started_ms, start_ms(pid)) {
        (Some(was), Some(now)) => was.abs_diff(now) <= 2_000,
        // The platform cannot say (macOS) or the process is not ours to look
        // at: liveness is all there is.
        _ => true,
    }
}

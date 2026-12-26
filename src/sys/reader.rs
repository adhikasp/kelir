//! Whether anyone still reads this process's output.

use std::time::Duration;

/// Sleep for `time`. `false` as soon as the reader of standard output is gone: a command that has nothing
/// to write would otherwise outlive it.
#[cfg(unix)]
pub fn wait_while_read(time: Duration) -> bool {
    let mut out = libc::pollfd {
        fd: libc::STDOUT_FILENO,
        events: 0,
        revents: 0,
    };
    let millis = i32::try_from(time.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: one valid pollfd, alive for the call.
    let ready = unsafe { libc::poll(&raw mut out, 1, millis) };
    if ready < 0 {
        // Interrupted by a signal that did not end the process: do not spin.
        std::thread::sleep(time);
    }
    ready <= 0
}

/// Sleep for `time`. `false` when the reader of standard output is gone.
#[cfg(windows)]
pub fn wait_while_read(time: Duration) -> bool {
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_PIPE_CLOSING_STATE, FILE_PIPE_LOCAL_INFORMATION, FilePipeLocalInformation,
        NtQueryInformationFile,
    };
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE};
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    std::thread::sleep(time);
    // SAFETY: plain data, valid as zeroes.
    let (mut status, mut pipe): (IO_STATUS_BLOCK, FILE_PIPE_LOCAL_INFORMATION) =
        unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    // SAFETY: both structures live for the call and the length is the second one's. Anything but a pipe
    // fails, which reads as "still there".
    let failed = unsafe {
        NtQueryInformationFile(
            GetStdHandle(STD_OUTPUT_HANDLE),
            &raw mut status,
            (&raw mut pipe).cast(),
            size_of::<FILE_PIPE_LOCAL_INFORMATION>() as u32,
            FilePipeLocalInformation,
        )
    } != 0;
    failed || pipe.NamedPipeState != FILE_PIPE_CLOSING_STATE
}

//! Windows process inspection for tests, without spawning PowerShell/WMI.
//!
//! `Get-CimInstance Win32_Process` costs a PowerShell start (and often a WMI
//! round trip) on every poll; a poll loop that asks twice per second paid
//! seconds per test on a loaded runner. The kernel can answer the same
//! questions directly: a ToolHelp snapshot gives pid/parent/name, and
//! `NtQueryInformationProcess(ProcessCommandLineInformation)` gives the command
//! line with only the query rights the hardened process DACL still allows
//! (reading the PEB through `ReadProcessMemory` needs `PROCESS_VM_READ`, which
//! is deliberately denied).
#![cfg(windows)]

use std::ffi::c_void;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32, Process32First, Process32Next, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
};

#[derive(Debug, Clone)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub command_line: String,
}

/// The command line of `pid`, or `None` when the process is gone or not ours
/// to inspect.
pub fn command_line(pid: u32) -> Option<String> {
    // SAFETY: every pointer below is a live local buffer or a handle checked
    // before use, and the handle is closed on every path.
    unsafe {
        let process = OpenProcess(
            PROCESS_QUERY_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        );
        if process.is_null() {
            return None;
        }
        let mut size: u32 = 4096;
        let mut buf = vec![0u8; size as usize];
        let mut needed: u32 = 0;
        let mut status = NtQueryInformationProcess(
            process,
            ProcessCommandLineInformation,
            buf.as_mut_ptr().cast::<c_void>(),
            size,
            &mut needed,
        );
        // STATUS_INFO_LENGTH_MISMATCH (0xC000_0004): grow to the reported size.
        if status < 0 && needed > size && needed <= 1 << 20 {
            size = needed;
            buf = vec![0u8; size as usize];
            status = NtQueryInformationProcess(
                process,
                ProcessCommandLineInformation,
                buf.as_mut_ptr().cast::<c_void>(),
                size,
                &mut needed,
            );
        }
        CloseHandle(process);
        if status < 0 {
            return None;
        }
        if buf.len() < 16 {
            return None;
        }
        let length = usize::from(u16::from_ne_bytes([buf[0], buf[1]]));
        let ptr = usize::from_ne_bytes(buf[8..16].try_into().ok()?);
        let base = buf.as_ptr() as usize;
        // The returned UNICODE_STRING points either into our own buffer or at
        // a kernel-provided copy; only read a pointer that lands inside `buf`.
        let offset = if ptr >= base && ptr.checked_add(length)? <= base + buf.len() {
            ptr - base
        } else if 16 + length <= buf.len() {
            16
        } else {
            return None;
        };
        let words: Vec<u16> = buf[offset..offset + length]
            .chunks_exact(2)
            .map(|pair| u16::from_ne_bytes([pair[0], pair[1]]))
            .collect();
        Some(String::from_utf16_lossy(&words))
    }
}

/// Every process on the machine with its command line (empty when the query
/// is refused).
pub fn processes() -> Vec<Proc> {
    let mut out = Vec::new();
    // SAFETY: the snapshot handle is checked and closed; the entry is a local
    // value with `dwSize` set as the API requires.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut entry: PROCESSENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32>() as u32;
        let mut more = Process32First(snapshot, &mut entry) != 0;
        while more {
            let pid = entry.th32ProcessID;
            if pid != 0 {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf8_lossy(
                    &entry.szExeFile[..end]
                        .iter()
                        .map(|&c| c as u8)
                        .collect::<Vec<_>>(),
                )
                .into_owned();
                out.push(Proc {
                    pid,
                    ppid: entry.th32ParentProcessID,
                    name,
                    command_line: command_line(pid).unwrap_or_default(),
                });
            }
            more = Process32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    out
}

/// Pids whose command line contains `marker`, excluding `exclude_name` (for
/// example a shell wrapper whose own argv contains the marker).
pub fn pids_with(marker: &str, exclude_name: &str) -> Vec<u32> {
    let me = std::process::id();
    processes()
        .into_iter()
        .filter(|proc| {
            proc.pid != me
                && proc.command_line.contains(marker)
                && (exclude_name.is_empty() || !proc.name.eq_ignore_ascii_case(exclude_name))
        })
        .map(|proc| proc.pid)
        .collect()
}

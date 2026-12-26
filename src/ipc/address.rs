//! Where a session's socket is: a path on Unix, a pipe name on Windows.

use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

#[cfg(not(windows))]
use interprocess::local_socket::GenericFilePath;
#[cfg(windows)]
use interprocess::local_socket::GenericNamespaced;
use interprocess::local_socket::Name;
use interprocess::local_socket::prelude::*;

/// The socket's file name on Unix; on Windows the pipe name carries the id.
pub const SOCKET_FILE: &str = "sock";
/// A Unix socket path must fit in `sun_path` (108 bytes on Linux, 104 on the
/// BSDs and macOS); this leaves the last byte for the terminator.
#[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
pub(super) const MAX_SOCKET_PATH: usize = 107;
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
pub(super) const MAX_SOCKET_PATH: usize = 103;
/// Where a session records the socket path it bound when that is not
/// `<session dir>/sock` (see [`socket_path`]).
#[cfg(unix)]
pub const SOCKET_POINTER_FILE: &str = "sock.path";
/// Named-pipe prefix on Windows.
#[cfg(windows)]
pub(super) const PIPE_PREFIX: &str = "kelir-";

/// True when `path` fits in `sun_path`.
#[cfg(unix)]
pub(super) fn fits(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    path.as_os_str().as_bytes().len() <= MAX_SOCKET_PATH
}

/// A short place for a socket whose session dir path does not fit: `$XDG_RUNTIME_DIR` (per- user, 0700)
/// when it exists, else the temp dir.
#[cfg(unix)]
pub(super) fn fallback_path(id: &str) -> PathBuf {
    let base = crate::envs::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    base.join(format!("kelir-{id}.sock"))
}

#[cfg(unix)]
pub(super) fn socket_path(dir: &Path, id: &str) -> PathBuf {
    if let Ok(recorded) = std::fs::read_to_string(dir.join(SOCKET_POINTER_FILE)) {
        let recorded = PathBuf::from(recorded.trim());
        if !recorded.as_os_str().is_empty() {
            return recorded;
        }
    }
    let canonical = dir.join(SOCKET_FILE);
    if fits(&canonical) {
        canonical
    } else {
        fallback_path(id)
    }
}

/// Record the socket path when it is not the canonical one, so `kelir ctl` and
/// every bash child holding `KELIR_SOCK` open the socket that was really bound.
#[cfg(unix)]
pub(super) fn record_socket_path(dir: &Path, path: &Path) {
    let pointer = dir.join(SOCKET_POINTER_FILE);
    if path == dir.join(SOCKET_FILE) {
        let _ = std::fs::remove_file(pointer);
    } else {
        let _ = std::fs::write(pointer, crate::util::path_string(path));
    }
}

/// The address of a session's socket, for `KELIR_SOCK`, error messages and the
/// client.
#[cfg(unix)]
pub fn value(dir: &Path, id: &str) -> String {
    crate::util::path_string(&socket_path(dir, id))
}
#[cfg(windows)]
pub fn value(_dir: &Path, id: &str) -> String {
    format!(r"\\.\pipe\{PIPE_PREFIX}{id}")
}

#[cfg(not(any(unix, windows)))]
pub fn value(dir: &Path, _id: &str) -> String {
    crate::util::path_string(&dir.join(SOCKET_FILE))
}

pub(super) fn name(dir: &Path, id: &str) -> Result<Name<'static>, String> {
    #[cfg(unix)]
    {
        let path = socket_path(dir, id);
        if !fits(&path) {
            return Err(format!(
                "the session socket path {} is {} bytes and a Unix socket takes at most \
                 {MAX_SOCKET_PATH}; set KELIR_STATE_DIR to a shorter directory",
                crate::util::path_string(&path),
                path.as_os_str().len(),
            ));
        }
        path.to_fs_name::<GenericFilePath>()
            .map_err(|error| format!("cannot name the session socket: {error}"))
    }
    #[cfg(windows)]
    {
        let _ = dir;
        format!("{PIPE_PREFIX}{id}")
            .to_ns_name::<GenericNamespaced>()
            .map_err(|error| format!("cannot name the session pipe: {error}"))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let path = dir.join(SOCKET_FILE);
        path.to_fs_name::<GenericFilePath>()
            .map_err(|error| format!("cannot name the session socket: {error}"))
    }
}

/// The name behind an address as exported in `KELIR_SOCK`.
pub(super) fn parse(address: &str) -> Result<Name<'static>, String> {
    #[cfg(not(windows))]
    return Path::new(address)
        .to_path_buf()
        .to_fs_name::<GenericFilePath>()
        .map_err(|error| format!("cannot name the session socket: {error}"));
    #[cfg(windows)]
    return address
        .trim_start_matches(r"\\.\pipe\")
        .to_string()
        .to_ns_name::<GenericNamespaced>()
        .map_err(|error| format!("cannot name the session pipe: {error}"));
}

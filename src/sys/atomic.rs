//! Small file primitives shared by the names store, the job lock and STATUS.
//! Two operations, both all-or-nothing as far as a reader can tell:

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A temp name beside `path`: dot-prefixed (listings skip it), unique to this
/// process and call.
pub fn temp_beside(path: &Path) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let stem = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    path.with_file_name(format!(".{stem}.{}.{n}.tmp", std::process::id()))
}

fn write_temp(path: &Path, bytes: &[u8], durable: bool) -> io::Result<PathBuf> {
    let tmp = temp_beside(path);
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        if durable { file.sync_all() } else { Ok(()) }
    })();
    match result {
        Ok(()) => Ok(tmp),
        Err(error) => {
            let _ = std::fs::remove_file(&tmp);
            Err(error)
        }
    }
}

/// Replace `path` with `bytes` atomically.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace(path, bytes, true)
}

/// Replace `path` with `bytes` in one step for every reader, but without an fsync: for a file that
/// says something about running processes, and so means nothing after a power cut.
pub fn write_atomic_volatile(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace(path, bytes, false)
}

fn replace(path: &Path, bytes: &[u8], durable: bool) -> io::Result<()> {
    let tmp = write_temp(path, bytes, durable)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// What [`publish_new`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Published {
    /// The file did not exist; it does now, complete.
    Created,
    /// Somebody else's file is there; nothing was changed.
    Exists,
}

/// Create `path` with `bytes` unless it exists.
pub fn publish_new(path: &Path, bytes: &[u8]) -> io::Result<Published> {
    let tmp = write_temp(path, bytes, true)?;
    let linked = std::fs::hard_link(&tmp, path);
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(Published::Created),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(Published::Exists),
        Err(_) => {
            // No hard links here (a share, a FAT volume): create-new is still
            // exclusive, only the content arrives a moment later.
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(mut file) => {
                    file.write_all(bytes)?;
                    file.sync_all()?;
                    Ok(Published::Created)
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(Published::Exists),
                Err(error) => Err(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("kelir-atomic-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn atomic_writes_and_create_once_never_replace_or_race() {
        let temp = dir();
        let path = temp.join("f");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(
            std::fs::read_dir(&temp).unwrap().count(),
            1,
            "temp file left"
        );

        let temp = dir();
        let path = temp.join("f");
        assert_eq!(publish_new(&path, b"one").unwrap(), Published::Created);
        assert_eq!(publish_new(&path, b"two").unwrap(), Published::Exists);
        assert_eq!(std::fs::read(&path).unwrap(), b"one");
        let names: Vec<_> = std::fs::read_dir(&temp)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");

        let temp = dir();
        let path = std::sync::Arc::new(temp.join("lock"));
        let handles: Vec<_> = (0..8)
            .map(|n| {
                let path = path.clone();
                std::thread::spawn(move || {
                    publish_new(&path, format!("owner {n}").as_bytes()).unwrap()
                })
            })
            .collect();
        let won = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .filter(|outcome| *outcome == Published::Created)
            .count();
        assert_eq!(won, 1, "exactly one create-or-fail winner");
        let _ = std::fs::remove_dir_all(&temp);
    }
}

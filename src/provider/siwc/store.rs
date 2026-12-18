//! Durable, per-runtime account vault. Rotating refresh operations use the same file lock.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::Vault;

pub(super) struct Store(pub(super) PathBuf);

fn io_error(error: &io::Error) -> String {
    format!("ChatGPT credential storage: {error}")
}

impl Store {
    pub(super) fn current() -> Self {
        Self(crate::paths::state_dir().join("chatgpt"))
    }

    fn open_secure(path: &Path, create_new: bool) -> io::Result<File> {
        let mut opts = OpenOptions::new();
        opts.read(true)
            .write(true)
            .create(!create_new)
            .create_new(create_new);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        opts.open(path)
    }

    pub(super) async fn lock(&self) -> Result<File, String> {
        if let Ok(existing) = fs::symlink_metadata(&self.0)
            && !existing.file_type().is_dir()
        {
            return Err("ChatGPT credential directory must be a real directory".into());
        }
        crate::paths::create_private_dir(&self.0).map_err(|e| io_error(&e))?;
        #[cfg(windows)]
        crate::sys::perm::restrict_file_to_owner(&self.0)?;
        let lock =
            Self::open_secure(&self.0.join("vault.lock"), false).map_err(|e| io_error(&e))?;
        let wait = async {
            loop {
                match lock.try_lock() {
                    Ok(()) => return Ok(()),
                    Err(std::fs::TryLockError::WouldBlock) => {
                        tokio::time::sleep(Duration::from_millis(50)).await
                    }
                    Err(std::fs::TryLockError::Error(e)) => return Err(io_error(&e)),
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(40), wait)
            .await
            .map_err(|_| {
                "another Kelir process is updating the ChatGPT connection; try again".to_string()
            })??;
        Ok(lock)
    }

    pub(super) fn read(&self) -> Result<Vault, String> {
        let path = self.0.join("vault.json");
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let mut file = match options.open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vault::default()),
            Err(e) => return Err(io_error(&e)),
        };
        let metadata = file.metadata().map_err(|e| io_error(&e))?;
        if !metadata.is_file() || metadata.len() > 1024 * 1024 {
            return Err("invalid ChatGPT credential file".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            // SAFETY: no arguments; geteuid simply reads the process owner.
            if metadata.mode() & 0o077 != 0 || metadata.uid() != unsafe { libc::geteuid() } {
                return Err("ChatGPT credential file must be owned by you and mode 0600".into());
            }
        }
        serde_json::from_reader(&mut file).map_err(|_| "cannot read ChatGPT credential file".into())
    }

    pub(super) fn save(&self, vault: &Vault) -> Result<(), String> {
        let path = self.0.join("vault.json");
        let tmp = crate::sys::atomic::temp_beside(&path);
        let mut file = Self::open_secure(&tmp, true).map_err(|e| io_error(&e))?;
        let result = (|| {
            crate::sys::trust::restrict_to_owner(&tmp)?;
            serde_json::to_writer(&mut file, vault)
                .map_err(|_| "cannot encode ChatGPT credentials".to_string())?;
            file.flush()
                .and_then(|()| file.sync_all())
                .map_err(|e| io_error(&e))?;
            drop(file);
            fs::rename(&tmp, &path).map_err(|e| io_error(&e))?;
            #[cfg(unix)]
            File::open(&self.0)
                .and_then(|dir| dir.sync_all())
                .map_err(|e| io_error(&e))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}

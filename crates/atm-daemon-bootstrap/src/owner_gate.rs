//! Minimal process-lifetime singleton guard for the replacement daemon.
//!
//! The operating system releases an advisory file lock when its owning process
//! exits. That lets the Tokio replacement avoid the frozen daemon's polling
//! stale-owner recovery thread while retaining the owner-record schema that
//! binds `local-http.json` to the active daemon instance.

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use std::fs::TryLockError;
use ulid::Ulid;

#[derive(Debug)]
pub(crate) struct DaemonOwnerGuard {
    lock_file: File,
    lock_path: PathBuf,
    instance_id: Ulid,
    record: String,
}

impl DaemonOwnerGuard {
    /// Acquires the OS-user-scoped owner lock before a listener can bind.
    pub(crate) fn acquire_at(lock_path: PathBuf) -> Result<Self, sc_error::Error> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent).map_err(|source| {
                atm_error::atm_daemon_unavailable_default(
                    "failed to create daemon owner-lock directory",
                )
                .with_source(source)
            })?;
        }
        let mut lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|source| {
                atm_error::atm_daemon_unavailable_default("failed to open daemon owner lock")
                    .with_source(source)
            })?;
        match lock_file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(atm_error::atm_daemon_serving_state_rejected(format!(
                    "an ATM daemon already owns {}",
                    lock_path.display()
                )));
            }
            Err(TryLockError::Error(source)) => {
                return Err(atm_error::atm_daemon_serving_state_rejected(format!(
                    "failed to acquire ATM daemon owner lock at {}: {source}",
                    lock_path.display()
                )));
            }
        }
        let instance_id = Ulid::generate();
        let token = Ulid::generate();
        let record = format!("{}:{token}:{instance_id}\n", std::process::id());
        lock_file.set_len(0).map_err(|source| {
            atm_error::atm_daemon_unavailable_default("failed to reset daemon owner record")
                .with_source(source)
        })?;
        lock_file.seek(SeekFrom::Start(0)).map_err(|source| {
            atm_error::atm_daemon_unavailable_default("failed to seek daemon owner record")
                .with_source(source)
        })?;
        lock_file.write_all(record.as_bytes()).map_err(|source| {
            atm_error::atm_daemon_unavailable_default("failed to write daemon owner record")
                .with_source(source)
        })?;
        lock_file.sync_data().map_err(|source| {
            atm_error::atm_daemon_unavailable_default("failed to commit daemon owner record")
                .with_source(source)
        })?;
        sync_owner_record_shadow(&lock_path, &record)?;
        Ok(Self {
            lock_file,
            lock_path,
            instance_id,
            record,
        })
    }

    #[must_use]
    pub(crate) const fn instance_id(&self) -> Ulid {
        self.instance_id
    }

    /// Fails closed when the lock path or its owner record no longer names
    /// this process. The running daemon calls this continuously: retaining an
    /// open file descriptor alone is not sufficient after unlink/replace.
    pub(crate) fn verify_ownership(&self) -> Result<(), sc_error::Error> {
        let record = read_owner_record(&self.lock_path)?;
        if record != self.record {
            return Err(atm_error::atm_daemon_serving_state_rejected(format!(
                "ATM daemon owner lock changed at {}",
                self.lock_path.display()
            )));
        }
        Ok(())
    }
}

#[cfg(windows)]
fn read_owner_record(lock_path: &Path) -> Result<String, sc_error::Error> {
    read_owner_record_with(lock_path, |path| fs::read_to_string(path))
}

#[cfg(windows)]
fn read_owner_record_with(
    lock_path: &Path,
    read_locked_record: impl FnOnce(&Path) -> std::io::Result<String>,
) -> Result<String, sc_error::Error> {
    match read_locked_record(lock_path) {
        Ok(record) => Ok(record),
        Err(lock_error) => {
            let shadow_path = owner_record_shadow_path(lock_path);
            fs::read_to_string(&shadow_path).map_err(|shadow_error| {
                atm_error::atm_daemon_serving_state_rejected(format!(
                    "ATM daemon owner lock at {} could not be read ({lock_error}); \
                     Windows owner shadow {} could not be read: {shadow_error}",
                    lock_path.display(),
                    shadow_path.display()
                ))
            })
        }
    }
}

#[cfg(not(windows))]
fn read_owner_record(lock_path: &Path) -> Result<String, sc_error::Error> {
    fs::read_to_string(lock_path).map_err(|source| {
        atm_error::atm_daemon_serving_state_rejected(format!(
            "ATM daemon owner lock disappeared at {}: {source}",
            lock_path.display()
        ))
    })
}

impl Drop for DaemonOwnerGuard {
    fn drop(&mut self) {
        if let Err(error) = self.lock_file.set_len(0) {
            tracing::error!(%error, path = %self.lock_path.display(), "failed to clear daemon owner record during cleanup");
        }
        if let Err(error) = self.lock_file.seek(SeekFrom::Start(0)) {
            tracing::error!(%error, path = %self.lock_path.display(), "failed to rewind daemon owner record during cleanup");
        }
        if let Err(error) = self.lock_file.sync_data() {
            tracing::error!(%error, path = %self.lock_path.display(), "failed to sync daemon owner record cleanup");
        }
        if let Err(error) = sync_owner_record_shadow(&self.lock_path, "") {
            tracing::error!(%error, path = %self.lock_path.display(), "failed to clear daemon owner shadow record during cleanup");
        }
        if let Err(error) = self.lock_file.unlock() {
            tracing::error!(%error, path = %self.lock_path.display(), "failed to unlock daemon owner record during cleanup");
        }
    }
}

#[cfg(windows)]
fn sync_owner_record_shadow(lock_path: &Path, record: &str) -> Result<(), sc_error::Error> {
    let shadow_path = owner_record_shadow_path(lock_path);
    let temp_path = shadow_path.with_file_name(format!(
        ".{}.tmp.{}.shadow",
        shadow_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("owner.lock.meta"),
        std::process::id()
    ));
    let mut file = File::create(&temp_path).map_err(|source| {
        atm_error::atm_daemon_unavailable_default("failed to create daemon owner shadow record")
            .with_source(source)
    })?;
    file.write_all(record.as_bytes()).map_err(|source| {
        atm_error::atm_daemon_unavailable_default("failed to write daemon owner shadow record")
            .with_source(source)
    })?;
    file.sync_all().map_err(|source| {
        atm_error::atm_daemon_unavailable_default("failed to sync daemon owner shadow record")
            .with_source(source)
    })?;
    fs::rename(&temp_path, &shadow_path).map_err(|source| {
        atm_error::atm_daemon_unavailable_default("failed to publish daemon owner shadow record")
            .with_source(source)
    })
}

#[cfg(windows)]
fn owner_record_shadow_path(lock_path: &Path) -> PathBuf {
    lock_path.with_file_name(format!(
        "{}.meta",
        lock_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("owner.lock")
    ))
}

#[cfg(not(windows))]
fn sync_owner_record_shadow(_lock_path: &PathBuf, _record: &str) -> Result<(), sc_error::Error> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Seek, SeekFrom};

    use super::DaemonOwnerGuard;
    #[cfg(windows)]
    use super::read_owner_record_with;

    #[test]
    fn owner_record_uses_the_local_http_instance_schema() {
        let temporary_directory = tempfile::tempdir().expect("temporary directory");
        let lock = temporary_directory.path().join("owner.lock");
        let mut guard = DaemonOwnerGuard::acquire_at(lock).expect("acquire owner");
        guard
            .lock_file
            .seek(SeekFrom::Start(0))
            .expect("seek owner record");
        let mut record = String::new();
        guard
            .lock_file
            .read_to_string(&mut record)
            .expect("read owner record through the owner handle");
        assert!(record.contains(&guard.instance_id().to_string()));
        assert_eq!(record.trim().split(':').count(), 3);
    }

    #[test]
    fn second_daemon_start_is_rejected_by_the_live_owner_lock() {
        let temporary_directory = tempfile::tempdir().expect("temporary directory");
        let lock = temporary_directory.path().join("owner.lock");
        let _first = DaemonOwnerGuard::acquire_at(lock.clone()).expect("first owner acquires");
        let error = DaemonOwnerGuard::acquire_at(lock).expect_err("second owner is rejected");
        assert_eq!(error.code(), atm_error::ATM_DAEMON_SERVING_STATE_REJECTED);
        assert!(error.message().contains("an ATM daemon already owns"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_owner_shadow_tracks_and_clears_the_serving_record() {
        let temporary_directory = tempfile::tempdir().expect("temporary directory");
        let lock = temporary_directory.path().join("owner.lock");
        let shadow = temporary_directory.path().join("owner.lock.meta");
        {
            let guard = DaemonOwnerGuard::acquire_at(lock).expect("owner acquires");
            let record = std::fs::read_to_string(&shadow).expect("shadow record exists");
            assert!(record.starts_with(&format!("{}:", std::process::id())));
            assert!(record.contains(&guard.instance_id().to_string()));
        }
        assert!(
            std::fs::read_to_string(shadow)
                .expect("cleared shadow record exists")
                .is_empty()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_owner_verification_uses_the_shadow_after_a_lock_sharing_failure() {
        let temporary_directory = tempfile::tempdir().expect("temporary directory");
        let lock = temporary_directory.path().join("owner.lock");
        let guard = DaemonOwnerGuard::acquire_at(lock.clone()).expect("owner acquires");

        let record = read_owner_record_with(&lock, |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "Windows sharing violation",
            ))
        })
        .expect("owner shadow is used when the locked record is unreadable");

        assert_eq!(record, guard.record);
    }
}

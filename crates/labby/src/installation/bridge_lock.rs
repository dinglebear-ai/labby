//! Exclusion for local MCP bridges that write the daemon's durable inbox
//! without owning its exclusive installation lifecycle lock.
//!
//! Bridges acquire both shared locks. The rolling controller holds the
//! admission file exclusively before prepare through release. Offline state
//! commands acquire the separate store file exclusively after lifecycle
//! ownership. The controller and its same-user offline child therefore never
//! need to reacquire each other's lock.
#[cfg(unix)]
use std::fs;
use std::fs::File;
use std::path::Path;

#[cfg(target_os = "linux")]
use anyhow::ensure;
use anyhow::{Context, Result};

use super::{
    InstallationPaths, open_private_lock_file, reject_symlink_if_present, validate_lock_metadata,
};

pub(crate) const ADMISSION_FILE: &str = "bridge-admission.lock";
pub(crate) const STORE_FILE: &str = "bridge-store.lock";
pub(crate) const LOCAL_CLI_FILE: &str = "rolling-local-cli.lock";

#[derive(Debug)]
struct OwnedLock {
    _lock: fd_lock::RwLock<File>,
}

impl OwnedLock {
    fn acquire(file: File, shared: bool) -> Result<Self> {
        let mut lock = fd_lock::RwLock::new(file);
        if shared {
            let guard = lock
                .try_read()
                .context("local bridge admission is unavailable")?;
            std::mem::forget(guard);
        } else {
            let guard = lock
                .try_write()
                .context("local bridge work has not stopped")?;
            std::mem::forget(guard);
        }
        Ok(Self { _lock: lock })
    }
}

fn open_current_user(paths: &InstallationPaths, name: &str) -> Result<File> {
    paths.prepare_root()?;
    let path = paths.root().join(name);
    reject_symlink_if_present(&path)?;
    let file = open_private_lock_file(&path)?;
    validate_lock_metadata(&path, &file)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let current = fs::symlink_metadata(&path)?;
        let opened = file.metadata()?;
        anyhow::ensure!(
            current.is_file() && current.dev() == opened.dev() && current.ino() == opened.ino(),
            "bridge lock path changed during open"
        );
    }
    Ok(file)
}

/// Called by the normal daemon under its lifecycle lock so the canonical
/// service controller never creates a root-owned lock in a service-user root.
pub(crate) fn prepare(paths: &InstallationPaths) -> Result<()> {
    for name in [ADMISSION_FILE, STORE_FILE] {
        drop(open_current_user(paths, name)?);
    }
    #[cfg(target_os = "linux")]
    drop(open_current_user(paths, LOCAL_CLI_FILE)?);
    Ok(())
}

/// Short, serialized durable local-CLI receipt updates. The caller holds
/// its shared transition exclusion separately for the actual work lifetime.
/// A bounded wait does not hold a second exclusive lifecycle lock.
#[cfg(target_os = "linux")]
pub(crate) fn with_local_cli_journal<T>(
    paths: &InstallationPaths,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let mut lock = fd_lock::RwLock::new(open_current_user(paths, LOCAL_CLI_FILE)?);
    for _ in 0..100 {
        match lock.try_write() {
            Ok(_guard) => return operation(),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("local CLI ownership journal is busy; no local operation was started")
}

/// Shared lifetime of a local inbox bridge. Store clones and actual blocking
/// database workers retain this owner until their connection is released.
#[cfg(feature = "gateway")]
pub(crate) struct BridgeLease {
    _store: OwnedLock,
    _admission: OwnedLock,
    paths: InstallationPaths,
}

#[cfg(feature = "gateway")]
impl BridgeLease {
    pub(crate) fn acquire(paths: &InstallationPaths) -> Result<Self> {
        // Nonblocking, fixed acquisition order avoids waiting while holding
        // the other lock. An active recovery refuses new bridge writers.
        let admission = OwnedLock::acquire(open_current_user(paths, ADMISSION_FILE)?, true)?;
        let store = OwnedLock::acquire(open_current_user(paths, STORE_FILE)?, true)?;
        Ok(Self {
            _store: store,
            _admission: admission,
            paths: paths.clone(),
        })
    }

    pub(crate) fn root(&self) -> &Path {
        self.paths.root()
    }
}

/// Offline state commands already own the main lifecycle lock. This second
/// lock additionally excludes local bridges that do not own that lifecycle.
pub(crate) struct RecoveryLease {
    _store: OwnedLock,
}

impl RecoveryLease {
    pub(crate) fn acquire(paths: &InstallationPaths) -> Result<Self> {
        Ok(Self {
            _store: OwnedLock::acquire(open_current_user(paths, STORE_FILE)?, false)?,
        })
    }
}

/// The Linux host service controller may run as root; open only an existing
/// exact private service-user lock, never create or change its ownership.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub(crate) struct TransitionLease {
    _admission: OwnedLock,
}

#[cfg(target_os = "linux")]
impl TransitionLease {
    pub(crate) fn acquire(root: &Path, expected_uid: nix::unistd::Uid) -> Result<Self> {
        use std::os::unix::fs::MetadataExt as _;
        let root_metadata = fs::symlink_metadata(root)?;
        ensure!(
            root_metadata.is_dir()
                && !root_metadata.file_type().is_symlink()
                && root_metadata.uid() == expected_uid.as_raw()
                && root_metadata.mode() & 0o077 == 0,
            "bridge installation owner unverified"
        );
        let admission = OwnedLock::acquire(
            open_service_file(root, ADMISSION_FILE, expected_uid)?,
            false,
        )?;
        // The child will acquire the distinct store lock as the same service
        // user. Refuse incomplete control metadata before preparing.
        drop(open_service_file(root, STORE_FILE, expected_uid)?);
        Ok(Self {
            _admission: admission,
        })
    }
}

/// Exact participating-bridge exclusion observation. A successful shared
/// lock proves admission is open, not excluded. Only the existing verified
/// inode's WouldBlock result is evidence of an exclusive owner; missing or
/// unreadable control files are unknown.
#[cfg(target_os = "linux")]
pub(crate) fn transition_excluded(root: &Path) -> bool {
    let Ok(file) = open_service_file(root, ADMISSION_FILE, nix::unistd::Uid::effective()) else {
        return false;
    };
    let lock = fd_lock::RwLock::new(file);
    let excluded = match lock.try_read() {
        Ok(guard) => {
            drop(guard);
            false
        }
        Err(error) => error.kind() == std::io::ErrorKind::WouldBlock,
    };
    excluded
}

#[cfg(target_os = "linux")]
fn open_service_file(root: &Path, name: &str, expected_uid: nix::unistd::Uid) -> Result<File> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let path = root.join(name);
    reject_symlink_if_present(&path)?;
    let expected = fs::symlink_metadata(&path)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&path)?;
    let metadata = file.metadata()?;
    ensure!(
        expected.is_file()
            && metadata.is_file()
            && metadata.uid() == expected_uid.as_raw()
            && metadata.mode() & 0o077 == 0
            && metadata.nlink() == 1
            && metadata.dev() == expected.dev()
            && metadata.ino() == expected.ino(),
        "bridge control lock owner unverified"
    );
    Ok(file)
}

#[cfg(all(test, target_os = "linux", feature = "gateway"))]
mod tests;

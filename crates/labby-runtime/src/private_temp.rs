//! Temporary files for atomic replacement, and removal of those that a killed
//! process left behind.
//!
//! A writer creates its file through [`new_in`], which gives it a name only
//! Labby uses and, on Unix, holds an advisory lock on it for as long as the
//! writer lives. The kernel drops that lock when the process ends, so
//! [`remove_abandoned`] can tell a leftover from a write in progress in any
//! process. The writers share no other lock: `config.toml` and `.env` each
//! have their own, the last-good copy and runtime state have none, and a CLI
//! command can write while a daemon starts.

use std::ffi::OsStr;
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::Path;
use std::time::Duration;

use tempfile::NamedTempFile;

const PREFIX: &str = ".labby-tmp-";
/// Random characters that `tempfile` and `atomic-write-file` put in a name.
const RANDOM_LEN: usize = 6;
/// Applies when no lock shows whether the writer is alive. Labby's writes take
/// seconds.
const UNPROVEN_MIN_AGE: Duration = Duration::from_hours(24);

/// Create an owner-only temporary file in `directory`, for a write that ends in
/// `persist` or in dropping the file.
pub fn new_in(directory: &Path) -> io::Result<NamedTempFile> {
    let file = tempfile::Builder::new()
        .prefix(PREFIX)
        .rand_bytes(RANDOM_LEN)
        .tempfile_in(directory)?;
    // Windows locks are mandatory and would follow the file through its rename,
    // so there only the age of a leftover counts.
    #[cfg(unix)]
    match file.as_file().lock() {
        // Without lock support the cleanup cannot take the lock either, and
        // leaves the file alone.
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {}
        result => result?,
    }
    Ok(file)
}

/// What [`remove_abandoned`] did in one directory.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Cleanup {
    pub removed: usize,
    /// Leftovers that could not be inspected or removed.
    pub failed: usize,
    /// Files with the default name of the `tempfile` crate (`.tmpXXXXXX`).
    /// Earlier Labby versions used it, but so do other programs, so these are
    /// counted and kept.
    pub unattributed: usize,
}

enum Name {
    /// Made by [`new_in`]: the lock tells whether its writer lives.
    Locked,
    /// Labby's name for another kind of write, which takes no lock on the file.
    Unlocked,
    Unattributed,
}

/// Remove the temporary files that ended Labby processes left in `directory`.
///
/// Only regular files directly in `directory`, with a name Labby gives its
/// temporary files and the owner of `directory`, are candidates. Links are
/// never followed. A file whose writer cannot be shown to have ended is kept
/// until it is a day old.
pub fn remove_abandoned(directory: &Path) -> io::Result<Cleanup> {
    let owner = std::fs::metadata(directory)?;
    let mut cleanup = Cleanup::default();
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let Some(name) = classify(&entry.file_name()) else {
            continue;
        };
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let result = match name {
            Name::Unattributed => {
                cleanup.unattributed += 1;
                continue;
            }
            Name::Locked => remove_if_abandoned(&entry.path(), &owner, cfg!(unix)),
            Name::Unlocked => remove_if_abandoned(&entry.path(), &owner, false),
        };
        match result {
            Ok(true) => cleanup.removed += 1,
            Ok(false) => {}
            // Its writer published or removed it in the meantime.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => cleanup.failed += 1,
        }
    }
    Ok(cleanup)
}

fn remove_if_abandoned(path: &Path, directory: &Metadata, locked: bool) -> io::Result<bool> {
    let file = open_no_follow(path)?;
    if locked {
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    let metadata = file.metadata()?;
    if !metadata.is_file() || !same_owner(&metadata, directory) {
        return Ok(false);
    }
    // A writer locks its file before the first byte, so content without a lock
    // means that the writer has ended. An empty file may be about to be locked.
    let writer_ended = locked && metadata.len() > 0;
    if !writer_ended
        && !metadata
            .modified()?
            .elapsed()
            .is_ok_and(|age| age >= UNPROVEN_MIN_AGE)
    {
        return Ok(false);
    }
    // The handle, and with it the lock, stays open until the name is gone.
    std::fs::remove_file(path)?;
    Ok(true)
}

fn classify(name: &OsStr) -> Option<Name> {
    let name = name.to_str()?;
    if name.strip_prefix(PREFIX).is_some_and(is_random) {
        return Some(Name::Locked);
    }
    if name.strip_prefix(".tmp").is_some_and(is_random) {
        return Some(Name::Unattributed);
    }
    let atomic_write = [".codemode-catalog.json.", ".execution-loadouts.json."]
        .iter()
        .any(|prefix| name.strip_prefix(prefix).is_some_and(is_random));
    let restore_journal = name
        .strip_prefix(".restore-journal-")
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .is_some_and(|id| id.len() == 26 && id.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    let signing_key = name
        .strip_prefix(".auth-jwt.pem.tmp-")
        .and_then(|rest| rest.rsplit_once('-'))
        .is_some_and(|(nonce, attempt)| {
            nonce.len() == 32
                && nonce
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                && matches!(attempt.len(), 1 | 2)
                && attempt.bytes().all(|byte| byte.is_ascii_digit())
        });
    (atomic_write || restore_journal || signing_key).then_some(Name::Unlocked)
}

fn is_random(suffix: &str) -> bool {
    suffix.len() == RANDOM_LEN && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn open_no_follow(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        options.custom_flags(flags.bits().cast_signed());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    options.open(path)
}

#[cfg(unix)]
fn same_owner(file: &Metadata, directory: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    file.uid() == directory.uid()
}

#[cfg(not(unix))]
fn same_owner(_file: &Metadata, _directory: &Metadata) -> bool {
    true
}

#[cfg(all(test, unix))]
#[path = "private_temp_tests.rs"]
mod tests;

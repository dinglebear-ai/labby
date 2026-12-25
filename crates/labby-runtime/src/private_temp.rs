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
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::time::SystemTime;

    fn put(directory: &Path, name: &str, content: &[u8], age: Duration) {
        let mut file = File::create(directory.join(name)).unwrap();
        file.write_all(content).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
    }

    const NOW: Duration = Duration::ZERO;
    const DAY: Duration = Duration::from_hours(25);

    #[test]
    fn a_live_write_is_kept_and_an_ended_one_is_removed() {
        let directory = tempfile::tempdir().unwrap();
        let mut live = new_in(directory.path()).unwrap();
        live.write_all(b"pending").unwrap();
        live.as_file()
            .set_modified(SystemTime::now() - DAY)
            .unwrap();
        assert_eq!(
            remove_abandoned(directory.path()).unwrap(),
            Cleanup::default()
        );
        // Closing the file without the usual removal is what a kill does.
        let (file, path) = live.keep().unwrap();
        assert_eq!(
            remove_abandoned(directory.path()).unwrap(),
            Cleanup::default()
        );
        drop(file);
        assert_eq!(remove_abandoned(directory.path()).unwrap().removed, 1);
        assert!(!path.exists());
    }

    #[test]
    fn a_published_file_keeps_its_content_mode_and_no_lock() {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("config.toml");
        let mut file = new_in(directory.path()).unwrap();
        file.write_all(b"saved").unwrap();
        file.persist(&target).unwrap();
        assert_eq!(
            remove_abandoned(directory.path()).unwrap(),
            Cleanup::default()
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"saved");
        let published = File::open(&target).unwrap();
        assert_eq!(
            published.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        published.try_lock().unwrap();
    }

    #[test]
    fn a_file_with_no_proof_that_its_writer_ended_waits_a_day() {
        let directory = tempfile::tempdir().unwrap();
        let key = format!(".auth-jwt.pem.tmp-{}-0", "a-_Z".repeat(8));
        let names = [
            ".labby-tmp-empty1",
            ".codemode-catalog.json.AbC123",
            ".execution-loadouts.json.AbC123",
            ".restore-journal-01ARZ3NDEKTSV4RRFFQ69G5FAV.tmp",
            &key,
        ];
        for name in names {
            let content: &[u8] = if name == names[0] { b"" } else { b"x" };
            put(directory.path(), name, content, NOW);
        }
        assert_eq!(
            remove_abandoned(directory.path()).unwrap(),
            Cleanup::default()
        );
        for name in names {
            let file = File::options()
                .write(true)
                .open(directory.path().join(name))
                .unwrap();
            file.set_modified(SystemTime::now() - DAY).unwrap();
        }
        assert_eq!(
            remove_abandoned(directory.path()).unwrap().removed,
            names.len()
        );
    }

    #[test]
    fn other_names_kinds_and_folders_are_left_alone() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let names = [
            "config.toml",
            "config.toml.last-good",
            "config.toml.bak.1.2",
            ".env",
            ".env.draft",
            ".env.tmpABC",
            ".labby-tmp-",
            ".labby-tmp-notes12",
            ".labby-tmp-ab-123",
            "labby-tmp-abc123",
            ".auth-jwt.pem.tmp-short-0",
            ".restore-journal-notes.tmp",
            ".tmp",
            ".tmpfiles",
            ".tmux.conf",
        ];
        for name in names {
            put(root, name, b"mine", DAY);
        }
        // A name Labby could have given, on something that is no plain file here.
        std::os::unix::fs::symlink(root.join("config.toml"), root.join(".labby-tmp-link01"))
            .unwrap();
        std::fs::create_dir(root.join(".labby-tmp-dir001")).unwrap();
        std::fs::create_dir(root.join("cli-sessions")).unwrap();
        put(&root.join("cli-sessions"), ".labby-tmp-abc123", b"x", DAY);
        // The default name of the `tempfile` crate.
        put(root, ".tmpAbC123", b"whose", DAY);

        assert_eq!(
            remove_abandoned(root).unwrap(),
            Cleanup {
                unattributed: 1,
                ..Cleanup::default()
            }
        );
        assert_eq!(std::fs::read_dir(root).unwrap().count(), names.len() + 4);
        assert!(root.join("cli-sessions/.labby-tmp-abc123").exists());
        assert_eq!(std::fs::read(root.join("config.toml")).unwrap(), b"mine");
    }
}

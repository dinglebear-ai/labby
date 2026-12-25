//! Numbered, retained recovery copies of host configuration files.
//!
//! Every writer of `config.toml` (settings and gateway mutations) records the
//! file here before replacing it, so all of them share one naming scheme
//! (`<file>.bak.<nanos>.<pid>.<counter>`) and one retention policy.

use std::fs::OpenOptions;
use std::io::{Error, Result, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Copies older than this are pruned.
pub const CONFIG_BACKUP_MAX_AGE: Duration = Duration::from_hours(30 * 24);
/// Total size the retained copies may use.
pub const CONFIG_BACKUP_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Retention for `config.toml` copies.
pub const CONFIG_BACKUP_RETENTION: ConfigBackupRetention = ConfigBackupRetention {
    max_count: 10,
    max_age: CONFIG_BACKUP_MAX_AGE,
    max_bytes: CONFIG_BACKUP_MAX_BYTES,
};

static CONFIG_BACKUP_COUNTER: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Debug)]
pub struct ConfigBackupCandidate {
    pub path: PathBuf,
    pub modified: SystemTime,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct ConfigBackupRetention {
    pub max_count: usize,
    pub max_age: Duration,
    pub max_bytes: u64,
}

/// Save `contents`, the current text of `target`, as a recovery copy beside it.
///
/// When the newest copy already holds exactly these bytes it is refreshed and
/// returned instead, so repeated edits that change nothing (or roll back) do
/// not push older copies out of the retention window. `restrict` applies the
/// platform's private-file policy and runs before any content is written.
pub fn create_config_backup(
    target: &Path,
    contents: &[u8],
    restrict: impl Fn(&Path) -> Result<()>,
) -> Result<PathBuf> {
    let newest = newest_backup(target);
    // Always later than the copies already there, even after the system clock
    // was set back, so pruning keeps this one.
    let stamp = newest.as_ref().map_or_else(SystemTime::now, |newest| {
        let next = newest.modified.checked_add(Duration::from_micros(1));
        next.unwrap_or(newest.modified).max(SystemTime::now())
    });
    if let Some(existing) =
        newest.and_then(|newest| reuse_backup(newest, contents, stamp, &restrict))
    {
        return Ok(existing);
    }
    let name = target
        .file_name()
        .ok_or_else(|| Error::other(format!("{} has no file name", target.display())))?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let pid = std::process::id();
    for _ in 0..10 {
        let counter = CONFIG_BACKUP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut backup_name = name.to_os_string();
        backup_name.push(format!(".bak.{nanos}.{pid}.{counter}"));
        let backup = target.with_file_name(backup_name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = match options.open(&backup) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(at("create backup", &backup, &error)),
        };
        let written = restrict(&backup)
            .and_then(|()| file.write_all(contents))
            // Filesystem timestamps lag the clock that refreshes a reused copy;
            // stamp both the same way so quick edits keep their order.
            .and_then(|()| file.set_modified(stamp))
            .and_then(|()| file.sync_all());
        if let Err(error) = written {
            drop(file);
            drop(std::fs::remove_file(&backup));
            return Err(at("write backup", &backup, &error));
        }
        return Ok(backup);
    }
    Err(Error::other(format!(
        "failed to create unique backup for {}",
        target.display()
    )))
}

/// Remove copies of `target` outside `retention`; returns how many were removed.
/// The newest copy always survives.
pub fn prune_config_backups(target: &Path, retention: ConfigBackupRetention) -> Result<usize> {
    let removals =
        select_config_backups_to_prune(list_config_backups(target)?, SystemTime::now(), retention);
    for backup in &removals {
        match std::fs::remove_file(backup) {
            // Another process may be pruning the same copies.
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(at("remove old config backup", backup, &error));
            }
            _ => {}
        }
    }
    Ok(removals.len())
}

/// Choose the copies to remove, oldest first, never the newest.
#[must_use]
pub fn select_config_backups_to_prune(
    mut backups: Vec<ConfigBackupCandidate>,
    now: SystemTime,
    retention: ConfigBackupRetention,
) -> Vec<PathBuf> {
    sort_oldest_first(&mut backups);
    let Some(newest) = backups.last().map(|candidate| candidate.path.clone()) else {
        return Vec::new();
    };
    let mut retained_count = backups.len();
    let mut retained_bytes = backups.iter().fold(0_u64, |total, candidate| {
        total.saturating_add(candidate.bytes)
    });
    let mut removals = Vec::new();
    for candidate in backups {
        if candidate.path == newest {
            continue;
        }
        let expired = now
            .duration_since(candidate.modified)
            .is_ok_and(|age| age > retention.max_age);
        let over_count = retained_count > retention.max_count.max(1);
        let over_bytes = retained_bytes > retention.max_bytes;
        if expired || over_count || over_bytes {
            retained_count = retained_count.saturating_sub(1);
            retained_bytes = retained_bytes.saturating_sub(candidate.bytes);
            removals.push(candidate.path);
        }
    }
    removals
}

fn sort_oldest_first(backups: &mut [ConfigBackupCandidate]) {
    backups.sort_by(|left, right| {
        left.modified
            .cmp(&right.modified)
            .then_with(|| left.path.cmp(&right.path))
    });
}

fn list_config_backups(target: &Path) -> Result<Vec<ConfigBackupCandidate>> {
    let Some(name) = target.file_name().and_then(|name| name.to_str()) else {
        return Ok(Vec::new());
    };
    let prefix = format!("{name}.bak.");
    let parent = parent_directory(target);
    let mut backups = Vec::new();
    for entry in std::fs::read_dir(parent)
        .map_err(|error| at("read config backup directory", parent, &error))?
    {
        let entry = entry.map_err(|error| at("read config backup entry in", parent, &error))?;
        if !entry.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        let path = entry.path();
        let metadata = match entry.metadata() {
            // Another process pruned it since the directory was listed.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            other => other.map_err(|error| at("inspect config backup", &path, &error))?,
        };
        // A folder is never one of these copies and cannot be removed as one.
        if metadata.is_dir() {
            continue;
        }
        let modified = metadata
            .modified()
            .map_err(|error| at("inspect config backup", &path, &error))?;
        let bytes = metadata.len();
        backups.push(ConfigBackupCandidate {
            path,
            modified,
            bytes,
        });
    }
    Ok(backups)
}

/// Any failure to look only means a new copy is written.
fn newest_backup(target: &Path) -> Option<ConfigBackupCandidate> {
    let mut backups = list_config_backups(target).ok()?;
    sort_oldest_first(&mut backups);
    backups.pop()
}

/// Any failure here only means a new copy is written instead.
fn reuse_backup(
    newest: ConfigBackupCandidate,
    contents: &[u8],
    stamp: SystemTime,
    restrict: &impl Fn(&Path) -> Result<()>,
) -> Option<PathBuf> {
    let is_file = std::fs::symlink_metadata(&newest.path).ok()?.is_file();
    if !is_file
        || newest.bytes != contents.len() as u64
        || std::fs::read(&newest.path).ok()? != contents
    {
        return None;
    }
    restrict(&newest.path).ok()?;
    // Retention age counts from the last time this was the current file.
    OpenOptions::new()
        .write(true)
        .open(&newest.path)
        .and_then(|file| file.set_modified(stamp))
        .ok()?;
    Some(newest.path)
}

fn parent_directory(target: &Path) -> &Path {
    target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn at(action: &str, path: &Path, error: &Error) -> Error {
    Error::new(
        error.kind(),
        format!("{action} {}: {error}", path.display()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(path: &str, bytes: u64, modified: SystemTime) -> ConfigBackupCandidate {
        ConfigBackupCandidate {
            path: PathBuf::from(path),
            modified,
            bytes,
        }
    }

    fn save(target: &Path, contents: &str) -> PathBuf {
        create_config_backup(target, contents.as_bytes(), |_| Ok(())).unwrap()
    }

    #[test]
    fn backup_retention_enforces_age_and_bytes_without_pruning_newest() {
        let now = UNIX_EPOCH + Duration::from_secs(10_000);
        let candidates = vec![
            candidate("old", 100, now - Duration::from_secs(5_000)),
            candidate("large", 900, now - Duration::from_secs(20)),
            candidate("newest", 900, now - Duration::from_secs(10)),
        ];

        let pruned = select_config_backups_to_prune(
            candidates,
            now,
            ConfigBackupRetention {
                max_count: 10,
                max_age: Duration::from_secs(1_000),
                max_bytes: 500,
            },
        );

        assert_eq!(pruned, vec![PathBuf::from("old"), PathBuf::from("large")]);
    }

    #[test]
    fn backup_retention_is_deterministic_for_equal_timestamps() {
        let now = UNIX_EPOCH + Duration::from_secs(10_000);
        let modified = now - Duration::from_secs(10);
        let candidates = vec![
            candidate("c", 1, modified),
            candidate("a", 1, modified),
            candidate("b", 1, modified),
        ];

        let pruned = select_config_backups_to_prune(
            candidates,
            now,
            ConfigBackupRetention {
                max_count: 2,
                max_age: Duration::MAX,
                max_bytes: u64::MAX,
            },
        );

        assert_eq!(pruned, vec![PathBuf::from("a")]);
    }

    #[test]
    fn changed_contents_get_their_own_copy_and_unchanged_contents_reuse_the_newest() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        let first = save(&target, "a = 1\n");
        assert_eq!(save(&target, "a = 1\n"), first);
        let second = save(&target, "a = 2\n");
        assert_ne!(second, first);
        // Only the newest copy is reused, so the order of states stays readable.
        let third = save(&target, "a = 1\n");
        assert_ne!(third, first);
        assert_eq!(std::fs::read_to_string(first).unwrap(), "a = 1\n");
        assert_eq!(std::fs::read_to_string(second).unwrap(), "a = 2\n");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn a_reused_copy_counts_its_age_from_the_last_edit() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        let copy = save(&target, "a = 1\n");
        let long_ago = SystemTime::now() - CONFIG_BACKUP_MAX_AGE * 2;
        OpenOptions::new()
            .write(true)
            .open(&copy)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        assert_eq!(save(&target, "a = 1\n"), copy);
        save(&target, "a = 2\n");
        assert_eq!(
            prune_config_backups(&target, CONFIG_BACKUP_RETENTION).unwrap(),
            0
        );
        assert!(copy.exists());
    }

    #[test]
    fn pruning_leaves_files_that_are_not_numbered_copies_of_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        for name in ["config.toml", "config.toml.bak", ".env.bak.1"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        for index in 0..13 {
            save(&target, &format!("a = {index}\n"));
        }
        assert_eq!(
            prune_config_backups(&target, CONFIG_BACKUP_RETENTION).unwrap(),
            3
        );
        for name in ["config.toml", "config.toml.bak", ".env.bak.1"] {
            assert!(dir.path().join(name).exists(), "{name}");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 13);
    }

    #[test]
    fn a_copy_that_cannot_be_restricted_is_removed_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        let error =
            create_config_backup(&target, b"secret", |_| Err(Error::other("refused"))).unwrap_err();
        assert!(error.to_string().contains("refused"), "{error}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_new_copy_outlives_copies_dated_in_the_future() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        for index in 0..10 {
            let copy = save(&target, &format!("a = {index}\n"));
            let future = SystemTime::now() + Duration::from_secs(3_600 + index);
            let file = OpenOptions::new().write(true).open(copy).unwrap();
            file.set_modified(future).unwrap();
        }
        let latest = save(&target, "a = 99\n");
        assert_eq!(
            prune_config_backups(&target, CONFIG_BACKUP_RETENTION).unwrap(),
            1
        );
        assert!(latest.exists());
        assert_eq!(save(&target, "a = 99\n"), latest);
    }

    #[test]
    fn a_folder_with_a_matching_name_neither_counts_nor_stops_pruning() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        let folder = dir.path().join("config.toml.bak.mine");
        std::fs::create_dir(&folder).unwrap();
        for index in 0..12 {
            save(&target, &format!("a = {index}\n"));
        }
        assert_eq!(
            prune_config_backups(&target, CONFIG_BACKUP_RETENTION).unwrap(),
            2
        );
        assert!(folder.exists());
    }

    #[test]
    fn writers_may_save_and_prune_at_the_same_time() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        std::thread::scope(|scope| {
            for writer in 0..8 {
                let target = &target;
                scope.spawn(move || {
                    for step in 0..20 {
                        save(target, &format!("a = \"{writer}.{step}\"\n"));
                        prune_config_backups(target, CONFIG_BACKUP_RETENTION).unwrap();
                    }
                });
            }
        });
        prune_config_backups(&target, CONFIG_BACKUP_RETENTION).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 10);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_never_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.toml");
        let outside = dir.path().join("outside");
        std::fs::write(&outside, "a = 1\n").unwrap();
        let link = dir.path().join("config.toml.bak.9");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let before = std::fs::metadata(&outside).unwrap().modified().unwrap();
        let copy = save(&target, "a = 1\n");
        assert_ne!(copy, link);
        let after = std::fs::metadata(&outside).unwrap().modified().unwrap();
        assert_eq!(before, after);
        let only_newest = ConfigBackupRetention {
            max_count: 1,
            ..CONFIG_BACKUP_RETENTION
        };
        prune_config_backups(&target, only_newest).unwrap();
        assert!(!link.exists() && copy.exists());
        assert_eq!(std::fs::read_to_string(outside).unwrap(), "a = 1\n");
    }

    #[cfg(unix)]
    #[test]
    fn copies_are_private_from_the_start() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        // `restrict` runs before any content is written: the file is already
        // private and still empty then.
        let copy = create_config_backup(&dir.path().join("config.toml"), b"a = 1\n", |path| {
            let created = std::fs::metadata(path)?;
            assert_eq!(created.permissions().mode() & 0o777, 0o600);
            assert_eq!(created.len(), 0);
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::read(copy).unwrap(), b"a = 1\n");
    }
}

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
#[path = "config_backup_tests.rs"]
mod tests;

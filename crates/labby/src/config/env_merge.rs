//! Shared `.env` merge primitive.
//!
//! `setup.draft.commit` and gateway config mutations write to `~/.labby/.env`
//! through this module. This is the only sanctioned way to mutate the file:
//!
//! 1. Backup is part of merge: `.env` → `.env.bak.<unix-seconds>` before any
//!    write. Backup retention pruned to the last 10 entries.
//! 2. Atomic write via [`labby_runtime::private_temp::new_in`] (same directory) +
//!    [`std::fs::File::sync_all`] + [`tempfile::NamedTempFile::persist`].
//! 3. Existing key order is preserved.
//! 4. Comments (`#`) and blank lines pass through unchanged.
//! 5. Dedupe by key — one entry per key in the output.
//! 6. Conflicts (key exists with different value): skip-and-warn unless the
//!    request or individual entry is forced.
//! 7. Values containing whitespace, `#`, or shell metacharacters are
//!    double-quoted with `\"` / `\\` escaping.
//! 8. Idempotence: running merge with the same inputs is a no-op (no backup,
//!    no rewrite).
//!
//! Secret files are owner-only: mode 0600 on Unix and a protected owner-only
//! DACL on Windows.

use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

use super::host_write::HostConfigLock;

/// Maximum number of `.env.bak.*` files retained after a successful merge.
pub const BACKUP_RETENTION: usize = 10;

/// Process-wide counter used to disambiguate same-millisecond backup names
/// without spinning on filesystem existence checks.
static BACKUP_COUNTER: AtomicU32 = AtomicU32::new(0);

/// Single key-value entry to merge into the target file.
#[derive(Debug, Clone)]
pub struct EnvEntry {
    pub key: String,
    pub value: String,
    /// Override an existing conflicting value for this entry only.
    pub force: bool,
}

impl EnvEntry {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            force: false,
        }
    }

    #[must_use]
    pub fn force(mut self) -> Self {
        self.force = true;
        self
    }
}

/// Caller-supplied request for [`merge`].
#[derive(Debug, Clone, Default)]
pub struct MergeRequest {
    /// Entries to merge in the order they should be considered.
    pub entries: Vec<EnvEntry>,
    /// When `true`, conflicting keys are overwritten instead of skipped.
    pub force: bool,
    /// When `Some(mtime)`, abort with [`MergeError::WriteConflict`] if the
    /// target's current mtime differs or is unavailable. Pass [`snapshot_mtime`]
    /// taken at read time to detect interleaved writers, including deletion.
    pub expected_mtime: Option<SystemTime>,
}

/// Outcome of a successful [`merge`].
#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct MergeOutcome {
    /// Number of entries that resulted in a key change (new key or override).
    pub written: usize,
    /// Human-readable warnings for skipped conflicts (`force=false`).
    pub skipped: Vec<String>,
    /// Path of the `.env.bak.<ts>` backup, if a backup was created. None
    /// indicates idempotent no-op (file unchanged).
    pub backup_path: Option<PathBuf>,
    /// Backup retention stats after this merge.
    pub pruned: PruneStats,
}

/// Dry-run classification for a merge request.
#[cfg(test)]
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct MergePreview {
    pub changes: Vec<PreviewChange>,
    pub skipped: Vec<String>,
    pub written: usize,
}

#[cfg(test)]
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub struct PreviewChange {
    pub key: String,
    pub status: PreviewStatus,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewStatus {
    Add,
    Update,
    Unchanged,
    Conflict,
}

#[derive(Debug, Clone, Copy, Default)]
#[allow(dead_code)]
pub struct PruneStats {
    pub kept: usize,
    pub removed: usize,
}

/// Stable error kinds for merge failures. Surface this through `kind()` when
/// building [`crate::dispatch::error::ToolError`] envelopes.
#[derive(Debug, thiserror::Error)]
#[allow(dead_code)]
pub enum MergeError {
    #[error("create temp file in {parent}: {source}")]
    TempCreate {
        parent: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("sync temp file: {source}")]
    SyncFailed {
        #[source]
        source: std::io::Error,
    },
    #[error("persist temp file across filesystems: {source}")]
    PersistCrossFs {
        #[source]
        source: std::io::Error,
    },
    #[error("write conflict ({reason}) on {path}")]
    WriteConflict {
        path: PathBuf,
        reason: WriteConflictReason,
    },
    #[error("write {path}: {reason:?}")]
    WriteFailed {
        path: PathBuf,
        reason: WriteFailReason,
    },
    #[error("rollback failed; backup retained at {backup_path}: {source}")]
    CommitRollbackFailed {
        backup_path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "commit replaced {path}, but the parent directory was not durably synced; recovery backup: {backup_path:?}: {source}"
    )]
    CommittedNotDurable {
        path: PathBuf,
        backup_path: Option<PathBuf>,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "commit replaced {path}, but post-commit maintenance failed; recovery backup: {backup_path:?}: {source}"
    )]
    CommittedMaintenanceFailed {
        path: PathBuf,
        backup_path: Option<PathBuf>,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, Copy)]
pub enum WriteConflictReason {
    MtimeSkew,
}

impl std::fmt::Display for WriteConflictReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MtimeSkew => write!(f, "mtime_skew"),
        }
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum WriteFailReason {
    StorageFull,
    PermissionDenied,
    Other(String),
}

impl WriteFailReason {
    fn from_io(err: &std::io::Error) -> Self {
        match err.kind() {
            ErrorKind::StorageFull => Self::StorageFull,
            ErrorKind::PermissionDenied => Self::PermissionDenied,
            _ => Self::Other(err.to_string()),
        }
    }
}

impl MergeError {
    /// Whether the file may have been replaced although the call failed.
    #[must_use]
    pub fn may_have_written(&self) -> bool {
        matches!(
            self,
            Self::CommitRollbackFailed { .. }
                | Self::CommittedNotDurable { .. }
                | Self::CommittedMaintenanceFailed { .. }
        )
    }

    /// Stable error kind string for dispatch envelopes (see `docs/dev/ERRORS.md`).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::TempCreate { .. } => "merge_temp_create",
            Self::SyncFailed { .. } => "merge_sync_failed",
            Self::PersistCrossFs { .. } => "merge_persist_cross_fs",
            Self::WriteConflict { .. } => "merge_write_conflict",
            Self::WriteFailed { .. } => "write_failed",
            Self::CommitRollbackFailed { .. } => "commit_rollback_failed",
            Self::CommittedNotDurable { .. } => "merge_committed_not_durable",
            Self::CommittedMaintenanceFailed { .. } => "merge_committed_maintenance_failed",
        }
    }
}

/// Read the current mtime of `path`, returning `None` if absent or unreadable.
pub fn snapshot_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

fn invalid_dotenv(path: &Path) -> MergeError {
    MergeError::WriteFailed {
        path: path.to_path_buf(),
        reason: WriteFailReason::Other("cannot rewrite an invalid dotenv file".into()),
    }
}

fn find_env_value<'a>(
    values: &'a HashMap<String, String>,
    key: &str,
    case_insensitive: bool,
) -> Option<&'a String> {
    values.iter().find_map(|(name, value)| {
        labby_runtime::helpers::environment_names_equal_with_case(name, key, case_insensitive)
            .then_some(value)
    })
}

fn collapse_request_entries(entries: &[EnvEntry], case_insensitive: bool) -> Vec<EnvEntry> {
    let mut result: Vec<EnvEntry> = Vec::new();
    for entry in entries {
        if let Some(slot) = result.iter_mut().find(|existing| {
            labby_runtime::helpers::environment_names_equal_with_case(
                &existing.key,
                &entry.key,
                case_insensitive,
            )
        }) {
            slot.value = entry.value.clone();
            slot.force = entry.force;
        } else {
            result.push(entry.clone());
        }
    }
    result
}

fn parse_env_assignments(path: &Path, raw: &str) -> Result<HashMap<String, String>, MergeError> {
    let mut values: HashMap<String, String> = HashMap::new();
    for entry in dotenvy::from_read_iter(raw.as_bytes()) {
        let (key, value) = entry.map_err(|_| invalid_dotenv(path))?;
        // dotenv loading preserves the first assignment of each name.
        if find_env_value(&values, &key, cfg!(windows)).is_none() {
            values.insert(key, value);
        }
    }
    Ok(values)
}

/// Merge `req.entries` into `path`, writing atomically with backup + prune.
/// Writers using this primitive are serialized through a sibling lock file.
pub fn merge(path: &Path, req: MergeRequest) -> Result<MergeOutcome, MergeError> {
    let parent = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    let host_lock = HostConfigLock::acquire(path).map_err(|error| MergeError::WriteFailed {
        path: path.to_path_buf(),
        reason: WriteFailReason::Other(error.to_string()),
    })?;
    let existing_raw = host_lock
        .read_raw()
        .map_err(|error| MergeError::WriteFailed {
            path: path.to_path_buf(),
            reason: WriteFailReason::Other(error.to_string()),
        })?;

    if let Some(expected) = req.expected_mtime
        && snapshot_mtime(path) != Some(expected)
    {
        return Err(MergeError::WriteConflict {
            path: path.to_path_buf(),
            reason: WriteConflictReason::MtimeSkew,
        });
    }

    let existing_map = parse_env_assignments(path, &existing_raw)?;

    // Collapse duplicate request keys before comparing against existing state.
    // Last value wins, while the output order follows the first occurrence.
    let request_entries = collapse_request_entries(&req.entries, cfg!(windows));

    // Classify each final entry.
    let mut skipped: Vec<String> = Vec::new();
    let mut overrides: HashMap<String, String> = HashMap::new();
    let mut new_keys: Vec<(String, String)> = Vec::new();
    let mut written_count: usize = 0;

    for entry in &request_entries {
        match find_env_value(&existing_map, &entry.key, cfg!(windows)) {
            None => {
                new_keys.push((entry.key.clone(), entry.value.clone()));
                written_count += 1;
            }
            Some(existing_val) if existing_val == &entry.value => {
                // Idempotent — no change.
            }
            Some(_) => {
                if req.force || entry.force {
                    overrides.insert(entry.key.clone(), entry.value.clone());
                    written_count += 1;
                } else {
                    skipped.push(conflict_warning(&entry.key));
                }
            }
        }
    }

    // Idempotent fast path: nothing to write, nothing to back up.
    if overrides.is_empty() && new_keys.is_empty() {
        return Ok(MergeOutcome {
            written: 0,
            skipped,
            backup_path: None,
            pruned: PruneStats::default(),
        });
    }

    // Backup BEFORE any write.
    let backup_path = if path.exists() {
        Some(create_backup(path)?)
    } else {
        None
    };

    // Rewrite logical assignments, preserving unrelated multiline values and
    // comments byte-for-byte. The shared parser handles exports and duplicates.
    let mut output = existing_raw;
    for (key, value) in &overrides {
        let assignment = format!("{key}={}", quote_value(value));
        output = labby_runtime::dotenv::rewrite_key(&output, key, Some(&assignment))
            .map_err(|_| invalid_dotenv(path))?;
    }
    if !new_keys.is_empty() {
        if !output.is_empty() {
            if !output.ends_with('\n') {
                output.push('\n');
            }
            if !output.ends_with("\n\n") {
                output.push('\n');
            }
        }
        for (key, value) in &new_keys {
            let assignment = format!("{key}={}", quote_value(value));
            output = labby_runtime::dotenv::rewrite_key(&output, key, Some(&assignment))
                .map_err(|_| invalid_dotenv(path))?;
        }
    }

    // Atomic write.
    host_lock
        .write(&output)
        .map_err(|error| MergeError::WriteFailed {
            path: path.to_path_buf(),
            reason: WriteFailReason::Other(error.to_string()),
        })?;

    // Prune backups (post-write).
    let pruned =
        prune_backups(&parent, path).map_err(|source| MergeError::CommittedMaintenanceFailed {
            path: path.to_path_buf(),
            backup_path: backup_path.clone(),
            source,
        })?;

    Ok(MergeOutcome {
        written: written_count,
        skipped,
        backup_path,
        pruned,
    })
}

/// Remove one credential key through the canonical compensation primitive.
pub fn remove_key(path: &Path, key: &str) -> Result<MergeOutcome, MergeError> {
    rewrite_key(path, key, None, None)
}

/// Remove `key`, unless the file changed since `expected` was taken.
pub fn remove_key_if_unchanged(
    path: &Path,
    key: &str,
    expected: Option<SystemTime>,
) -> Result<MergeOutcome, MergeError> {
    rewrite_key(path, key, None, expected)
}

/// Restore the effective credential under one host lock. Canonicalize only this
/// key (including exported/duplicate rows), retaining unrelated current bytes.
pub fn restore_key(
    path: &Path,
    key: &str,
    previous: Option<&str>,
) -> Result<MergeOutcome, MergeError> {
    rewrite_key(path, key, previous, None)
}

fn rewrite_key(
    path: &Path,
    key: &str,
    previous: Option<&str>,
    expected: Option<SystemTime>,
) -> Result<MergeOutcome, MergeError> {
    let write_error = |error: super::host_write::HostWriteError| MergeError::WriteFailed {
        path: path.to_path_buf(),
        reason: WriteFailReason::Other(error.to_string()),
    };
    let lock = HostConfigLock::acquire(path).map_err(write_error)?;
    let raw = lock.read_raw().map_err(write_error)?;
    if expected.is_some() && snapshot_mtime(path) != expected {
        return Err(MergeError::WriteConflict {
            path: path.to_path_buf(),
            reason: WriteConflictReason::MtimeSkew,
        });
    }
    let replacement = previous.map(|value| format!("{key}={}", quote_value(value)));
    let output =
        labby_runtime::dotenv::rewrite_key(&raw, key, replacement.as_deref()).map_err(|_| {
            MergeError::WriteFailed {
                path: path.to_path_buf(),
                reason: WriteFailReason::Other("cannot rewrite an invalid dotenv file".into()),
            }
        })?;
    if output == raw {
        return Ok(MergeOutcome::default());
    }
    let backup_path = if path.exists() {
        Some(create_backup(path)?)
    } else {
        None
    };
    lock.write(&output).map_err(write_error)?;
    let parent = path.parent().unwrap_or(Path::new("."));
    let pruned =
        prune_backups(parent, path).map_err(|source| MergeError::CommittedMaintenanceFailed {
            path: path.to_path_buf(),
            backup_path: backup_path.clone(),
            source,
        })?;
    Ok(MergeOutcome {
        written: 1,
        backup_path,
        pruned,
        ..Default::default()
    })
}

/// Classify a merge without writing, backing up, or pruning files.
#[cfg(test)]
pub fn preview(path: &Path, req: &MergeRequest) -> Result<MergePreview, MergeError> {
    let existing_raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(MergeError::WriteFailed {
                path: path.to_path_buf(),
                reason: WriteFailReason::from_io(&e),
            });
        }
    };

    let existing_map = parse_env_assignments(path, &existing_raw)?;

    let request_entries = collapse_request_entries(&req.entries, cfg!(windows));

    let mut preview = MergePreview::default();
    for entry in request_entries {
        match find_env_value(&existing_map, &entry.key, cfg!(windows)) {
            None => {
                preview.written += 1;
                preview.changes.push(PreviewChange {
                    key: entry.key,
                    status: PreviewStatus::Add,
                });
            }
            Some(existing_val) if existing_val == &entry.value => {
                preview.changes.push(PreviewChange {
                    key: entry.key,
                    status: PreviewStatus::Unchanged,
                });
            }
            Some(_) if req.force || entry.force => {
                preview.written += 1;
                preview.changes.push(PreviewChange {
                    key: entry.key,
                    status: PreviewStatus::Update,
                });
            }
            Some(_) => {
                preview.skipped.push(conflict_warning(&entry.key));
                preview.changes.push(PreviewChange {
                    key: entry.key,
                    status: PreviewStatus::Conflict,
                });
            }
        }
    }
    Ok(preview)
}

fn conflict_warning(key: &str) -> String {
    format!("CONFLICT: {key} already set; skipping (set force=true to overwrite)")
}

#[allow(dead_code)]
fn write_atomically(
    path: &Path,
    lines: &[String],
    parent: &Path,
    backup_path: Option<&Path>,
) -> Result<(), MergeError> {
    let mut tmp =
        labby_runtime::private_temp::new_in(parent).map_err(|e| MergeError::TempCreate {
            parent: parent.to_path_buf(),
            source: e,
        })?;
    set_secure_perms(tmp.path())?;
    #[cfg(windows)]
    labby_winjob::fs::set_created_owner(tmp.path(), tmp.as_file(), false).map_err(|error| {
        MergeError::WriteFailed {
            path: path.to_path_buf(),
            reason: WriteFailReason::from_io(&error),
        }
    })?;
    #[cfg(windows)]
    labby_winjob::fs::verify_private_acl(tmp.as_file()).map_err(|error| {
        MergeError::WriteFailed {
            path: path.to_path_buf(),
            reason: WriteFailReason::Other(format!("private environment temporary: {error}")),
        }
    })?;
    {
        let file = tmp.as_file_mut();
        for line in lines {
            writeln!(file, "{line}").map_err(|e| MergeError::WriteFailed {
                path: path.to_path_buf(),
                reason: WriteFailReason::from_io(&e),
            })?;
        }
        file.sync_all()
            .map_err(|e| MergeError::SyncFailed { source: e })?;
    }
    tmp.persist(path).map_err(|persist_err| {
        let io_err = persist_err.error;
        // EXDEV (18 on Linux) signals a cross-filesystem rename; the temp must
        // be in the same directory as the target to avoid this.
        if io_err.raw_os_error() == Some(18) {
            MergeError::PersistCrossFs { source: io_err }
        } else {
            MergeError::WriteFailed {
                path: path.to_path_buf(),
                reason: WriteFailReason::from_io(&io_err),
            }
        }
    })?;
    // fsync the parent directory so the rename is durable across power loss.
    // tempfile::persist guarantees atomicity on the rename, but Linux durability
    // requires an additional fsync on the parent to flush the directory entry.
    set_secure_perms(path).map_err(|error| MergeError::CommittedMaintenanceFailed {
        path: path.to_path_buf(),
        backup_path: backup_path.map(Path::to_path_buf),
        source: std::io::Error::other(error.to_string()),
    })?;
    sync_parent_directory(parent).map_err(|source| MergeError::CommittedNotDurable {
        path: path.to_path_buf(),
        backup_path: backup_path.map(Path::to_path_buf),
        source,
    })?;
    Ok(())
}

#[cfg(unix)]
fn sync_parent_directory(parent: &Path) -> std::io::Result<()> {
    fs::File::open(parent)?.sync_all()
}

#[cfg(windows)]
fn sync_parent_directory(parent: &Path) -> std::io::Result<()> {
    // File data is flushed before atomic replacement. Windows does not provide
    // the Unix directory-fsync guarantee here; still reject an absent,
    // non-directory, or reparse-point parent rather than reporting success.
    labby_winjob::fs::open_directory(parent).map(drop)
}

#[cfg(unix)]
fn set_secure_perms(path: &Path) -> Result<(), MergeError> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)
        .map_err(|error| MergeError::WriteFailed {
            path: path.to_path_buf(),
            reason: WriteFailReason::from_io(&error),
        })?
        .permissions();
    perms.set_mode(0o600);
    fs::set_permissions(path, perms).map_err(|error| MergeError::WriteFailed {
        path: path.to_path_buf(),
        reason: WriteFailReason::from_io(&error),
    })
}

#[cfg(windows)]
fn set_secure_perms(path: &Path) -> Result<(), MergeError> {
    labby_auth::util::harden_secret_file(path).map_err(|error| MergeError::WriteFailed {
        path: path.to_path_buf(),
        reason: WriteFailReason::Other(error.to_string()),
    })
}

fn create_backup(path: &Path) -> Result<PathBuf, MergeError> {
    // Millisecond timestamp + monotonic process counter + pid disambiguates
    // same-millisecond commits without filesystem existence checks.
    let ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let counter = BACKUP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let backup = PathBuf::from(format!("{}.bak.{ms}.{pid}.{counter}", path.display()));
    copy_file_contents(path, &backup).map_err(|e| MergeError::WriteFailed {
        path: backup.clone(),
        reason: WriteFailReason::from_io(&e),
    })?;
    set_secure_perms(&backup)?;
    Ok(backup)
}

fn prune_backups(parent: &Path, target: &Path) -> std::io::Result<PruneStats> {
    prune_backups_with_retention(
        parent,
        target,
        super::ConfigBackupRetention {
            max_count: BACKUP_RETENTION,
            max_age: super::CONFIG_BACKUP_MAX_AGE,
            max_bytes: super::CONFIG_BACKUP_MAX_BYTES,
        },
    )
}

fn prune_backups_with_retention(
    parent: &Path,
    target: &Path,
    retention: super::ConfigBackupRetention,
) -> std::io::Result<PruneStats> {
    let target_name = target.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if target_name.is_empty() {
        return Ok(PruneStats::default());
    }
    let prefix = format!("{target_name}.bak.");
    let mut backups = Vec::new();
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with(&prefix) {
            continue;
        }
        let metadata = entry.metadata()?;
        backups.push(super::ConfigBackupCandidate {
            path: entry.path(),
            modified: metadata.modified()?,
            bytes: metadata.len(),
        });
    }
    let original_count = backups.len();
    let removals = super::select_config_backups_to_prune(backups, SystemTime::now(), retention);
    let mut removed = 0;
    for path in removals {
        fs::remove_file(path)?;
        removed += 1;
    }
    if removed != 0 {
        sync_parent_directory(parent)?;
    }
    Ok(PruneStats {
        kept: original_count.saturating_sub(removed),
        removed,
    })
}

/// Restore a backup over `target`. Used by setup.draft.commit on rollback.
#[allow(dead_code)]
pub fn restore_backup(target: &Path, backup: &Path) -> Result<(), MergeError> {
    copy_file_contents(backup, target).map_err(|e| MergeError::CommitRollbackFailed {
        backup_path: backup.to_path_buf(),
        source: e,
    })?;
    set_secure_perms(target)?;
    Ok(())
}

fn copy_file_contents(src: &Path, dest_path: &Path) -> std::io::Result<()> {
    let mut src = fs::File::open(src)?;
    let dest_existed = dest_path.exists();
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut dest = options.open(dest_path)?;
    if let Err(error) = labby_auth::util::harden_secret_file(dest_path) {
        drop(dest);
        if !dest_existed {
            drop(fs::remove_file(dest_path));
        }
        return Err(std::io::Error::other(error.to_string()));
    }
    #[cfg(windows)]
    if !dest_existed {
        if let Err(error) = labby_winjob::fs::set_created_owner(dest_path, &dest, false) {
            drop(dest);
            drop(fs::remove_file(dest_path));
            return Err(error);
        }
    }
    let copied = std::io::copy(&mut src, &mut dest).map(|_| ());
    if copied.is_err() && !dest_existed {
        drop(dest);
        drop(fs::remove_file(dest_path));
    }
    copied
}

fn quote_value(value: &str) -> String {
    let needs_quote = value.is_empty()
        || value
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '#' | '"' | '\\' | '$' | '`' | '\''));
    if !needs_quote {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str(r#"\""#),
            '\\' => out.push_str(r"\\"),
            '$' => out.push_str(r"\$"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Strip enclosing double quotes from a serialized `.env` value and undo
/// the `\"` / `\\` / `\$` escapes applied by the private `quote_value` helper. Pub so the dispatch
/// layer can use the same parser when reading `.env.draft` directly
/// (no second copy of the same logic in `dispatch/setup/draft.rs`).
#[must_use]
pub fn strip_quotes(value: &str) -> String {
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        value[1..value.len() - 1]
            .replace(r#"\""#, "\"")
            .replace(r"\$", "$")
            .replace(r"\\", r"\")
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn credential_literal_dollar_roundtrips_through_restore_and_draft_decoder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        for value in [
            r"prefix${LABBY_TEST_LITERAL_SECRET_UNSET_91B09}slash\$suffix",
            r"$",
            r"\$",
            r"\\$",
            r#"quote\"$suffix"#,
            "first\n${LABBY_TEST_LITERAL_SECRET_UNSET_91B09}\nlast",
        ] {
            restore_key(&path, "TOKEN", Some(value)).unwrap();
            let raw = fs::read_to_string(&path).unwrap();
            let (_, loaded) = dotenvy::from_read_iter(raw.as_bytes())
                .next()
                .unwrap()
                .unwrap();
            assert_eq!(loaded, value);
            assert_eq!(strip_quotes(&quote_value(value)), value);
        }
    }

    #[test]
    fn multiline_credential_restore_preserves_unrelated_assignment_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        let unrelated = "# operator comment\r\nNOTE=\"first\r\nTOKEN=keep-this-value\r\nlast\"\r\n";
        let raw = format!("{unrelated}TOKEN=abc\n");
        fs::write(&path, &raw).unwrap();
        assert_eq!(restore_key(&path, "TOKEN", Some("abc")).unwrap().written, 0);
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        restore_key(&path, "TOKEN", Some("replacement")).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{unrelated}TOKEN=replacement\n")
        );
        remove_key(&path, "TOKEN").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), unrelated);
    }

    #[test]
    fn multiline_credential_restore_removes_complete_target_assignments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        let raw = "# top\nexport TOKEN=\"old\nOTHER=inside-token\nlast\"\nTOKEN=duplicate\nKEEP=unchanged";
        fs::write(&path, raw).unwrap();
        restore_key(&path, "TOKEN", Some("new")).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# top\nTOKEN=new\nKEEP=unchanged"
        );
        remove_key(&path, "TOKEN").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "# top\nKEEP=unchanged");
    }

    #[test]
    fn multiline_credential_restore_rejects_unclosed_values_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        let raw = "NOTE=\"first\nTOKEN=continuation\n";
        fs::write(&path, raw).unwrap();
        assert!(restore_key(&path, "TOKEN", Some("new")).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        assert!(fs::read_dir(dir.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".env.bak.")
        }));
    }

    fn write_initial(dir: &Path, name: &str, contents: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn merge_preserves_multiline_values_and_exported_assignments() {
        let directory = crate::access::test_support::secure_tempdir();
        let path = directory.path().join(".env");
        let note = "NOTE=\"first\nTOKEN=embedded\nlast\"\n";
        fs::write(&path, format!("{note}export TOKEN=old\nTOKEN=duplicate\n")).unwrap();
        let request = MergeRequest {
            entries: vec![EnvEntry::new("TOKEN", "new")],
            force: true,
            ..Default::default()
        };
        assert_eq!(merge(&path, request.clone()).unwrap().written, 1);
        let raw = fs::read_to_string(&path).unwrap();
        assert!(
            raw.starts_with(note),
            "unrelated multiline bytes changed: {raw:?}"
        );
        let values: Vec<_> = dotenvy::from_read_iter(raw.as_bytes())
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            values,
            vec![
                ("NOTE".into(), "first\nTOKEN=embedded\nlast".into()),
                ("TOKEN".into(), "new".into())
            ]
        );
        assert_eq!(merge(&path, request).unwrap().written, 0);
        assert_eq!(fs::read_to_string(path).unwrap(), raw);
    }

    #[test]
    fn merge_name_resolution_uses_explicit_platform_case_semantics() {
        let values = HashMap::from([("Token".into(), "old".into())]);
        assert_eq!(
            find_env_value(&values, "TOKEN", true).map(String::as_str),
            Some("old")
        );
        assert_eq!(find_env_value(&values, "TOKEN", false), None);
        let entries = [
            EnvEntry::new("Token", "first"),
            EnvEntry::new("TOKEN", "last").force(),
        ];
        let windows = collapse_request_entries(&entries, true);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].value, "last");
        assert!(windows[0].force);
        assert_eq!(collapse_request_entries(&entries, false).len(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn merge_and_preview_use_windows_environment_name_equivalence() {
        let directory = crate::access::test_support::secure_tempdir();
        let path = directory.path().join(".env");
        fs::write(&path, "Token=old\n").unwrap();
        let mut request = MergeRequest {
            entries: vec![EnvEntry::new("TOKEN", "new")],
            ..Default::default()
        };
        assert!(matches!(
            preview(&path, &request).unwrap().changes[0].status,
            PreviewStatus::Conflict
        ));
        assert_eq!(merge(&path, request.clone()).unwrap().written, 0);
        assert_eq!(fs::read_to_string(&path).unwrap(), "Token=old\n");
        request.force = true;
        assert_eq!(merge(&path, request).unwrap().written, 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), "TOKEN=new\n");

        fs::write(&path, "").unwrap();
        let request = MergeRequest {
            entries: vec![
                EnvEntry::new("Token", "first"),
                EnvEntry::new("TOKEN", "last"),
            ],
            ..Default::default()
        };
        assert_eq!(preview(&path, &request).unwrap().written, 1);
        assert_eq!(merge(&path, request).unwrap().written, 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), "Token=last\n");
    }

    #[cfg(windows)]
    #[test]
    fn merged_env_and_backup_support_protected_current_user_reads() {
        let directory = crate::access::test_support::secure_tempdir();
        let path = directory.path().join(".env");
        let assert_private_contents = |file_path: &Path, expected: &[u8]| {
            let parents = labby_winjob::fs::AncestorGuard::for_file(file_path).unwrap();
            parents.verify_parent_acl().expect("merged env parent ACL");
            let file = labby_winjob::fs::open_read(file_path, false).unwrap();
            labby_winjob::fs::verify_private_acl(&file).expect("merged env file owner and ACL");
            drop(file);
            drop(parents);
            let bytes = crate::installation::secure_file::read_private(file_path).unwrap();
            assert_eq!(bytes, expected);
        };

        let initial = merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("LABBY_LOG", "first")],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(initial.written, 1);
        assert!(initial.skipped.is_empty());
        assert!(initial.backup_path.is_none());
        assert_private_contents(&path, b"LABBY_LOG=first\n");

        let skipped = merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("LABBY_LOG", "second")],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(skipped.written, 0);
        assert_eq!(skipped.skipped, vec![conflict_warning("LABBY_LOG")]);
        assert!(skipped.backup_path.is_none());
        assert_private_contents(&path, b"LABBY_LOG=first\n");

        let overwritten = merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("LABBY_LOG", "second")],
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(overwritten.written, 1);
        assert!(overwritten.skipped.is_empty());
        let backup = overwritten
            .backup_path
            .expect("forced merge creates backup");
        assert_private_contents(&path, b"LABBY_LOG=second\n");
        assert_private_contents(&backup, b"LABBY_LOG=first\n");
    }

    #[test]
    fn remove_key_preserves_comments_exports_and_unrelated_current_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        let raw = "# operator note\nexport\tTOKEN=one\nTOKEN=two\nexport=literal-key\nTOKEN_SUFFIX=keep\nOTHER=\"new writer\"\n";
        fs::write(&path, raw).unwrap();
        let outcome = remove_key(&path, "TOKEN").unwrap();
        assert_eq!(outcome.written, 1);
        assert_eq!(
            fs::read_to_string(outcome.backup_path.unwrap()).unwrap(),
            raw
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# operator note\nexport=literal-key\nTOKEN_SUFFIX=keep\nOTHER=\"new writer\"\n"
        );
        assert_eq!(remove_key(&path, "TOKEN").unwrap().written, 0);
    }

    #[test]
    fn idempotent_no_change_skips_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_initial(dir.path(), ".env", "FOO=bar\n");
        let outcome = merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("FOO", "bar")],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(outcome.written, 0);
        assert!(outcome.backup_path.is_none());
    }

    #[test]
    fn appends_new_key_with_blank_separator() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_initial(dir.path(), ".env", "FOO=bar\n");
        merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("BAR", "baz")],
                ..Default::default()
            },
        )
        .unwrap();
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("FOO=bar"));
        assert!(after.contains("BAR=baz"));
        // FOO must precede BAR (order preservation + append semantics).
        assert!(after.find("FOO=").unwrap() < after.find("BAR=").unwrap());
    }

    #[test]
    fn preserves_comments_and_blank_lines() {
        let dir = tempfile::tempdir().unwrap();
        let initial = "# top comment\n\nFOO=1\n# inline\nBAR=2\n";
        let path = write_initial(dir.path(), ".env", initial);
        merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("FOO", "1.5")],
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("# top comment"));
        assert!(after.contains("# inline"));
        assert!(after.contains("FOO=1.5"));
        assert!(after.contains("BAR=2"));
        // Blank line preserved between comment and FOO.
        assert!(after.contains("# top comment\n\nFOO="));
    }

    #[test]
    fn skip_and_warn_on_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_initial(dir.path(), ".env", "FOO=bar\n");
        let outcome = merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("FOO", "baz")],
                force: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(outcome.written, 0);
        assert_eq!(outcome.skipped.len(), 1);
        assert!(!outcome.skipped[0].contains("bar"));
        assert!(fs::read_to_string(&path).unwrap().contains("FOO=bar"));
    }

    #[test]
    fn preview_classifies_without_writing_or_leaking_existing_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_initial(dir.path(), ".env", "FOO=secret\nBAR=same\n");
        let outcome = preview(
            &path,
            &MergeRequest {
                entries: vec![
                    EnvEntry::new("FOO", "new-secret"),
                    EnvEntry::new("BAR", "same"),
                    EnvEntry::new("BAZ", "new"),
                ],
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(outcome.written, 1);
        assert_eq!(outcome.skipped.len(), 1);
        assert!(!outcome.skipped[0].contains("secret"));
        assert!(fs::read_to_string(&path).unwrap().contains("FOO=secret"));
    }

    #[test]
    fn force_overwrite_replaces_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_initial(dir.path(), ".env", "FOO=bar\n");
        let outcome = merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("FOO", "baz")],
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(outcome.written, 1);
        assert!(outcome.backup_path.is_some());
        assert!(fs::read_to_string(&path).unwrap().contains("FOO=baz"));
    }

    #[cfg(unix)]
    #[test]
    fn merge_uses_private_persistent_lock() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = write_initial(dir.path(), ".env", "FOO=bar\n");
        merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("BAR", "baz")],
                ..Default::default()
            },
        )
        .unwrap();
        let lock_path = PathBuf::from(format!("{}.lock", path.display()));
        assert_eq!(
            fs::metadata(lock_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn entry_force_overwrites_only_selected_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_initial(dir.path(), ".env", "SERVER=old\nAUTH=oauth\n");
        let outcome = merge(
            &path,
            MergeRequest {
                entries: vec![
                    EnvEntry::new("SERVER", "new").force(),
                    EnvEntry::new("AUTH", "bearer"),
                ],
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(outcome.written, 1);
        assert_eq!(outcome.skipped.len(), 1);
        let after = fs::read_to_string(path).unwrap();
        assert!(after.contains("SERVER=new"));
        assert!(after.contains("AUTH=oauth"));
    }

    #[test]
    fn merge_waits_for_path_lock_before_reading() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_initial(dir.path(), ".env", "FOO=initial\n");
        let lock_path = PathBuf::from(format!("{}.lock", path.display()));
        let lock_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)
            .unwrap();
        lock_file.lock().unwrap();

        let merge_path = path.clone();
        let handle = std::thread::spawn(move || {
            merge(
                &merge_path,
                MergeRequest {
                    entries: vec![EnvEntry::new("BAR", "added")],
                    ..Default::default()
                },
            )
            .unwrap();
        });
        std::thread::sleep(std::time::Duration::from_millis(25));
        assert!(!handle.is_finished());
        fs::write(&path, "FOO=updated\n").unwrap();
        fs::File::unlock(&lock_file).unwrap();
        handle.join().unwrap();

        let after = fs::read_to_string(path).unwrap();
        assert!(after.contains("FOO=updated"));
        assert!(after.contains("BAR=added"));
    }

    #[test]
    fn quotes_values_with_whitespace_and_metachars() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        merge(
            &path,
            MergeRequest {
                entries: vec![
                    EnvEntry::new("WITH_SPACES", "hello world"),
                    EnvEntry::new("WITH_HASH", "abc#def"),
                    EnvEntry::new("PLAIN", "alphanum"),
                ],
                ..Default::default()
            },
        )
        .unwrap();
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains(r#"WITH_SPACES="hello world""#));
        assert!(after.contains(r#"WITH_HASH="abc#def""#));
        assert!(after.contains("PLAIN=alphanum"));
    }

    #[test]
    fn mtime_skew_returns_write_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_initial(dir.path(), ".env", "FOO=bar\n");
        let stale = SystemTime::UNIX_EPOCH;
        let err = merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("FOO", "baz")],
                force: true,
                expected_mtime: Some(stale),
            },
        )
        .unwrap_err();
        assert_eq!(err.kind(), "merge_write_conflict");
        match err {
            MergeError::WriteConflict { reason, .. } => {
                assert!(matches!(reason, WriteConflictReason::MtimeSkew));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn deleted_snapshotted_target_returns_write_conflict_without_recreating_env() {
        for force in [false, true] {
            let dir = crate::access::test_support::secure_tempdir();
            let path = dir.path().join(".env");
            crate::installation::secure_file::publish_new(&path, b"FOO=before\n")
                .expect("publish private original env");
            let expected = snapshot_mtime(&path).expect("snapshot the existing target");
            fs::remove_file(&path).expect("delete target after its snapshot");

            let error = merge(
                &path,
                MergeRequest {
                    entries: vec![EnvEntry::new("FOO", "after")],
                    force,
                    expected_mtime: Some(expected),
                },
            )
            .expect_err("a deleted snapshot target cannot be recreated by a stale merge");
            assert_eq!(error.kind(), "merge_write_conflict");
            assert!(matches!(
                error,
                MergeError::WriteConflict {
                    reason: WriteConflictReason::MtimeSkew,
                    ..
                }
            ));
            assert!(!path.exists(), "force={force}: stale merge recreated env");
            assert!(
                fs::read_dir(dir.path())
                    .unwrap()
                    .all(|entry| entry.unwrap().file_name() == ".env.lock"),
                "force={force}: rejected merge created a backup or temporary artifact"
            );
        }
    }

    #[test]
    fn merge_without_expected_mtime_recreates_deleted_target() {
        let dir = crate::access::test_support::secure_tempdir();
        let path = dir.path().join(".env");
        crate::installation::secure_file::publish_new(&path, b"FOO=before\n")
            .expect("publish private original env");
        fs::remove_file(&path).expect("delete the original env");

        let outcome = merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("FOO", "after")],
                expected_mtime: None,
                ..Default::default()
            },
        )
        .expect("an unconditional merge may recreate a deleted target");
        assert_eq!(outcome.written, 1);
        assert!(outcome.backup_path.is_none());
        assert_eq!(fs::read(&path).unwrap(), b"FOO=after\n");
    }

    #[test]
    fn backup_pruning_keeps_last_ten() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_initial(dir.path(), ".env", "FOO=0\n");
        for i in 1..=15 {
            // Force a backup each iteration by changing the value.
            merge(
                &path,
                MergeRequest {
                    entries: vec![EnvEntry::new("FOO", i.to_string())],
                    force: true,
                    ..Default::default()
                },
            )
            .unwrap();
            // Tweak mtime so each backup has a unique timestamp.
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let backups: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(".env.bak."))
            .collect();
        assert_eq!(
            backups.len(),
            BACKUP_RETENTION,
            "expected {BACKUP_RETENTION} backups, got {}",
            backups.len()
        );
    }

    #[test]
    fn dotenv_backup_pruning_applies_byte_budget_and_preserves_newest() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join(".env");
        let oldest = dir.path().join(".env.bak.1");
        let newest = dir.path().join(".env.bak.2");
        fs::write(&oldest, vec![b'a'; 32]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        fs::write(&newest, vec![b'b'; 32]).unwrap();

        let stats = prune_backups_with_retention(
            dir.path(),
            &target,
            super::super::ConfigBackupRetention {
                max_count: 10,
                max_age: std::time::Duration::MAX,
                max_bytes: 16,
            },
        )
        .unwrap();

        assert_eq!(stats.removed, 1);
        assert!(!oldest.exists());
        assert!(newest.exists(), "newest known-good backup must survive");
    }

    #[test]
    fn merge_reports_committed_with_recovery_metadata_when_backup_pruning_fails() {
        let dir = tempfile::tempdir().unwrap();
        let target = write_initial(dir.path(), ".env", "FOO=before\n");
        for index in 0..=BACKUP_RETENTION {
            let backup = dir.path().join(format!(".env.bak.{index:02}"));
            if index == 0 {
                fs::create_dir(&backup).unwrap();
            } else {
                fs::write(&backup, "backup").unwrap();
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        let error = merge(
            &target,
            MergeRequest {
                entries: vec![EnvEntry::new("FOO", "after")],
                force: true,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(fs::read_to_string(&target).unwrap(), "FOO=after\n");
        match error {
            MergeError::CommittedMaintenanceFailed { backup_path, .. } => {
                assert!(backup_path.is_some(), "recovery backup must be reported");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn parent_directory_sync_failure_is_visible() {
        let missing = tempfile::tempdir().unwrap().path().join("missing-parent");

        assert!(sync_parent_directory(&missing).is_err());
    }

    #[test]
    fn dedupes_within_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        merge(
            &path,
            MergeRequest {
                entries: vec![
                    EnvEntry::new("FOO", "first"),
                    EnvEntry::new("FOO", "second"),
                ],
                ..Default::default()
            },
        )
        .unwrap();
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("FOO=second"));
        assert_eq!(after.matches("FOO=").count(), 1);
    }

    #[test]
    fn restore_backup_recovers_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_initial(dir.path(), ".env", "FOO=original\n");
        let outcome = merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("FOO", "modified")],
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        let backup = outcome.backup_path.expect("backup created");
        restore_backup(&path, &backup).unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains("FOO=original"));
    }

    #[cfg(unix)]
    #[test]
    fn copy_file_contents_creates_destination_with_secure_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let source = write_initial(dir.path(), "source.env", "SECRET=value\n");
        let dest = dir.path().join("dest.env");

        copy_file_contents(&source, &dest).unwrap();

        let mode = fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected 0600, got {mode:o}");
    }

    #[test]
    fn error_kind_strings_are_stable() {
        // Pin the public stable kind strings used in docs/dev/ERRORS.md.
        let cases: &[(&str, MergeError)] = &[
            (
                "merge_temp_create",
                MergeError::TempCreate {
                    parent: PathBuf::from("/x"),
                    source: std::io::Error::other("e"),
                },
            ),
            (
                "merge_sync_failed",
                MergeError::SyncFailed {
                    source: std::io::Error::other("e"),
                },
            ),
            (
                "merge_persist_cross_fs",
                MergeError::PersistCrossFs {
                    source: std::io::Error::other("e"),
                },
            ),
            (
                "merge_write_conflict",
                MergeError::WriteConflict {
                    path: PathBuf::from("/x"),
                    reason: WriteConflictReason::MtimeSkew,
                },
            ),
            (
                "write_failed",
                MergeError::WriteFailed {
                    path: PathBuf::from("/x"),
                    reason: WriteFailReason::Other("e".into()),
                },
            ),
            (
                "commit_rollback_failed",
                MergeError::CommitRollbackFailed {
                    backup_path: PathBuf::from("/x"),
                    source: std::io::Error::other("e"),
                },
            ),
        ];
        for (expected, err) in cases {
            assert_eq!(err.kind(), *expected);
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config {
            cases: 64,
            ..proptest::test_runner::Config::default()
        })]

        /// merge(merge(empty, X), X) is identical to merge(empty, X) — no churn.
        #[test]
        fn idempotent_under_repeat_application(
            entries in proptest::collection::vec(
                (
                    "[A-Z][A-Z0-9_]{0,15}",
                    "[a-zA-Z0-9 _.-]{0,32}",
                ),
                0..8,
            )
        ) {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(".env");

            let to_entries = |v: &Vec<(String, String)>| -> Vec<EnvEntry> {
                v.iter().map(|(k, val)| EnvEntry::new(k.clone(), val.clone())).collect()
            };

            merge(&path, MergeRequest {
                entries: to_entries(&entries),
                force: true,
                ..Default::default()
            }).unwrap();

            let snapshot = fs::read_to_string(&path).unwrap_or_default();

            let outcome = merge(&path, MergeRequest {
                entries: to_entries(&entries),
                force: true,
                ..Default::default()
            }).unwrap();

            // Second application must be a no-op.
            assert_eq!(outcome.written, 0);
            assert!(outcome.backup_path.is_none());
            let after = fs::read_to_string(&path).unwrap_or_default();
            assert_eq!(after, snapshot, "file mutated on idempotent reapply");
        }

        /// Comments and blank lines from the original file survive merge.
        #[test]
        fn preserves_comments_property(
            tail in "[a-zA-Z0-9_=.\\- ]{0,40}",
        ) {
            let dir = tempfile::tempdir().unwrap();
            let initial = format!(
                "# top comment\n\nFOO=existing\n# inline {tail}\nBAR=baz\n"
            );
            let path = dir.path().join(".env");
            fs::write(&path, &initial).unwrap();

            merge(&path, MergeRequest {
                entries: vec![EnvEntry::new("NEW_KEY", "value")],
                ..Default::default()
            }).unwrap();

            let after = fs::read_to_string(&path).unwrap();
            assert!(after.contains("# top comment"));
            assert!(after.contains(&format!("# inline {tail}")));
        }
    }

    // Inherently unix-only: asserts 0o600 mode bits. Whole-fn gated rather than
    // wrapping the body in `#[cfg(unix)] { ... }` (which would compile to an
    // empty test that still counts on Windows).
    #[cfg(unix)]
    #[test]
    fn unix_perms_set_to_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("FOO", "bar")],
                ..Default::default()
            },
        )
        .unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected 0600, got {mode:o}");
    }
}

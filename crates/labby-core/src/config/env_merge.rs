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
use std::io::ErrorKind;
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
/// building [`labby_runtime::error::ToolError`] envelopes.
#[derive(Debug, thiserror::Error)]
#[allow(dead_code)]
pub enum MergeError {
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
            Self::CommittedNotDurable { .. } | Self::CommittedMaintenanceFailed { .. }
        )
    }

    /// Stable error kind string for dispatch envelopes (see `docs/dev/ERRORS.md`).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::WriteConflict { .. } => "merge_write_conflict",
            Self::WriteFailed { .. } => "write_failed",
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
mod tests;

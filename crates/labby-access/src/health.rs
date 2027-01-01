use std::path::{Path, PathBuf};

use rusqlite::{Connection, ErrorCode, OpenFlags};

/// Stable, agent-safe classification of the on-disk access store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessHealthStatus {
    Missing,
    Uninitialized,
    /// A valid store of an older schema. Its users and policy are kept, and
    /// only the offline migration makes it usable again.
    MigrationRequired {
        found: i64,
    },
    Prepared,
    Ready,
    Insecure,
    Corrupt,
    NewerSchema,
    Locked,
    ReadOnly,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccessHealth {
    pub status: AccessHealthStatus,
    /// A stable recovery-oriented code. It deliberately contains no path, SQL, or raw error text.
    pub detail: &'static str,
}

impl AccessHealth {
    const fn new(status: AccessHealthStatus, detail: &'static str) -> Self {
        Self { status, detail }
    }
}

/// What the operator does about a store in
/// [`AccessHealthStatus::MigrationRequired`]. Shared by every surface that
/// reports it, so none of them advises owner setup instead.
pub fn migration_guidance(found: i64) -> String {
    format!(
        "the access store is schema v{found} and this Labby needs v{}. Its users and access policy are kept. Stop Labby, run `labby state access migrate` with the approval described in docs/access-control/MIGRATION.md, and start Labby again. Do not repeat owner setup and do not delete the store.",
        super::migrations::SCHEMA_VERSION
    )
}

/// Inspects an access store without creating files, migrating schemas, changing pragmas, or
/// acquiring a write transaction.
pub fn inspect_health(path: &Path) -> AccessHealth {
    if !valid_store_path(path) {
        return AccessHealth::new(AccessHealthStatus::Insecure, "use_secure_access_store_path");
    }
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // A missing store is observational setup state. Creation still
            // validates and, where appropriate, creates the restrictive owned
            // parent before writing anything.
            return AccessHealth::new(AccessHealthStatus::Missing, "initialize_access_store");
        }
        Err(error) => {
            warn_health_io("store_metadata", &error);
            return AccessHealth::new(AccessHealthStatus::Unavailable, "check_access_store_file");
        }
    };
    let Some(parent) = path.parent() else {
        return AccessHealth::new(AccessHealthStatus::Insecure, "use_secure_access_store_path");
    };
    match std::fs::symlink_metadata(parent) {
        Ok(metadata) if secure_parent(&metadata) => {}
        Ok(_) => {
            return AccessHealth::new(AccessHealthStatus::Insecure, "secure_access_store_parent");
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return AccessHealth::new(AccessHealthStatus::Missing, "initialize_access_store");
        }
        Err(error) => {
            warn_health_io("parent_metadata", &error);
            return AccessHealth::new(AccessHealthStatus::Unavailable, "check_access_store_parent");
        }
    }

    if !secure_store_file(&metadata) {
        return AccessHealth::new(AccessHealthStatus::Insecure, "secure_access_store_file");
    }
    if store_is_read_only(&metadata) {
        return AccessHealth::new(AccessHealthStatus::ReadOnly, "make_access_store_writable");
    }
    let sidecars = match capture_sidecars(path) {
        Ok(sidecars) => sidecars,
        Err(health) => return health,
    };
    let has_wal = sidecars.iter().any(|sidecar| sidecar.suffix == "-wal");
    let has_shm = sidecars.iter().any(|sidecar| sidecar.suffix == "-shm");
    let has_journal = sidecars.iter().any(|sidecar| sidecar.suffix == "-journal");
    if has_wal != has_shm {
        return AccessHealth::new(AccessHealthStatus::Locked, "retry_access_store_check");
    }

    // With no sidecars immutable mode prevents their creation. A live WAL store instead uses a
    // normal read-only snapshot so SQLite honors WAL and locking. The DB is an exact snapshot, and
    // so is the WAL apart from its ctime (see `same_write_ahead_log`). SQLite may update the
    // existing SHM lock region, so only its identity/security are stable.
    let snapshot = file_snapshot(&metadata);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let connection = match if sidecars.is_empty() {
        immutable_uri(path).and_then(|uri| {
            Connection::open_with_flags(uri.as_str(), flags | OpenFlags::SQLITE_OPEN_URI)
                .map_err(|error| classify_sqlite_error(&error))
        })
    } else {
        canonical_store_path(path).and_then(|canonical_path| {
            Connection::open_with_flags(canonical_path, flags)
                .map_err(|error| classify_sqlite_error(&error))
        })
    } {
        Ok(connection) => connection,
        Err(health) => return health,
    };
    if let Err(error) = connection.busy_timeout(std::time::Duration::from_millis(50)) {
        tracing::warn!(
            surface = "access_health",
            operation = "configure_busy_timeout",
            sqlite_code = ?error.sqlite_error_code(),
            "access store health inspection failed"
        );
        return AccessHealth::new(AccessHealthStatus::Unavailable, "check_access_store");
    }
    if !same_snapshot(path, snapshot) {
        return AccessHealth::new(AccessHealthStatus::Locked, "retry_access_store_check");
    }
    if !same_sidecars(path, &sidecars) {
        return AccessHealth::new(AccessHealthStatus::Locked, "retry_access_store_check");
    }
    let health = inspect_connection(&connection);
    drop(connection);
    if !same_snapshot(path, snapshot) {
        return AccessHealth::new(AccessHealthStatus::Locked, "retry_access_store_check");
    }
    if !same_sidecars(path, &sidecars) {
        return AccessHealth::new(AccessHealthStatus::Locked, "retry_access_store_check");
    }
    if has_journal {
        return AccessHealth::new(AccessHealthStatus::Locked, "retry_access_store_check");
    }
    health
}

fn immutable_uri(path: &Path) -> Result<url::Url, AccessHealth> {
    let canonical_path = canonical_store_path(path)?;
    let mut uri = url::Url::from_file_path(canonical_path).map_err(|()| {
        AccessHealth::new(AccessHealthStatus::Insecure, "use_secure_access_store_path")
    })?;
    uri.query_pairs_mut().append_pair("immutable", "1");
    Ok(uri)
}

fn canonical_store_path(path: &Path) -> Result<PathBuf, AccessHealth> {
    let parent = path.parent().ok_or_else(|| {
        AccessHealth::new(AccessHealthStatus::Insecure, "use_secure_access_store_path")
    })?;
    let canonical_path = std::fs::canonicalize(parent)
        .map_err(|_| {
            AccessHealth::new(AccessHealthStatus::Unavailable, "check_access_store_parent")
        })?
        .join("access.db");
    Ok(canonical_path)
}

fn valid_store_path(path: &Path) -> bool {
    path.is_absolute() && path.file_name().is_some_and(|name| name == "access.db")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SidecarSnapshot {
    suffix: &'static str,
    snapshot: FileSnapshot,
}

fn capture_sidecars(path: &Path) -> Result<Vec<SidecarSnapshot>, AccessHealth> {
    let mut snapshots = Vec::new();
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = sidecar_path(path, suffix);
        match std::fs::symlink_metadata(sidecar) {
            Ok(metadata) if !secure_store_file(&metadata) => {
                return Err(AccessHealth::new(
                    AccessHealthStatus::Insecure,
                    "secure_access_store_sidecars",
                ));
            }
            Ok(metadata) => snapshots.push(SidecarSnapshot {
                suffix,
                snapshot: file_snapshot(&metadata),
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                warn_health_io("sidecar_metadata", &error);
                return Err(AccessHealth::new(
                    AccessHealthStatus::Unavailable,
                    "check_access_store_sidecars",
                ));
            }
        }
    }
    Ok(snapshots)
}

fn warn_health_io(operation: &'static str, error: &std::io::Error) {
    tracing::warn!(
        surface = "access_health",
        operation,
        error_kind = ?error.kind(),
        raw_os_error = error.raw_os_error(),
        "access store health inspection failed"
    );
}

fn same_sidecars(path: &Path, expected: &[SidecarSnapshot]) -> bool {
    let Ok(actual) = capture_sidecars(path) else {
        return false;
    };
    actual.len() == expected.len()
        && actual.iter().zip(expected).all(|(actual, expected)| {
            actual.suffix == expected.suffix
                && match actual.suffix {
                    "-shm" => actual.snapshot.same_coordination_file(expected.snapshot),
                    "-wal" => actual.snapshot.same_write_ahead_log(expected.snapshot),
                    _ => actual.snapshot == expected.snapshot,
                }
        })
}

fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn inspect_connection(connection: &Connection) -> AccessHealth {
    let version = match connection.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
    {
        Ok(version) => version,
        Err(error) => return classify_sqlite_error(&error),
    };
    if version > super::migrations::SCHEMA_VERSION {
        return AccessHealth::new(AccessHealthStatus::NewerSchema, "upgrade_labby");
    }
    if version > 0 && version < super::migrations::SCHEMA_VERSION {
        return match super::migrations::validate_migratable(connection, version) {
            Ok(()) => AccessHealth::new(
                AccessHealthStatus::MigrationRequired { found: version },
                "migrate_access_store",
            ),
            Err(error) => classify_access_store_error(&error),
        };
    }
    if version == 0 {
        return AccessHealth::new(AccessHealthStatus::Uninitialized, "initialize_access_store");
    }
    if version != super::migrations::SCHEMA_VERSION {
        return AccessHealth::new(AccessHealthStatus::Corrupt, "repair_access_store");
    }
    match super::integrity::validate(connection) {
        Ok(()) => {
            let generation = connection.query_row(
                "SELECT bootstrap_generation FROM access_metadata WHERE singleton = 1",
                [],
                |row| row.get::<_, i64>(0),
            );
            match generation {
                Ok(0) => match connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM bootstrap_proofs WHERE status = 'active')",
                    [],
                    |row| row.get::<_, bool>(0),
                ) {
                    Ok(true) => {
                        AccessHealth::new(AccessHealthStatus::Prepared, "consume_bootstrap_proof")
                    }
                    Ok(false) => AccessHealth::new(
                        AccessHealthStatus::Uninitialized,
                        "bootstrap_access_store_owner",
                    ),
                    Err(error) => classify_sqlite_error(&error),
                },
                Ok(1) => AccessHealth::new(AccessHealthStatus::Ready, "ready"),
                Ok(_) => AccessHealth::new(AccessHealthStatus::Corrupt, "repair_access_store"),
                Err(error) => classify_sqlite_error(&error),
            }
        }
        Err(error) => classify_access_store_error(&error),
    }
}

fn classify_access_store_error(error: &super::error::AccessStoreError) -> AccessHealth {
    match error {
        super::error::AccessStoreError::Locked => {
            AccessHealth::new(AccessHealthStatus::Locked, "retry_access_store_check")
        }
        super::error::AccessStoreError::ReadOnly => {
            AccessHealth::new(AccessHealthStatus::ReadOnly, "make_access_store_writable")
        }
        super::error::AccessStoreError::Corrupt
        | super::error::AccessStoreError::IntegrityViolation { .. }
        | super::error::AccessStoreError::ForeignKeyViolation => {
            AccessHealth::new(AccessHealthStatus::Corrupt, "repair_access_store")
        }
        _ => AccessHealth::new(AccessHealthStatus::Unavailable, "check_access_store"),
    }
}

fn classify_sqlite_error(error: &rusqlite::Error) -> AccessHealth {
    let Some(failure) = error.sqlite_error() else {
        return AccessHealth::new(AccessHealthStatus::Unavailable, "check_access_store");
    };
    match failure.code {
        ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => {
            AccessHealth::new(AccessHealthStatus::Locked, "retry_access_store_check")
        }
        ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase => {
            AccessHealth::new(AccessHealthStatus::Corrupt, "repair_access_store")
        }
        ErrorCode::ReadOnly => {
            AccessHealth::new(AccessHealthStatus::ReadOnly, "make_access_store_writable")
        }
        _ => AccessHealth::new(AccessHealthStatus::Unavailable, "check_access_store"),
    }
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileSnapshot {
    dev: u64,
    ino: u64,
    len: u64,
    uid: u32,
    links: u64,
    modified_seconds: i64,
    modified_nanoseconds: i64,
    changed_seconds: i64,
    changed_nanoseconds: i64,
    mode: u32,
}

#[cfg(unix)]
fn file_snapshot(metadata: &std::fs::Metadata) -> FileSnapshot {
    use std::os::unix::fs::MetadataExt as _;
    FileSnapshot {
        dev: metadata.dev(),
        ino: metadata.ino(),
        len: metadata.len(),
        uid: metadata.uid(),
        links: metadata.nlink(),
        modified_seconds: metadata.mtime(),
        modified_nanoseconds: metadata.mtime_nsec(),
        changed_seconds: metadata.ctime(),
        changed_nanoseconds: metadata.ctime_nsec(),
        mode: metadata.mode(),
    }
}

#[cfg(unix)]
impl FileSnapshot {
    fn same_coordination_file(self, other: Self) -> bool {
        self.dev == other.dev
            && self.ino == other.ino
            && self.len == other.len
            && self.uid == other.uid
            && self.links == other.links
            && self.mode == other.mode
    }

    /// Every field except ctime. SQLite running as root calls `fchown` on the
    /// WAL each time it opens it, even for a read and even when the owner is
    /// already right. That moves ctime alone, so comparing it would report a
    /// healthy store as locked whenever root inspects it.
    fn same_write_ahead_log(self, other: Self) -> bool {
        Self {
            changed_seconds: other.changed_seconds,
            changed_nanoseconds: other.changed_nanoseconds,
            ..self
        } == other
    }
}

#[cfg(unix)]
fn same_snapshot(path: &Path, expected: FileSnapshot) -> bool {
    std::fs::symlink_metadata(path)
        .map(|metadata| secure_store_file(&metadata) && file_snapshot(&metadata) == expected)
        .unwrap_or(false)
}

#[cfg(not(unix))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileSnapshot {
    len: u64,
    modified: std::time::SystemTime,
    read_only: bool,
}

#[cfg(not(unix))]
impl FileSnapshot {
    fn same_coordination_file(self, other: Self) -> bool {
        self.len == other.len && self.read_only == other.read_only
    }

    fn same_write_ahead_log(self, other: Self) -> bool {
        self == other
    }
}

#[cfg(not(unix))]
fn file_snapshot(metadata: &std::fs::Metadata) -> FileSnapshot {
    FileSnapshot {
        len: metadata.len(),
        modified: metadata.modified().unwrap_or(std::time::UNIX_EPOCH),
        read_only: metadata.permissions().readonly(),
    }
}

#[cfg(not(unix))]
fn same_snapshot(path: &Path, expected: FileSnapshot) -> bool {
    std::fs::symlink_metadata(path)
        .map(|metadata| secure_store_file(&metadata) && file_snapshot(&metadata) == expected)
        .unwrap_or(false)
}

#[cfg(unix)]
fn secure_parent(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    metadata.is_dir()
        && !metadata.file_type().is_symlink()
        && metadata.uid() == nix::unistd::geteuid().as_raw()
        && metadata.permissions().mode().trailing_zeros() >= 6
}

#[cfg(not(unix))]
fn secure_parent(metadata: &std::fs::Metadata) -> bool {
    metadata.is_dir() && !metadata.file_type().is_symlink()
}

#[cfg(unix)]
fn secure_store_file(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    metadata.is_file()
        && !metadata.file_type().is_symlink()
        && metadata.uid() == nix::unistd::geteuid().as_raw()
        && metadata.nlink() == 1
        && metadata.permissions().mode().trailing_zeros() >= 6
}

#[cfg(not(unix))]
fn secure_store_file(metadata: &std::fs::Metadata) -> bool {
    metadata.is_file() && !metadata.file_type().is_symlink()
}

#[cfg(unix)]
fn store_is_read_only(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    metadata.permissions().mode() & 0o200 == 0
}

#[cfg(not(unix))]
fn store_is_read_only(metadata: &std::fs::Metadata) -> bool {
    metadata.permissions().readonly()
}

#[cfg(test)]
mod tests;

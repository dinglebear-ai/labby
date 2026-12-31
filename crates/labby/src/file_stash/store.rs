use super::schema;
use hmac::{Hmac, KeyInit as _, Mac as _};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior, params};
use sha2::Sha256;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const ADMISSION_TIMEOUT: Duration = Duration::from_millis(100);
/// Shortest wait for the writer when finishing or releasing an upload that was
/// already admitted. Refusing that work as overload would leave its name and
/// quota reserved until the pending TTL.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) type Result<T> = std::result::Result<T, FileStashStoreError>;
#[derive(Debug, thiserror::Error)]
pub(crate) enum FileStashStoreError {
    #[error("File Stash is busy")]
    Busy,
    #[error("File Stash quota is exhausted")]
    QuotaExceeded,
    #[error("File Stash volume is almost full")]
    DiskLow,
    #[error("File Stash name already exists")]
    Conflict,
    #[error("File Stash object was not found")]
    NotFound,
    #[error("File Stash upload length does not match its reservation")]
    LengthMismatch,
    #[error("File Stash metadata and blob state do not agree")]
    Integrity,
    #[error("File Stash schema {0} is newer than this binary")]
    NewerSchema(i64),
    #[error("File Stash metadata is corrupt")]
    Corrupt,
    #[error("File Stash database and blob snapshot markers do not match")]
    BackupMismatch,
    #[error("File Stash storage is unavailable")]
    Unavailable,
}

/// A file that is stored, committed, and not past its own expiry. An expired
/// file is gone for every caller at once; the janitor reclaims it later.
const LIVE: &str = "ready=1 AND (expires_at IS NULL OR expires_at>unixepoch())";

/// What storing any file takes besides its bytes: its metadata and indexes, and
/// the rest of its last disk block. Charged so that small files cannot take
/// more of the volume than the quotas say.
pub(super) const FILE_OVERHEAD_BYTES: u64 = 8 * 1024;
/// Revoked grants are only a record, so they are not kept for good.
const REVOKED_GRANT_SECONDS: i64 = 30 * 24 * 60 * 60;

/// What a reservation must stay within.
#[derive(Clone)]
pub(crate) struct UploadLimits {
    pub(super) principal_quota: u64,
    pub(super) instance_quota: u64,
    pub(super) file_overhead: u64,
    pub(super) max_live_files: Option<u32>,
    pub(super) max_instance_live_files: Option<u32>,
    pub(super) disk: Option<DiskReserve>,
}

/// Free space that a save must leave on the volume that holds the Stash.
#[derive(Clone)]
pub(crate) struct DiskReserve {
    pub(super) directory: Arc<std::fs::File>,
    /// `None` is the default: 5 GiB or a tenth of the volume, whichever is
    /// smaller, so that a small volume can still be used.
    pub(super) keep_free: Option<u64>,
}

impl DiskReserve {
    const DEFAULT_KEEP_FREE_BYTES: u64 = 5 * 1024 * 1024 * 1024;

    /// Bytes the Stash may still promise, or `None` when the volume does not
    /// say, as some network file systems do; then only the quotas apply.
    fn spendable(&self) -> Result<Option<u64>> {
        if self.keep_free == Some(0) {
            return Ok(None);
        }
        #[cfg(target_os = "linux")]
        {
            let space = crate::storage_health::space_at(&self.directory)
                .map_err(|_| FileStashStoreError::Unavailable)?;
            Ok(space.map(|space| self.spendable_of(space.available_bytes, space.total_bytes)))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self.directory;
            Ok(None)
        }
    }

    fn spendable_of(&self, available: u64, total: u64) -> u64 {
        let keep = self
            .keep_free
            .unwrap_or_else(|| Self::DEFAULT_KEEP_FREE_BYTES.min(total / 10));
        available.saturating_sub(keep)
    }
}

/// What an upload stores beside its bytes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct UploadMetadata {
    pub(crate) folder: String,
    pub(crate) content_type: String,
    /// Delete the file this many seconds after it is stored.
    pub(crate) retain_seconds: Option<u32>,
    /// The agent or task the file is from, as its saver put it.
    pub(crate) saved_by: Option<String>,
}

/// Whether files in `folder` are leftovers by its name: the folder, or one it
/// is in, is called `temp` or something ending in `-temp`.
pub(crate) fn is_temp_folder(folder: &str) -> bool {
    folder.split('/').any(|part| {
        let part = part.to_lowercase();
        part == "temp" || part.ends_with("-temp")
    })
}

/// One use of the Stash by whoever holds the link. Consuming it removes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StashLink {
    pub(crate) owner_principal_id: String,
    pub(crate) target: LinkTarget,
    pub(crate) expires_at: i64,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum LinkTarget {
    Download {
        file_id: String,
    },
    Upload {
        display_name: String,
        folder: String,
        /// The type to store; `None` takes it from the upload.
        content_type: Option<String>,
        retain_seconds: Option<u32>,
        saved_by: Option<String>,
        max_bytes: u64,
    },
}

/// Metadata changes that must remain unpublished until the caller gate passes.
pub(crate) enum MetadataMutation {
    Rename {
        display_name: String,
        collision_key: String,
    },
    Move {
        folder: String,
    },
    CreateGrant {
        grantee: String,
    },
    RevokeGrant {
        grant_id: String,
    },
}
pub(crate) enum MetadataReceipt {
    File(StashFile),
    Grant(StashGrant),
    Revoked,
}

#[derive(Clone, Debug)]
pub(crate) struct UploadReservation {
    pub(crate) upload_id: String,
    pub(crate) owner_principal_id: String,
    pub(crate) display_name: String,
    pub(crate) collision_key: String,
    pub(crate) reserved_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct StashUsage {
    pub(crate) committed_bytes: u64,
    pub(crate) reserved_bytes: u64,
    pub(crate) live_files: u64,
    pub(crate) owned_shared_file_count: u64,
}

impl StashUsage {
    /// What counts against the owner's quota.
    pub(crate) fn charged_bytes(&self) -> u64 {
        self.committed_bytes
            .saturating_add(self.reserved_bytes)
            .saturating_add(self.live_files.saturating_mul(FILE_OVERHEAD_BYTES))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StashFile {
    pub(crate) folder: String,
    pub(crate) content_type: String,
    pub(crate) file_id: String,
    pub(crate) display_name: String,
    pub(crate) size_bytes: u64,
    pub(crate) blob_key: String,
    pub(crate) created_at: i64,
    pub(crate) updated_at: i64,
    pub(crate) expires_at: Option<i64>,
    pub(crate) saved_by: Option<String>,
    pub(crate) owned: bool,
    pub(crate) owner_ref: String,
}

/// Signs the owner codes callers see. The key is this Stash's private snapshot
/// marker: random per Stash, kept across restarts and matching backups, and
/// never returned, so a caller who knows principal IDs cannot test one against
/// a code.
#[derive(Clone)]
struct OwnerRefs(Arc<str>);

impl OwnerRefs {
    /// One owner's code as `viewer` sees it. It is the same on all of that
    /// owner's files, and differs between viewers so codes cannot be compared
    /// directly between them.
    fn owner_ref(&self, viewer: &str, owner: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.0.as_bytes())
            .expect("HMAC accepts keys of any length");
        mac.update(b"labby-file-stash-owner-ref-v1\0");
        // The length keeps (viewer, owner) pairs from running into each other.
        mac.update(&(viewer.len() as u64).to_be_bytes());
        mac.update(viewer.as_bytes());
        mac.update(owner.as_bytes());
        hex::encode(&mac.finalize().into_bytes()[..16])
    }

    /// Reads a row selected with `FILE_COLUMNS`, as `viewer` sees it.
    fn file(&self, viewer: &str, row: &rusqlite::Row<'_>) -> rusqlite::Result<StashFile> {
        let owner: String = row.get(6)?;
        Ok(StashFile {
            file_id: row.get(0)?,
            display_name: row.get(1)?,
            size_bytes: row.get::<_, i64>(2)? as u64,
            blob_key: row.get(3)?,
            created_at: row.get(4)?,
            updated_at: row.get(5)?,
            owned: owner == viewer,
            owner_ref: self.owner_ref(viewer, &owner),
            folder: row.get(7)?,
            content_type: row.get(8)?,
            expires_at: row.get(9)?,
            // Whoever a file is shared with learns nothing of its owner's work.
            saved_by: if owner == viewer { row.get(10)? } else { None },
        })
    }

    /// Signs a one-time link's random part, so that a made-up link is refused
    /// without a database read.
    fn link_tag(&self, random: &[u8]) -> [u8; 16] {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.0.as_bytes())
            .expect("HMAC accepts keys of any length");
        mac.update(b"labby-file-stash-link-v1\0");
        mac.update(random);
        let mut tag = [0; 16];
        tag.copy_from_slice(&mac.finalize().into_bytes()[..16]);
        tag
    }
}

const LINK_RANDOM_BYTES: usize = 32;

/// How many unused links one owner may hold at once. They live an hour at
/// most, so this only bounds a runaway caller.
const MAX_OPEN_LINKS: i64 = 1_000;

fn link_token_hash(token: &str) -> String {
    use sha2::Digest as _;
    hex::encode(Sha256::digest(token.as_bytes()))
}

const FILE_COLUMNS: &str = "f.file_id,f.display_name,f.size_bytes,f.blob_key,f.created_at,f.updated_at,f.owner_principal_id,f.folder,f.content_type,f.expires_at,f.saved_by";

impl StashFile {
    pub(crate) fn uri(&self) -> String {
        format!("stash://me/files/{}", self.file_id)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StashGrant {
    pub(crate) grant_id: String,
    pub(crate) file_id: String,
    pub(crate) grantee_principal_id: String,
    pub(crate) created_at: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StashCursor {
    pub(crate) created_at: i64,
    pub(crate) id: String,
}

#[derive(Clone, Debug)]
pub(crate) struct PendingRecovery {
    pub(crate) upload_id: String,
    pub(crate) state: String,
    pub(crate) reserved_bytes: u64,
}
impl FileStashStoreError {
    pub(super) fn sqlite(e: rusqlite::Error) -> Self {
        match &e {
            rusqlite::Error::SqliteFailure(c, _)
                if matches!(c.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) =>
            {
                Self::Busy
            }
            rusqlite::Error::SqliteFailure(c, _)
                if matches!(c.code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) =>
            {
                Self::Corrupt
            }
            rusqlite::Error::SqliteFailure(c, _) if c.code == ErrorCode::ReadOnly => {
                Self::Unavailable
            }
            _ => Self::Unavailable,
        }
    }
}
#[derive(Clone)]
pub(crate) struct FileStashStore {
    connection: Arc<Mutex<Connection>>,
    readers: Arc<Vec<Mutex<Connection>>>,
    reader_cursor: Arc<AtomicUsize>,
    reader_admission: Arc<Semaphore>,
    admission: Arc<Semaphore>,
    queue: Arc<Semaphore>,
    admission_timeout: Duration,
    path: Arc<PathBuf>,
    owner_refs: OwnerRefs,
}
impl FileStashStore {
    pub(crate) async fn begin_recovery(&self) -> Result<String> {
        self.with_connection(|connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(FileStashStoreError::sqlite)?;
            let (phase, cursor): (String, String) = tx
                .query_row(
                    "SELECT phase,cursor FROM stash_recovery WHERE singleton=1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(FileStashStoreError::sqlite)?;
            let cursor = if phase == "complete" {
                tx.execute(
                    "UPDATE stash_recovery SET phase='pending',cursor='',updated_at=unixepoch() WHERE singleton=1",
                    [],
                )
                .map_err(FileStashStoreError::sqlite)?;
                String::new()
            } else {
                cursor
            };
            tx.commit().map_err(FileStashStoreError::sqlite)?;
            Ok(cursor)
        })
        .await
    }

    pub(crate) async fn checkpoint_recovery(&self, cursor: String) -> Result<()> {
        self.with_connection(move |connection| {
            connection
                .execute(
                    "UPDATE stash_recovery SET cursor=?1,updated_at=unixepoch() WHERE singleton=1 AND phase='pending'",
                    [&cursor],
                )
                .map_err(FileStashStoreError::sqlite)?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn complete_recovery(&self) -> Result<()> {
        self.with_connection(|connection| {
            connection
                .execute(
                    "UPDATE stash_recovery SET phase='complete',cursor='',updated_at=unixepoch() WHERE singleton=1",
                    [],
                )
                .map_err(FileStashStoreError::sqlite)?;
            Ok(())
        })
        .await
    }
    pub(super) async fn open(path: PathBuf, snapshot_id: String) -> Result<Self> {
        Self::open_with_limits(path, snapshot_id, true, 64, ADMISSION_TIMEOUT).await
    }

    /// `may_initialize` says whether a database without a schema may become a
    /// new, empty Stash.
    pub(super) async fn open_with_limits(
        path: PathBuf,
        snapshot_id: String,
        may_initialize: bool,
        queue_capacity: usize,
        admission_timeout: Duration,
    ) -> Result<Self> {
        let p = path.clone();
        let owner_refs = OwnerRefs(snapshot_id.as_str().into());
        let connection =
            tokio::task::spawn_blocking(move || open_connection(&p, &snapshot_id, may_initialize))
                .await
                .map_err(|_| FileStashStoreError::Unavailable)??;
        let reader_path = path.clone();
        let readers = tokio::task::spawn_blocking(move || {
            (0..4)
                .map(|_| open_read_connection(&reader_path).map(Mutex::new))
                .collect::<Result<Vec<_>>>()
        })
        .await
        .map_err(|_| FileStashStoreError::Unavailable)??;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            readers: Arc::new(readers),
            reader_cursor: Arc::new(AtomicUsize::new(0)),
            reader_admission: Arc::new(Semaphore::new(4)),
            admission: Arc::new(Semaphore::new(1)),
            queue: Arc::new(Semaphore::new(queue_capacity)),
            admission_timeout,
            path: Arc::new(path),
            owner_refs,
        })
    }
    pub(super) async fn with_read_connection<T: Send + 'static>(
        &self,
        op: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let queued = Arc::clone(&self.queue)
            .try_acquire_owned()
            .map_err(|_| FileStashStoreError::Busy)?;
        let permit = tokio::time::timeout(
            self.admission_timeout,
            Arc::clone(&self.reader_admission).acquire_owned(),
        )
        .await
        .map_err(|_| FileStashStoreError::Busy)?
        .map_err(|_| FileStashStoreError::Unavailable)?;
        let readers = Arc::clone(&self.readers);
        let index = self.reader_cursor.fetch_add(1, Ordering::Relaxed) % readers.len();
        tokio::task::spawn_blocking(move || {
            let _queued = queued;
            let _permit = permit;
            let connection = readers[index]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            op(&connection)
        })
        .await
        .map_err(|_| FileStashStoreError::Unavailable)?
    }
    pub(super) async fn with_connection<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let queued = Arc::clone(&self.queue)
            .try_acquire_owned()
            .map_err(|error| match error {
                tokio::sync::TryAcquireError::Closed => FileStashStoreError::Unavailable,
                tokio::sync::TryAcquireError::NoPermits => FileStashStoreError::Busy,
            })?;
        let permit = tokio::time::timeout(
            self.admission_timeout,
            Arc::clone(&self.admission).acquire_owned(),
        )
        .await
        .map_err(|_| FileStashStoreError::Busy)?
        .map_err(|_| FileStashStoreError::Unavailable)?;
        self.run_writer(queued, permit, op).await
    }
    /// Like [`Self::with_connection`], for finishing or releasing an upload
    /// that was already admitted: waits for its turn instead of being refused
    /// while the writer is busy.
    async fn with_settling_connection<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (queued, permit) =
            tokio::time::timeout(self.admission_timeout.max(SETTLE_TIMEOUT), async {
                let queued = Arc::clone(&self.queue).acquire_owned().await?;
                let permit = Arc::clone(&self.admission).acquire_owned().await?;
                Ok((queued, permit))
            })
            .await
            .map_err(|_| FileStashStoreError::Busy)?
            .map_err(|_: tokio::sync::AcquireError| FileStashStoreError::Unavailable)?;
        self.run_writer(queued, permit, op).await
    }
    async fn run_writer<T: Send + 'static>(
        &self,
        queued: OwnedSemaphorePermit,
        permit: OwnedSemaphorePermit,
        op: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let connection = Arc::clone(&self.connection);
        tokio::task::spawn_blocking(move || {
            let _queued = queued;
            let _permit = permit;
            let mut c = connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            op(&mut c)
        })
        .await
        .map_err(|_| FileStashStoreError::Unavailable)?
    }
    pub(super) fn path(&self) -> &Path {
        &self.path
    }
    pub(super) async fn checkpoint(&self) -> Result<()> {
        self.with_connection(|connection| {
            connection
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }
    pub(super) fn close(&self) {
        self.queue.close();
        self.admission.close();
        self.reader_admission.close();
    }

    pub(crate) async fn reserve_upload_within(
        &self,
        owner: String,
        display_name: String,
        collision_key: String,
        declared_bytes: u64,
        expires_at: i64,
        limits: UploadLimits,
    ) -> Result<UploadReservation> {
        let upload_id = ulid::Ulid::new().to_string();
        self.with_connection(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(FileStashStoreError::sqlite)?;
            let usage = |sql: &str, params: &[&dyn rusqlite::ToSql]| {
                // The schema keeps every counter at zero or more.
                let count = |row: &rusqlite::Row<'_>, column| {
                    row.get::<_, i64>(column).map(i64::unsigned_abs)
                };
                tx.query_row(sql, params, |row| {
                    Ok((count(row, 0)?, count(row, 1)?, count(row, 2)?))
                })
                .map_err(FileStashStoreError::sqlite)
            };
            let (committed, reserved, files) = usage(
                "SELECT committed_bytes,reserved_bytes,live_files+pending_files FROM stash_usage WHERE owner_principal_id=?1 UNION ALL SELECT 0,0,0 LIMIT 1",
                &[&owner],
            )?;
            let (instance_committed, instance_reserved, instance_files) = usage(
                "SELECT committed_bytes,reserved_bytes,live_files+pending_files FROM stash_instance_usage WHERE singleton=1",
                &[],
            )?;
            let declared = i64::try_from(declared_bytes).map_err(|_| FileStashStoreError::QuotaExceeded)?;
            // The overhead of the files already there, not of this one: a quota
            // as large as the largest file must still take that file.
            let after = |committed: u64, reserved: u64, files: u64| {
                committed
                    .saturating_add(reserved)
                    .saturating_add(files.saturating_mul(limits.file_overhead))
                    .saturating_add(declared_bytes)
            };
            if limits.max_live_files.is_some_and(|max| files >= u64::from(max))
                || limits.max_instance_live_files.is_some_and(|max| instance_files >= u64::from(max))
                || after(committed, reserved, files) > limits.principal_quota
                || after(instance_committed, instance_reserved, instance_files) > limits.instance_quota
            {
                return Err(FileStashStoreError::QuotaExceeded);
            }
            // Measured inside the transaction, so that an upload is counted
            // either as reserved here or as space already taken on the volume.
            if let Some(disk) = &limits.disk
                && let Some(spendable) = disk.spendable()?
                && instance_reserved
                    .saturating_add(limits.file_overhead)
                    .saturating_add(declared_bytes)
                    > spendable
            {
                return Err(FileStashStoreError::DiskLow);
            }
            let now = unix_now();
            release_expired_names(&tx, &owner)?;
            tx.execute(
                "INSERT INTO pending_uploads(upload_id,owner_principal_id,display_name,collision_key,reserved_bytes,state,expires_at,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,'pending',?6,?7,?7)",
                params![upload_id, owner, display_name, collision_key, declared, expires_at, now],
            )
            .map_err(map_constraint)?;
            tx.commit().map_err(FileStashStoreError::sqlite)?;
            Ok(UploadReservation { upload_id, owner_principal_id: owner, display_name, collision_key, reserved_bytes: declared_bytes })
        }).await
    }

    #[cfg(test)]
    pub(crate) async fn reserve_upload(
        &self,
        owner: String,
        display_name: String,
        collision_key: String,
        declared_bytes: u64,
        expires_at: i64,
        principal_quota: u64,
        instance_quota: u64,
        max_live_files: u32,
    ) -> Result<UploadReservation> {
        self.reserve_upload_within(
            owner,
            display_name,
            collision_key,
            declared_bytes,
            expires_at,
            UploadLimits {
                principal_quota,
                instance_quota,
                file_overhead: 0,
                max_live_files: Some(max_live_files),
                max_instance_live_files: None,
                disk: None,
            },
        )
        .await
    }

    pub(crate) async fn set_upload_metadata(
        &self,
        upload_id: String,
        metadata: UploadMetadata,
    ) -> Result<()> {
        self.with_settling_connection(move |connection| {
            let changed = connection.execute("UPDATE pending_uploads SET folder=?2,content_type=?3,retain_seconds=?4,saved_by=?5 WHERE upload_id=?1 AND state='pending'", params![upload_id,metadata.folder,metadata.content_type,metadata.retain_seconds,metadata.saved_by]).map_err(FileStashStoreError::sqlite)?;
            if changed == 1 { Ok(()) } else { Err(FileStashStoreError::Integrity) }
        }).await
    }

    pub(crate) async fn mark_blob_published(&self, upload_id: String) -> Result<()> {
        self.with_settling_connection(move |connection| {
            let changed = connection.execute(
                "UPDATE pending_uploads SET state='blob_published',updated_at=unixepoch() WHERE upload_id=?1 AND state='pending'",
                [&upload_id],
            ).map_err(FileStashStoreError::sqlite)?;
            if changed == 1 { Ok(()) } else { Err(FileStashStoreError::Integrity) }
        }).await
    }

    pub(crate) async fn commit_upload(&self, upload_id: String) -> Result<String> {
        self.with_settling_connection(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(FileStashStoreError::sqlite)?;
            let state: Option<String> = tx
                .query_row("SELECT state FROM pending_uploads WHERE upload_id=?1", [&upload_id], |r| r.get(0))
                .optional()
                .map_err(FileStashStoreError::sqlite)?;
            if state.as_deref() != Some("blob_published") { return Err(FileStashStoreError::Integrity); }
            // Delete pending first so its cross-table name claim is released in this transaction.
            let (owner,name,key,size,folder,content_type,retain_seconds,saved_by): (String,String,String,i64,String,String,Option<i64>,Option<String>) = tx.query_row(
                "DELETE FROM pending_uploads WHERE upload_id=?1 RETURNING owner_principal_id,display_name,collision_key,reserved_bytes,folder,content_type,retain_seconds,saved_by",
                [&upload_id],
                |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?)),
            ).map_err(FileStashStoreError::sqlite)?;
            tx.execute(
                "INSERT INTO files(file_id,owner_principal_id,display_name,collision_key,size_bytes,blob_key,ready,created_at,updated_at,folder,content_type,expires_at,saved_by) VALUES(?1,?2,?3,?4,?5,?1,1,unixepoch(),unixepoch(),?6,?7,unixepoch()+?8,?9)",
                params![upload_id,owner,name,key,size,folder,content_type,retain_seconds,saved_by],
            ).map_err(map_constraint)?;
            tx.commit().map_err(FileStashStoreError::sqlite)?;
            Ok(upload_id)
        }).await
    }

    /// Drop an unfinished upload's reservation. `false` means no reservation
    /// was left, for example because the upload was committed.
    pub(crate) async fn cancel_upload(&self, upload_id: String) -> Result<bool> {
        #[cfg(all(test, target_os = "linux"))]
        {
            let mut injected = FAIL_CANCEL_IDS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(remaining) = injected.get_mut(&upload_id) {
                *remaining = remaining.saturating_sub(1);
                if *remaining == 0 {
                    injected.remove(&upload_id);
                }
                return Err(FileStashStoreError::Busy);
            }
        }
        self.with_settling_connection(move |connection| {
            let deleted = connection
                .execute(
                    "DELETE FROM pending_uploads WHERE upload_id=?1",
                    [&upload_id],
                )
                .map_err(FileStashStoreError::sqlite)?;
            Ok(deleted == 1)
        })
        .await
    }

    pub(crate) async fn usage(&self, owner: String) -> Result<StashUsage> {
        self.with_read_connection(move |connection| {
            connection.query_row(
                &format!("SELECT COALESCE((SELECT committed_bytes FROM stash_usage WHERE owner_principal_id=?1),0),COALESCE((SELECT reserved_bytes FROM stash_usage WHERE owner_principal_id=?1),0),COALESCE((SELECT live_files FROM stash_usage WHERE owner_principal_id=?1),0),COALESCE((SELECT COUNT(*) FROM files f WHERE f.owner_principal_id=?1 AND {LIVE} AND EXISTS(SELECT 1 FROM grants g WHERE g.file_id=f.file_id AND g.state='active')),0)"),
                [&owner],
                |r| Ok(StashUsage { committed_bytes: r.get::<_, i64>(0)? as u64, reserved_bytes: r.get::<_, i64>(1)? as u64, live_files: r.get::<_, i64>(2)? as u64, owned_shared_file_count: r.get::<_, i64>(3)? as u64 }),
            ).map_err(FileStashStoreError::sqlite)
        }).await
    }

    pub(crate) async fn list_files(
        &self,
        principal: String,
        after: Option<StashCursor>,
        limit: usize,
    ) -> Result<Vec<StashFile>> {
        self.list_files_in_folder(principal, after, limit, None, None)
            .await
    }

    /// `search` is a case-folded part of the display name. It is matched here,
    /// so a page is full of matches instead of being what is left of one.
    pub(crate) async fn list_files_in_folder(
        &self,
        principal: String,
        after: Option<StashCursor>,
        limit: usize,
        folder: Option<String>,
        search: Option<String>,
    ) -> Result<Vec<StashFile>> {
        let owner_refs = self.owner_refs.clone();
        self.with_read_connection(move |connection| {
            let (after_created, after_id) = after
                .map(|cursor| (cursor.created_at, cursor.id))
                .unwrap_or((i64::MAX, String::new()));
            let mut statement = connection.prepare(&format!(
                "SELECT {FILE_COLUMNS} \
                 FROM files f WHERE {LIVE} \
                 AND (f.owner_principal_id=?1 OR EXISTS(SELECT 1 FROM grants g WHERE g.file_id=f.file_id AND g.grantee_principal_id=?1 AND g.state='active')) \
                 AND (f.created_at<?2 OR (f.created_at=?2 AND (?3='' OR f.file_id<?3))) \
                 AND (?5 IS NULL OR f.folder=?5) \
                 AND (?6 IS NULL OR instr(CASE WHEN f.folder='' THEN f.collision_key ELSE substr(f.collision_key,length(f.folder)+2) END,?6)>0) \
                 ORDER BY f.created_at DESC,f.file_id DESC LIMIT ?4"
            )).map_err(FileStashStoreError::sqlite)?;
            let rows = statement.query_map(
                params![principal, after_created, after_id, i64::try_from(limit).unwrap_or(i64::MAX),folder,search],
                |row| owner_refs.file(&principal, row),
            ).map_err(FileStashStoreError::sqlite)?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(FileStashStoreError::sqlite)
        }).await
    }

    pub(crate) async fn authorized_file(
        &self,
        principal: String,
        file_id: String,
    ) -> Result<StashFile> {
        let owner_refs = self.owner_refs.clone();
        self.with_read_connection(move |connection| {
            connection.query_row(
                &format!("SELECT {FILE_COLUMNS} FROM files f WHERE f.file_id=?2 AND {LIVE} AND (f.owner_principal_id=?1 OR EXISTS(SELECT 1 FROM grants g WHERE g.file_id=f.file_id AND g.grantee_principal_id=?1 AND g.state='active'))"),
                params![principal,file_id],
                |row| owner_refs.file(&principal, row),
            ).optional().map_err(FileStashStoreError::sqlite)?.ok_or(FileStashStoreError::NotFound)
        }).await
    }

    /// The gate runs inside the unpublished transaction, immediately before
    /// commit. A denied gate returns its original error and drops the transaction.
    /// The caller bounds the callback; the owned blocking task finishes even if
    /// its awaiting request disappears.
    pub(crate) async fn mutate_metadata_checked<E: Send + 'static, G: Send + 'static>(
        &self,
        owner: String,
        file_id: String,
        mutation: MetadataMutation,
        check: impl FnOnce() -> std::result::Result<G, E> + Send + 'static,
    ) -> Result<std::result::Result<MetadataReceipt, E>> {
        let owner_refs = self.owner_refs.clone();
        self.stage_checked(
            move |tx| stage_metadata_mutation(tx, &owner_refs, &owner, &file_id, mutation),
            check,
        )
        .await
    }

    /// Delete an owner's files together, behind the same gate, and return their
    /// blob keys. An ID that names none of them fails the whole delete.
    pub(crate) async fn delete_files_checked<E: Send + 'static, G: Send + 'static>(
        &self,
        owner: String,
        file_ids: Vec<String>,
        check: impl FnOnce() -> std::result::Result<G, E> + Send + 'static,
    ) -> Result<std::result::Result<Vec<String>, E>> {
        self.stage_checked(move |tx| stage_deletes(tx, &owner, &file_ids), check)
            .await
    }

    async fn stage_checked<T: Send + 'static, E: Send + 'static, G: Send + 'static>(
        &self,
        stage: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
        check: impl FnOnce() -> std::result::Result<G, E> + Send + 'static,
    ) -> Result<std::result::Result<T, E>> {
        self.with_connection(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(FileStashStoreError::sqlite)?;
            let receipt = stage(&tx)?;
            let authority_guard = match check() {
                Ok(guard) => guard,
                Err(error) => return Ok(Err(error)),
            };
            tx.commit().map_err(FileStashStoreError::sqlite)?;
            // Successful gates may return leases: keep them until publication.
            drop(authority_guard);
            Ok(Ok(receipt))
        })
        .await
    }

    // Trusted internal operations (fixtures and compensating cleanup) use the
    // same SQL/transaction path; caller-facing adapters supply a real gate.
    async fn mutate_metadata(
        &self,
        owner: String,
        file_id: String,
        mutation: MetadataMutation,
    ) -> Result<MetadataReceipt> {
        match self
            .mutate_metadata_checked(owner, file_id, mutation, || {
                Ok::<(), std::convert::Infallible>(())
            })
            .await?
        {
            Ok(receipt) => Ok(receipt),
            Err(never) => match never {},
        }
    }

    pub(crate) async fn rename_file(
        &self,
        owner: String,
        file_id: String,
        display_name: String,
        collision_key: String,
    ) -> Result<StashFile> {
        match self
            .mutate_metadata(
                owner,
                file_id,
                MetadataMutation::Rename {
                    display_name,
                    collision_key,
                },
            )
            .await?
        {
            MetadataReceipt::File(file) => Ok(file),
            _ => Err(FileStashStoreError::Integrity),
        }
    }
    pub(crate) async fn move_file(
        &self,
        owner: String,
        file_id: String,
        folder: String,
    ) -> Result<StashFile> {
        match self
            .mutate_metadata(owner, file_id, MetadataMutation::Move { folder })
            .await?
        {
            MetadataReceipt::File(file) => Ok(file),
            _ => Err(FileStashStoreError::Integrity),
        }
    }
    pub(crate) async fn list_folders(
        &self,
        principal: String,
        after: Option<String>,
        limit: usize,
    ) -> Result<Vec<(String, u64)>> {
        self.with_read_connection(move |connection| {
            // Enumerate owned and granted rows through their existing indexes.
            // UNION retains one row per file even if visibility sources overlap.
            let mut statement = connection.prepare(&format!("SELECT folder,COUNT(*) FROM (SELECT file_id,folder FROM files WHERE {LIVE} AND owner_principal_id=?1 UNION SELECT f.file_id,f.folder FROM grants g JOIN files f ON f.file_id=g.file_id WHERE g.grantee_principal_id=?1 AND g.state='active' AND {LIVE}) WHERE (?2 IS NULL OR folder>?2) GROUP BY folder ORDER BY folder LIMIT ?3")).map_err(FileStashStoreError::sqlite)?;
            let rows = statement.query_map(params![principal,after,limit as i64], |row| Ok((row.get(0)?,row.get::<_,i64>(1)? as u64))).map_err(FileStashStoreError::sqlite)?;
            rows.collect::<std::result::Result<Vec<_>,_>>().map_err(FileStashStoreError::sqlite)
        }).await
    }
    pub(crate) async fn delete_file(&self, owner: String, file_id: String) -> Result<String> {
        match self
            .delete_files_checked(owner, vec![file_id], || {
                Ok::<(), std::convert::Infallible>(())
            })
            .await?
        {
            Ok(mut blob_keys) => blob_keys.pop().ok_or(FileStashStoreError::NotFound),
            Err(never) => match never {},
        }
    }

    /// The owner's own files by ID, in the order asked for; `None` for an ID
    /// that names none of them.
    pub(crate) async fn owned_files(
        &self,
        owner: String,
        file_ids: Vec<String>,
    ) -> Result<Vec<Option<StashFile>>> {
        let owner_refs = self.owner_refs.clone();
        self.with_read_connection(move |connection| {
            let mut statement = connection
                .prepare(&format!(
                    "SELECT {FILE_COLUMNS} FROM files f WHERE f.file_id=?2 AND f.owner_principal_id=?1 AND {LIVE}"
                ))
                .map_err(FileStashStoreError::sqlite)?;
            file_ids
                .iter()
                .map(|file_id| {
                    statement
                        .query_row(params![owner, file_id], |row| owner_refs.file(&owner, row))
                        .optional()
                        .map_err(FileStashStoreError::sqlite)
                })
                .collect()
        })
        .await
    }

    /// Every file the owner keeps in exactly this folder, oldest first.
    pub(crate) async fn owned_files_in_folder(
        &self,
        owner: String,
        folder: String,
    ) -> Result<Vec<StashFile>> {
        let owner_refs = self.owner_refs.clone();
        self.with_read_connection(move |connection| {
            let mut statement = connection
                .prepare(&format!(
                    "SELECT {FILE_COLUMNS} FROM files f WHERE f.owner_principal_id=?1 AND f.folder=?2 AND {LIVE} ORDER BY f.created_at,f.file_id"
                ))
                .map_err(FileStashStoreError::sqlite)?;
            let rows = statement
                .query_map(params![owner, folder], |row| owner_refs.file(&owner, row))
                .map_err(FileStashStoreError::sqlite)?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }

    /// Remove files past their own expiry, links nobody used in time, and old
    /// records of revoked grants.
    /// Returns the blobs that nothing refers to any more.
    pub(crate) async fn delete_expired(&self, limit: usize) -> Result<Vec<String>> {
        self.with_connection(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(FileStashStoreError::sqlite)?;
            tx.execute("DELETE FROM links WHERE expires_at<=unixepoch()", [])
                .map_err(FileStashStoreError::sqlite)?;
            tx.execute(
                "DELETE FROM grants WHERE state='revoked' AND revoked_at<=unixepoch()-?1",
                [REVOKED_GRANT_SECONDS],
            )
            .map_err(FileStashStoreError::sqlite)?;
            let expired = tx
                .prepare("DELETE FROM files WHERE file_id IN(SELECT file_id FROM files WHERE expires_at IS NOT NULL AND expires_at<=unixepoch() ORDER BY expires_at,file_id LIMIT ?1) RETURNING blob_key")
                .and_then(|mut statement| {
                    statement
                        .query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<String>>>()
                })
                .map_err(FileStashStoreError::sqlite)?;
            tx.commit().map_err(FileStashStoreError::sqlite)?;
            Ok(expired)
        })
        .await
    }

    /// Store a link and return its token, which is kept only as a hash.
    pub(crate) async fn create_link(&self, link: StashLink) -> Result<String> {
        let mut bytes = vec![0; LINK_RANDOM_BYTES];
        getrandom::fill(&mut bytes).map_err(|_| FileStashStoreError::Unavailable)?;
        bytes.extend(self.owner_refs.link_tag(&bytes));
        let token = hex::encode(bytes);
        let token_hash = link_token_hash(&token);
        self.with_connection(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(FileStashStoreError::sqlite)?;
            let open: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM links WHERE owner_principal_id=?1 AND expires_at>unixepoch()",
                    [&link.owner_principal_id],
                    |row| row.get(0),
                )
                .map_err(FileStashStoreError::sqlite)?;
            if open >= MAX_OPEN_LINKS {
                return Err(FileStashStoreError::QuotaExceeded);
            }
            insert_link(&tx, &token_hash, &link)?;
            tx.commit().map_err(FileStashStoreError::sqlite)
        })
        .await?;
        Ok(token)
    }

    /// Put a link back that was taken but not used.
    pub(crate) async fn restore_link(&self, token: &str, link: StashLink) -> Result<()> {
        let token_hash = self.issued_link(token)?;
        self.with_settling_connection(move |connection| insert_link(connection, &token_hash, &link))
            .await
    }

    /// The link behind `token`, if it was issued here, is unused, and has not
    /// expired. Reading it does not use it.
    pub(crate) async fn find_link(&self, token: &str) -> Result<StashLink> {
        let token_hash = self.issued_link(token)?;
        self.with_read_connection(move |connection| {
            connection
                .query_row(
                    &format!("SELECT {LINK_COLUMNS} FROM links WHERE token_hash=?1 AND expires_at>unixepoch()"),
                    [token_hash],
                    link_from_row,
                )
                .optional()
                .map_err(FileStashStoreError::sqlite)?
                .ok_or(FileStashStoreError::NotFound)
        })
        .await
    }

    /// Use the link up. Of several callers with the same token, one gets it.
    pub(crate) async fn take_link(&self, token: &str) -> Result<StashLink> {
        let token_hash = self.issued_link(token)?;
        self.with_connection(move |connection| {
            connection
                .query_row(
                    &format!("DELETE FROM links WHERE token_hash=?1 AND expires_at>unixepoch() RETURNING {LINK_COLUMNS}"),
                    [token_hash],
                    link_from_row,
                )
                .optional()
                .map_err(FileStashStoreError::sqlite)?
                .ok_or(FileStashStoreError::NotFound)
        })
        .await
    }

    fn issued_link(&self, token: &str) -> Result<String> {
        use subtle::ConstantTimeEq as _;
        let bytes = hex::decode(token).map_err(|_| FileStashStoreError::NotFound)?;
        let (random, tag) = bytes
            .split_at_checked(LINK_RANDOM_BYTES)
            .ok_or(FileStashStoreError::NotFound)?;
        if bool::from(self.owner_refs.link_tag(random).ct_eq(tag)) {
            Ok(link_token_hash(&token.to_ascii_lowercase()))
        } else {
            Err(FileStashStoreError::NotFound)
        }
    }
    pub(crate) async fn create_grant(
        &self,
        owner: String,
        file_id: String,
        grantee: String,
    ) -> Result<StashGrant> {
        match self
            .mutate_metadata(owner, file_id, MetadataMutation::CreateGrant { grantee })
            .await?
        {
            MetadataReceipt::Grant(grant) => Ok(grant),
            _ => Err(FileStashStoreError::Integrity),
        }
    }
    pub(crate) async fn revoke_grant(
        &self,
        owner: String,
        file_id: String,
        grant_id: String,
    ) -> Result<()> {
        match self
            .mutate_metadata(owner, file_id, MetadataMutation::RevokeGrant { grant_id })
            .await?
        {
            MetadataReceipt::Revoked => Ok(()),
            _ => Err(FileStashStoreError::Integrity),
        }
    }

    pub(crate) async fn list_grants(
        &self,
        owner: String,
        file_id: String,
        after: String,
        limit: usize,
    ) -> Result<Vec<StashGrant>> {
        self.with_read_connection(move|connection|{
            let owns:bool=connection.query_row(&format!("SELECT EXISTS(SELECT 1 FROM files WHERE file_id=?2 AND owner_principal_id=?1 AND {LIVE})"),params![owner,file_id],|r|r.get(0)).map_err(FileStashStoreError::sqlite)?;
            if !owns{return Err(FileStashStoreError::NotFound)}
            let mut statement=connection.prepare("SELECT grant_id,file_id,grantee_principal_id,created_at FROM grants WHERE file_id=?1 AND state='active' AND grant_id>?2 ORDER BY grant_id LIMIT ?3").map_err(FileStashStoreError::sqlite)?;
            let rows=statement.query_map(params![file_id,after,i64::try_from(limit).unwrap_or(i64::MAX)],|r|Ok(StashGrant{grant_id:r.get(0)?,file_id:r.get(1)?,grantee_principal_id:r.get(2)?,created_at:r.get(3)?})).map_err(FileStashStoreError::sqlite)?;
            rows.collect::<std::result::Result<Vec<_>,_>>().map_err(FileStashStoreError::sqlite)
        }).await
    }

    pub(crate) async fn pending_for_recovery(
        &self,
        after: String,
        limit: usize,
    ) -> Result<Vec<PendingRecovery>> {
        self.with_read_connection(move |connection| {
            let mut statement = connection
                .prepare(
                    "SELECT upload_id,state,reserved_bytes FROM pending_uploads WHERE upload_id>?1 ORDER BY upload_id LIMIT ?2",
                )
                .map_err(FileStashStoreError::sqlite)?;
            let rows = statement
                .query_map(params![after, i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
                    Ok(PendingRecovery {
                        upload_id: r.get(0)?,
                        state: r.get(1)?,
                        reserved_bytes: r.get::<_, i64>(2)? as u64,
                    })
                })
                .map_err(FileStashStoreError::sqlite)?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }

    pub(crate) async fn expired_pending(
        &self,
        now: i64,
        limit: usize,
    ) -> Result<Vec<PendingRecovery>> {
        self.with_read_connection(move |connection| {
            let mut statement = connection.prepare("SELECT upload_id,state,reserved_bytes FROM pending_uploads WHERE expires_at<=?1 ORDER BY expires_at,upload_id LIMIT ?2").map_err(FileStashStoreError::sqlite)?;
            let rows = statement.query_map(params![now, i64::try_from(limit).unwrap_or(i64::MAX)], |r| Ok(PendingRecovery { upload_id:r.get(0)?, state:r.get(1)?, reserved_bytes:r.get::<_, i64>(2)? as u64 })).map_err(FileStashStoreError::sqlite)?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(FileStashStoreError::sqlite)
        }).await
    }

    pub(crate) async fn committed_blob_keys(
        &self,
        after: String,
        limit: usize,
    ) -> Result<Vec<(String, u64)>> {
        self.with_read_connection(move |connection| {
            let mut statement = connection
                .prepare("SELECT blob_key,size_bytes FROM files WHERE ready=1 AND blob_key>?1 ORDER BY blob_key LIMIT ?2")
                .map_err(FileStashStoreError::sqlite)?;
            let rows = statement
                .query_map(params![after, i64::try_from(limit).unwrap_or(i64::MAX)], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))
                .map_err(FileStashStoreError::sqlite)?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }

    /// Which of `keys` some metadata row still refers to. Unfinished uploads
    /// count: restart recovery needs the blob of a published one.
    pub(crate) async fn referenced_blob_keys(&self, keys: Vec<String>) -> Result<HashSet<String>> {
        self.with_read_connection(move |connection| {
            if keys.is_empty() {
                return Ok(HashSet::new());
            }
            let placeholders = (1..=keys.len())
                .map(|index| format!("?{index}"))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT blob_key FROM files WHERE blob_key IN({placeholders}) \
                 UNION SELECT upload_id FROM pending_uploads WHERE upload_id IN({placeholders})"
            );
            let mut statement = connection
                .prepare(&sql)
                .map_err(FileStashStoreError::sqlite)?;
            let rows = statement
                .query_map(rusqlite::params_from_iter(keys.iter()), |row| row.get(0))
                .map_err(FileStashStoreError::sqlite)?;
            rows.collect::<std::result::Result<HashSet<_>, _>>()
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }

    /// Let a file reach its own expiry, as if its time had passed.
    #[cfg(test)]
    pub(crate) async fn expire_file_now(&self, file_id: String) {
        self.with_connection(move |connection| {
            connection
                .execute(
                    "UPDATE files SET expires_at=unixepoch() WHERE file_id=?1",
                    [&file_id],
                )
                .map_err(FileStashStoreError::sqlite)
        })
        .await
        .unwrap();
    }

    pub(crate) async fn expire_upload_now(&self, upload_id: String) -> Result<()> {
        self.with_settling_connection(move |connection| {
            connection.execute("UPDATE pending_uploads SET expires_at=0,updated_at=unixepoch() WHERE upload_id=?1", [&upload_id]).map_err(FileStashStoreError::sqlite)?;
            Ok(())
        }).await
    }
}

#[cfg(all(test, target_os = "linux"))]
static FAIL_CANCEL_IDS: std::sync::LazyLock<Mutex<std::collections::HashMap<String, u32>>> =
    std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// Reject the next `times` cancel attempts for `upload_id` with `Busy`. The
/// caller retries admission failures, so a test that needs the janitor
/// fallback must exhaust every attempt.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn inject_cancel_failure(upload_id: String, times: u32) {
    FAIL_CANCEL_IDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(upload_id, times.max(1));
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .try_into()
        .unwrap_or(i64::MAX)
}

const LINK_COLUMNS: &str = "owner_principal_id,file_id,display_name,folder,content_type,retain_seconds,max_bytes,expires_at,saved_by";

fn link_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StashLink> {
    let target = match row.get::<_, Option<String>>(1)? {
        Some(file_id) => LinkTarget::Download { file_id },
        None => LinkTarget::Upload {
            display_name: row.get(2)?,
            folder: row.get(3)?,
            content_type: row.get(4)?,
            retain_seconds: row.get(5)?,
            saved_by: row.get(8)?,
            max_bytes: row.get::<_, Option<i64>>(6)?.unwrap_or_default() as u64,
        },
    };
    Ok(StashLink {
        owner_principal_id: row.get(0)?,
        target,
        expires_at: row.get(7)?,
    })
}

fn insert_link(c: &Connection, token_hash: &str, link: &StashLink) -> Result<()> {
    let owner = &link.owner_principal_id;
    match &link.target {
        LinkTarget::Download { file_id } => c.execute(
            "INSERT INTO links(token_hash,kind,owner_principal_id,file_id,display_name,folder,expires_at,created_at) VALUES(?1,'download',?2,?3,'','',?4,unixepoch())",
            params![token_hash, owner, file_id, link.expires_at],
        ),
        LinkTarget::Upload {
            display_name,
            folder,
            content_type,
            retain_seconds,
            saved_by,
            max_bytes,
        } => c.execute(
            "INSERT INTO links(token_hash,kind,owner_principal_id,display_name,folder,content_type,retain_seconds,max_bytes,expires_at,created_at,saved_by) VALUES(?1,'upload',?2,?3,?4,?5,?6,?7,?8,unixepoch(),?9)",
            params![token_hash, owner, display_name, folder, content_type, retain_seconds, i64::try_from(*max_bytes).unwrap_or(i64::MAX), link.expires_at, saved_by],
        ),
    }
    .map(|_| ())
    .map_err(map_constraint)
}

/// Free the names of the owner's expired files ahead of the janitor, so that a
/// name nobody can see is not refused as taken. Their blobs become ordinary
/// orphans.
fn release_expired_names(c: &Connection, owner: &str) -> Result<()> {
    c.execute(
        "DELETE FROM files WHERE owner_principal_id=?1 AND expires_at IS NOT NULL AND expires_at<=unixepoch()",
        [owner],
    )
    .map(|_| ())
    .map_err(FileStashStoreError::sqlite)
}

fn stage_deletes(c: &Connection, owner: &str, file_ids: &[String]) -> Result<Vec<String>> {
    let mut statement = c
        .prepare(&format!(
            "DELETE FROM files WHERE file_id=?2 AND owner_principal_id=?1 AND {LIVE} RETURNING blob_key"
        ))
        .map_err(FileStashStoreError::sqlite)?;
    file_ids
        .iter()
        .map(|file_id| {
            statement
                .query_row(params![owner, file_id], |row| row.get(0))
                .optional()
                .map_err(FileStashStoreError::sqlite)?
                .ok_or(FileStashStoreError::NotFound)
        })
        .collect()
}

fn stage_metadata_mutation(
    c: &Connection,
    owner_refs: &OwnerRefs,
    owner: &str,
    file_id: &str,
    mutation: MetadataMutation,
) -> Result<MetadataReceipt> {
    match mutation {
        MetadataMutation::Rename {
            display_name,
            collision_key,
        } => {
            release_expired_names(c, owner)?;
            let changed = c.execute(&format!("UPDATE files SET display_name=?3,collision_key=CASE WHEN folder='' THEN ?4 ELSE folder||'/'||?4 END,updated_at=unixepoch() WHERE file_id=?2 AND owner_principal_id=?1 AND {LIVE}"), params![owner,file_id,display_name,collision_key]).map_err(map_constraint)?;
            if changed != 1 {
                return Err(FileStashStoreError::NotFound);
            }
        }
        MetadataMutation::Move { folder } => {
            release_expired_names(c, owner)?;
            let from: Option<String> = c
                .query_row(
                    "SELECT folder FROM files WHERE file_id=?2 AND owner_principal_id=?1",
                    params![owner, file_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(FileStashStoreError::sqlite)?;
            // Taking a file out of a temp folder is how to keep it.
            let keeps = !is_temp_folder(&folder) && from.is_some_and(|from| is_temp_folder(&from));
            let changed = c.execute(&format!("UPDATE files SET collision_key=(CASE WHEN ?3='' THEN '' ELSE ?3||'/' END)||(CASE WHEN folder='' THEN collision_key ELSE substr(collision_key,length(folder)+2) END),folder=?3,expires_at=CASE WHEN ?4 THEN NULL ELSE expires_at END,updated_at=unixepoch() WHERE file_id=?2 AND owner_principal_id=?1 AND {LIVE}"), params![owner,file_id,folder,keeps]).map_err(map_constraint)?;
            if changed != 1 {
                return Err(FileStashStoreError::NotFound);
            }
        }
        MetadataMutation::CreateGrant { grantee } => {
            if owner == grantee {
                return Err(FileStashStoreError::Conflict);
            }
            let owns: bool = c.query_row(&format!("SELECT EXISTS(SELECT 1 FROM files WHERE file_id=?2 AND owner_principal_id=?1 AND {LIVE})"), params![owner,file_id], |row| row.get(0)).map_err(FileStashStoreError::sqlite)?;
            if !owns {
                return Err(FileStashStoreError::NotFound);
            }
            let grant_id = ulid::Ulid::new().to_string();
            let now = unix_now();
            c.execute("INSERT INTO grants(grant_id,file_id,grantee_principal_id,state,created_at,revoked_at) VALUES(?1,?2,?3,'active',?4,NULL)", params![grant_id,file_id,grantee,now]).map_err(map_constraint)?;
            return Ok(MetadataReceipt::Grant(StashGrant {
                grant_id,
                file_id: file_id.to_owned(),
                grantee_principal_id: grantee,
                created_at: now,
            }));
        }
        MetadataMutation::RevokeGrant { grant_id } => {
            let changed = c.execute(&format!("UPDATE grants SET state='revoked',revoked_at=unixepoch() WHERE grant_id=?3 AND file_id=?2 AND state='active' AND EXISTS(SELECT 1 FROM files WHERE file_id=?2 AND owner_principal_id=?1 AND {LIVE})"), params![owner,file_id,grant_id]).map_err(FileStashStoreError::sqlite)?;
            return if changed == 1 {
                Ok(MetadataReceipt::Revoked)
            } else {
                Err(FileStashStoreError::NotFound)
            };
        }
    }
    c.query_row(
        &format!("SELECT {FILE_COLUMNS} FROM files f WHERE f.file_id=?1"),
        [file_id],
        |row| owner_refs.file(owner, row),
    )
    .map(MetadataReceipt::File)
    .map_err(FileStashStoreError::sqlite)
}

fn map_constraint(error: rusqlite::Error) -> FileStashStoreError {
    match &error {
        rusqlite::Error::SqliteFailure(code, _) if code.code == ErrorCode::ConstraintViolation => {
            FileStashStoreError::Conflict
        }
        _ => FileStashStoreError::sqlite(error),
    }
}
fn open_connection(path: &Path, snapshot_id: &str, may_initialize: bool) -> Result<Connection> {
    // The Linux runtime supplies a path beneath `/proc/self/fd/<root-fd>` so
    // SQLite and its WAL sidecars remain anchored to the verified directory.
    // SQLITE_OPEN_NOFOLLOW rejects that required procfs descriptor link; the
    // final database entry is instead opened and identity-checked with
    // openat(..., NOFOLLOW) by the runtime before this connection is exposed.
    let mut c = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(FileStashStoreError::sqlite)?;
    c.busy_timeout(BUSY_TIMEOUT)
        .map_err(FileStashStoreError::sqlite)?;
    let version: i64 = c
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(FileStashStoreError::sqlite)?;
    if version == 0 && !may_initialize {
        // A database without a schema cannot describe the blobs beside it.
        return Err(FileStashStoreError::Corrupt);
    }
    c.pragma_update(None, "journal_mode", "WAL")
        .map_err(FileStashStoreError::sqlite)?;
    c.pragma_update(None, "synchronous", "FULL")
        .map_err(FileStashStoreError::sqlite)?;
    c.pragma_update(None, "foreign_keys", true)
        .map_err(FileStashStoreError::sqlite)?;
    schema::migrate(&mut c, snapshot_id)?;
    Ok(c)
}

fn open_read_connection(path: &Path) -> Result<Connection> {
    // Same anchored `/proc/self/fd/<root-fd>` pathname as the mutation
    // connection: NOFOLLOW would reject the procfs descriptor link, and the
    // runtime has already identity-checked the database entry with
    // openat(..., NOFOLLOW) before any connection is exposed.
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(FileStashStoreError::sqlite)?;
    connection
        .busy_timeout(BUSY_TIMEOUT)
        .map_err(FileStashStoreError::sqlite)?;
    connection
        .pragma_update(None, "query_only", true)
        .map_err(FileStashStoreError::sqlite)?;
    Ok(connection)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    async fn store() -> (tempfile::TempDir, FileStashStore) {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("metadata.sqlite3");
        std::fs::File::create(&path).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let store = FileStashStore::open(path, ulid::Ulid::new().to_string())
            .await
            .unwrap();
        (temp, store)
    }

    #[tokio::test]
    async fn cancel_failure_budgets_are_independent_for_two_uploads() {
        let (_temp, store) = store().await;
        let first = store
            .reserve_upload(
                "owner".into(),
                "a".into(),
                "a".into(),
                2,
                i64::MAX,
                16,
                32,
                8,
            )
            .await
            .unwrap();
        let second = store
            .reserve_upload(
                "owner".into(),
                "b".into(),
                "b".into(),
                3,
                i64::MAX,
                16,
                32,
                8,
            )
            .await
            .unwrap();
        inject_cancel_failure(first.upload_id.clone(), 3);
        inject_cancel_failure(second.upload_id.clone(), 1);
        assert!(matches!(
            store.cancel_upload(first.upload_id.clone()).await,
            Err(FileStashStoreError::Busy)
        ));
        assert!(matches!(
            store.cancel_upload(second.upload_id.clone()).await,
            Err(FileStashStoreError::Busy)
        ));
        assert_eq!(store.usage("owner".into()).await.unwrap().reserved_bytes, 5);
        store.cancel_upload(second.upload_id).await.unwrap();
        assert_eq!(store.usage("owner".into()).await.unwrap().reserved_bytes, 2);
        for _ in 0..2 {
            assert!(matches!(
                store.cancel_upload(first.upload_id.clone()).await,
                Err(FileStashStoreError::Busy)
            ));
        }
        assert_eq!(store.usage("owner".into()).await.unwrap().reserved_bytes, 2);
        store.cancel_upload(first.upload_id).await.unwrap();
        assert_eq!(store.usage("owner".into()).await.unwrap().reserved_bytes, 0);
    }

    #[tokio::test]
    async fn reservations_enforce_name_and_both_byte_quotas_transactionally() {
        let (_temp, store) = store().await;
        let first = store
            .reserve_upload(
                "owner".into(),
                "Report".into(),
                "report".into(),
                6,
                i64::MAX,
                10,
                20,
                2,
            )
            .await
            .unwrap();
        assert_eq!(first.owner_principal_id, "owner");
        assert_eq!(first.display_name, "Report");
        assert_eq!(first.collision_key, "report");
        assert!(matches!(
            store
                .reserve_upload(
                    "owner".into(),
                    "REPORT".into(),
                    "report".into(),
                    1,
                    i64::MAX,
                    10,
                    20,
                    2
                )
                .await,
            Err(FileStashStoreError::Conflict)
        ));
        assert!(matches!(
            store
                .reserve_upload(
                    "owner".into(),
                    "other".into(),
                    "other".into(),
                    5,
                    i64::MAX,
                    10,
                    20,
                    2
                )
                .await,
            Err(FileStashStoreError::QuotaExceeded)
        ));
        assert!(matches!(
            store
                .reserve_upload(
                    "second".into(),
                    "other".into(),
                    "other".into(),
                    15,
                    i64::MAX,
                    20,
                    20,
                    2
                )
                .await,
            Err(FileStashStoreError::QuotaExceeded)
        ));
        assert_eq!(store.usage("owner".into()).await.unwrap().reserved_bytes, 6);
        store.cancel_upload(first.upload_id).await.unwrap();
        assert_eq!(
            store.usage("owner".into()).await.unwrap(),
            StashUsage::default()
        );
    }

    #[tokio::test]
    async fn empty_files_use_up_the_quota_and_disk_space_is_kept_free() {
        let (temp, store) = store().await;
        let reserve = |owner: &str, name: &str, bytes, instance_quota, keep_free| {
            store.reserve_upload_within(
                owner.into(),
                name.into(),
                format!("{owner}/{name}"),
                bytes,
                i64::MAX,
                UploadLimits {
                    principal_quota: 2 * FILE_OVERHEAD_BYTES,
                    instance_quota,
                    file_overhead: FILE_OVERHEAD_BYTES,
                    max_live_files: None,
                    max_instance_live_files: None,
                    disk: Some(DiskReserve {
                        directory: Arc::new(std::fs::File::open(temp.path()).unwrap()),
                        keep_free: Some(keep_free),
                    }),
                },
            )
        };
        let roomy = 100 * FILE_OVERHEAD_BYTES;
        // Files of no size at all still fill the owner's share, then everyone's.
        for name in ["a", "b", "c"] {
            reserve("owner", name, 0, roomy, 1).await.unwrap();
        }
        assert!(matches!(
            reserve("owner", "d", 0, roomy, 1).await,
            Err(FileStashStoreError::QuotaExceeded)
        ));
        assert!(matches!(
            reserve("other", "a", 1, 3 * FILE_OVERHEAD_BYTES, 1).await,
            Err(FileStashStoreError::QuotaExceeded)
        ));
        // The quota has room, but the volume must keep more free than it has.
        assert!(matches!(
            reserve("other", "a", 1, roomy, u64::MAX).await,
            Err(FileStashStoreError::DiskLow)
        ));
        reserve("other", "a", 1, roomy, 0).await.unwrap();
    }

    #[test]
    fn the_free_space_kept_by_default_fits_the_volume() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let temp = tempfile::tempdir().unwrap();
        let disk = |keep_free| DiskReserve {
            directory: Arc::new(std::fs::File::open(temp.path()).unwrap()),
            keep_free,
        };
        assert_eq!(disk(None).spendable_of(20 * GIB, 1_000 * GIB), 15 * GIB);
        assert_eq!(disk(None).spendable_of(3 * GIB, 20 * GIB), GIB);
        assert_eq!(disk(None).spendable_of(GIB, 20 * GIB), 0);
        assert_eq!(disk(Some(GIB)).spendable_of(3 * GIB, 20 * GIB), 2 * GIB);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_pool_allows_independent_reads_to_overlap() {
        let (_temp, store) = store().await;
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let mut tasks = Vec::new();
        for _ in 0..2 {
            let store = store.clone();
            let barrier = Arc::clone(&barrier);
            tasks.push(tokio::spawn(async move {
                store
                    .with_read_connection(move |_| {
                        barrier.wait();
                        Ok(())
                    })
                    .await
            }));
        }
        for task in tasks {
            task.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn recovery_cursor_resumes_an_interrupted_pass_and_resets_after_completion() {
        let (_temp, store) = store().await;
        assert_eq!(store.begin_recovery().await.unwrap(), "");
        store
            .checkpoint_recovery("01J00000000000000000000000".into())
            .await
            .unwrap();
        assert_eq!(
            store.begin_recovery().await.unwrap(),
            "01J00000000000000000000000"
        );
        store.complete_recovery().await.unwrap();
        assert_eq!(store.begin_recovery().await.unwrap(), "");
    }

    #[tokio::test]
    async fn pending_uploads_count_toward_the_live_file_limit_under_concurrency() {
        let (_temp, store) = store().await;
        let left = store.clone();
        let right = store.clone();
        let (a, b) = tokio::join!(
            left.reserve_upload(
                "owner".into(),
                "a".into(),
                "a".into(),
                0,
                i64::MAX,
                10,
                20,
                1
            ),
            right.reserve_upload(
                "owner".into(),
                "b".into(),
                "b".into(),
                0,
                i64::MAX,
                10,
                20,
                1
            ),
        );
        assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
        assert!(matches!(
            a.err().or_else(|| b.err()),
            Some(FileStashStoreError::QuotaExceeded)
        ));
    }

    /// Limits on bytes and counts alone.
    fn within(
        principal_quota: u64,
        instance_quota: u64,
        max_live_files: Option<u32>,
        max_instance_live_files: Option<u32>,
    ) -> UploadLimits {
        UploadLimits {
            principal_quota,
            instance_quota,
            file_overhead: 0,
            max_live_files,
            max_instance_live_files,
            disk: None,
        }
    }

    #[tokio::test]
    async fn pending_uploads_count_toward_the_instance_live_file_limit() {
        let (_temp, store) = store().await;
        store
            .reserve_upload_within(
                "owner-a".into(),
                "a".into(),
                "a".into(),
                0,
                i64::MAX,
                within(10, 20, Some(10), Some(1)),
            )
            .await
            .unwrap();
        assert!(matches!(
            store
                .reserve_upload_within(
                    "owner-b".into(),
                    "b".into(),
                    "b".into(),
                    0,
                    i64::MAX,
                    within(10, 20, Some(10), Some(1)),
                )
                .await,
            Err(FileStashStoreError::QuotaExceeded)
        ));
    }

    #[tokio::test]
    async fn without_a_count_limit_only_bytes_are_limited() {
        let (_temp, store) = store().await;
        let reserve = |n: u32, bytes| {
            store.reserve_upload_within(
                "owner".into(),
                n.to_string(),
                n.to_string(),
                bytes,
                i64::MAX,
                within(1_500, 20_000, None, None),
            )
        };
        for n in 0..1_200 {
            reserve(n, 1).await.unwrap();
        }
        reserve(1_200, 300).await.unwrap();
        assert!(matches!(
            reserve(1_201, 1).await,
            Err(FileStashStoreError::QuotaExceeded)
        ));
    }

    /// Store a file whose name is `folder/name`, as an upload would.
    async fn stored(
        store: &FileStashStore,
        owner: &str,
        folder: &str,
        name: &str,
        retain_seconds: Option<u32>,
    ) -> String {
        let key = if folder.is_empty() {
            name.to_lowercase()
        } else {
            format!("{folder}/{}", name.to_lowercase())
        };
        let pending = store
            .reserve_upload(owner.into(), name.into(), key, 1, i64::MAX, 100, 100, 100)
            .await
            .unwrap();
        let metadata = UploadMetadata {
            folder: folder.into(),
            content_type: "image/png".into(),
            retain_seconds,
            saved_by: Some("triage (test-app)".into()),
        };
        store
            .set_upload_metadata(pending.upload_id.clone(), metadata)
            .await
            .unwrap();
        store
            .mark_blob_published(pending.upload_id.clone())
            .await
            .unwrap();
        store.commit_upload(pending.upload_id).await.unwrap()
    }

    #[tokio::test]
    async fn search_covers_every_file_and_only_its_name() {
        let (_temp, store) = store().await;
        let old = stored(&store, "owner", "Needles", "Relay-Page.png", None).await;
        let loose = stored(&store, "owner", "", "relay-page.txt", None).await;
        for n in 0..40 {
            stored(&store, "owner", "Needles", &format!("{n}.png"), None).await;
        }
        let find = |query: &str, folder: Option<&str>, limit| {
            store.list_files_in_folder(
                "owner".into(),
                None,
                limit,
                folder.map(Into::into),
                Some(query.into()),
            )
        };
        // Both are older than a page of others and still come back at once.
        let found = find("relay-page", None, 2).await.unwrap();
        let ids: HashSet<_> = found.iter().map(|file| file.file_id.clone()).collect();
        assert_eq!(ids, HashSet::from([old.clone(), loose]));
        let found = find("relay-page", Some("Needles"), 5).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].file_id, old);
        // A folder's name is no part of its files' names, and nothing in a
        // query is a pattern.
        assert_eq!(find("needles", None, 5).await.unwrap().len(), 0);
        assert_eq!(find("%", None, 5).await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn an_expired_file_is_gone_for_everyone_before_it_is_reclaimed() {
        let (_temp, store) = store().await;
        let kept = stored(&store, "owner", "work", "kept.png", None).await;
        let short = stored(&store, "owner", "work", "short.png", Some(60)).await;
        let owner = || "owner".to_owned();
        store
            .create_grant(owner(), short.clone(), "reader".into())
            .await
            .unwrap();
        let before = store.authorized_file(owner(), short.clone()).await.unwrap();
        assert_eq!(before.expires_at, Some(before.created_at + 60));
        assert_eq!(
            store
                .authorized_file(owner(), kept.clone())
                .await
                .unwrap()
                .expires_at,
            None
        );
        assert_eq!(store.delete_expired(10).await.unwrap().len(), 0);

        store.expire_file_now(short.clone()).await;
        for principal in ["owner", "reader"] {
            assert!(matches!(
                store.authorized_file(principal.into(), short.clone()).await,
                Err(FileStashStoreError::NotFound)
            ));
        }
        let listed = store.list_files(owner(), None, 10).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(
            store.list_folders(owner(), None, 10).await.unwrap(),
            [("work".to_owned(), 1)]
        );
        assert!(matches!(
            store.delete_file(owner(), short.clone()).await,
            Err(FileStashStoreError::NotFound)
        ));
        assert!(matches!(
            store.move_file(owner(), short.clone(), String::new()).await,
            Err(FileStashStoreError::NotFound)
        ));
        assert_eq!(store.delete_expired(10).await.unwrap(), [short]);
        let usage = store.usage(owner()).await.unwrap();
        assert_eq!((usage.live_files, usage.committed_bytes), (1, 1));
        store.authorized_file(owner(), kept).await.unwrap();
    }

    #[test]
    fn a_temp_folder_is_known_by_a_whole_part_of_its_name() {
        for folder in [
            "temp",
            "triage-temp",
            "Triage-Temp",
            "vml/temp/x",
            "a-temp/b",
        ] {
            assert!(is_temp_folder(folder), "{folder}");
        }
        for folder in ["", "attempt", "templates", "temp-notes", "mytemp", "tmp"] {
            assert!(!is_temp_folder(folder), "{folder}");
        }
    }

    #[tokio::test]
    async fn a_file_moved_out_of_a_temp_folder_is_kept() {
        let (_temp, store) = store().await;
        let move_to = async |id: &str, folder: &str| {
            store
                .move_file("owner".into(), id.into(), folder.into())
                .await
                .unwrap()
                .expires_at
                .is_some()
        };
        let id = stored(&store, "owner", "triage-temp", "a.png", Some(60)).await;
        assert!(move_to(&id, "other-temp").await);
        assert!(!move_to(&id, "triage").await);
        // One saved as temporary elsewhere keeps its end wherever it goes.
        let id = stored(&store, "owner", "triage", "b.png", Some(60)).await;
        assert!(move_to(&id, "vml").await);
        assert!(move_to(&id, "vml-temp").await);
    }

    #[tokio::test]
    async fn only_the_owner_sees_who_saved_a_file() {
        let (_temp, store) = store().await;
        let id = stored(&store, "owner", "work", "a.png", None).await;
        store
            .create_grant("owner".into(), id.clone(), "reader".into())
            .await
            .unwrap();
        let saver = async |who: &str| {
            store
                .authorized_file(who.into(), id.clone())
                .await
                .unwrap()
                .saved_by
        };
        assert_eq!(saver("owner").await.as_deref(), Some("triage (test-app)"));
        assert_eq!(saver("reader").await, None);
        let listed = store.list_files("reader".into(), None, 5).await.unwrap();
        assert_eq!(listed[0].saved_by, None);
    }

    #[tokio::test]
    async fn an_expired_name_is_free_at_once() {
        let (_temp, store) = store().await;
        let old = stored(&store, "owner", "work", "same.png", Some(60)).await;
        store.expire_file_now(old).await;
        let new = stored(&store, "owner", "work", "same.png", Some(60)).await;
        store.expire_file_now(new).await;
        let other = stored(&store, "owner", "work", "other.png", None).await;
        store
            .rename_file("owner".into(), other, "same.png".into(), "same.png".into())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn several_files_are_deleted_together_or_not_at_all() {
        let (_temp, store) = store().await;
        let ids = [
            stored(&store, "owner", "work", "a.png", None).await,
            stored(&store, "owner", "work", "b.png", None).await,
        ];
        let foreign = stored(&store, "other", "work", "c.png", None).await;
        let delete = |ids: Vec<String>, allowed: bool| {
            store.delete_files_checked("owner".into(), ids, move || {
                if allowed { Ok(()) } else { Err("denied") }
            })
        };
        let mut mixed = ids.to_vec();
        mixed.push(foreign.clone());
        assert!(matches!(
            delete(mixed, true).await,
            Err(FileStashStoreError::NotFound)
        ));
        assert!(matches!(
            delete(ids.to_vec(), false).await,
            Ok(Err("denied"))
        ));
        assert_eq!(store.usage("owner".into()).await.unwrap().live_files, 2);
        let folder = store
            .owned_files_in_folder("owner".into(), "work".into())
            .await
            .unwrap();
        assert_eq!(folder.len(), 2, "another owner's file is not in it");
        assert_eq!(delete(ids.to_vec(), true).await.unwrap().unwrap(), ids);
        assert_eq!(store.usage("owner".into()).await.unwrap().live_files, 0);
        store
            .authorized_file("other".into(), foreign)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_link_is_used_once_and_kept_only_as_a_hash() {
        let (_temp, store) = store().await;
        let file_id = stored(&store, "owner", "", "a.png", None).await;
        let link = |expires_at| StashLink {
            owner_principal_id: "owner".into(),
            target: LinkTarget::Download {
                file_id: file_id.clone(),
            },
            expires_at,
        };
        let token = store.create_link(link(i64::MAX)).await.unwrap();
        assert_eq!(token.len(), 96);
        store.find_link(&token).await.unwrap();
        let (one, other) = tokio::join!(store.take_link(&token), store.take_link(&token));
        assert_eq!(usize::from(one.is_ok()) + usize::from(other.is_ok()), 1);
        assert!(store.find_link(&token).await.is_err());
        store
            .restore_link(&token, one.or(other).unwrap())
            .await
            .unwrap();
        let mut forged = token.clone().into_bytes();
        forged[0] = if forged[0] == b'0' { b'1' } else { b'0' };
        for unknown in [
            String::from_utf8(forged).unwrap(),
            "zz".into(),
            String::new(),
        ] {
            assert!(matches!(
                store.take_link(&unknown).await,
                Err(FileStashStoreError::NotFound)
            ));
        }
        let hash = link_token_hash(&token);
        let stored: String = store
            .with_connection(|connection| {
                connection
                    .query_row("SELECT token_hash FROM links", [], |row| row.get(0))
                    .map_err(FileStashStoreError::sqlite)
            })
            .await
            .unwrap();
        assert_eq!(stored, hash);

        let late = store.create_link(link(1)).await.unwrap();
        assert!(store.take_link(&late).await.is_err());
        store.delete_expired(1).await.unwrap();
        // A link goes with its file.
        store.delete_file("owner".into(), file_id).await.unwrap();
        let left: i64 = store
            .with_connection(|connection| {
                connection
                    .query_row("SELECT COUNT(*) FROM links", [], |row| row.get(0))
                    .map_err(FileStashStoreError::sqlite)
            })
            .await
            .unwrap();
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn publication_moves_reservation_to_committed_usage_in_one_transaction() {
        let (_temp, store) = store().await;
        let pending = store
            .reserve_upload(
                "owner".into(),
                "a".into(),
                "a".into(),
                7,
                i64::MAX,
                20,
                20,
                2,
            )
            .await
            .unwrap();
        store
            .mark_blob_published(pending.upload_id.clone())
            .await
            .unwrap();
        let file = store
            .commit_upload(pending.upload_id.clone())
            .await
            .unwrap();
        assert_eq!(file, pending.upload_id);
        assert_eq!(
            store.usage("owner".into()).await.unwrap(),
            StashUsage {
                committed_bytes: 7,
                reserved_bytes: 0,
                live_files: 1,
                owned_shared_file_count: 0,
            }
        );
    }

    #[tokio::test]
    async fn shared_count_is_distinct_per_file_and_ignores_revoked_grants() {
        let (_temp, store) = store().await;
        let pending = store
            .reserve_upload(
                "owner".into(),
                "a".into(),
                "a".into(),
                1,
                i64::MAX,
                10,
                20,
                2,
            )
            .await
            .unwrap();
        store
            .mark_blob_published(pending.upload_id.clone())
            .await
            .unwrap();
        let file_id = store.commit_upload(pending.upload_id).await.unwrap();
        store
            .with_connection(move |connection| {
                connection
                    .execute(
                        "INSERT INTO grants VALUES('g1',?1,'p1','active',1,NULL)",
                        [&file_id],
                    )
                    .map_err(FileStashStoreError::sqlite)?;
                connection
                    .execute(
                        "INSERT INTO grants VALUES('g2',?1,'p2','active',1,NULL)",
                        [&file_id],
                    )
                    .map_err(FileStashStoreError::sqlite)?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            store
                .usage("owner".into())
                .await
                .unwrap()
                .owned_shared_file_count,
            1
        );
        store.with_connection(|connection| {
            connection.execute("UPDATE grants SET state='revoked',revoked_at=2 WHERE grant_id IN('g1','g2')", []).map_err(FileStashStoreError::sqlite)?;
            Ok(())
        }).await.unwrap();
        assert_eq!(
            store
                .usage("owner".into())
                .await
                .unwrap()
                .owned_shared_file_count,
            0
        );
    }

    #[tokio::test]
    async fn grants_are_non_enumerating_and_revocation_removes_access() {
        let (_temp, store) = store().await;
        let pending = store
            .reserve_upload(
                "owner".into(),
                "Report.txt".into(),
                "report.txt".into(),
                4,
                i64::MAX,
                20,
                20,
                3,
            )
            .await
            .unwrap();
        store
            .mark_blob_published(pending.upload_id.clone())
            .await
            .unwrap();
        let file_id = store.commit_upload(pending.upload_id).await.unwrap();

        assert!(matches!(
            store
                .authorized_file("stranger".into(), file_id.clone())
                .await,
            Err(FileStashStoreError::NotFound)
        ));
        assert!(matches!(
            store
                .create_grant("stranger".into(), file_id.clone(), "reader".into())
                .await,
            Err(FileStashStoreError::NotFound)
        ));
        assert!(matches!(
            store
                .create_grant("owner".into(), file_id.clone(), "owner".into())
                .await,
            Err(FileStashStoreError::Conflict)
        ));
        let grant = store
            .create_grant("owner".into(), file_id.clone(), "reader".into())
            .await
            .unwrap();
        assert!(
            !store
                .authorized_file("reader".into(), file_id.clone())
                .await
                .unwrap()
                .owned
        );
        assert!(matches!(
            store
                .create_grant("owner".into(), file_id.clone(), "reader".into())
                .await,
            Err(FileStashStoreError::Conflict)
        ));
        store
            .revoke_grant("owner".into(), file_id.clone(), grant.grant_id)
            .await
            .unwrap();
        assert!(matches!(
            store.authorized_file("reader".into(), file_id).await,
            Err(FileStashStoreError::NotFound)
        ));
    }

    #[test]
    fn owner_refs_depend_on_the_stash_key_and_never_contain_the_owner() {
        let refs = OwnerRefs("01J00000000000000000000000".into());
        let code = refs.owner_ref("viewer", "principal-owner");
        assert_eq!(code, refs.owner_ref("viewer", "principal-owner"));
        assert_eq!(code.len(), 32);
        assert!(!code.contains("principal"));
        let other_stash = OwnerRefs("01J00000000000000000000001".into());
        assert_ne!(code, other_stash.owner_ref("viewer", "principal-owner"));
        assert_ne!(code, refs.owner_ref("viewer", "principal-other"));
        assert_ne!(refs.owner_ref("ab", "c"), refs.owner_ref("a", "bc"));
    }

    #[tokio::test]
    async fn list_search_and_delete_preserve_principal_boundaries() {
        let (_temp, store) = store().await;
        let mut ids = Vec::new();
        for (owner, name) in [
            ("owner", "Alpha.txt"),
            ("owner", "Beta.txt"),
            ("other", "Alpha other.txt"),
        ] {
            let pending = store
                .reserve_upload(
                    owner.into(),
                    name.into(),
                    name.to_lowercase(),
                    1,
                    i64::MAX,
                    20,
                    20,
                    3,
                )
                .await
                .unwrap();
            store
                .mark_blob_published(pending.upload_id.clone())
                .await
                .unwrap();
            ids.push(store.commit_upload(pending.upload_id).await.unwrap());
        }
        store
            .create_grant("other".into(), ids[2].clone(), "owner".into())
            .await
            .unwrap();
        let available = store.list_files("owner".into(), None, 10).await.unwrap();
        assert_eq!(available.len(), 3);
        assert_eq!(available.iter().filter(|file| file.owned).count(), 2);
        let refs = |owned: bool| {
            available
                .iter()
                .filter(|file| file.owned == owned)
                .map(|file| file.owner_ref.as_str())
                .collect::<HashSet<_>>()
        };
        assert_eq!(refs(true).len(), 1, "one owner, one code");
        assert!(refs(true).is_disjoint(&refs(false)));
        let shared = available.iter().find(|file| !file.owned).unwrap();
        assert_eq!(
            store
                .authorized_file("owner".into(), ids[2].clone())
                .await
                .unwrap()
                .owner_ref,
            shared.owner_ref
        );
        // Another viewer gets another code for the same owner.
        let own_view = store
            .authorized_file("other".into(), ids[2].clone())
            .await
            .unwrap();
        assert_ne!(own_view.owner_ref, shared.owner_ref);
        let renamed = store
            .rename_file(
                "other".into(),
                ids[2].clone(),
                "Moved.txt".into(),
                "moved.txt".into(),
            )
            .await
            .unwrap();
        assert_eq!(renamed.owner_ref, own_view.owner_ref);
        assert!(matches!(
            store.delete_file("other".into(), ids[0].clone()).await,
            Err(FileStashStoreError::NotFound)
        ));
        store
            .delete_file("owner".into(), ids[0].clone())
            .await
            .unwrap();
        assert!(matches!(
            store.authorized_file("owner".into(), ids[0].clone()).await,
            Err(FileStashStoreError::NotFound)
        ));
    }

    #[tokio::test]
    async fn rename_moves_the_name_claim_and_rejects_pending_and_committed_collisions() {
        let (_temp, store) = store().await;
        let mut ids = Vec::new();
        for name in ["first", "second"] {
            let pending = store
                .reserve_upload(
                    "owner".into(),
                    name.into(),
                    name.into(),
                    1,
                    i64::MAX,
                    20,
                    20,
                    5,
                )
                .await
                .unwrap();
            store
                .mark_blob_published(pending.upload_id.clone())
                .await
                .unwrap();
            ids.push(store.commit_upload(pending.upload_id).await.unwrap());
        }
        let pending = store
            .reserve_upload(
                "owner".into(),
                "pending".into(),
                "pending".into(),
                1,
                i64::MAX,
                20,
                20,
                5,
            )
            .await
            .unwrap();
        assert!(matches!(
            store
                .rename_file(
                    "owner".into(),
                    ids[0].clone(),
                    "second".into(),
                    "second".into()
                )
                .await,
            Err(FileStashStoreError::Conflict)
        ));
        assert!(matches!(
            store
                .rename_file(
                    "owner".into(),
                    ids[0].clone(),
                    "pending".into(),
                    "pending".into()
                )
                .await,
            Err(FileStashStoreError::Conflict)
        ));
        store
            .rename_file(
                "owner".into(),
                ids[0].clone(),
                "renamed".into(),
                "renamed".into(),
            )
            .await
            .unwrap();
        let reused = store
            .reserve_upload(
                "owner".into(),
                "first".into(),
                "first".into(),
                1,
                i64::MAX,
                20,
                20,
                5,
            )
            .await
            .unwrap();
        store.cancel_upload(reused.upload_id).await.unwrap();
        store.cancel_upload(pending.upload_id).await.unwrap();
    }

    #[tokio::test]
    async fn scale_queries_are_cardinality_bounded_and_use_authority_indexes() {
        const FILES: usize = 5_000;
        const PENDING: usize = 1_000;
        let (_temp, store) = store().await;
        store
            .with_connection(|connection| {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(FileStashStoreError::sqlite)?;
                {
                    let mut files = transaction.prepare("INSERT INTO files(file_id,owner_principal_id,display_name,collision_key,size_bytes,blob_key,ready,created_at,updated_at) VALUES(?1,?2,?3,?4,1,?5,1,?6,?6)").map_err(FileStashStoreError::sqlite)?;
                    let mut grants = transaction.prepare("INSERT INTO grants(grant_id,file_id,grantee_principal_id,state,created_at,revoked_at) VALUES(?1,?2,'reader','active',?3,NULL)").map_err(FileStashStoreError::sqlite)?;
                    for index in 0..FILES {
                        let ordinal = i64::try_from(index).unwrap();
                        let id = format!("file-{index:05}");
                        let owner = if index % 2 == 0 { "owner" } else { "other" };
                        let name = if index % 100 == 0 {
                            format!("needle-{index:05}")
                        } else {
                            format!("ordinary-{index:05}")
                        };
                        files.execute(params![id, owner, name, name, format!("blob-{index:05}"), ordinal]).map_err(FileStashStoreError::sqlite)?;
                        grants.execute(params![format!("grant-{index:05}"), id, ordinal]).map_err(FileStashStoreError::sqlite)?;
                    }
                    let mut pending = transaction.prepare("INSERT INTO pending_uploads(upload_id,owner_principal_id,display_name,collision_key,reserved_bytes,state,expires_at,created_at,updated_at) VALUES(?1,'owner',?2,?2,1,'pending',?3,?3,?3)").map_err(FileStashStoreError::sqlite)?;
                    for index in 0..PENDING {
                        let ordinal = i64::try_from(index).unwrap();
                        let id = format!("pending-{index:05}");
                        pending.execute(params![id, format!("pending-name-{index:05}"), ordinal]).map_err(FileStashStoreError::sqlite)?;
                    }
                }
                transaction.commit().map_err(FileStashStoreError::sqlite)
            })
            .await
            .unwrap();

        assert_eq!(
            store
                .list_files("owner".into(), None, 37)
                .await
                .unwrap()
                .len(),
            37
        );
        assert_eq!(
            store
                .list_files("owner".into(), None, 13)
                .await
                .unwrap()
                .len(),
            13
        );
        let usage = store.usage("owner".into()).await.unwrap();
        assert_eq!(usage.live_files, (FILES / 2) as u64);
        assert_eq!(usage.committed_bytes, (FILES / 2) as u64);
        assert_eq!(usage.reserved_bytes, PENDING as u64);
        assert_eq!(usage.owned_shared_file_count, (FILES / 2) as u64);
        assert_eq!(
            store
                .list_grants("owner".into(), "file-00000".into(), String::new(), 7)
                .await
                .unwrap()
                .len(),
            1
        );
        let expired = store.expired_pending(10_000, 19).await.unwrap();
        assert_eq!(expired.len(), 19);
        assert_eq!(expired.first().unwrap().upload_id, "pending-00000");
        assert_eq!(expired.last().unwrap().upload_id, "pending-00018");

        let plans = store
            .with_connection(|connection| {
                let statements = [
                    ("list", "EXPLAIN QUERY PLAN SELECT f.file_id FROM files f WHERE f.ready=1 AND (f.owner_principal_id='owner' OR EXISTS(SELECT 1 FROM grants g WHERE g.file_id=f.file_id AND g.grantee_principal_id='owner' AND g.state='active')) AND (f.created_at<99999 OR (f.created_at=99999 AND f.file_id<'z')) ORDER BY f.created_at DESC,f.file_id DESC LIMIT 51"),
                    ("stats", "EXPLAIN QUERY PLAN SELECT COUNT(*) FROM files f WHERE f.owner_principal_id='owner' AND f.ready=1 AND EXISTS(SELECT 1 FROM grants g WHERE g.file_id=f.file_id AND g.state='active')"),
                    ("grants", "EXPLAIN QUERY PLAN SELECT grant_id FROM grants WHERE file_id='file-00000' AND state='active' AND grant_id>'' ORDER BY grant_id LIMIT 51"),
                    ("janitor", "EXPLAIN QUERY PLAN SELECT upload_id FROM pending_uploads WHERE expires_at<=10000 ORDER BY expires_at,upload_id LIMIT 51"),
                ];
                statements.into_iter().map(|(name, sql)| {
                    let mut statement=connection.prepare(sql).map_err(FileStashStoreError::sqlite)?;
                    let rows=statement.query_map([],|row|row.get::<_,String>(3)).map_err(FileStashStoreError::sqlite)?;
                    let detail=rows.collect::<std::result::Result<Vec<_>,_>>().map_err(FileStashStoreError::sqlite)?.join(" | ");
                    Ok((name.to_owned(),detail))
                }).collect::<Result<Vec<_>>>()
            })
            .await
            .unwrap();
        let detail = |name: &str| plans.iter().find(|plan| plan.0 == name).unwrap().1.as_str();
        assert!(
            detail("list").contains("stash_grants_active_unique")
                || detail("list").contains("stash_grants_file_grantee")
                || detail("list").contains("stash_grants_grantee_files"),
            "unexpected list plan: {}",
            detail("list")
        );
        assert!(detail("stats").contains("stash_files_owner_list"));
        assert!(
            detail("stats").contains("stash_grants_active_unique")
                || detail("stats").contains("stash_grants_file_grantee")
                || detail("stats").contains("stash_grants_grantee_files")
                || detail("stats").contains("stash_grants_active_page"),
            "unexpected stats plan: {}",
            detail("stats")
        );
        assert!(detail("grants").contains("stash_grants_active_page"));
        assert!(!detail("grants").contains("USE TEMP B-TREE"));
        assert!(detail("janitor").contains("stash_pending_janitor"));
        assert!(!detail("janitor").contains("USE TEMP B-TREE"));
    }
}

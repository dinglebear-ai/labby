use super::{
    blob::BlobStore,
    store::{FileStashStore, FileStashStoreError},
};
use crate::config::FileStashPreferences;
#[cfg(unix)]
use std::io::{Read, Seek, Write};
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{Mutex, Semaphore};

const SHUTDOWN_STEP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FileStashBlockedReason {
    UnsafeRoot,
    Permission,
    Corrupt,
    /// Blobs are stored but the metadata that describes them is missing or
    /// empty.
    MetadataMissing,
    NewerSchema,
    BackupMismatch,
    Unavailable,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FileStashStatus {
    Recovering,
    Ready,
    Blocked(FileStashBlockedReason),
    Shutdown,
}
enum State {
    Recovering(FileStashStore),
    Ready(FileStashStore),
    Blocked(FileStashBlockedReason),
    Shutdown,
}

/// Sole process owner for Stash persistence. The retained root handle pins the
/// verified directory while SQLite and later blob operations address children.
pub(crate) struct FileStashRuntime {
    root: Arc<PathBuf>,
    _root_handle: Option<Arc<File>>,
    state: Arc<Mutex<State>>,
    blobs: Option<BlobStore>,
    janitor_admission: Arc<Semaphore>,
    janitor_cancel: tokio_util::sync::CancellationToken,
    janitor_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    page_limit: usize,
    max_query_bytes: usize,
}
impl FileStashRuntime {
    pub(crate) fn blocked() -> Self {
        Self {
            root: Arc::new(PathBuf::new()),
            _root_handle: None,
            state: Arc::new(Mutex::new(State::Blocked(
                FileStashBlockedReason::Unavailable,
            ))),
            blobs: None,
            janitor_admission: Arc::new(Semaphore::new(1)),
            janitor_cancel: tokio_util::sync::CancellationToken::new(),
            janitor_task: Mutex::new(None),
            page_limit: usize::from(FileStashPreferences::default().page_size),
            max_query_bytes: FileStashPreferences::default().max_query_bytes,
        }
    }
    pub(crate) async fn initialize(root: PathBuf) -> Self {
        Self::initialize_with_preferences(root, FileStashPreferences::default()).await
    }
    pub(crate) async fn initialize_with_interval(
        root: PathBuf,
        janitor_interval: std::time::Duration,
    ) -> Self {
        let preferences = FileStashPreferences {
            janitor_interval_seconds: janitor_interval.as_secs(),
            ..FileStashPreferences::default()
        };
        Self::initialize_with_preferences(root, preferences).await
    }

    pub(crate) async fn initialize_with_preferences(
        root: PathBuf,
        preferences: FileStashPreferences,
    ) -> Self {
        let page_limit = usize::from(preferences.page_size);
        let max_query_bytes = preferences.max_query_bytes;
        #[cfg(not(target_os = "linux"))]
        {
            drop(preferences);
            tracing::warn!("File Stash is unavailable: this target is not Linux-qualified");
            Self {
                root: Arc::new(root),
                _root_handle: None,
                state: Arc::new(Mutex::new(State::Blocked(
                    FileStashBlockedReason::UnsafeRoot,
                ))),
                blobs: None,
                janitor_admission: Arc::new(Semaphore::new(1)),
                janitor_cancel: tokio_util::sync::CancellationToken::new(),
                janitor_task: Mutex::new(None),
                page_limit,
                max_query_bytes,
            }
        }
        #[cfg(target_os = "linux")]
        {
            let initialized = initialize_owned(&root, &preferences).await;
            let admission = Arc::new(Semaphore::new(1));
            let cancel = tokio_util::sync::CancellationToken::new();
            let (state, root_handle, blobs, janitor_task) = match initialized {
                Ok((store, handle, tmp, blob_dir)) => {
                    let blob_store =
                        BlobStore::new(tmp, blob_dir, store.clone(), preferences.clone());
                    let state = Arc::new(Mutex::new(State::Recovering(store.clone())));
                    let task = spawn_recovery_and_janitor(
                        blob_store.clone(),
                        Arc::clone(&state),
                        Arc::clone(&admission),
                        cancel.clone(),
                        std::time::Duration::from_secs(preferences.janitor_interval_seconds),
                        std::time::Duration::from_secs(preferences.janitor_backoff_max_seconds),
                    );
                    (state, Some(Arc::new(handle)), Some(blob_store), Some(task))
                }
                Err(reason) => {
                    tracing::warn!(?reason, "file stash runtime initialization blocked");
                    (
                        Arc::new(Mutex::new(State::Blocked(reason))),
                        None,
                        None,
                        None,
                    )
                }
            };
            Self {
                root: Arc::new(root),
                _root_handle: root_handle,
                state,
                blobs,
                janitor_admission: admission,
                janitor_cancel: cancel,
                janitor_task: Mutex::new(janitor_task),
                page_limit,
                max_query_bytes,
            }
        }
    }
    pub(crate) fn page_limit(&self) -> usize {
        self.page_limit
    }
    pub(crate) fn max_query_bytes(&self) -> usize {
        self.max_query_bytes
    }
    pub(crate) async fn status(&self) -> FileStashStatus {
        match &*self.state.lock().await {
            State::Recovering(_) => FileStashStatus::Recovering,
            State::Ready(_) => FileStashStatus::Ready,
            State::Blocked(reason) => FileStashStatus::Blocked(*reason),
            State::Shutdown => FileStashStatus::Shutdown,
        }
    }
    #[cfg(test)]
    pub(crate) async fn wait_for_recovery(&self) -> FileStashStatus {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let status = self.status().await;
                if status != FileStashStatus::Recovering {
                    return status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("File Stash recovery did not settle")
    }
    pub(crate) async fn store(&self) -> Result<FileStashStore, FileStashBlockedReason> {
        #[cfg(test)]
        if self.status().await == FileStashStatus::Recovering {
            self.wait_for_recovery().await;
        }
        resolve_store(&*self.state.lock().await)
    }

    /// Production resolution without any recovery wait: a store that is still
    /// recovering is unavailable to callers, never handed out early.
    #[cfg(test)]
    pub(crate) async fn store_without_waiting(
        &self,
    ) -> Result<FileStashStore, FileStashBlockedReason> {
        resolve_store(&*self.state.lock().await)
    }
    pub(crate) async fn blob_store(&self) -> Result<BlobStore, FileStashBlockedReason> {
        #[cfg(test)]
        if self.status().await == FileStashStatus::Recovering {
            self.wait_for_recovery().await;
        }
        match self.status().await {
            FileStashStatus::Ready => self
                .blobs
                .clone()
                .ok_or(FileStashBlockedReason::Unavailable),
            FileStashStatus::Recovering => Err(FileStashBlockedReason::Unavailable),
            FileStashStatus::Blocked(reason) => Err(reason),
            FileStashStatus::Shutdown => Err(FileStashBlockedReason::Unavailable),
        }
    }
    #[cfg(test)]
    pub(crate) async fn stop_janitor_for_test(&self) {
        self.janitor_cancel.cancel();
        if let Some(task) = self.janitor_task.lock().await.take() {
            let _unused = task.await;
        }
    }
    pub(crate) async fn shutdown(&self) {
        let store = match &*self.state.lock().await {
            State::Recovering(store) | State::Ready(store) => Some(store.clone()),
            State::Blocked(_) | State::Shutdown => None,
        };
        self.janitor_admission.close();
        self.janitor_cancel.cancel();
        if let Some(mut task) = self.janitor_task.lock().await.take()
            && tokio::time::timeout(SHUTDOWN_STEP_TIMEOUT, &mut task)
                .await
                .is_err()
        {
            tracing::warn!("file stash janitor did not stop before the shutdown deadline");
            task.abort();
        }
        if let Some(store) = store {
            match tokio::time::timeout(SHUTDOWN_STEP_TIMEOUT, store.checkpoint()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(?error, "file stash shutdown checkpoint failed"),
                Err(_) => tracing::warn!("file stash shutdown checkpoint exceeded its deadline"),
            }
        }
        if let Some(store) = match &*self.state.lock().await {
            State::Recovering(store) | State::Ready(store) => Some(store.clone()),
            State::Blocked(_) | State::Shutdown => None,
        } {
            store.close();
        }
        *self.state.lock().await = State::Shutdown;
    }
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
}

fn spawn_recovery_and_janitor(
    blobs: BlobStore,
    state: Arc<Mutex<State>>,
    admission: Arc<Semaphore>,
    cancel: tokio_util::sync::CancellationToken,
    interval: std::time::Duration,
    max_backoff: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let recovery = tokio::select! {
            () = cancel.cancelled() => return,
            result = blobs.recover() => result,
        };
        match recovery {
            Ok(()) => {
                let mut current = state.lock().await;
                if let State::Recovering(store) = &*current {
                    *current = State::Ready(store.clone());
                } else {
                    return;
                }
                drop(current);
            }
            Err(error) => {
                tracing::warn!(?error, "file stash recovery blocked initialization");
                blobs.close_store();
                let mut current = state.lock().await;
                if matches!(&*current, State::Recovering(_)) {
                    *current = State::Blocked(map_store_error(error));
                }
                return;
            }
        }
        if let Err(error) = blobs.scrub_integrity(cancel.clone()).await {
            tracing::warn!(?error, "file stash background integrity scrub failed");
        }
        let mut delay = interval;
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(delay) => {
                    let Ok(_permit) = Arc::clone(&admission).try_acquire_owned() else { continue };
                    match blobs.cleanup_expired().await {
                        Ok(_) => delay = interval,
                        Err(error) => {
                            tracing::warn!(?error, "file stash janitor pass failed");
                            delay = next_janitor_delay(delay, interval, max_backoff);
                        }
                    }
                    if let Err(error) = blobs.scrub_integrity(cancel.clone()).await {
                        tracing::warn!(?error, "file stash background hygiene pass failed");
                    }
                }
            }
        }
    })
}

/// Non-blocking state resolution shared by the production `store()` path.
fn resolve_store(state: &State) -> Result<FileStashStore, FileStashBlockedReason> {
    match state {
        State::Ready(store) => Ok(store.clone()),
        State::Recovering(_) => Err(FileStashBlockedReason::Unavailable),
        State::Blocked(reason) => Err(*reason),
        State::Shutdown => Err(FileStashBlockedReason::Unavailable),
    }
}

fn next_janitor_delay(
    previous: std::time::Duration,
    interval: std::time::Duration,
    max_backoff: std::time::Duration,
) -> std::time::Duration {
    previous
        .saturating_mul(2)
        .max(interval)
        .min(max_backoff.max(interval))
}

async fn initialize_owned(
    root: &Path,
    preferences: &FileStashPreferences,
) -> Result<(FileStashStore, File, File, File), FileStashBlockedReason> {
    let owned = root.to_path_buf();
    let verified = tokio::task::spawn_blocking(move || prepare_root(&owned))
        .await
        .map_err(|_| FileStashBlockedReason::Unavailable)??;
    let blobs = open_private_directory(&verified.handle, "blobs")?;
    // Metadata is created only for a Stash that stores nothing. Otherwise the
    // hygiene pass would find every stored blob unreferenced. Decide before any
    // file is created or opened: SQLite discards a WAL beside an empty database.
    let may_initialize = !has_entries(&blobs)?;
    let has_metadata = has_metadata(&verified.handle)?;
    if !may_initialize && !has_metadata {
        tracing::error!(
            "file stash metadata is missing or empty while blobs/ is not; nothing was changed; copy the whole Stash root aside before restoring a backup, because blobs that restored metadata does not list are removed"
        );
        return Err(FileStashBlockedReason::MetadataMissing);
    }
    prepare_database_files(&verified.handle).map_err(|_| FileStashBlockedReason::UnsafeRoot)?;
    // The marker is written before the first schema, so existing metadata
    // without one is an incomplete copy. A new marker would never match it.
    let marker = read_or_create_marker(&verified.handle, !has_metadata).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            FileStashBlockedReason::BackupMismatch
        } else {
            FileStashBlockedReason::UnsafeRoot
        }
    })?;
    let database = anchored_child_path(&verified.handle, &verified.path, "metadata.sqlite3")?;
    let store = FileStashStore::open_with_limits(
        database,
        marker,
        may_initialize,
        preferences.queue_capacity,
        std::time::Duration::from_millis(preferences.database_deadline_ms),
    )
    .await
    .map_err(map_store_error)?;
    verify_database_identity(&verified.handle, store.path())?;
    let tmp = open_private_directory(&verified.handle, "tmp")?;
    Ok((store, verified.handle, tmp, blobs))
}
fn map_store_error(error: FileStashStoreError) -> FileStashBlockedReason {
    match error {
        FileStashStoreError::Corrupt => FileStashBlockedReason::Corrupt,
        FileStashStoreError::NewerSchema(_) => FileStashBlockedReason::NewerSchema,
        FileStashStoreError::BackupMismatch => FileStashBlockedReason::BackupMismatch,
        FileStashStoreError::Integrity | FileStashStoreError::LengthMismatch => {
            FileStashBlockedReason::Corrupt
        }
        FileStashStoreError::Busy
        | FileStashStoreError::Unavailable
        | FileStashStoreError::QuotaExceeded
        | FileStashStoreError::Conflict
        | FileStashStoreError::NotFound => FileStashBlockedReason::Unavailable,
    }
}

#[cfg(target_os = "linux")]
fn open_private_directory(root: &File, name: &str) -> Result<File, FileStashBlockedReason> {
    use rustix::fs::{Mode, OFlags, openat};
    let fd = openat(
        root,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| FileStashBlockedReason::UnsafeRoot)?;
    let file = File::from(fd);
    validate_private_directory(&file)?;
    Ok(file)
}

#[cfg(not(target_os = "linux"))]
fn open_private_directory(_: &File, _: &str) -> Result<File, FileStashBlockedReason> {
    Err(FileStashBlockedReason::UnsafeRoot)
}

/// Whether a directory holds anything at all. An unexpected entry counts:
/// the answer decides whether starting empty could cost stored data.
#[cfg(target_os = "linux")]
fn has_entries(directory: &File) -> Result<bool, FileStashBlockedReason> {
    let entries =
        rustix::fs::Dir::read_from(directory).map_err(|_| FileStashBlockedReason::Unavailable)?;
    for entry in entries {
        let entry = entry.map_err(|_| FileStashBlockedReason::Unavailable)?;
        if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
            return Ok(true);
        }
    }
    Ok(false)
}
#[cfg(not(target_os = "linux"))]
fn has_entries(_: &File) -> Result<bool, FileStashBlockedReason> {
    Err(FileStashBlockedReason::UnsafeRoot)
}

/// Whether `metadata.sqlite3` exists with content. Later steps check that it
/// is a safe regular file and a valid database.
#[cfg(target_os = "linux")]
fn has_metadata(root: &File) -> Result<bool, FileStashBlockedReason> {
    use rustix::fs::{AtFlags, statat};
    match statat(root, "metadata.sqlite3", AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(stat.st_size > 0),
        Err(rustix::io::Errno::NOENT) => Ok(false),
        Err(_) => Err(FileStashBlockedReason::Unavailable),
    }
}
#[cfg(not(target_os = "linux"))]
fn has_metadata(_: &File) -> Result<bool, FileStashBlockedReason> {
    Err(FileStashBlockedReason::UnsafeRoot)
}

#[cfg(unix)]
struct VerifiedRoot {
    handle: File,
    path: PathBuf,
}
#[cfg(not(unix))]
struct VerifiedRoot {
    handle: File,
    path: PathBuf,
}

#[cfg(unix)]
fn prepare_root(root: &Path) -> Result<VerifiedRoot, FileStashBlockedReason> {
    use rustix::fs::{Mode, OFlags, mkdirat, openat};
    if !root.is_absolute() {
        return Err(FileStashBlockedReason::UnsafeRoot);
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut fd = openat(rustix::fs::CWD, "/", flags, Mode::empty())
        .map_err(|_| FileStashBlockedReason::UnsafeRoot)?;
    for component in root.components() {
        let std::path::Component::Normal(name) = component else {
            continue;
        };
        fd = match openat(&fd, name, flags, Mode::empty()) {
            Ok(next) => next,
            Err(rustix::io::Errno::NOENT) => {
                mkdirat(&fd, name, Mode::RUSR | Mode::WUSR | Mode::XUSR)
                    .map_err(|_| FileStashBlockedReason::Permission)?;
                openat(&fd, name, flags, Mode::empty())
                    .map_err(|_| FileStashBlockedReason::UnsafeRoot)?
            }
            Err(_) => return Err(FileStashBlockedReason::UnsafeRoot),
        };
    }
    let path = std::fs::canonicalize(root).map_err(|_| FileStashBlockedReason::UnsafeRoot)?;
    let root = File::from(fd);
    validate_private_directory(&root)?;
    for name in ["blobs", "tmp"] {
        let child = match openat(&root, name, flags, Mode::empty()) {
            Ok(child) => child,
            Err(rustix::io::Errno::NOENT) => {
                mkdirat(&root, name, Mode::RUSR | Mode::WUSR | Mode::XUSR)
                    .map_err(|_| FileStashBlockedReason::Permission)?;
                openat(&root, name, flags, Mode::empty())
                    .map_err(|_| FileStashBlockedReason::UnsafeRoot)?
            }
            Err(_) => return Err(FileStashBlockedReason::UnsafeRoot),
        };
        validate_private_directory(&File::from(child))?;
    }
    verify_root_identity(&root, &path)?;
    Ok(VerifiedRoot { handle: root, path })
}
#[cfg(not(unix))]
fn prepare_root(_: &Path) -> Result<VerifiedRoot, FileStashBlockedReason> {
    // Fail closed until a handle-relative Windows creator is available in the
    // sanctioned labby-winjob boundary.
    Err(FileStashBlockedReason::UnsafeRoot)
}

#[cfg(unix)]
fn verify_root_identity(handle: &File, path: &Path) -> Result<(), FileStashBlockedReason> {
    use std::os::unix::fs::MetadataExt as _;
    let expected = handle
        .metadata()
        .map_err(|_| FileStashBlockedReason::Unavailable)?;
    let observed = std::fs::metadata(path).map_err(|_| FileStashBlockedReason::Unavailable)?;
    if expected.dev() != observed.dev() || expected.ino() != observed.ino() {
        return Err(FileStashBlockedReason::UnsafeRoot);
    }
    Ok(())
}
#[cfg(unix)]
fn validate_private_directory(file: &File) -> Result<(), FileStashBlockedReason> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let metadata = file
        .metadata()
        .map_err(|_| FileStashBlockedReason::Unavailable)?;
    if !metadata.is_dir()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.permissions().mode() & 0o777 != 0o700
    {
        return Err(FileStashBlockedReason::Permission);
    }
    Ok(())
}

/// Read the snapshot marker, creating it only when `may_create`. A first start
/// that stopped before the marker was complete leaves a short or blank file;
/// it is written again under the same condition, since nothing refers to it.
#[cfg(unix)]
fn read_or_create_marker(root: &File, may_create: bool) -> std::io::Result<String> {
    use rustix::fs::{Mode, OFlags, openat};
    let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut file = match openat(root, "snapshot-id", flags, Mode::empty()) {
        Ok(fd) => {
            let mut file = File::from(fd);
            validate_private_regular(&file)?;
            let mut id = String::new();
            (&mut file).take(27).read_to_string(&mut id)?;
            if id.len() == 26 && id.bytes().all(valid_ulid_byte) {
                return Ok(id);
            }
            if !may_create || id.trim_end_matches('\0').len() >= 26 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "invalid snapshot marker",
                ));
            }
            file.set_len(0)?;
            file.rewind()?;
            file
        }
        Err(rustix::io::Errno::NOENT) if may_create => File::from(
            openat(
                root,
                "snapshot-id",
                flags | OFlags::CREATE | OFlags::EXCL,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(std::io::Error::from)?,
        ),
        Err(error) => return Err(std::io::Error::from(error)),
    };
    let id = ulid::Ulid::new().to_string();
    file.write_all(id.as_bytes())?;
    file.sync_all()?;
    root.sync_all()?;
    Ok(id)
}
#[cfg(not(unix))]
fn read_or_create_marker(_: &File, _: bool) -> std::io::Result<String> {
    Err(std::io::Error::other("unsupported File Stash platform"))
}
fn valid_ulid_byte(byte: u8) -> bool {
    byte.is_ascii_digit()
        || matches!(byte, b'A'..=b'H' | b'J'..=b'K' | b'M'..=b'N' | b'P'..=b'T' | b'V'..=b'Z')
}
#[cfg(unix)]
fn prepare_database_files(root: &File) -> std::io::Result<()> {
    use rustix::fs::{Mode, OFlags, openat};
    match openat(
        root,
        "metadata.sqlite3",
        OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    ) {
        Ok(fd) => validate_private_regular(&File::from(fd)),
        Err(rustix::io::Errno::EXIST) => {
            let fd = openat(
                root,
                "metadata.sqlite3",
                OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(std::io::Error::from)?;
            validate_private_regular(&File::from(fd))
        }
        Err(error) => Err(std::io::Error::from(error)),
    }?;
    for name in ["metadata.sqlite3-wal", "metadata.sqlite3-shm"] {
        match openat(
            root,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => validate_private_regular(&File::from(fd))?,
            Err(rustix::io::Errno::NOENT) => {}
            Err(error) => return Err(std::io::Error::from(error)),
        }
    }
    Ok(())
}
#[cfg(not(unix))]
fn prepare_database_files(_: &File) -> std::io::Result<()> {
    Err(std::io::Error::other("unsupported File Stash platform"))
}
#[cfg(unix)]
fn validate_private_regular(file: &File) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.permissions().mode() & 0o777 != 0o600
    {
        return Err(std::io::Error::other("unsafe File Stash file"));
    }
    Ok(())
}

#[cfg(unix)]
fn verify_database_identity(root: &File, opened_path: &Path) -> Result<(), FileStashBlockedReason> {
    use rustix::fs::{Mode, OFlags, openat};
    use std::os::unix::fs::MetadataExt as _;
    let fd = openat(
        root,
        "metadata.sqlite3",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| FileStashBlockedReason::UnsafeRoot)?;
    let anchored = File::from(fd);
    let expected = anchored
        .metadata()
        .map_err(|_| FileStashBlockedReason::Unavailable)?;
    let observed =
        std::fs::metadata(opened_path).map_err(|_| FileStashBlockedReason::Unavailable)?;
    if expected.dev() != observed.dev() || expected.ino() != observed.ino() {
        return Err(FileStashBlockedReason::UnsafeRoot);
    }
    Ok(())
}
#[cfg(not(unix))]
fn verify_database_identity(_: &File, _: &Path) -> Result<(), FileStashBlockedReason> {
    Err(FileStashBlockedReason::UnsafeRoot)
}

#[cfg(target_os = "linux")]
fn anchored_child_path(
    root: &File,
    _: &Path,
    child: &str,
) -> Result<PathBuf, FileStashBlockedReason> {
    use std::os::fd::AsRawFd as _;
    if child.is_empty() || child.contains('/') {
        return Err(FileStashBlockedReason::UnsafeRoot);
    }
    // SQLite accepts only pathnames. On Linux, address the child through the
    // already-verified directory descriptor so renaming or replacing the
    // configured pathname cannot redirect database or WAL/SHM writes.
    Ok(PathBuf::from(format!(
        "/proc/self/fd/{}/{}",
        root.as_raw_fd(),
        child
    )))
}
#[cfg(not(target_os = "linux"))]
fn anchored_child_path(_: &File, _: &Path, _: &str) -> Result<PathBuf, FileStashBlockedReason> {
    Err(FileStashBlockedReason::UnsafeRoot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn janitor_failure_delay_never_drops_below_the_normal_interval() {
        let interval = std::time::Duration::from_mins(1);
        assert_eq!(
            next_janitor_delay(interval, interval, std::time::Duration::from_secs(1)),
            interval
        );
        assert_eq!(
            next_janitor_delay(interval, interval, std::time::Duration::from_mins(5)),
            std::time::Duration::from_mins(2)
        );
    }
    #[cfg(target_os = "linux")]
    fn root(temp: &tempfile::TempDir, name: &str) -> PathBuf {
        std::fs::canonicalize(temp.path()).unwrap().join(name)
    }
    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn initializes_restarts_checkpoints_and_detects_mismatch() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        let runtime = FileStashRuntime::initialize(root.clone()).await;
        assert_eq!(runtime.wait_for_recovery().await, FileStashStatus::Ready);
        runtime.shutdown().await;
        assert_eq!(runtime.status().await, FileStashStatus::Shutdown);
        assert_eq!(
            FileStashRuntime::initialize(root.clone())
                .await
                .wait_for_recovery()
                .await,
            FileStashStatus::Ready
        );
        std::fs::write(root.join("snapshot-id"), "01J00000000000000000000000").unwrap();
        assert_eq!(
            FileStashRuntime::initialize(root).await.status().await,
            FileStashStatus::Blocked(FileStashBlockedReason::BackupMismatch)
        );
    }
    /// Store one file and stop, leaving a populated root behind.
    #[cfg(target_os = "linux")]
    async fn populated(root: &Path) -> String {
        let runtime = FileStashRuntime::initialize(root.to_path_buf()).await;
        let id = store_file(&runtime, "a.txt").await;
        runtime.shutdown().await;
        id
    }

    #[cfg(target_os = "linux")]
    async fn store_file(runtime: &FileStashRuntime, name: &str) -> String {
        let blobs = runtime.blob_store().await.unwrap();
        let owner = super::super::PrincipalId::for_test("owner");
        let (reservation, admission) = blobs
            .reserve(&owner, name.into(), name.into(), 4)
            .await
            .unwrap();
        blobs
            .write_reserved(
                reservation,
                admission,
                &b"kept"[..],
                tokio_util::sync::CancellationToken::new(),
            )
            .await
            .unwrap()
    }

    #[cfg(target_os = "linux")]
    fn private(path: &Path) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// Settle a start whose hygiene passes run every second, and give the first
    /// pass time to finish.
    #[cfg(target_os = "linux")]
    async fn settled(root: &Path) -> (FileStashRuntime, FileStashStatus) {
        let runtime = FileStashRuntime::initialize_with_interval(
            root.to_path_buf(),
            std::time::Duration::from_secs(1),
        )
        .await;
        let status = runtime.wait_for_recovery().await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        (runtime, status)
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn stored_blobs_survive_missing_or_empty_metadata() {
        for case in [
            "missing",
            "zero-length",
            "blank",
            "uninitialized",
            "missing-and-unmarked",
        ] {
            let temp = tempfile::TempDir::new().unwrap();
            let root = root(&temp, "stash");
            let id = populated(&root).await;
            let metadata = root.join("metadata.sqlite3");
            let marker = std::fs::read(root.join("snapshot-id")).unwrap();
            let backup = std::fs::read(&metadata).unwrap();
            std::fs::remove_file(&metadata).unwrap();
            match case {
                "missing" => {}
                "missing-and-unmarked" => {
                    std::fs::remove_file(root.join("snapshot-id")).unwrap();
                }
                "zero-length" => {
                    std::fs::write(&metadata, b"").unwrap();
                    private(&metadata);
                }
                "blank" => {
                    std::fs::write(&metadata, vec![0; backup.len()]).unwrap();
                    private(&metadata);
                }
                _ => {
                    // A database whose first migration never reached the main
                    // file: valid SQLite, no schema.
                    let connection = rusqlite::Connection::open(&metadata).unwrap();
                    connection
                        .execute_batch("CREATE TABLE t(x); DROP TABLE t;")
                        .unwrap();
                    drop(connection);
                    private(&metadata);
                    assert!(std::fs::metadata(&metadata).unwrap().len() > 0);
                }
            }
            let wal = root.join("metadata.sqlite3-wal");
            std::fs::write(&wal, b"leftover").unwrap();
            private(&wal);

            let (runtime, status) = settled(&root).await;
            assert_eq!(
                std::fs::read(root.join("blobs").join(&id)).ok().as_deref(),
                Some(&b"kept"[..]),
                "{case}: the stored blob must survive"
            );
            assert!(
                matches!(
                    status,
                    FileStashStatus::Blocked(
                        FileStashBlockedReason::MetadataMissing | FileStashBlockedReason::Corrupt
                    )
                ),
                "{case}: {status:?}"
            );
            assert_eq!(
                metadata.exists(),
                !case.starts_with("missing"),
                "{case}: a refused start must not create metadata"
            );
            if case.starts_with("missing") || case == "zero-length" {
                assert_eq!(
                    status,
                    FileStashStatus::Blocked(FileStashBlockedReason::MetadataMissing)
                );
                assert_eq!(
                    std::fs::read(&wal).ok().as_deref(),
                    Some(&b"leftover"[..]),
                    "{case}: a refused start must not touch the WAL"
                );
            }
            assert_eq!(
                root.join("snapshot-id").exists(),
                case != "missing-and-unmarked",
                "{case}: a refused start must not create a marker"
            );
            runtime.shutdown().await;

            // Restoring the matching metadata brings the file back.
            let _missing = std::fs::remove_file(&wal);
            std::fs::write(&metadata, &backup).unwrap();
            private(&metadata);
            std::fs::write(root.join("snapshot-id"), &marker).unwrap();
            private(&root.join("snapshot-id"));
            let restored = FileStashRuntime::initialize(root.clone()).await;
            assert_eq!(
                restored.wait_for_recovery().await,
                FileStashStatus::Ready,
                "{case}"
            );
            restored
                .store()
                .await
                .unwrap()
                .authorized_file("owner".into(), id)
                .await
                .unwrap();
            restored.shutdown().await;
        }
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn an_unclean_stop_keeps_stored_files_with_or_without_the_wal() {
        let temp = tempfile::TempDir::new().unwrap();
        let live = root(&temp, "stash");
        let runtime = FileStashRuntime::initialize(live.clone()).await;
        let id = store_file(&runtime, "a.txt").await;
        for with_wal in [true, false] {
            // What a killed process leaves: nothing was checkpointed yet.
            let stopped = root(&temp, if with_wal { "with-wal" } else { "without-wal" });
            let copied = std::process::Command::new("cp")
                .arg("-a")
                .args([&live, &stopped])
                .status()
                .unwrap();
            assert!(copied.success());
            assert!(stopped.join("metadata.sqlite3-wal").exists());
            if !with_wal {
                std::fs::remove_file(stopped.join("metadata.sqlite3-wal")).unwrap();
                std::fs::remove_file(stopped.join("metadata.sqlite3-shm")).unwrap();
            }
            let (restarted, status) = settled(&stopped).await;
            if with_wal {
                assert_eq!(status, FileStashStatus::Ready);
            } else {
                assert_eq!(
                    status,
                    FileStashStatus::Blocked(FileStashBlockedReason::Corrupt)
                );
            }
            assert!(stopped.join("blobs").join(&id).exists(), "{with_wal}");
            restarted.shutdown().await;
        }
        runtime.shutdown().await;
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn metadata_that_lists_a_missing_blob_never_costs_an_unlisted_one() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        let old = populated(&root).await;
        let metadata = root.join("metadata.sqlite3");
        let backup = std::fs::read(&metadata).unwrap();
        // After the backup one file is deleted and another one is stored.
        let runtime = FileStashRuntime::initialize(root.clone()).await;
        let deleted = runtime
            .store()
            .await
            .unwrap()
            .delete_file("owner".into(), old)
            .await
            .unwrap();
        runtime
            .blob_store()
            .await
            .unwrap()
            .remove_blob(&deleted)
            .unwrap();
        let new = store_file(&runtime, "b.txt").await;
        runtime.shutdown().await;
        std::fs::write(&metadata, &backup).unwrap();
        private(&metadata);

        let (restarted, status) = settled(&root).await;
        assert_eq!(status, FileStashStatus::Ready);
        tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
        assert!(root.join("blobs").join(&new).exists());
        restarted.shutdown().await;
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn an_interrupted_first_start_still_initializes_an_empty_stash() {
        // Every state a stop can leave between creating the files and finishing
        // the first migration.
        let blank = "\0".repeat(26);
        for (marker, migrating) in [
            (None, false),
            (Some(""), false),
            (Some("01J0000"), false),
            (Some(blank.as_str()), false),
            (None, true),
        ] {
            let temp = tempfile::TempDir::new().unwrap();
            let root = root(&temp, "stash");
            let verified = prepare_root(&root).unwrap();
            prepare_database_files(&verified.handle).unwrap();
            let metadata = root.join("metadata.sqlite3");
            assert_eq!(std::fs::metadata(&metadata).unwrap().len(), 0);
            if migrating {
                read_or_create_marker(&verified.handle, true).unwrap();
                rusqlite::Connection::open(&metadata)
                    .unwrap()
                    .pragma_update(None, "journal_mode", "WAL")
                    .unwrap();
                assert!(std::fs::metadata(&metadata).unwrap().len() > 0);
            } else if let Some(torn) = marker {
                std::fs::write(root.join("snapshot-id"), torn).unwrap();
                private(&root.join("snapshot-id"));
            }
            let (runtime, status) = settled(&root).await;
            assert_eq!(status, FileStashStatus::Ready, "{marker:?} {migrating}");
            runtime.shutdown().await;
            let (runtime, status) = settled(&root).await;
            assert_eq!(status, FileStashStatus::Ready, "{marker:?} {migrating}");
            runtime.shutdown().await;
        }
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn an_empty_stash_without_metadata_starts_again_under_the_same_marker() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        settled(&root).await.0.shutdown().await;
        let marker = std::fs::read(root.join("snapshot-id")).unwrap();
        std::fs::remove_file(root.join("metadata.sqlite3")).unwrap();
        std::fs::write(root.join("metadata.sqlite3-wal"), b"leftover").unwrap();
        private(&root.join("metadata.sqlite3-wal"));
        let (runtime, status) = settled(&root).await;
        assert_eq!(status, FileStashStatus::Ready);
        runtime.shutdown().await;
        assert_eq!(std::fs::read(root.join("snapshot-id")).unwrap(), marker);
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn an_unrecognized_blob_entry_prevents_starting_empty() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        drop(prepare_root(&root).unwrap());
        std::fs::write(root.join("blobs/moved-aside"), b"kept").unwrap();
        let (_runtime, status) = settled(&root).await;
        assert_eq!(
            status,
            FileStashStatus::Blocked(FileStashBlockedReason::MetadataMissing)
        );
        assert!(root.join("blobs/moved-aside").exists());
        assert!(!root.join("metadata.sqlite3").exists());
        assert!(!root.join("snapshot-id").exists());
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn metadata_without_its_marker_is_a_mismatch_and_gets_no_new_marker() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        let id = populated(&root).await;
        let marker = root.join("snapshot-id");
        let original = std::fs::read(&marker).unwrap();
        std::fs::remove_file(&marker).unwrap();
        let (_blocked, status) = settled(&root).await;
        assert_eq!(
            status,
            FileStashStatus::Blocked(FileStashBlockedReason::BackupMismatch)
        );
        assert!(!marker.exists());
        // A damaged marker beside metadata is never replaced either.
        std::fs::write(&marker, b"").unwrap();
        private(&marker);
        let (_blocked, status) = settled(&root).await;
        assert_eq!(
            status,
            FileStashStatus::Blocked(FileStashBlockedReason::UnsafeRoot)
        );
        assert_eq!(std::fs::read(&marker).unwrap(), b"");
        std::fs::write(&marker, original).unwrap();
        let (runtime, status) = settled(&root).await;
        assert_eq!(status, FileStashStatus::Ready);
        assert!(root.join("blobs").join(&id).exists());
        runtime.shutdown().await;
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn a_populated_stash_from_an_older_schema_keeps_its_blobs() {
        const TO_V2: &str = "
ALTER TABLE files DROP COLUMN folder; ALTER TABLE files DROP COLUMN content_type;
ALTER TABLE pending_uploads DROP COLUMN folder; ALTER TABLE pending_uploads DROP COLUMN content_type;
UPDATE stash_metadata SET schema_version=2,schema_fingerprint='labby-file-stash-v2-20260906-quota-counters';
PRAGMA user_version=2;";
        const TO_V1: &str = "
DROP TRIGGER stash_pending_usage_insert; DROP TRIGGER stash_pending_usage_delete;
DROP TRIGGER stash_file_usage_insert; DROP TRIGGER stash_file_usage_delete;
DROP TABLE stash_usage; DROP TABLE stash_instance_usage; DROP TABLE stash_recovery;
UPDATE stash_metadata SET schema_version=1,schema_fingerprint='labby-file-stash-v1-20260905-service-3';
PRAGMA user_version=1;";
        for downgrade in [TO_V2.to_owned(), format!("{TO_V2}{TO_V1}")] {
            let temp = tempfile::TempDir::new().unwrap();
            let root = root(&temp, "stash");
            let id = populated(&root).await;
            rusqlite::Connection::open(root.join("metadata.sqlite3"))
                .unwrap()
                .execute_batch(&downgrade)
                .unwrap();
            let (runtime, status) = settled(&root).await;
            assert_eq!(status, FileStashStatus::Ready);
            assert_eq!(
                std::fs::read(root.join("blobs").join(&id)).unwrap(),
                b"kept"
            );
            runtime
                .store()
                .await
                .unwrap()
                .authorized_file("owner".into(), id)
                .await
                .unwrap();
            runtime.shutdown().await;
        }
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn metadata_emptied_while_running_never_costs_a_blob() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        let id = populated(&root).await;
        let runtime = FileStashRuntime::initialize(root.clone()).await;
        let blobs = runtime.blob_store().await.unwrap();
        runtime.stop_janitor_for_test().await;
        std::fs::OpenOptions::new()
            .write(true)
            .open(root.join("metadata.sqlite3"))
            .unwrap()
            .set_len(0)
            .unwrap();
        let _outcome = blobs
            .scrub_integrity(tokio_util::sync::CancellationToken::new())
            .await;
        assert!(root.join("blobs").join(&id).exists());
        runtime.shutdown().await;
        let (_restarted, status) = settled(&root).await;
        assert!(matches!(status, FileStashStatus::Blocked(_)), "{status:?}");
        assert!(root.join("blobs").join(&id).exists());
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn hygiene_still_runs_when_expired_upload_cleanup_fails() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        let runtime = FileStashRuntime::initialize_with_interval(
            root.clone(),
            std::time::Duration::from_secs(1),
        )
        .await;
        let store = runtime.store().await.unwrap();
        let stuck = store
            .reserve_upload("owner".into(), "a".into(), "a".into(), 1, 0, 16, 32, 10)
            .await
            .unwrap();
        super::super::store::inject_cancel_failure(stuck.upload_id, u32::MAX);
        // Let the pass that follows readiness finish, so that only a janitor
        // tick can reclaim the orphan.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let orphan = root.join("blobs/01J00000000000000000000000");
        std::fs::write(&orphan, b"orphan").unwrap();
        std::fs::set_permissions(&orphan, std::fs::Permissions::from_mode(0o600)).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while orphan.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a failing cleanup pass must not stop hygiene");
        runtime.shutdown().await;
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn background_recovery_is_observable_and_fails_closed_until_complete() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        let initial = FileStashRuntime::initialize(root.clone()).await;
        assert_eq!(initial.wait_for_recovery().await, FileStashStatus::Ready);
        initial.shutdown().await;
        std::fs::write(root.join("tmp/recovery.pause"), b"pause").unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            root.join("tmp/recovery.pause"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();

        let restarted = Arc::new(FileStashRuntime::initialize(root).await);
        assert_eq!(restarted.status().await, FileStashStatus::Recovering);
        use axum::{extract::State as AxumState, http::StatusCode, response::IntoResponse as _};
        let app_state =
            crate::api::state::AppState::new().with_file_stash_runtime(Arc::clone(&restarted));
        assert_eq!(
            crate::api::health::ready(AxumState(app_state.clone()))
                .await
                .into_response()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(matches!(
            &*restarted.state.lock().await,
            State::Recovering(_)
        ));
        // The production resolution never waits: while recovery is in
        // progress every caller is refused with Unavailable.
        assert!(matches!(
            restarted.store_without_waiting().await,
            Err(FileStashBlockedReason::Unavailable)
        ));

        super::super::blob::TEST_RECOVERY_RESUME.notify_one();
        assert_eq!(restarted.wait_for_recovery().await, FileStashStatus::Ready);
        assert!(restarted.store().await.is_ok());
        assert_eq!(
            crate::api::health::ready(AxumState(app_state.clone()))
                .await
                .into_response()
                .status(),
            StatusCode::OK
        );
        restarted.shutdown().await;
        assert_eq!(
            crate::api::health::ready(AxumState(app_state))
                .await
                .into_response()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn ready_precedes_bounded_orphan_hygiene_and_shutdown_cancels_future_passes() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        let initial = FileStashRuntime::initialize(root.clone()).await;
        assert_eq!(initial.wait_for_recovery().await, FileStashStatus::Ready);
        initial.shutdown().await;

        let first_orphan = root.join("blobs/01J00000000000000000000000");
        std::fs::write(&first_orphan, b"orphan").unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&first_orphan, std::fs::Permissions::from_mode(0o600)).unwrap();
        let restarted = FileStashRuntime::initialize_with_interval(
            root.clone(),
            std::time::Duration::from_secs(1),
        )
        .await;

        // Readiness is published by the recovery pass itself. Exhaustive
        // hygiene runs behind it, so the transition must not wait for a
        // janitor tick. Timing the transition proves that without racing the
        // scrub, which may legitimately finish before the next statement.
        let ready_at = std::time::Instant::now();
        assert_eq!(restarted.wait_for_recovery().await, FileStashStatus::Ready);
        assert!(
            ready_at.elapsed() < std::time::Duration::from_millis(500),
            "exhaustive orphan hygiene must not delay the Ready transition"
        );
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while first_orphan.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("bounded janitor cadence did not remove orphan");

        // `shutdown` cancels the token and joins the janitor before it
        // returns, so an orphan created afterwards can only survive if no
        // further hygiene pass runs.
        restarted.shutdown().await;
        assert_eq!(restarted.status().await, FileStashStatus::Shutdown);
        let cancelled_orphan = root.join("blobs/01J00000000000000000000001");
        std::fs::write(&cancelled_orphan, b"keep after shutdown").unwrap();
        std::fs::set_permissions(&cancelled_orphan, std::fs::Permissions::from_mode(0o600))
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2_100)).await;
        assert!(
            cancelled_orphan.exists(),
            "shutdown must cancel later hygiene passes"
        );
    }
    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn schema_enforces_cross_table_names_and_grantee_separation() {
        let temp = tempfile::TempDir::new().unwrap();
        let runtime = FileStashRuntime::initialize(root(&temp, "stash")).await;
        let store = runtime.store().await.unwrap();
        store.with_connection(|connection| {
            connection.execute("INSERT INTO files(file_id,owner_principal_id,display_name,collision_key,size_bytes,blob_key,ready,created_at,updated_at) VALUES('a','owner','Name','name',0,'a',1,1,1)",[]).map_err(FileStashStoreError::sqlite)?;
            assert!(connection.execute("INSERT INTO pending_uploads(upload_id,owner_principal_id,display_name,collision_key,reserved_bytes,state,expires_at,created_at,updated_at) VALUES('u','owner','NAME','name',0,'pending',9,1,1)",[]).is_err());
            assert!(connection.execute("INSERT INTO grants VALUES('g','a','owner','active',1,NULL)",[]).is_err());
            connection.execute("INSERT INTO grants VALUES('g','a','other','active',1,NULL)",[]).map_err(FileStashStoreError::sqlite)?;
            assert!(connection.execute("UPDATE grants SET grantee_principal_id='owner' WHERE grant_id='g'",[]).is_err());
            let plan: String = connection.query_row(
                "EXPLAIN QUERY PLAN SELECT file_id FROM files WHERE owner_principal_id='owner' AND ready=1 ORDER BY created_at DESC,file_id DESC LIMIT 50",
                [],
                |row| row.get(3),
            ).map_err(FileStashStoreError::sqlite)?;
            assert!(plan.contains("stash_files_owner_list"), "unexpected plan: {plan}");
            Ok(())
        }).await.unwrap();
    }
    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn rejects_intermediate_symlink_and_insecure_existing_mode() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let temp = tempfile::TempDir::new().unwrap();
        let canonical = std::fs::canonicalize(temp.path()).unwrap();
        let target = canonical.join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = canonical.join("link");
        symlink(&target, &link).unwrap();
        assert_eq!(
            FileStashRuntime::initialize(link.join("stash"))
                .await
                .status()
                .await,
            FileStashStatus::Blocked(FileStashBlockedReason::UnsafeRoot)
        );
        let insecure = canonical.join("insecure");
        std::fs::create_dir(&insecure).unwrap();
        std::fs::set_permissions(&insecure, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            FileStashRuntime::initialize(insecure).await.status().await,
            FileStashStatus::Blocked(FileStashBlockedReason::Permission)
        );
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn database_symlink_substitution_is_rejected_before_target_mutation() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::TempDir::new().unwrap();
        let stash_root = root(&temp, "stash");
        let runtime = FileStashRuntime::initialize(stash_root.clone()).await;
        assert_eq!(runtime.wait_for_recovery().await, FileStashStatus::Ready);
        runtime.shutdown().await;
        std::fs::remove_file(stash_root.join("metadata.sqlite3")).unwrap();
        let target = temp.path().join("victim");
        std::fs::write(&target, b"must-not-change").unwrap();
        symlink(&target, stash_root.join("metadata.sqlite3")).unwrap();
        assert_eq!(
            FileStashRuntime::initialize(stash_root)
                .await
                .status()
                .await,
            FileStashStatus::Blocked(FileStashBlockedReason::UnsafeRoot)
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"must-not-change");
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn database_open_stays_bound_to_verified_root_after_path_replacement() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::TempDir::new().unwrap();
        let stash_root = root(&temp, "stash");
        let verified = prepare_root(&stash_root).unwrap();
        prepare_database_files(&verified.handle).unwrap();
        let marker = read_or_create_marker(&verified.handle, true).unwrap();

        let displaced = temp.path().join("verified-root");
        std::fs::rename(&stash_root, &displaced).unwrap();
        std::fs::create_dir(&stash_root).unwrap();
        std::fs::set_permissions(&stash_root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let victim = stash_root.join("metadata.sqlite3");
        std::fs::write(&victim, b"must-not-change").unwrap();
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o600)).unwrap();

        let database =
            anchored_child_path(&verified.handle, &verified.path, "metadata.sqlite3").unwrap();
        let store = FileStashStore::open(database, marker).await.unwrap();
        store.checkpoint().await.unwrap();
        store.close();

        assert_eq!(std::fs::read(&victim).unwrap(), b"must-not-change");
        assert!(!stash_root.join("metadata.sqlite3-wal").exists());
        assert!(!stash_root.join("metadata.sqlite3-shm").exists());
        assert!(displaced.join("metadata.sqlite3").metadata().unwrap().len() > 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[cfg(target_os = "linux")]
    async fn database_queue_saturates_and_shutdown_closes_existing_handles() {
        let temp = tempfile::TempDir::new().unwrap();
        let runtime = FileStashRuntime::initialize(root(&temp, "stash")).await;
        let store = runtime.store().await.unwrap();
        let held = store.clone();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let entered = Arc::clone(&barrier);
        let task = tokio::spawn(async move {
            held.with_connection(move |_| {
                entered.wait();
                std::thread::sleep(std::time::Duration::from_millis(250));
                Ok(())
            })
            .await
        });
        barrier.wait();
        assert!(matches!(
            store.with_connection(|_| Ok(())).await,
            Err(FileStashStoreError::Busy)
        ));
        task.await.unwrap().unwrap();
        runtime.shutdown().await;
        assert!(matches!(
            store.with_connection(|_| Ok(())).await,
            Err(FileStashStoreError::Unavailable)
        ));
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn rejects_corrupt_schema_fingerprint() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        let runtime = FileStashRuntime::initialize(root.clone()).await;
        runtime.shutdown().await;
        let connection = rusqlite::Connection::open(root.join("metadata.sqlite3")).unwrap();
        connection
            .execute(
                "UPDATE stash_metadata SET schema_fingerprint='tampered' WHERE singleton=1",
                [],
            )
            .unwrap();
        drop(connection);
        assert_eq!(
            FileStashRuntime::initialize(root).await.status().await,
            FileStashStatus::Blocked(FileStashBlockedReason::Corrupt)
        );
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn rejects_future_schema_without_partial_migration() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        let runtime = FileStashRuntime::initialize(root.clone()).await;
        runtime.shutdown().await;
        let connection = rusqlite::Connection::open(root.join("metadata.sqlite3")).unwrap();
        let future = super::super::schema::SCHEMA_VERSION + 1;
        connection
            .pragma_update(None, "user_version", future)
            .unwrap();
        drop(connection);
        assert_eq!(
            FileStashRuntime::initialize(root.clone())
                .await
                .status()
                .await,
            FileStashStatus::Blocked(FileStashBlockedReason::NewerSchema)
        );
        let connection = rusqlite::Connection::open(root.join("metadata.sqlite3")).unwrap();
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            future
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn unsupported_targets_fail_closed_without_descriptor_rooted_sqlite() {
        let temp = tempfile::TempDir::new().unwrap();
        let runtime = FileStashRuntime::initialize(temp.path().join("stash")).await;
        assert_eq!(
            runtime.status().await,
            FileStashStatus::Blocked(FileStashBlockedReason::UnsafeRoot)
        );
        assert!(!temp.path().join("stash").exists());
    }
}

use super::{
    blob::BlobStore,
    store::{FileStashStore, FileStashStoreError},
};
use crate::config::FileStashPreferences;
use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};
#[cfg(unix)]
use std::io::{Read, Seek, Write};
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{Mutex, Notify, Semaphore};

mod work_owner;
use work_owner::StashWorkOwner;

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
    drain: Option<Arc<dyn RuntimeDrainSource>>,
    work_owner: Arc<StashWorkOwner>,
    janitor_admission: Arc<Semaphore>,
    janitor_start: Arc<Notify>,
    janitor_cancel: tokio_util::sync::CancellationToken,
    janitor_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    page_limit: usize,
    max_query_bytes: usize,
    max_file_bytes: u64,
    principal_quota_bytes: u64,
    /// Labby's public address without a trailing slash, for one-time links.
    public_url: Option<String>,
    /// Who waits for a file to land. In memory only: a restart forgets them.
    #[cfg(feature = "gateway")]
    watches: super::watches::StashWatches,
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
            drain: None,
            work_owner: Arc::new(StashWorkOwner::default()),
            janitor_admission: Arc::new(Semaphore::new(1)),
            janitor_start: Arc::new(Notify::new()),
            janitor_cancel: tokio_util::sync::CancellationToken::new(),
            janitor_task: Mutex::new(None),
            page_limit: usize::from(FileStashPreferences::default().page_size),
            max_query_bytes: FileStashPreferences::default().max_query_bytes,
            max_file_bytes: FileStashPreferences::default().max_file_bytes,
            principal_quota_bytes: FileStashPreferences::default().principal_quota_bytes,
            public_url: None,
            #[cfg(feature = "gateway")]
            watches: super::watches::StashWatches::default(),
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
        let runtime = Self::initialize_with_preferences_deferred(root, preferences).await;
        runtime.start_janitor();
        runtime
    }

    /// Start local durable recovery immediately but hold all nonessential
    /// hygiene until the startup owner explicitly permits it. Ready still
    /// requires successful recovery; starting the janitor is not a proof.
    pub(crate) async fn initialize_with_preferences_deferred(
        root: PathBuf,
        preferences: FileStashPreferences,
    ) -> Self {
        Self::initialize_with_preferences_deferred_and_drain(root, preferences, None).await
    }

    pub(crate) async fn initialize_with_preferences_deferred_and_drain(
        root: PathBuf,
        preferences: FileStashPreferences,
        drain: Option<Arc<dyn RuntimeDrainSource>>,
    ) -> Self {
        let page_limit = usize::from(preferences.page_size);
        let max_query_bytes = preferences.max_query_bytes;
        let max_file_bytes = preferences.max_file_bytes;
        let principal_quota_bytes = preferences.principal_quota_bytes;
        #[cfg(not(target_os = "linux"))]
        {
            drop(preferences);
            drop(drain);
            tracing::warn!("File Stash is unavailable: this target is not Linux-qualified");
            Self {
                root: Arc::new(root),
                _root_handle: None,
                state: Arc::new(Mutex::new(State::Blocked(
                    FileStashBlockedReason::UnsafeRoot,
                ))),
                blobs: None,
                drain: None,
                work_owner: Arc::new(StashWorkOwner::default()),
                janitor_admission: Arc::new(Semaphore::new(1)),
                janitor_start: Arc::new(Notify::new()),
                janitor_cancel: tokio_util::sync::CancellationToken::new(),
                janitor_task: Mutex::new(None),
                page_limit,
                max_query_bytes,
                max_file_bytes,
                principal_quota_bytes,
                public_url: None,
                #[cfg(feature = "gateway")]
                watches: super::watches::StashWatches::default(),
            }
        }
        #[cfg(target_os = "linux")]
        {
            let initialized = initialize_owned(&root, &preferences).await;
            let work_owner = Arc::new(StashWorkOwner::default());
            let admission = Arc::new(Semaphore::new(1));
            let start = Arc::new(Notify::new());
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
                        Arc::clone(&start),
                        cancel.clone(),
                        (
                            std::time::Duration::from_secs(preferences.janitor_interval_seconds),
                            std::time::Duration::from_secs(preferences.janitor_backoff_max_seconds),
                        ),
                        (drain.clone(), Arc::clone(&work_owner)),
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
                drain,
                work_owner,
                janitor_admission: admission,
                janitor_start: start,
                janitor_cancel: cancel,
                janitor_task: Mutex::new(janitor_task),
                page_limit,
                max_query_bytes,
                max_file_bytes,
                principal_quota_bytes,
                public_url: None,
                #[cfg(feature = "gateway")]
                watches: super::watches::StashWatches::default(),
            }
        }
    }
    /// Release the existing owned worker's one-shot startup latch. A release
    /// before recovery completes is retained; a repeat cannot spawn a second
    /// worker. Shutdown wins over a parked release.
    pub(crate) fn start_janitor(&self) {
        if !self.janitor_cancel.is_cancelled() {
            self.janitor_start.notify_one();
        }
    }

    /// Enter before starting an owned File Stash operation. Existing admitted
    /// work carries the same lease through settlement instead of re-entering
    /// while a reversible drain is in progress.
    pub(crate) fn admit_work(
        &self,
    ) -> Result<Option<Arc<dyn RuntimeDrainLease>>, FileStashStoreError> {
        let source_lease = match &self.drain {
            Some(source) => Some(source.enter().ok_or(FileStashStoreError::Busy)?),
            None => None,
        };
        self.work_owner
            .enter(source_lease)
            .map(Some)
            .ok_or(FileStashStoreError::Busy)
    }

    /// Say where this Labby is reached from outside, for one-time links.
    pub(crate) fn with_public_url(mut self, public_url: Option<&str>) -> Self {
        self.public_url = public_url
            .map(|url| url.trim_end_matches('/').to_owned())
            .filter(|url| !url.is_empty());
        self
    }
    pub(crate) fn public_url(&self) -> Option<&str> {
        self.public_url.as_deref()
    }
    #[cfg(feature = "gateway")]
    pub(crate) const fn watches(&self) -> &super::watches::StashWatches {
        &self.watches
    }
    pub(crate) fn max_file_bytes(&self) -> u64 {
        self.max_file_bytes
    }
    pub(crate) fn principal_quota_bytes(&self) -> u64 {
        self.principal_quota_bytes
    }
    pub(crate) fn page_limit(&self) -> usize {
        self.page_limit
    }
    pub(crate) fn max_query_bytes(&self) -> usize {
        self.max_query_bytes
    }
    /// Whether this Labby has a Stash at all, also one that is blocked by what is
    /// on its disk.
    pub(crate) fn is_served(&self) -> bool {
        cfg!(target_os = "linux") && !self.root.as_os_str().is_empty()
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
    /// Local shutdown receipt only. The installation owner must separately
    /// verify generation provenance and all other source owners.
    pub(crate) async fn shutdown(&self) -> bool {
        self.work_owner.close();
        let (store, ready) = match &*self.state.lock().await {
            State::Ready(store) => (Some(store.clone()), true),
            State::Recovering(store) => (Some(store.clone()), false),
            State::Blocked(_) | State::Shutdown => (None, false),
        };
        self.janitor_admission.close();
        self.janitor_cancel.cancel();
        let joined = if let Some(mut task) = self.janitor_task.lock().await.take() {
            match tokio::time::timeout(SHUTDOWN_STEP_TIMEOUT, &mut task).await {
                Ok(Ok(())) => true,
                Ok(Err(error)) => {
                    tracing::warn!(?error, "file stash worker exit unconfirmed");
                    false
                }
                Err(_) => {
                    tracing::warn!("file stash janitor did not stop before the shutdown deadline");
                    task.abort();
                    false
                }
            }
        } else {
            false
        };
        let idle = tokio::time::timeout(SHUTDOWN_STEP_TIMEOUT, self.work_owner.wait_idle())
            .await
            .is_ok();
        if !idle {
            tracing::warn!("file stash local work did not settle before shutdown deadline");
        }
        let mut durable = false;
        // Do not treat a checkpoint racing live work as evidence. On
        // ordinary shutdown the existing store close still runs.
        if let Some(store) = store
            && idle
        {
            match tokio::time::timeout(SHUTDOWN_STEP_TIMEOUT, store.checkpoint()).await {
                Ok(Ok(())) => match tokio::time::timeout(
                    SHUTDOWN_STEP_TIMEOUT,
                    store.has_pending_durable_work(),
                )
                .await
                {
                    Ok(Ok(false)) => durable = true,
                    Ok(Ok(true)) => {
                        tracing::warn!("file stash durable recovery or upload work remains pending")
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(?error, "file stash durable settlement unknown")
                    }
                    Err(_) => {
                        tracing::warn!("file stash durable settlement query exceeded its deadline")
                    }
                },
                Ok(Err(error)) => {
                    tracing::warn!(?error, "file stash shutdown checkpoint failed")
                }
                Err(_) => {
                    tracing::warn!("file stash shutdown checkpoint exceeded its deadline")
                }
            }
        }
        if let Some(store) = match &*self.state.lock().await {
            State::Recovering(store) | State::Ready(store) => Some(store.clone()),
            State::Blocked(_) | State::Shutdown => None,
        } {
            store.close();
        }
        *self.state.lock().await = State::Shutdown;
        ready && joined && idle && durable
    }
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
}

impl Drop for FileStashRuntime {
    fn drop(&mut self) {
        // Startup can fail before the explicit async shutdown path owns this
        // runtime. Stop admitting hygiene and wake a parked worker. Drop
        // cannot join a running worker or prove that persistence settled.
        self.work_owner.close();
        self.janitor_admission.close();
        self.janitor_cancel.cancel();
    }
}

fn spawn_recovery_and_janitor(
    blobs: BlobStore,
    state: Arc<Mutex<State>>,
    admission: Arc<Semaphore>,
    start: Arc<Notify>,
    cancel: tokio_util::sync::CancellationToken,
    timing: (std::time::Duration, std::time::Duration),
    ownership: (Option<Arc<dyn RuntimeDrainSource>>, Arc<StashWorkOwner>),
) -> tokio::task::JoinHandle<()> {
    let (interval, max_backoff) = timing;
    let (drain, work_owner) = ownership;
    tokio::spawn(async move {
        // Ordinary startup recovery participates in the local work census.
        // Quarantined startup must still reconcile local durable state before
        // readiness, but a closed source cannot prove that generation settled.
        let recovery = {
            let source_lease = drain.as_ref().and_then(|source| source.enter());
            let Some(recovery_lease) = work_owner.enter(source_lease) else {
                return;
            };
            let recovery_blobs = blobs.clone().with_drain_lease(Some(recovery_lease));
            tokio::select! {
                () = cancel.cancelled() => return,
                result = recovery_blobs.recover() => result,
            }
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
        // Recovery concluded independently of this barrier. The held worker
        // owns no janitor pass and can be joined on shutdown without admitting
        // any cleanup. A cancelled worker never becomes a new worker on release.
        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            () = start.notified() => {}
        }
        // The initial hygiene pass remains pending while admission is
        // closed. Its lease is shared with every admitted blocking worker.
        {
            let lease = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                lease = crate::update_drain::watch_admission::wait_for_admission(drain.as_ref()) => lease,
            };
            let Some(lease) = work_owner.enter(lease) else {
                return;
            };
            let admitted = blobs.clone().with_drain_lease(Some(lease));
            if let Err(error) = admitted.scrub_integrity(cancel.clone()).await {
                tracing::warn!(?error, "file stash background integrity scrub failed");
            }
        }
        index_text(&blobs, &cancel).await;
        let mut delay = interval;
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(delay) => {
                    let Ok(_permit) = Arc::clone(&admission).try_acquire_owned() else { continue };
                    let lease = match &drain {
                        Some(source) => {
                            let Some(lease) = source.enter() else { continue };
                            Some(lease)
                        }
                        None => None,
                    };
                    let Some(lease) = work_owner.enter(lease) else { break };
                    let admitted = blobs.clone().with_drain_lease(Some(lease));
                    match admitted.cleanup_expired().await {
                        Ok(_) => delay = interval,
                        Err(error) => {
                            tracing::warn!(?error, "file stash janitor pass failed");
                            delay = next_janitor_delay(delay, interval, max_backoff);
                        }
                    }
                    if let Err(error) = admitted.scrub_integrity(cancel.clone()).await {
                        tracing::warn!(?error, "file stash background hygiene pass failed");
                    }
                    index_text(&blobs, &cancel).await;
                }
            }
        }
    })
}

/// Fill the text index for files that arrived without it: those stored
/// before the index existed, and any whose indexing at save time failed.
async fn index_text(blobs: &BlobStore, cancel: &tokio_util::sync::CancellationToken) {
    if let Err(error) = blobs.index_missing_text(cancel).await {
        tracing::debug!(?error, "file stash text indexing deferred");
    }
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
        | FileStashStoreError::DiskLow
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
mod tests;

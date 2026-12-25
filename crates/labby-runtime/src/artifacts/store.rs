//! Canonical local Artifact store and persistence primitives.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use atomic_write_file::AtomicWriteFile;

use crate::path_safety::{
    reject_existing_symlink_ancestors, reject_existing_symlinks_in_path, reject_symlink,
    resolve_store_root,
};

use super::ArtifactError;
use super::library::{LibrarySnapshot, MAX_LIBRARY_STATE_BYTES};
use super::local_io::{
    SnapshotFile, ensure_private_dir, prepare_empty_internal_dir, read_json, revision_dir,
    storage_key, sync_directory, write_json_atomic, write_tree,
};
use super::model::{
    ARTIFACT_INTERCHANGE_SCHEMA, ArtifactInterchange, ArtifactLicenseState, ArtifactProvenance,
    ArtifactRecord, ArtifactRevision, JsonMap,
};
use super::validation::{
    self, MAX_RECORD_JSON_BYTES, MAX_REVISION_MANIFEST_BYTES, validate_id, validate_reference_id,
};

/// Maximum immutable revision manifests accepted by one bounded read batch.
pub const MAX_REVISION_READ_BATCH: usize = 100;
/// Maximum local Artifact head records returned by one bounded catalog read.
pub const MAX_ARTIFACT_LIST_RECORDS: usize = 16_384;
static NEXT_WORKSPACE_STAGING_ID: AtomicU64 = AtomicU64::new(1);

/// Inputs for importing a local file or multi-file package.
#[derive(Debug, Clone)]
pub struct ArtifactImportRequest {
    pub kind: String,
    pub namespace: String,
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub metadata: JsonMap,
    pub provenance: ArtifactProvenance,
    pub license: ArtifactLicenseState,
    pub authored_at: Option<String>,
    pub message: Option<String>,
}

impl ArtifactImportRequest {
    /// Start a local import request with conservative provenance/license defaults.
    #[must_use]
    pub fn new(
        kind: impl Into<String>,
        namespace: impl Into<String>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            kind: kind.into(),
            namespace: namespace.into(),
            name: name.into(),
            title: None,
            description: None,
            tags: Vec::new(),
            metadata: JsonMap::new(),
            provenance: ArtifactProvenance::default(),
            license: ArtifactLicenseState::default(),
            authored_at: None,
            message: None,
        }
    }
}

/// Inputs for a local fork. The source revision is always pinned exactly.
#[derive(Debug, Clone)]
pub struct ArtifactForkRequest {
    pub source_artifact_id: String,
    pub namespace: String,
    pub name: String,
    pub title: Option<String>,
    pub following: bool,
    pub forked_at: Option<String>,
}

/// Safe local export policy.
#[derive(Debug, Clone, Copy, Default)]
pub struct ArtifactExportOptions {
    /// Explicitly allow export of text that matches Labby's secret detector.
    pub include_secrets: bool,
    /// Allow overwriting Artifact-owned destination paths in a non-empty directory.
    pub force: bool,
}

/// Explicit-root local Artifact store.
#[derive(Debug, Clone)]
pub struct ArtifactStore {
    pub(crate) root: PathBuf,
    catalog: Arc<Mutex<CatalogCache>>,
}

// File metadata must be checked for every query: a TTL would retain revoked
// publication metadata after edits by another process. Unix change time catches
// in-place writes even if their length and modification time are restored.
const MAX_CATALOG_CACHE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct HeadFingerprint {
    len: u64,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64, i64, i64, u32),
}

impl HeadFingerprint {
    fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Self {
            len: metadata.len(),
            #[cfg(unix)]
            identity: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
                metadata.mtime(),
                metadata.mtime_nsec(),
                metadata.mode(),
            ),
        }
    }
}

#[derive(Debug, Default)]
struct CatalogCache {
    library: Option<(
        HeadFingerprint,
        Arc<LibrarySnapshot>,
        Arc<[HeadFingerprint]>,
    )>,
    heads: BTreeMap<PathBuf, (HeadFingerprint, Arc<ArtifactRecord>)>,
    sorted: Vec<Arc<ArtifactRecord>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "fault stages are exercised by deterministic persistence tests"
)]
pub(crate) enum LibraryPersistFault {
    Write,
    FileSync,
    Commit,
    DirectorySync,
    Enospc,
}

#[cfg(test)]
fn library_faults() -> &'static Mutex<BTreeMap<PathBuf, LibraryPersistFault>> {
    static FAULTS: std::sync::OnceLock<Mutex<BTreeMap<PathBuf, LibraryPersistFault>>> =
        std::sync::OnceLock::new();
    FAULTS.get_or_init(Default::default)
}

#[cfg(test)]
thread_local! {
    static CATALOG_RECORD_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn read_catalog_record(path: &Path) -> Result<ArtifactRecord, ArtifactError> {
    #[cfg(test)]
    CATALOG_RECORD_READS.with(|reads| reads.set(reads.get() + 1));
    read_json(path, MAX_RECORD_JSON_BYTES)
}

impl ArtifactStore {
    /// Open or initialize the canonical local store at an explicit root.
    pub fn new(root: impl AsRef<Path>) -> Result<Self, ArtifactError> {
        let root = root.as_ref();
        if !root.is_absolute() {
            return Err(ArtifactError::UnsafePath("store_root_relative"));
        }
        let root = canonical_store_creation_target(root)?;
        ensure_private_dir(&root)?;
        let root =
            resolve_store_root(&root).map_err(|_| ArtifactError::UnsafePath("store_root"))?;
        ensure_private_dir(&root.join("artifacts"))?;
        ensure_private_dir(&root.join("locks"))?;
        ensure_private_dir(&root.join("library"))?;
        Ok(Self {
            root,
            catalog: Arc::default(),
        })
    }

    /// Canonical store root.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[cfg(test)]
    pub(crate) fn inject_library_persist_fault(&self, fault: LibraryPersistFault) {
        library_faults()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(self.root.clone(), fault);
    }

    /// Read one local Artifact head record.
    pub fn get(&self, artifact_id: &str) -> Result<ArtifactRecord, ArtifactError> {
        validate_id(artifact_id, "artifact_id")?;
        self.read_record_optional(artifact_id)?
            .ok_or(ArtifactError::NotFound("record"))
    }

    /// Read all canonical local Artifact heads within the catalog safety budget.
    ///
    /// Clones share a bounded parsed-head cache. Every call enumerates current heads and
    /// checks their file identity/change metadata before reuse, so external publication
    /// edits and removals remain visible without a TTL or filesystem-watcher dependency.
    /// On platforms without Unix change metadata, records are always read and validated.
    pub fn list_records(&self) -> Result<Vec<ArtifactRecord>, ArtifactError> {
        let started = std::time::Instant::now();
        let mut cache_hits = 0_usize;
        let mut parsed_heads = 0_usize;
        let artifacts = self.root.join("artifacts");
        let mut cache = self
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut heads = BTreeMap::new();
        let mut cache_bytes = 0_u64;
        let mut unchanged = true;
        for (entry_count, entry) in std::fs::read_dir(&artifacts)?.enumerate() {
            if entry_count >= MAX_ARTIFACT_LIST_RECORDS {
                return Err(ArtifactError::LimitExceeded {
                    what: "artifact_count",
                    limit: MAX_ARTIFACT_LIST_RECORDS as u64,
                });
            }
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                return Err(ArtifactError::UnsafePath("stored_symlink"));
            }
            if !file_type.is_dir() {
                return Err(ArtifactError::UnsafePath("stored_entry"));
            }
            let path = entry.path().join("artifact.json");
            // The atomically written head is the publication marker. Pending
            // imports are absent; corrupt committed heads must fail closed.
            let metadata = match std::fs::symlink_metadata(&path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
                Ok(metadata) => metadata,
            };
            if metadata.file_type().is_symlink() {
                return Err(ArtifactError::UnsafePath("stored_symlink"));
            }
            if !metadata.is_file() {
                return Err(ArtifactError::UnsafePath("stored_entry"));
            }
            let fingerprint = HeadFingerprint::from_metadata(&metadata);
            cache_bytes = cache_bytes.saturating_add(fingerprint.len);
            // Portable metadata lacks a trustworthy change counter. Always read
            // there rather than risk caching a same-length/restored-mtime edit.
            let cached = if cfg!(unix) {
                cache
                    .heads
                    .get(&path)
                    .filter(|(stamp, _)| *stamp == fingerprint)
            } else {
                None
            };
            let record = if let Some((_, record)) = cached {
                cache_hits += 1;
                Arc::clone(record)
            } else {
                unchanged = false;
                parsed_heads += 1;
                let record = read_catalog_record(&path)?;
                record.validate()?;
                let expected_key = storage_key(&record.descriptor.id);
                if entry.file_name() != std::ffi::OsStr::new(&expected_key) {
                    return Err(ArtifactError::Conflict("record_identity_mismatch"));
                }
                Arc::new(record)
            };
            heads.insert(path, (fingerprint, record));
        }
        unchanged &= heads.len() == cache.heads.len();
        let sorted = if unchanged {
            cache.sorted.clone()
        } else {
            let mut sorted: Vec<_> = heads
                .values()
                .map(|(_, record)| Arc::clone(record))
                .collect();
            sorted.sort_by(|left, right| left.descriptor.id.cmp(&right.descriptor.id));
            sorted
        };
        if cfg!(unix) && cache_bytes <= MAX_CATALOG_CACHE_BYTES {
            cache.heads = heads;
            cache.sorted.clone_from(&sorted);
        } else {
            cache.heads.clear();
            cache.sorted.clear();
        }
        tracing::debug!(
            elapsed_ms = started.elapsed().as_millis(),
            records = sorted.len(),
            cache_hits,
            parsed_heads,
            reused_order = unchanged,
            cached = cfg!(unix) && cache_bytes <= MAX_CATALOG_CACHE_BYTES,
            "local Artifact catalog refreshed"
        );
        Ok(sorted
            .iter()
            .map(|record| record.as_ref().clone())
            .collect())
    }

    /// Read and verify an immutable revision.
    pub fn revision(
        &self,
        artifact_id: &str,
        revision_id: &str,
    ) -> Result<ArtifactRevision, ArtifactError> {
        validate_id(artifact_id, "artifact_id")?;
        validate_reference_id(revision_id, "revision_id")?;
        self.read_revision(artifact_id, revision_id)
    }

    /// Read and verify a bounded batch of immutable revisions in input order.
    ///
    /// Reads are deliberately sequential. Callers admit this blocking operation through their
    /// shared bounded executor, so spawning another per-request worker set here would bypass that
    /// process-wide capacity limit.
    pub fn revision_batch(
        &self,
        artifact_id: &str,
        revision_ids: &[&str],
    ) -> Result<Vec<ArtifactRevision>, ArtifactError> {
        validate_id(artifact_id, "artifact_id")?;
        if revision_ids.len() > MAX_REVISION_READ_BATCH {
            return Err(ArtifactError::LimitExceeded {
                what: "revision_batch",
                limit: MAX_REVISION_READ_BATCH as u64,
            });
        }
        for revision_id in revision_ids {
            validate_reference_id(revision_id, "revision_id")?;
        }
        revision_ids
            .iter()
            .map(|revision_id| self.read_revision(artifact_id, revision_id))
            .collect()
    }

    /// Project one exact local revision into the frozen cross-product envelope.
    pub fn interchange(
        &self,
        artifact_id: &str,
        revision_id: Option<&str>,
    ) -> Result<ArtifactInterchange, ArtifactError> {
        let record = self.get(artifact_id)?;
        let revision_id = revision_id.unwrap_or(&record.current_revision_id);
        let revision = self.read_revision(artifact_id, revision_id)?;
        let interchange = ArtifactInterchange {
            schema_version: ARTIFACT_INTERCHANGE_SCHEMA.to_string(),
            descriptor: record.descriptor,
            revision,
            provenance: record.provenance,
            license: record.license,
            lineage: record.lineage,
            publication: record.publication,
            downloads: Vec::new(),
            materialization_hints: JsonMap::new(),
        };
        interchange.validate()?;
        Ok(interchange)
    }

    /// Path to the editable workspace for an Artifact. No filesystem mutation occurs.
    pub fn workspace_path(&self, artifact_id: &str) -> Result<PathBuf, ArtifactError> {
        Ok(self.artifact_dir(artifact_id)?.join("workspace"))
    }

    pub(crate) fn materialize_workspace(
        &self,
        artifact_id: &str,
        files: &[SnapshotFile],
    ) -> Result<(), ArtifactError> {
        let workspace = self.workspace_path(artifact_id)?;
        let artifact_dir = workspace
            .parent()
            .ok_or(ArtifactError::UnsafePath("workspace_parent"))?;
        let staging_id = NEXT_WORKSPACE_STAGING_ID.fetch_add(1, Ordering::Relaxed);
        let staging = artifact_dir.join(format!(
            ".workspace.stage-{}-{staging_id}",
            std::process::id()
        ));
        let previous = artifact_dir.join(format!(
            ".workspace.previous-{}-{staging_id}",
            std::process::id()
        ));

        prepare_empty_internal_dir(&staging)?;
        if let Err(error) = write_tree(&staging, files, false)
            .and_then(|()| sync_directory(&staging).map_err(ArtifactError::from))
        {
            cleanup_recovery_dir(&staging, artifact_id, "staging");
            return Err(error);
        }

        if workspace.exists()
            && let Err(error) =
                reject_symlink(&workspace).map_err(|_| ArtifactError::UnsafePath("stored_symlink"))
        {
            cleanup_recovery_dir(&staging, artifact_id, "staging");
            return Err(error);
        }
        // A promotion failure has already rolled back internally, so the fully
        // materialized staging tree is now unreferenced. Without this it is left in
        // the artifact directory with nothing to reap it, and repeated failures
        // accumulate full copies of the workspace on disk.
        let promotion = match promote_workspace(&staging, &workspace, &previous) {
            Ok(promotion) => promotion,
            Err(error) => {
                cleanup_recovery_dir(&staging, artifact_id, "staging");
                return Err(error);
            }
        };
        if let Err(sync_error) = sync_directory(artifact_dir) {
            rollback_promoted_workspace(&workspace, &previous, &staging, promotion).map_err(
                |rollback_error| {
                    ArtifactError::Io(std::io::Error::new(
                        rollback_error.kind(),
                        format!(
                            "workspace parent sync failed ({sync_error}); rollback failed ({rollback_error}); recovery trees retained at {} and {}",
                            staging.display(),
                            previous.display()
                        ),
                    ))
                },
            )?;
            if let Err(resync_error) = sync_directory(artifact_dir) {
                return Err(ArtifactError::Io(std::io::Error::new(
                    resync_error.kind(),
                    format!(
                        "workspace parent sync failed ({sync_error}); rollback succeeded but its parent sync failed ({resync_error}); recovery tree retained at {}",
                        staging.display()
                    ),
                )));
            }
            cleanup_recovery_dir(&staging, artifact_id, "rolled-back staging");
            return Err(ArtifactError::Io(sync_error));
        }
        if promotion == WorkspacePromotion::Replaced {
            cleanup_recovery_dir(&previous, artifact_id, "previous workspace");
        }
        Ok(())
    }

    pub(crate) fn persist_revision(
        &self,
        artifact_id: &str,
        revision: &ArtifactRevision,
        files: &[SnapshotFile],
    ) -> Result<(), ArtifactError> {
        self.persist_revision_with_faults(revision, artifact_id, files, &mut |_| Ok(()))
    }

    pub(crate) fn persist_revision_with_faults(
        &self,
        revision: &ArtifactRevision,
        artifact_id: &str,
        files: &[SnapshotFile],
        fault: &mut impl FnMut(super::library::SkillTransactionBoundary) -> Result<(), ArtifactError>,
    ) -> Result<(), ArtifactError> {
        revision.verify_content_digest()?;
        let artifact_dir = self.artifact_dir(artifact_id)?;
        let revisions = artifact_dir.join("revisions");
        ensure_private_dir(&revisions)?;
        let final_dir = revision_dir(&artifact_dir, &revision.id);
        reject_existing_symlinks_in_path(&final_dir)
            .map_err(|_| ArtifactError::UnsafePath("stored_symlink"))?;
        let manifest = final_dir.join("revision.json");
        if manifest.exists() {
            reject_symlink(&manifest).map_err(|_| ArtifactError::UnsafePath("stored_symlink"))?;
            let existing: ArtifactRevision = read_json(&manifest, MAX_REVISION_MANIFEST_BYTES)?;
            existing.verify_content_digest()?;
            if existing != *revision {
                return Err(ArtifactError::Conflict("immutable_revision_reuse"));
            }
            return Ok(());
        }
        if final_dir.exists() {
            prepare_empty_internal_dir(&final_dir)?;
            std::fs::remove_dir_all(&final_dir)?;
        }
        let key = storage_key(&revision.id);
        let staging = revisions.join(format!(".{key}.stage-{}", std::process::id()));
        prepare_empty_internal_dir(&staging)?;
        let files_root = staging.join("files");
        ensure_private_dir(&files_root)?;
        fault(super::library::SkillTransactionBoundary::PromotionWrite)?;
        write_tree(&files_root, files, false)?;
        write_json_atomic(&staging.join("revision.json"), revision)?;
        fault(super::library::SkillTransactionBoundary::PromotionFileSync)?;
        sync_directory(&staging)?;
        fault(super::library::SkillTransactionBoundary::PromotionRename)?;
        std::fs::rename(&staging, &final_dir)?;
        fault(super::library::SkillTransactionBoundary::PromotionParentSync)?;
        sync_directory(&revisions)?;
        Ok(())
    }

    pub(crate) fn read_revision(
        &self,
        artifact_id: &str,
        revision_id: &str,
    ) -> Result<ArtifactRevision, ArtifactError> {
        validate_reference_id(revision_id, "revision_id")?;
        let artifact_dir = self.artifact_dir(artifact_id)?;
        let revision_root = revision_dir(&artifact_dir, revision_id);
        reject_existing_symlinks_in_path(&revision_root)
            .map_err(|_| ArtifactError::UnsafePath("stored_symlink"))?;
        let path = revision_root.join("revision.json");
        if !path.exists() {
            return Err(ArtifactError::NotFound("revision"));
        }
        reject_symlink(&path).map_err(|_| ArtifactError::UnsafePath("stored_symlink"))?;
        let revision: ArtifactRevision = read_json(&path, MAX_REVISION_MANIFEST_BYTES)?;
        validation::validate_revision(&revision)?;
        revision.verify_content_digest()?;
        if revision.id != revision_id {
            return Err(ArtifactError::Conflict("revision_identity_mismatch"));
        }
        Ok(revision)
    }

    pub(crate) fn persist_record(&self, record: &ArtifactRecord) -> Result<(), ArtifactError> {
        record.validate()?;
        let artifact_dir = self.artifact_dir(&record.descriptor.id)?;
        ensure_private_dir(&artifact_dir)?;
        write_json_atomic(&artifact_dir.join("artifact.json"), record)
    }

    pub(crate) fn persist_record_with_faults(
        &self,
        record: &ArtifactRecord,
        boundaries: [super::library::SkillTransactionBoundary; 4],
        fault: &mut impl FnMut(super::library::SkillTransactionBoundary) -> Result<(), ArtifactError>,
    ) -> Result<(), ArtifactError> {
        record.validate()?;
        let artifact_dir = self.artifact_dir(&record.descriptor.id)?;
        ensure_private_dir(&artifact_dir)?;
        super::local_io::write_json_atomic_with_faults(
            &artifact_dir.join("artifact.json"),
            record,
            boundaries,
            fault,
        )
    }

    pub(crate) fn persist_record_transition(
        &self,
        expected_current_revision_id: &str,
        record: &ArtifactRecord,
    ) -> Result<(), ArtifactError> {
        validate_reference_id(expected_current_revision_id, "expected_current_revision_id")?;
        record.validate()?;
        let current = self
            .read_record_optional(&record.descriptor.id)?
            .ok_or(ArtifactError::NotFound("record"))?;
        if current.current_revision_id != expected_current_revision_id {
            return Err(ArtifactError::Conflict("head_changed"));
        }
        self.persist_record(record)
    }

    pub(crate) fn read_record_optional(
        &self,
        artifact_id: &str,
    ) -> Result<Option<ArtifactRecord>, ArtifactError> {
        let artifact_dir = self.artifact_dir(artifact_id)?;
        let path = artifact_dir.join("artifact.json");
        if !path.exists() {
            return Ok(None);
        }
        reject_symlink(&path).map_err(|_| ArtifactError::UnsafePath("stored_symlink"))?;
        let record: ArtifactRecord = read_json(&path, MAX_RECORD_JSON_BYTES)?;
        record.validate()?;
        if record.descriptor.id != artifact_id {
            return Err(ArtifactError::Conflict("record_identity_mismatch"));
        }
        Ok(Some(record))
    }

    pub(crate) fn artifact_dir(&self, artifact_id: &str) -> Result<PathBuf, ArtifactError> {
        validate_id(artifact_id, "artifact_id")?;
        let path = self.root.join("artifacts").join(storage_key(artifact_id));
        reject_existing_symlinks_in_path(&path)
            .map_err(|_| ArtifactError::UnsafePath("stored_symlink"))?;
        Ok(path)
    }

    pub(crate) fn lock(&self, artifact_id: &str) -> Result<MutationLock, ArtifactError> {
        validate_id(artifact_id, "artifact_id")?;
        let locks_root = self.root.join("locks");
        let path = locks_root.join(format!("{}.lock", storage_key(artifact_id)));
        reject_existing_symlink_ancestors(&locks_root, &path)
            .map_err(|_| ArtifactError::UnsafePath("lock_symlink"))?;
        MutationLock::acquire(&path)
    }

    #[allow(
        dead_code,
        reason = "used by the sealed Skill Library mutation primitive"
    )]
    pub(crate) fn library_lock(&self) -> Result<MutationLock, ArtifactError> {
        let locks_root = self.root.join("locks");
        let path = locks_root.join("skill-library.lock");
        reject_existing_symlink_ancestors(&locks_root, &path)
            .map_err(|_| ArtifactError::UnsafePath("lock_symlink"))?;
        MutationLock::acquire_wait(&path)
    }

    /// Read the committed library after recovering pending intents and checking
    /// all referenced heads and active revision manifests. On Unix, unmodified
    /// state metadata can reuse its verified parse and scoped active-name index.
    pub fn library_snapshot(&self) -> Result<LibrarySnapshot, ArtifactError> {
        let path = self.root.join("library").join("state.json");
        let fingerprint = || -> Result<Option<HeadFingerprint>, ArtifactError> {
            reject_existing_symlinks_in_path(&path)
                .map_err(|_| ArtifactError::UnsafePath("stored_symlink"))?;
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() => Ok(Some(HeadFingerprint::from_metadata(&meta))),
                Ok(_) => Err(ArtifactError::UnsafePath("stored_entry")),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            }
        };
        // Pending intents always use the locked recovery path. Check both
        // sides of a cache observation so it cannot cross a durable write.
        let pending = self.pending_skill_transaction_path();
        let no_pending = || {
            matches!(std::fs::symlink_metadata(&pending),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound)
        };
        if cfg!(unix)
            && no_pending()
            && let Ok(Some(before)) = fingerprint()
        {
            let cached = self
                .catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .library
                .as_ref()
                .filter(|(stamp, _, _)| *stamp == before)
                .map(|(_, snapshot, refs)| (Arc::clone(snapshot), Arc::clone(refs)));
            if let Some((snapshot, refs)) = cached
                && self
                    .library_reference_fingerprints(&snapshot)
                    .ok()
                    .flatten()
                    .as_deref()
                    == Some(&*refs)
                && fingerprint().ok().flatten().as_ref() == Some(&before)
                && no_pending()
            {
                return Ok((*snapshot).clone());
            }
        }
        let _lock = self.library_lock()?;
        self.recover_pending_skill_transaction_locked()?;
        let before = fingerprint()?;
        let snapshot = Arc::new(self.load_library_snapshot_locked()?);
        if !cfg!(unix) {
            snapshot.validate_references(self)?;
            return Ok(Arc::unwrap_or_clone(snapshot));
        }
        let refs = self.library_reference_fingerprints(&snapshot)?;
        snapshot.validate_references(self)?;
        if let (Some(stamp), Some(refs)) = (before, refs)
            && Some(&stamp) == fingerprint()?.as_ref()
            && self.library_reference_fingerprints(&snapshot)?.as_ref() == Some(&refs)
        {
            self.catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .library = Some((stamp, Arc::clone(&snapshot), refs.into()));
        }
        Ok(Arc::unwrap_or_clone(snapshot))
    }

    fn library_reference_fingerprints(
        &self,
        snapshot: &LibrarySnapshot,
    ) -> Result<Option<Vec<HeadFingerprint>>, ArtifactError> {
        let mut stamps = Vec::with_capacity(snapshot.records.len());
        for record in snapshot.records.values() {
            let dir = self.artifact_dir(&record.artifact_id)?;
            let revision = record
                .active_revision_id
                .as_ref()
                .map(|id| revision_dir(&dir, id).join("revision.json"));
            for file in std::iter::once(dir.join("artifact.json")).chain(revision) {
                reject_existing_symlinks_in_path(&file)
                    .map_err(|_| ArtifactError::UnsafePath("stored_symlink"))?;
                match std::fs::symlink_metadata(&file) {
                    Ok(meta) if meta.is_file() => {
                        stamps.push(HeadFingerprint::from_metadata(&meta))
                    }
                    Ok(_) => return Ok(None),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(Some(stamps))
    }

    pub(crate) fn read_library_snapshot(&self) -> Result<LibrarySnapshot, ArtifactError> {
        let state = self.read_library_snapshot_unvalidated()?;
        state.validate(self)?;
        Ok(state)
    }

    pub(crate) fn read_library_snapshot_unvalidated(
        &self,
    ) -> Result<LibrarySnapshot, ArtifactError> {
        let path = self.root.join("library").join("state.json");
        if !path.exists() {
            return Ok(LibrarySnapshot::default());
        }
        reject_symlink(&path).map_err(|_| ArtifactError::UnsafePath("stored_symlink"))?;
        let state: LibrarySnapshot =
            read_json(&path, MAX_LIBRARY_STATE_BYTES).map_err(|error| match error {
                ArtifactError::Json(_) => ArtifactError::LibraryCorrupt("invalid_json"),
                other => other,
            })?;
        let bytes = super::canonical_json::to_canonical_vec(&state)?;
        if bytes.len() as u64 > MAX_LIBRARY_STATE_BYTES {
            return Err(ArtifactError::LimitExceeded {
                what: "library_state_bytes",
                limit: MAX_LIBRARY_STATE_BYTES,
            });
        }
        Ok(state)
    }

    #[allow(
        dead_code,
        reason = "used by the sealed Skill Library mutation primitive"
    )]
    pub(crate) fn persist_library_snapshot(
        &self,
        state: &LibrarySnapshot,
    ) -> Result<(), ArtifactError> {
        self.persist_library_snapshot_with_faults(state, &mut |_| Ok(()))
    }

    pub(crate) fn persist_library_snapshot_with_faults(
        &self,
        state: &LibrarySnapshot,
        fault: &mut impl FnMut(super::library::SkillTransactionBoundary) -> Result<(), ArtifactError>,
    ) -> Result<(), ArtifactError> {
        state.validate_metadata()?;
        let library_root = self.root.join("library");
        reject_existing_symlinks_in_path(&library_root)
            .map_err(|_| ArtifactError::UnsafePath("stored_symlink"))?;
        let path = library_root.join("state.json");
        let bytes = super::canonical_json::to_canonical_vec(state)?;
        let mut output = AtomicWriteFile::open(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            output
                .as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        self.fail_library_persist_if_injected(LibraryPersistFault::Enospc)?;
        self.fail_library_persist_if_injected(LibraryPersistFault::Write)?;
        fault(super::library::SkillTransactionBoundary::LibraryWrite)?;
        output.write_all(&bytes)?;
        self.fail_library_persist_if_injected(LibraryPersistFault::FileSync)?;
        fault(super::library::SkillTransactionBoundary::LibraryFileSync)?;
        output.sync_all()?;
        self.fail_library_persist_if_injected(LibraryPersistFault::Commit)?;
        fault(super::library::SkillTransactionBoundary::LibraryRename)?;
        output.commit()?;
        self.fail_library_persist_if_injected(LibraryPersistFault::DirectorySync)?;
        fault(super::library::SkillTransactionBoundary::LibraryParentSync)?;
        sync_directory(&library_root)?;
        Ok(())
    }

    fn fail_library_persist_if_injected(
        &self,
        stage: LibraryPersistFault,
    ) -> Result<(), ArtifactError> {
        #[cfg(test)]
        {
            let mut faults = library_faults()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if faults.get(&self.root) == Some(&stage) {
                faults.remove(&self.root);
                return Err(ArtifactError::Io(std::io::Error::other(format!(
                    "injected library persistence failure at {stage:?}"
                ))));
            }
        }
        let _ = stage;
        Ok(())
    }
}

fn promote_workspace(
    staging: &Path,
    workspace: &Path,
    previous: &Path,
) -> Result<WorkspacePromotion, ArtifactError> {
    promote_workspace_with(staging, workspace, previous, &mut |from, to| {
        std::fs::rename(from, to)
    })
}

fn promote_workspace_with(
    staging: &Path,
    workspace: &Path,
    previous: &Path,
    rename: &mut impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> Result<WorkspacePromotion, ArtifactError> {
    let had_workspace = workspace.exists();
    if had_workspace {
        rename(workspace, previous)?;
    }
    if let Err(promotion_error) = rename(staging, workspace) {
        if had_workspace {
            rename(previous, workspace).map_err(|rollback_error| {
                ArtifactError::Io(std::io::Error::new(
                    rollback_error.kind(),
                    format!(
                        "workspace promotion failed ({promotion_error}); rollback failed ({rollback_error})"
                    ),
                ))
            })?;
        }
        return Err(ArtifactError::Io(promotion_error));
    }
    Ok(if had_workspace {
        WorkspacePromotion::Replaced
    } else {
        WorkspacePromotion::Created
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkspacePromotion {
    Created,
    Replaced,
}

fn rollback_promoted_workspace(
    workspace: &Path,
    previous: &Path,
    staging: &Path,
    promotion: WorkspacePromotion,
) -> std::io::Result<()> {
    rollback_promoted_workspace_with(workspace, previous, staging, promotion, &mut |from, to| {
        std::fs::rename(from, to)
    })
}

/// Rollback with an injectable rename, so its recovery arms are reachable from
/// tests. The production path only reaches this after a parent-directory
/// `sync_all` failure, which a test cannot provoke.
fn rollback_promoted_workspace_with(
    workspace: &Path,
    previous: &Path,
    staging: &Path,
    promotion: WorkspacePromotion,
    rename: &mut impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    rename(workspace, staging)?;
    if promotion == WorkspacePromotion::Replaced {
        rename(previous, workspace).map_err(|error| {
            let restore_new_error = rename(staging, workspace).err();
            std::io::Error::new(
                error.kind(),
                match restore_new_error {
                    Some(restore_error) => format!(
                        "restoring previous workspace failed ({error}); restoring promoted workspace also failed ({restore_error})"
                    ),
                    None => format!("restoring previous workspace failed ({error})"),
                },
            )
        })?;
    }
    Ok(())
}

fn cleanup_recovery_dir(path: &Path, artifact_id: &str, kind: &str) {
    if let Err(error) = std::fs::remove_dir_all(path) {
        tracing::warn!(
            artifact_id,
            recovery_path = %path.display(),
            error = %error,
            "failed to remove {kind}; recovery tree retained"
        );
    }
}

fn canonical_store_creation_target(root: &Path) -> Result<PathBuf, ArtifactError> {
    let mut probe = root;
    while !probe.exists() {
        probe = probe
            .parent()
            .ok_or(ArtifactError::UnsafePath("store_root"))?;
    }
    // Validate the caller-controlled boundary component itself, then
    // canonicalize it. Platform-managed aliases above that boundary (notably
    // macOS `/var` -> `/private/var`) are not part of the artifact root and
    // must not make an otherwise private temp/store directory unsafe.
    reject_symlink(probe).map_err(|_| ArtifactError::UnsafePath("store_symlink"))?;
    resolve_store_root(root).map_err(|_| ArtifactError::UnsafePath("store_root"))
}

pub(crate) struct MutationLock {
    _file: File,
}

impl MutationLock {
    fn acquire(path: &Path) -> Result<Self, ArtifactError> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options.open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(ArtifactError::Busy),
            Err(std::fs::TryLockError::Error(error)) => Err(ArtifactError::Io(error)),
        }
    }

    fn acquire_wait(path: &Path) -> Result<Self, ArtifactError> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options.open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.lock()?;
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// The store follows `LABBY_HOME`, so it opens, writes, and reads back below
    /// a shared root that exports refuse.
    #[cfg(target_os = "linux")]
    #[test]
    fn store_works_below_a_shared_root_that_exports_refuse() {
        let home = tempfile::tempdir_in("/var/tmp").unwrap();
        let store = ArtifactStore::new(home.path().join("artifacts")).unwrap();
        let source = tempdir().unwrap();
        let file = source.path().join("prompt.md");
        std::fs::write(&file, "text").unwrap();
        let record = store
            .import_local(ArtifactImportRequest::new("prompt", "test", "home"), &file)
            .unwrap();
        let id = &record.descriptor.id;
        store
            .snapshot_workspace(
                id,
                super::super::ArtifactWorkspaceSnapshotRequest::default(),
            )
            .unwrap();
        assert!(matches!(
            store.export_local(
                id,
                None,
                &home.path().join("export"),
                ArtifactExportOptions::default(),
            ),
            Err(ArtifactError::UnsafePath("destination_root"))
        ));
        assert!(matches!(
            ArtifactStore::new("/etc/labby-test/artifacts"),
            Err(ArtifactError::UnsafePath("store_root"))
        ));
        assert!(!Path::new("/etc/labby-test").exists());
    }

    #[test]
    fn list_records_reads_generic_artifact_heads_in_stable_order() {
        let data = tempdir().unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        let first = data.path().join("first.md");
        let second = data.path().join("second.md");
        std::fs::write(&first, "first").unwrap();
        std::fs::write(&second, "second").unwrap();
        store
            .import_local(ArtifactImportRequest::new("prompt", "test", "zeta"), &first)
            .unwrap();
        store
            .import_local(
                ArtifactImportRequest::new("agent", "test", "alpha"),
                &second,
            )
            .unwrap();

        let records = store.list_records().unwrap();
        assert_eq!(records.len(), 2);
        assert!(records[0].descriptor.id < records[1].descriptor.id);
        assert!(
            records
                .iter()
                .any(|record| record.descriptor.kind == "prompt")
        );
        assert!(
            records
                .iter()
                .any(|record| record.descriptor.kind == "agent")
        );
    }

    #[cfg(unix)]
    #[test]
    fn unchanged_catalog_reuses_parsed_records_across_clones() {
        let data = tempdir().unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        let source = data.path().join("source.txt");
        std::fs::write(&source, "content").unwrap();
        store
            .import_local(
                ArtifactImportRequest::new("prompt", "test", "cached"),
                &source,
            )
            .unwrap();
        CATALOG_RECORD_READS.with(|reads| reads.set(0));
        let expected = store.list_records().unwrap();
        assert_eq!(store.clone().list_records().unwrap(), expected);
        assert_eq!(
            CATALOG_RECORD_READS.with(std::cell::Cell::get),
            1,
            "a repeated unchanged query must not read and parse every head again"
        );
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "local catalog timing experiment; no timing threshold"]
    fn catalog_cache_timings_for_1024_heads() {
        let data = tempdir().unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        let source = data.path().join("source.txt");
        std::fs::write(&source, "content").unwrap();
        let mut record = store
            .import_local(
                ArtifactImportRequest::new("prompt", "test", "benchmark"),
                &source,
            )
            .unwrap();
        record.descriptor.description = Some("catalog metadata ".repeat(200));
        for index in 0..1023 {
            record.descriptor.id = format!("art_benchmark_{index:04}");
            let dir = store.artifact_dir(&record.descriptor.id).unwrap();
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(
                dir.join("artifact.json"),
                serde_json::to_vec(&record).unwrap(),
            )
            .unwrap();
        }
        CATALOG_RECORD_READS.with(|reads| reads.set(0));
        let start = std::time::Instant::now();
        assert_eq!(store.list_records().unwrap().len(), 1024);
        let cold = start.elapsed();
        assert_eq!(CATALOG_RECORD_READS.with(std::cell::Cell::get), 1024);
        CATALOG_RECORD_READS.with(|reads| reads.set(0));
        let start = std::time::Instant::now();
        for _ in 0..10 {
            assert_eq!(store.list_records().unwrap().len(), 1024);
        }
        assert_eq!(CATALOG_RECORD_READS.with(std::cell::Cell::get), 0);
        eprintln!(
            "1024 heads: cold={cold:?}, mean warm={:?}; cold parses=1024 warm parses=0",
            start.elapsed() / 10
        );
    }

    #[cfg(unix)]
    #[test]
    fn catalog_cache_observes_same_size_external_edit_with_restored_mtime() {
        use super::super::model::Visibility;
        let data = tempdir().unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        let source = data.path().join("source.txt");
        std::fs::write(&source, "content").unwrap();
        let mut record = store
            .import_local(
                ArtifactImportRequest::new("prompt", "test", "external"),
                &source,
            )
            .unwrap();
        record.publication.visibility = Visibility::Public;
        store.persist_record(&record).unwrap();
        assert_eq!(
            store.list_records().unwrap()[0].publication.visibility,
            Visibility::Public
        );
        let path = store
            .artifact_dir(&record.descriptor.id)
            .unwrap()
            .join("artifact.json");
        let bytes = std::fs::read_to_string(&path).unwrap();
        let padded = format!("{bytes} ");
        std::fs::write(&path, &padded).unwrap();
        let before = std::fs::metadata(&path).unwrap();
        store.list_records().unwrap();
        // Both JSON strings have the same length, so length/mtime-only caches
        // would incorrectly continue exposing a public record.
        std::fs::write(&path, bytes.replace("\"public\"", "\"private\"")).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), before.len());
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(before.modified().unwrap()))
            .unwrap();
        assert_eq!(
            store.list_records().unwrap()[0].publication.visibility,
            Visibility::Private
        );
    }

    #[test]
    fn catalog_cache_observes_external_atomic_replacement_and_deletion() {
        let data = tempdir().unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        let source = data.path().join("source.txt");
        std::fs::write(&source, "content").unwrap();
        let mut record = store
            .import_local(
                ArtifactImportRequest::new("prompt", "test", "replaced"),
                &source,
            )
            .unwrap();
        store.list_records().unwrap();
        record.descriptor.title = Some("replacement".into());
        let path = store
            .artifact_dir(&record.descriptor.id)
            .unwrap()
            .join("artifact.json");
        let replacement = path.with_extension("replacement");
        std::fs::write(&replacement, serde_json::to_vec(&record).unwrap()).unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        assert_eq!(
            store.list_records().unwrap()[0].descriptor.title.as_deref(),
            Some("replacement")
        );
        std::fs::remove_file(&path).unwrap();
        assert_eq!(store.list_records().unwrap(), Vec::<ArtifactRecord>::new());
    }

    #[test]
    fn interrupted_first_revision_does_not_poison_catalog_after_reopen() {
        let data = tempdir().unwrap();
        let root = data.path().join("store");
        let store = ArtifactStore::new(&root).unwrap();
        let source = data.path().join("source.txt");
        std::fs::write(&source, "content").unwrap();
        let record = store
            .import_local(
                ArtifactImportRequest::new("prompt", "test", "published"),
                &source,
            )
            .unwrap();
        let revision = store
            .revision(&record.descriptor.id, &record.current_revision_id)
            .unwrap();
        let error = store
            .persist_revision_with_faults(&revision, "art_interrupted", &[], &mut |_| {
                // Observe the catalog while the first import is still pending.
                assert_eq!(store.list_records().unwrap(), vec![record.clone()]);
                Err(ArtifactError::Io(std::io::Error::other(
                    "injected first import failure",
                )))
            })
            .unwrap_err();
        assert!(matches!(error, ArtifactError::Io(_)));
        assert!(
            store
                .artifact_dir("art_interrupted")
                .unwrap()
                .join("revisions")
                .is_dir()
        );
        // A concurrent reader sees only the published head. Restart has the same view.
        assert_eq!(store.list_records().unwrap(), vec![record.clone()]);
        drop(store);
        let reopened = ArtifactStore::new(&root).unwrap();
        assert_eq!(reopened.list_records().unwrap(), vec![record.clone()]);
        std::fs::write(
            reopened
                .artifact_dir(&record.descriptor.id)
                .unwrap()
                .join("artifact.json"),
            "broken",
        )
        .unwrap();
        assert!(
            reopened.list_records().is_err(),
            "corrupt published heads must fail closed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unpublished_head_symlink_is_not_treated_as_missing() {
        let data = tempdir().unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        let artifact = store.artifact_dir("art_pending").unwrap();
        ensure_private_dir(&artifact).unwrap();
        std::os::unix::fs::symlink(data.path().join("absent"), artifact.join("artifact.json"))
            .unwrap();
        assert!(matches!(
            store.list_records(),
            Err(ArtifactError::UnsafePath("stored_symlink"))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn list_records_rejects_symlinked_catalog_entries() {
        use std::os::unix::fs::symlink;

        let data = tempdir().unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        let outside = data.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        symlink(&outside, store.root().join("artifacts").join("attacker")).unwrap();

        assert!(matches!(
            store.list_records(),
            Err(ArtifactError::UnsafePath("stored_symlink"))
        ));
    }

    #[test]
    fn revision_batch_rejects_more_than_the_page_cap() {
        let data = tempdir().unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        let ids = vec!["rev_0000000000000000"; MAX_REVISION_READ_BATCH + 1];
        assert!(matches!(
            store.revision_batch("art_batch", &ids),
            Err(ArtifactError::LimitExceeded {
                what: "revision_batch",
                limit: 100
            })
        ));
    }

    #[test]
    fn store_requires_an_explicit_absolute_root() {
        let error = ArtifactStore::new("relative-artifacts").unwrap_err();
        assert!(matches!(
            error,
            ArtifactError::UnsafePath("store_root_relative")
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn store_accepts_private_root_below_verified_macos_var_alias() {
        // Exercise the system alias even when the test runner selects a
        // different TMPDIR for its ordinary fixtures.
        let data = tempfile::tempdir_in("/var/tmp").unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();

        assert!(store.root().starts_with("/private/var"));
    }

    #[cfg(unix)]
    #[test]
    fn store_rejects_arbitrary_symlinked_ancestor() {
        use std::os::unix::fs::symlink;

        let data = tempdir().unwrap();
        let actual = data.path().join("actual");
        std::fs::create_dir(&actual).unwrap();
        let alias = data.path().join("alias");
        symlink(&actual, &alias).unwrap();

        assert!(matches!(
            ArtifactStore::new(alias.join("store")),
            Err(ArtifactError::UnsafePath("store_symlink"))
        ));
        assert!(!actual.join("store").exists());
    }

    #[cfg(unix)]
    #[test]
    fn store_root_and_lock_file_are_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let data = tempdir().unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        assert_eq!(
            std::fs::metadata(store.root())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );

        let _lock = store.lock("art_test").unwrap();
        let lock_path = store
            .root()
            .join("locks")
            .join(format!("{}.lock", storage_key("art_test")));
        assert_eq!(
            std::fs::metadata(lock_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn acquired_artifact_update_survives_store_reopen() {
        let data = tempdir().unwrap();
        let source = tempdir().unwrap();
        let root = data.path().join("store");
        let store = ArtifactStore::new(&root).unwrap();
        std::fs::write(source.path().join("a.txt"), b"alpha").unwrap();
        let first = store
            .import_local(
                ArtifactImportRequest::new("resource", "labby", "restart-demo"),
                source.path(),
            )
            .unwrap();
        std::fs::write(source.path().join("a.txt"), b"beta").unwrap();
        let second = store
            .import_local(
                ArtifactImportRequest::new("resource", "labby", "restart-demo"),
                source.path(),
            )
            .unwrap();
        assert_ne!(first.current_revision_id, second.current_revision_id);
        drop(store);
        let reopened = ArtifactStore::new(&root).unwrap();
        assert_eq!(reopened.get(&second.descriptor.id).unwrap(), second);
        assert_eq!(
            std::fs::read(
                reopened
                    .workspace_path(&second.descriptor.id)
                    .unwrap()
                    .join("a.txt")
            )
            .unwrap(),
            b"beta"
        );
        reopened
            .read_revision(&second.descriptor.id, &first.current_revision_id)
            .unwrap();
        reopened
            .read_revision(&second.descriptor.id, &second.current_revision_id)
            .unwrap();
    }

    #[test]
    fn stale_head_transition_is_rejected() {
        let data = tempdir().unwrap();
        let source = tempdir().unwrap();
        std::fs::write(source.path().join("a.txt"), b"alpha").unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        let first = store
            .import_local(
                ArtifactImportRequest::new("resource", "labby", "cas-demo"),
                source.path(),
            )
            .unwrap();

        std::fs::write(source.path().join("a.txt"), b"beta").unwrap();
        let second = store
            .import_local(
                ArtifactImportRequest::new("resource", "labby", "cas-demo"),
                source.path(),
            )
            .unwrap();
        assert_ne!(first.current_revision_id, second.current_revision_id);

        let error = store
            .persist_record_transition(&first.current_revision_id, &second)
            .unwrap_err();
        assert!(matches!(error, ArtifactError::Conflict("head_changed")));
    }

    #[test]
    fn failed_workspace_materialization_preserves_the_previous_tree() {
        let data = tempdir().unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        let artifact_id = "art_workspace";
        let workspace = store.workspace_path(artifact_id).unwrap();
        ensure_private_dir(&workspace).unwrap();
        std::fs::write(workspace.join("preserved.txt"), b"preserved").unwrap();

        let duplicate = SnapshotFile {
            path: "duplicate.txt".to_string(),
            bytes: b"replacement".to_vec(),
            unix_mode: None,
        };
        assert!(
            store
                .materialize_workspace(artifact_id, &[duplicate.clone(), duplicate])
                .is_err()
        );
        assert_eq!(
            std::fs::read(workspace.join("preserved.txt")).unwrap(),
            b"preserved"
        );
    }

    #[test]
    fn failed_workspace_promotion_restores_the_previous_tree() {
        let data = tempdir().unwrap();
        let workspace = data.path().join("workspace");
        let staging = data.path().join("staging");
        let previous = data.path().join("previous");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&staging).unwrap();
        std::fs::write(workspace.join("preserved.txt"), b"preserved").unwrap();
        std::fs::write(staging.join("replacement.txt"), b"replacement").unwrap();
        let mut rename_count = 0;
        let error = promote_workspace_with(&staging, &workspace, &previous, &mut |from, to| {
            rename_count += 1;
            if rename_count == 2 {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected promotion failure",
                ))
            } else {
                std::fs::rename(from, to)
            }
        })
        .unwrap_err();
        assert!(matches!(error, ArtifactError::Io(_)));
        assert_eq!(
            std::fs::read(workspace.join("preserved.txt")).unwrap(),
            b"preserved"
        );
        assert!(staging.join("replacement.txt").exists());
        assert!(!previous.exists());
    }

    #[test]
    fn rollback_restores_the_previous_tree_and_parks_the_promoted_one() {
        // The production caller only reaches rollback after a parent-directory
        // `sync_all` failure, which a test cannot provoke — hence the injectable
        // rename. Without coverage this recovery path ships unexercised.
        let data = tempdir().unwrap();
        let workspace = data.path().join("workspace");
        let staging = data.path().join("staging");
        let previous = data.path().join("previous");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&previous).unwrap();
        std::fs::write(workspace.join("promoted.txt"), b"promoted").unwrap();
        std::fs::write(previous.join("preserved.txt"), b"preserved").unwrap();

        rollback_promoted_workspace_with(
            &workspace,
            &previous,
            &staging,
            WorkspacePromotion::Replaced,
            &mut |from, to| std::fs::rename(from, to),
        )
        .expect("rollback succeeds");

        assert_eq!(
            std::fs::read(workspace.join("preserved.txt")).unwrap(),
            b"preserved",
            "the previous tree must be back in place"
        );
        assert!(
            staging.join("promoted.txt").exists(),
            "the promoted tree must be parked in staging, not destroyed"
        );
        assert!(!previous.exists());
    }

    #[test]
    fn a_rollback_that_cannot_restore_the_previous_tree_puts_the_promoted_one_back() {
        // Worst case: the previous tree cannot be restored. Rather than leaving
        // no workspace at all, the promoted tree is put back and the error names
        // both failures.
        let data = tempdir().unwrap();
        let workspace = data.path().join("workspace");
        let staging = data.path().join("staging");
        let previous = data.path().join("previous");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&previous).unwrap();
        std::fs::write(workspace.join("promoted.txt"), b"promoted").unwrap();

        let mut rename_count = 0;
        let error = rollback_promoted_workspace_with(
            &workspace,
            &previous,
            &staging,
            WorkspacePromotion::Replaced,
            &mut |from, to| {
                rename_count += 1;
                if rename_count == 2 {
                    Err(std::io::Error::other("injected restore failure"))
                } else {
                    std::fs::rename(from, to)
                }
            },
        )
        .expect_err("an unrestorable previous tree must surface as an error");

        assert!(
            error
                .to_string()
                .contains("restoring previous workspace failed"),
            "the error must name the restore failure, got: {error}"
        );
        assert!(
            workspace.join("promoted.txt").exists(),
            "the promoted tree must be put back rather than leaving no workspace"
        );
    }

    #[test]
    fn a_successful_materialization_leaves_no_recovery_trees_behind() {
        // A leaked `.workspace.stage-*` / `.workspace.previous-*` is a full copy
        // of a possibly-private workspace with nothing to reap it.
        let data = tempdir().unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        let artifact_id = "artifact-recovery-cleanup";
        let file = SnapshotFile {
            path: "only.txt".into(),
            bytes: b"first".to_vec(),
            unix_mode: None,
        };
        store.materialize_workspace(artifact_id, &[file]).unwrap();
        let replacement = SnapshotFile {
            path: "only.txt".into(),
            bytes: b"second".to_vec(),
            unix_mode: None,
        };
        store
            .materialize_workspace(artifact_id, &[replacement])
            .unwrap();

        let workspace = store.workspace_path(artifact_id).unwrap();
        let artifact_dir = workspace.parent().unwrap();
        let leaked: Vec<String> = std::fs::read_dir(artifact_dir)
            .unwrap()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| {
                name.starts_with(".workspace.stage-") || name.starts_with(".workspace.previous-")
            })
            .collect();
        assert!(
            leaked.is_empty(),
            "a successful promotion must reap its recovery trees, found: {leaked:?}"
        );
    }

    #[test]
    fn failed_workspace_rollback_reports_the_recovery_failure() {
        let data = tempdir().unwrap();
        let workspace = data.path().join("workspace");
        let staging = data.path().join("staging");
        let previous = data.path().join("previous");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&staging).unwrap();
        let mut rename_count = 0;
        let error = promote_workspace_with(&staging, &workspace, &previous, &mut |from, to| {
            rename_count += 1;
            match rename_count {
                2 => Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected promotion failure",
                )),
                3 => Err(std::io::Error::other("injected rollback failure")),
                _ => std::fs::rename(from, to),
            }
        })
        .unwrap_err();
        assert!(error.to_string().contains("rollback failed"));
        assert!(previous.exists());
        assert!(staging.exists());
        assert!(!workspace.exists());
    }

    #[cfg(unix)]
    #[test]
    fn store_rejects_symlink_substitution_inside_hashed_artifact_root() {
        use std::os::unix::fs::symlink;

        let data = tempdir().unwrap();
        let outside = data.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        let artifact_path = store.root().join("artifacts").join(storage_key("art_test"));
        symlink(&outside, &artifact_path).unwrap();
        assert!(matches!(
            store.artifact_dir("art_test"),
            Err(ArtifactError::UnsafePath("stored_symlink"))
        ));
    }
}

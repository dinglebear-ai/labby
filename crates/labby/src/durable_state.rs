//! Offline, lifecycle-locked disaster-recovery bundles for one installation.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, anyhow, bail, ensure};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::cli::invalid;
use crate::dispatch::helpers::path_input_error;
use crate::installation::{InstallationLifecycleLock, InstallationPaths};

const MANIFEST_VERSION: u32 = 1;
pub(crate) const RECOVERY_KEY_ENV: &str = "LABBY_RECOVERY_KEY_PATH";
/// Agent sessions' working folders, relative to the installation root. They
/// hold whatever an agent builds, links included, and are not durable state.
const AGENT_WORKSPACES: &str = "agent-host/workspaces";
/// The git skill source cache, fetched again from the configured sources.
const SKILL_SOURCES: &str = "skill-sources";
/// Log files. The commands that export and restore write to them themselves.
const LOGS: &str = "logs";
const AUTH_DATABASE_ENV: &str = "LABBY_AUTH_SQLITE_PATH";
const AUTH_KEY_ENV: &str = "LABBY_AUTH_KEY_PATH";
/// Present from before a restore's first change until its clean-up is done.
const RESTORE_JOURNAL: &str = "restore.journal.json";
const RESTORE_JOURNAL_DRAFT: &str = ".restore-journal.tmp";
const RESTORE_JOURNAL_FORMAT: u32 = 2;
type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableStateManifest {
    pub manifest_version: u32,
    pub labby_version: String,
    pub installation_root: PathBuf,
    pub entries: Vec<DurableStateEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableStateEntry {
    pub source: PathBuf,
    pub payload: PathBuf,
    pub size: u64,
    pub sha256: String,
    pub mode: u32,
}

#[derive(Debug)]
pub struct DurableStateExport {
    pub manifest: DurableStateManifest,
    /// An earlier restore had been interrupted and was undone first.
    pub undid_interrupted_restore: bool,
}

#[derive(Debug)]
pub struct DurableStateRestore {
    pub manifest: DurableStateManifest,
    pub removed: usize,
    /// An earlier restore had been interrupted and was undone first.
    pub undid_interrupted_restore: bool,
    pub maintenance_warning: Option<String>,
}

/// What a verified restore is about to do to the live installation.
#[derive(Debug)]
pub struct RestorePreview {
    /// Live files the backup does not hold.
    pub removed: Vec<PathBuf>,
    /// How many live files are replaced by their copy in the backup.
    pub replaced: usize,
    /// An earlier restore had been interrupted and was undone first.
    pub undid_interrupted_restore: bool,
}

/// Everything a restore will do, written before it does any of it. How far it
/// got is read from the files themselves, so the plan is never rewritten: the
/// only later write sets `committed`.
#[derive(Debug, Serialize, Deserialize)]
struct RestoreJournal {
    /// Releases before format 2 rewrote the journal at every step and recorded
    /// no digests.
    #[serde(default = "first_journal_format")]
    format: u32,
    committed: bool,
    entries: Vec<RestoreJournalEntry>,
}

const fn first_journal_format() -> u32 {
    1
}

#[derive(Debug, Serialize, Deserialize)]
struct RestoreJournalEntry {
    target: PathBuf,
    /// Where the live file goes until the commit; `None` if there was none.
    prior: Option<PathBuf>,
    /// Where the restored file is prepared; `None` if the live file is only
    /// removed.
    staged: Option<PathBuf>,
    /// The content being restored, to tell it from a later change.
    #[serde(default)]
    restored: Option<FileDigest>,
    /// Format 1 only: the last step it recorded for this file.
    #[serde(default, skip_serializing)]
    phase: Option<String>,
}

impl RestoreJournalEntry {
    /// There was no file, and the restore put none there either.
    fn never_had_a_file(&self) -> bool {
        self.prior.is_none() && (self.staged.is_none() || self.phase.as_deref() == Some("planned"))
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct FileDigest {
    size: u64,
    sha256: String,
}

pub fn export_bundle(destination: &Path) -> Result<DurableStateExport> {
    ensure_supported_platform()?;
    let paths = InstallationPaths::resolve()?;
    let destination = &absolute_bundle_path("--output", destination)?;
    check_bundle_location("--output", destination, &paths)?;
    if destination.exists() {
        bail!(invalid(format!(
            "--output {}: already exists; name a new folder for the backup",
            destination.display()
        )));
    }
    let key = recovery_key(&paths, destination)?;
    let _locks = lock_for_recovery(&paths)?;
    let undid_interrupted_restore = recover_interrupted_restore(&paths)?;
    let export = || {
        create_new_bundle(destination)?;
        let result = sync_parent(destination)
            .and_then(|()| private_dir(&destination.join("payload")))
            .and_then(|()| export_locked(&paths, destination))
            .and_then(|manifest| {
                write_bundle_authentication(destination, &key)?;
                Ok(manifest)
            });
        if result.is_err() {
            drop(fs::remove_dir_all(destination));
        }
        result
    };
    let manifest = mention_undone_restore(undid_interrupted_restore, export())?;
    Ok(DurableStateExport {
        manifest,
        undid_interrupted_restore,
    })
}

/// Export and restore undo an interrupted restore before their own work, so
/// their failure must not hide that the live files changed.
fn mention_undone_restore<T>(undone: bool, result: Result<T>) -> Result<T> {
    if undone {
        result.context(
            "an earlier interrupted restore was undone first, so the installation is as it was before that restore; then this command failed",
        )
    } else {
        result
    }
}

fn absolute_bundle_path(option: &str, bundle: &Path) -> Result<PathBuf> {
    std::path::absolute(bundle).map_err(|error| path_input_error(option, bundle, error.into()))
}

/// Create the bundle directory itself, never adopting one that exists.
fn create_new_bundle(destination: &Path) -> Result<()> {
    ensure!(
        !destination.exists(),
        "backup destination already exists: {}",
        destination.display()
    );
    let parent = destination
        .parent()
        .context("backup destination has no parent directory")?;
    private_dir(parent)?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(destination)
        .with_context(|| format!("create backup destination {}", destination.display()))
}

/// The lifecycle and browser locks, also while an interrupted restore is
/// waiting to be settled.
fn lock_for_recovery(
    paths: &InstallationPaths,
) -> Result<(
    InstallationLifecycleLock,
    crate::installation::bridge_lock::RecoveryLease,
    Option<labby_browser::BrowserStorageLock>,
)> {
    let lifecycle = InstallationLifecycleLock::acquire_recovery(paths)?;
    let bridges = crate::installation::bridge_lock::RecoveryLease::acquire(paths)
        .context("local bridge durable state is still owned")?;
    let database = paths.root().join("browser/browser.db");
    let browser = labby_browser::BrowserStorageLock::acquire_existing(&database)
        .with_context(|| format!("lock browser storage {}", database.display()))?;
    Ok((lifecycle, bridges, browser))
}

fn durable_sources(paths: &InstallationPaths) -> Result<Vec<PathBuf>> {
    let mut sources = Vec::new();
    collect_files(paths.root(), paths.root(), &mut sources)?;
    add_external_sources(
        paths,
        sources,
        configured_external_files(paths, Unreadable::Refuse)?,
    )
}

fn durable_sources_with_external(
    paths: &InstallationPaths,
    external: Vec<PathBuf>,
) -> Result<Vec<PathBuf>> {
    let mut sources = Vec::new();
    collect_files(paths.root(), paths.root(), &mut sources)?;
    add_external_sources(paths, sources, external)
}

fn add_external_sources(
    paths: &InstallationPaths,
    mut sources: Vec<PathBuf>,
    external: Vec<PathBuf>,
) -> Result<Vec<PathBuf>> {
    for external in external {
        ensure!(
            !external
                .strip_prefix(paths.root())
                .is_ok_and(rolling_control_path),
            "configured durable state conflicts with rolling-update admission control"
        );
        if external.exists() && !external.starts_with(paths.root()) {
            validate_regular_source(&external)?;
            sources.push(external);
        }
    }
    sources.sort();
    sources.dedup();
    sources.retain(|source| *source != paths.lifecycle_lock());
    Ok(sources)
}

fn export_locked(paths: &InstallationPaths, destination: &Path) -> Result<DurableStateManifest> {
    let sources = durable_sources(paths)?;
    let mut entries = Vec::new();
    for (index, source) in sources.into_iter().enumerate() {
        let payload = PathBuf::from("payload").join(format!("{index:08}"));
        let target = destination.join(&payload);
        let (size, sha256, mode) = secure_copy_and_digest(&source, &target)?;
        entries.push(DurableStateEntry {
            source,
            payload,
            size,
            sha256,
            mode,
        });
    }
    let manifest = DurableStateManifest {
        manifest_version: MANIFEST_VERSION,
        labby_version: env!("CARGO_PKG_VERSION").to_owned(),
        installation_root: paths.root().to_path_buf(),
        entries,
    };
    write_private(
        &destination.join("manifest.json"),
        &serde_json::to_vec_pretty(&manifest)?,
    )?;
    verify_bundle_locked(destination, Some(paths.root()))?;
    Ok(manifest)
}

/// Check a bundle. The live installation is only locked, never changed.
pub fn verify_bundle(bundle: &Path) -> Result<DurableStateManifest> {
    ensure_supported_platform()?;
    let paths = InstallationPaths::resolve()?;
    let bundle = &absolute_bundle_path("--bundle", bundle)?;
    require_bundle(bundle)?;
    check_bundle_location("--bundle", bundle, &paths)?;
    let key = recovery_key(&paths, bundle)?;
    let _locks = lock_for_recovery(&paths)?;
    verify_bundle_authentication(bundle, &key)?;
    verify_bundle_locked(bundle, None)
}

fn verify_bundle_locked(
    bundle: &Path,
    expected_root: Option<&Path>,
) -> Result<DurableStateManifest> {
    reject_symlink_chain(bundle)?;
    validate_secure_metadata(bundle, &fs::symlink_metadata(bundle)?)?;
    validate_regular_source(&bundle.join("manifest.json"))?;
    let raw = fs::read(bundle.join("manifest.json")).context("read durable-state manifest")?;
    verify_manifest_payloads(bundle, expected_root, &raw)
}

fn verify_manifest_payloads(
    bundle: &Path,
    expected_root: Option<&Path>,
    raw: &[u8],
) -> Result<DurableStateManifest> {
    reject_symlink_chain(bundle)?;
    validate_secure_metadata(bundle, &fs::symlink_metadata(bundle)?)?;
    let canonical_payload_root = fs::canonicalize(bundle.join("payload"))?;
    let manifest: DurableStateManifest =
        serde_json::from_slice(raw).context("parse durable-state manifest")?;
    ensure!(
        manifest.manifest_version == MANIFEST_VERSION,
        "unsupported durable-state manifest version {}",
        manifest.manifest_version
    );
    ensure_version_compatible(&manifest.labby_version)?;
    if let Some(root) = expected_root {
        ensure!(
            manifest.installation_root == root,
            "manifest installation root changed during export"
        );
    }
    let mut seen = BTreeSet::new();
    let mut seen_payloads = BTreeSet::new();
    for entry in &manifest.entries {
        ensure!(
            entry.source.is_absolute(),
            "manifest source is not absolute"
        );
        ensure!(
            safe_relative(&entry.payload),
            "unsafe manifest payload path"
        );
        ensure!(
            seen.insert(entry.source.clone()),
            "duplicate manifest source"
        );
        ensure!(
            seen_payloads.insert(entry.payload.clone()),
            "duplicate manifest payload"
        );
        ensure!(
            entry.mode <= 0o777 && entry.mode & 0o022 == 0,
            "insecure manifest mode"
        );
        let payload = bundle.join(&entry.payload);
        validate_regular_source(&payload)?;
        ensure!(
            fs::canonicalize(&payload)?.starts_with(&canonical_payload_root),
            "payload escapes the bundle"
        );
        let (size, digest) = digest_file(&payload)?;
        ensure!(
            size == entry.size && digest == entry.sha256,
            "backup payload integrity mismatch for {}",
            entry.source.display()
        );
    }
    let mut actual_payloads = Vec::new();
    collect_files(bundle, &bundle.join("payload"), &mut actual_payloads)?;
    let actual_payloads: BTreeSet<PathBuf> = actual_payloads
        .into_iter()
        .map(|path| path.strip_prefix(bundle).map(Path::to_path_buf))
        .collect::<std::result::Result<_, _>>()?;
    ensure!(
        actual_payloads == seen_payloads,
        "bundle has missing or extra payload files"
    );
    Ok(manifest)
}

/// Non-secret, exact bundle reference from the rolling controller's private marker.
#[cfg(unix)]
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CandidateRecoveryReference {
    pub(crate) bundle: PathBuf,
    pub(crate) manifest_sha256: String,
    pub(crate) key_path: PathBuf,
}

/// Holds the same extra storage owners used by offline recovery. The daemon
/// already owns the installation lifecycle; never reacquire or bypass it.
#[cfg(unix)]
pub(crate) struct CandidateRecoveryProof {
    pub(crate) reference: CandidateRecoveryReference,
    root: PathBuf,
    storage_directories: BTreeSet<PathBuf>,
    covered_files: BTreeSet<PathBuf>,
    storage_started: std::sync::atomic::AtomicBool,
    storage_verified: std::sync::atomic::AtomicBool,
    owners: std::sync::Mutex<Option<CandidateRecoveryOwners>>,
}

#[cfg(unix)]
struct CandidateRecoveryOwners {
    _bridges: crate::installation::bridge_lock::RecoveryLease,
    _browser: Option<labby_browser::BrowserStorageLock>,
    config: crate::config::host_write::HostConfigLock,
    dotenv: crate::config::host_write::HostConfigLock,
}

#[cfg(unix)]
pub(crate) struct CandidateStorageQualification {
    owner: std::sync::Arc<CandidateRecoveryProof>,
    probe: crate::storage_health::CandidateStorageProbe,
}

#[cfg(unix)]
impl CandidateRecoveryProof {
    /// The server loaded configuration and environment before lifecycle
    /// acquisition. Ensure its selected startup generation is exactly the
    /// still-owned, authenticated file generation, without exposing contents.
    pub(crate) fn matches_startup_config(&self, config: &crate::config::LabConfig) -> Result<bool> {
        let owners = self
            .owners
            .lock()
            .map_err(|_| anyhow!("candidate recovery owner unavailable"))?;
        let owner = owners
            .as_ref()
            .context("candidate recovery owner unavailable")?;
        let checked = crate::config::load_toml_from_held_lock(&owner.config)?;
        Ok(
            serde_json::to_value(checked)? == serde_json::to_value(config)?
                && crate::config::candidate_dotenv_matches(owner.dotenv.path())?,
        )
    }

    /// Identity-bearing stores may not be newly created or redirected during
    /// candidate initialization. The exact existing canonical file must have
    /// been authenticated in the verified manifest.
    pub(crate) fn covers_existing_file(&self, path: &Path) -> bool {
        self.covered_files.contains(path)
    }

    pub(crate) fn owners_live(&self) -> bool {
        self.owners.lock().is_ok_and(|owners| owners.is_some())
    }

    /// Only called by the exact gate after durable marker retirement and
    /// immediately before admitting new requests/startup effects. The
    /// failed/uncertain marker path never releases these owners.
    pub(crate) fn release_owners(&self) -> bool {
        let Ok(mut owners) = self.owners.lock() else {
            return false;
        };
        let Some(owners) = owners.take() else {
            return false;
        };
        drop(owners);
        true
    }

    /// Probe each actual covered directory and an explicitly selected local
    /// Stash root. A missing/aliased/uncovered directory cannot qualify.
    pub(crate) fn start_storage(
        self: &std::sync::Arc<Self>,
        selected_stash: Option<&Path>,
    ) -> Result<CandidateStorageQualification> {
        use std::sync::atomic::Ordering;
        ensure!(
            !self.storage_started.swap(true, Ordering::AcqRel),
            "candidate storage observation was already attempted"
        );
        let mut directories = self.storage_directories.clone();
        if let Some(stash) = selected_stash {
            ensure!(
                stash.is_absolute() && stash.starts_with(&self.root),
                "selected File Stash storage is not covered by candidate recovery"
            );
            directories.insert(stash.to_path_buf());
        }
        let probe =
            crate::storage_health::CandidateStorageProbe::start(directories.into_iter().collect())?;
        Ok(CandidateStorageQualification {
            owner: self.clone(),
            probe,
        })
    }

    pub(crate) fn storage_verified(&self) -> bool {
        self.storage_verified
            .load(std::sync::atomic::Ordering::Acquire)
    }
}

#[cfg(unix)]
impl CandidateStorageQualification {
    /// A timeout is sticky. Retain this owner and actual probe through hold;
    /// a late OS observation never promotes the candidate.
    pub(crate) async fn observe(&mut self) -> bool {
        let verified = self.probe.observe().await.is_ok();
        if verified {
            self.owner
                .storage_verified
                .store(true, std::sync::atomic::Ordering::Release);
        }
        verified
    }
}

#[cfg(unix)]
pub(crate) fn verify_candidate_recovery(
    lifecycle: &InstallationLifecycleLock,
    reference: &CandidateRecoveryReference,
) -> Result<CandidateRecoveryProof> {
    ensure_supported_platform()?;
    let paths = lifecycle.paths();
    let bundle = &reference.bundle;
    require_bundle(bundle)?;
    check_bundle_location("rolling backup", bundle, paths)?;
    ensure!(
        bundle.is_absolute() && fs::canonicalize(bundle)? == *bundle,
        "candidate backup must be canonical"
    );
    let bridges = crate::installation::bridge_lock::RecoveryLease::acquire(paths)?;
    let browser = labby_browser::BrowserStorageLock::acquire_existing(
        &paths.root().join("browser/browser.db"),
    )?;
    // Config and dotenv writers already serialize on these exact host locks.
    // Use the held config reader below rather than recursively acquiring it.
    let config_lock = crate::config::host_write::HostConfigLock::acquire(&paths.config_toml())?;
    let dotenv_lock = crate::config::host_write::HostConfigLock::acquire(&paths.dotenv())?;
    let key = read_recovery_key(&reference.key_path, paths, bundle)?;
    let raw = authenticated_manifest(bundle, &key)?;
    ensure!(
        hex::encode(Sha256::digest(&raw)) == reference.manifest_sha256,
        "candidate backup manifest differs from controller proof"
    );
    let manifest = verify_manifest_payloads(bundle, Some(paths.root()), &raw)?;
    let external =
        configured_external_files_with_lock(paths, Unreadable::Refuse, Some(&config_lock))?;
    // Existing bundles may contain host lock placeholders. They are not
    // application data; the actual held inode is the synchronization proof.
    let config_control = paths.root().join("config.toml.lock");
    let dotenv_control = paths.root().join(".env.lock");
    let is_control = |path: &Path| path == config_control || path == dotenv_control;
    ensure!(
        !external.iter().any(|path| is_control(path)),
        "configured external durable state conflicts with host lock"
    );
    let mut storage_directories = BTreeSet::from([paths.root().to_path_buf()]);
    for source in external
        .iter()
        .chain(manifest.entries.iter().map(|entry| &entry.source))
    {
        if !is_control(source) {
            storage_directories.insert(
                source
                    .parent()
                    .context("covered storage missing parent")?
                    .to_path_buf(),
            );
        }
    }
    let sources = durable_sources_with_external(paths, external)?;
    let expected: BTreeSet<_> = manifest
        .entries
        .iter()
        .filter(|entry| !is_control(&entry.source))
        .map(|entry| &entry.source)
        .collect();
    ensure!(
        sources
            .iter()
            .filter(|path| !is_control(path))
            .collect::<BTreeSet<_>>()
            == expected,
        "candidate durable inventory differs from verified backup"
    );
    let covered_files = expected.into_iter().cloned().collect();
    for entry in manifest.entries {
        if is_control(&entry.source) {
            continue;
        }
        validate_regular_source(&entry.source)?;
        let (size, digest) = digest_file(&entry.source)?;
        ensure!(
            size == entry.size && digest == entry.sha256 && file_mode(&entry.source)? == entry.mode,
            "candidate durable state differs from verified backup"
        );
    }
    Ok(CandidateRecoveryProof {
        reference: reference.clone(),
        root: paths.root().to_path_buf(),
        storage_directories,
        covered_files,
        storage_started: std::sync::atomic::AtomicBool::new(false),
        storage_verified: std::sync::atomic::AtomicBool::new(false),
        owners: std::sync::Mutex::new(Some(CandidateRecoveryOwners {
            _bridges: bridges,
            _browser: browser,
            config: config_lock,
            dotenv: dotenv_lock,
        })),
    })
}

/// Restore a bundle. `confirm` sees what will happen after everything has been
/// verified and before anything is changed; its error stops the restore.
pub fn restore_bundle(
    bundle: &Path,
    confirm: &mut dyn FnMut(&RestorePreview) -> Result<()>,
) -> Result<DurableStateRestore> {
    ensure_supported_platform()?;
    let paths = InstallationPaths::resolve()?;
    let bundle = &absolute_bundle_path("--bundle", bundle)?;
    require_bundle(bundle)?;
    check_bundle_location("--bundle", bundle, &paths)?;
    let key = recovery_key(&paths, bundle)?;
    let _locks = lock_for_recovery(&paths)?;
    let undone = recover_interrupted_restore(&paths)?;
    let mut restore = || {
        verify_bundle_authentication(bundle, &key)?;
        restore_locked(
            &paths,
            bundle,
            &mut |mut preview| {
                preview.undid_interrupted_restore = undone;
                confirm(&preview)
            },
            &mut |path| fs::remove_file(path),
            &mut |_| Ok(()),
        )
    };
    let outcome = mention_undone_restore(undone, restore())?;
    Ok(DurableStateRestore {
        undid_interrupted_restore: undone,
        ..outcome
    })
}

/// Refuse a `--bundle` that is not a backup folder before the installation is
/// locked or an interrupted restore is reconciled.
fn require_bundle(bundle: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(bundle)
        .map_err(|error| path_input_error("--bundle", bundle, error.into()))?;
    // `check_bundle_location` refuses a link in its own words.
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    let is_backup = metadata.is_dir()
        && ["manifest.json", "manifest.hmac"]
            .iter()
            .all(|name| fs::symlink_metadata(bundle.join(name)).is_ok());
    if !is_backup {
        bail!(invalid(format!(
            "--bundle {}: not a backup folder written by `labby state export`, which holds manifest.json and manifest.hmac",
            bundle.display()
        )));
    }
    Ok(())
}

fn configured_recovery_key_path() -> Result<PathBuf> {
    Ok(std::env::var_os(RECOVERY_KEY_ENV)
        .map(PathBuf::from)
        .ok_or_else(|| {
            invalid(
                "LABBY_RECOVERY_KEY_PATH must name the separately stored recovery authentication key",
            )
        })?)
}

/// Metadata and an actual same-user open, without reading key contents. This
/// is an availability preflight; export revalidates before authenticating.
#[cfg(feature = "gateway")]
pub(crate) fn preflight_recovery_key() -> Result<()> {
    ensure_supported_platform()?;
    let paths = InstallationPaths::resolve()?;
    let path = configured_recovery_key_path()?;
    open_recovery_key(&path, &paths, None)
        .map(drop)
        .map_err(|error| path_input_error(RECOVERY_KEY_ENV, &path, error))
}

/// Read the key before the installation is locked, so an unusable setting is
/// refused while nothing has been changed.
fn recovery_key(paths: &InstallationPaths, bundle: &Path) -> Result<Vec<u8>> {
    let path = configured_recovery_key_path()?;
    read_recovery_key(&path, paths, bundle)
        .map_err(|error| path_input_error(RECOVERY_KEY_ENV, &path, error))
}

fn open_recovery_key(
    path: &Path,
    paths: &InstallationPaths,
    bundle: Option<&Path>,
) -> Result<fs::File> {
    ensure!(
        path.is_absolute(),
        "recovery authentication key path must be absolute"
    );
    validate_regular_source(path)?;
    let resolved = fs::canonicalize(path)?;
    let bundle = bundle
        .map(canonicalize_external_allow_missing)
        .transpose()?;
    ensure!(
        !resolved.starts_with(paths.root())
            && bundle
                .as_ref()
                .is_none_or(|bundle| !resolved.starts_with(bundle)),
        "recovery authentication key must be stored outside Labby state and the backup bundle"
    );
    // The opened descriptor is the same file actually used for HMAC. Check
    // its metadata and identity rather than reopening a mutable pathname.
    let expected = fs::symlink_metadata(&resolved)?;
    let opened = fs::File::open(&resolved).context("open recovery authentication key")?;
    let metadata = opened.metadata()?;
    ensure!(
        metadata.is_file(),
        "recovery authentication key is not a regular file"
    );
    validate_secure_metadata(&resolved, &metadata)?;
    validate_recovery_key_metadata(&resolved, &metadata)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        ensure!(
            expected.dev() == metadata.dev() && expected.ino() == metadata.ino(),
            "recovery authentication key changed during open"
        );
    }
    #[cfg(not(unix))]
    let _ = expected;
    ensure!(
        metadata.len() >= 32,
        "recovery authentication key must contain at least 32 bytes"
    );
    Ok(opened)
}

fn read_recovery_key(path: &Path, paths: &InstallationPaths, bundle: &Path) -> Result<Vec<u8>> {
    let mut opened = open_recovery_key(path, paths, Some(bundle))?;
    let mut key = Vec::new();
    opened
        .read_to_end(&mut key)
        .context("read recovery authentication key")?;
    ensure!(
        key.len() >= 32,
        "recovery authentication key must contain at least 32 bytes"
    );
    Ok(key)
}

fn write_bundle_authentication(bundle: &Path, key: &[u8]) -> Result<()> {
    let manifest = fs::read(bundle.join("manifest.json"))?;
    let tag = authentication_tag(key, &manifest)?;
    write_private(&bundle.join("manifest.hmac"), hex::encode(tag).as_bytes())?;
    sync_parent(&bundle.join("manifest.hmac"))
}

fn verify_bundle_authentication(bundle: &Path, key: &[u8]) -> Result<()> {
    authenticated_manifest(bundle, key).map(drop)
}

fn authenticated_manifest(bundle: &Path, key: &[u8]) -> Result<Vec<u8>> {
    validate_regular_source(&bundle.join("manifest.hmac"))?;
    let signature = fs::read_to_string(bundle.join("manifest.hmac"))?;
    let signature = hex::decode(signature.trim()).context("invalid recovery authentication tag")?;
    validate_regular_source(&bundle.join("manifest.json"))?;
    let manifest = fs::read(bundle.join("manifest.json"))?;
    verify_authentication(key, &manifest, &signature)?;
    Ok(manifest)
}

fn authentication_tag(key: &[u8], manifest: &[u8]) -> Result<Vec<u8>> {
    let mut mac = HmacSha256::new_from_slice(&key).context("initialize recovery authenticator")?;
    mac.update(&manifest);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn verify_authentication(key: &[u8], manifest: &[u8], signature: &[u8]) -> Result<()> {
    let mut mac = HmacSha256::new_from_slice(key).context("initialize recovery authenticator")?;
    mac.update(manifest);
    mac.verify_slice(&signature)
        .context("recovery authentication failed: wrong key or modified manifest")
}

#[cfg(test)]
fn restore_bundle_locked(paths: &InstallationPaths, bundle: &Path) -> Result<DurableStateRestore> {
    restore_bundle_locked_with_cleanup(paths, bundle, &mut |path| fs::remove_file(path))
}

#[cfg(test)]
fn restore_bundle_locked_with_cleanup(
    paths: &InstallationPaths,
    bundle: &Path,
    cleanup_file: &mut dyn FnMut(&Path) -> std::io::Result<()>,
) -> Result<DurableStateRestore> {
    restore_bundle_locked_with_hooks(paths, bundle, cleanup_file, &mut |_| Ok(()))
}

#[cfg(test)]
fn restore_bundle_locked_with_hooks(
    paths: &InstallationPaths,
    bundle: &Path,
    cleanup_file: &mut dyn FnMut(&Path) -> std::io::Result<()>,
    after_step: &mut dyn FnMut(&Path) -> Result<()>,
) -> Result<DurableStateRestore> {
    restore_locked(paths, bundle, &mut |_| Ok(()), cleanup_file, after_step)
}

/// `cleanup_file` removes staged, rollback and journal files; `after_step` runs
/// after every change to the file system. Tests make either of them fail.
fn restore_locked(
    paths: &InstallationPaths,
    bundle: &Path,
    confirm: &mut dyn FnMut(RestorePreview) -> Result<()>,
    cleanup_file: &mut dyn FnMut(&Path) -> std::io::Result<()>,
    after_step: &mut dyn FnMut(&Path) -> Result<()>,
) -> Result<DurableStateRestore> {
    let manifest = verify_bundle_locked(bundle, None)?;
    ensure!(
        manifest.installation_root == paths.root(),
        "backup targets a different installation root"
    );
    let mut external = configured_external_files(paths, Unreadable::Ignore)?;
    external.extend(external_files_configured_by_bundle(
        paths, bundle, &manifest,
    )?);
    let destinations = trusted_restore_destinations(paths, &manifest, &external)?;
    let (mut journal, sources) = plan_restore(paths, &manifest, &destinations, &external)?;
    let removed: Vec<PathBuf> = journal
        .entries
        .iter()
        .filter(|entry| entry.staged.is_none())
        .map(|entry| entry.target.clone())
        .rev()
        .collect();
    let removed_count = removed.len();
    let replaced = journal
        .entries
        .iter()
        .filter(|entry| entry.staged.is_some() && entry.prior.is_some())
        .count();
    confirm(RestorePreview {
        removed,
        replaced,
        undid_interrupted_restore: false,
    })?;

    persist_journal(paths, &journal)?;
    if let Err(error) = apply_restore(&journal, &sources, bundle, after_step) {
        return Err(
            match undo_restore(&mut journal, SystemTime::now(), cleanup_file, after_step)
                .and_then(|()| remove_journal(paths))
            {
                Ok(()) => error.context("restore failed; prior files rolled back"),
                Err(rollback) => {
                    anyhow!("restore failed: {error:#}; rollback was incomplete: {rollback:#}")
                }
            },
        );
    }
    journal.committed = true;
    persist_journal(paths, &journal)
        .context("the restored files are in place, but the commit could not be recorded; run the restore again")?;
    after_step(&paths.root().join(RESTORE_JOURNAL))?;
    let mut cleanup_failure_count = 0_usize;
    let mut touched = BTreeSet::new();
    for prior in journal
        .entries
        .iter()
        .filter_map(|entry| entry.prior.as_ref())
    {
        if cleanup_file(prior).is_err() {
            cleanup_failure_count += 1;
        }
        touched.extend(prior.parent().map(Path::to_path_buf));
        after_step(prior)?;
    }
    cleanup_failure_count += touched
        .iter()
        .filter(|directory| sync_directory(directory).is_err())
        .count();
    let journal_path = paths.root().join(RESTORE_JOURNAL);
    if cleanup_file(&journal_path).is_err() || sync_directory(paths.root()).is_err() {
        cleanup_failure_count += 1;
    }
    Ok(DurableStateRestore {
        manifest,
        removed: removed_count,
        undid_interrupted_restore: false,
        maintenance_warning: (cleanup_failure_count > 0).then(|| {
            format!(
                "restore committed, but {cleanup_failure_count} cleanup operation(s) failed; inspect the installation root for retained rollback or journal artifacts"
            )
        }),
    })
}

/// Work out every change of a restore without making any. The second value
/// holds, for each journal entry, the backup file that goes there.
fn plan_restore<'a>(
    paths: &InstallationPaths,
    manifest: &'a DurableStateManifest,
    destinations: &[PathBuf],
    external: &[PathBuf],
) -> Result<(RestoreJournal, Vec<Option<&'a DurableStateEntry>>)> {
    let transaction_id = format!("{}-{}", std::process::id(), ulid::Ulid::new());
    let beside = |target: &Path, purpose: &str| -> Result<PathBuf> {
        let name = target.file_name().context("state path has no name")?;
        let parent = target.parent().context("state path has no parent")?;
        Ok(parent.join(format!(
            ".{}.labby-{purpose}-{transaction_id}",
            name.to_string_lossy()
        )))
    };
    let mut plan = Vec::with_capacity(destinations.len());
    for (entry, target) in manifest.entries.iter().zip(destinations) {
        reject_symlink_chain(target)?;
        let live = lexists(target)?;
        if live {
            validate_regular_source(target)?;
        }
        plan.push((
            RestoreJournalEntry {
                target: target.clone(),
                prior: live.then(|| beside(target, "rollback")).transpose()?,
                staged: Some(beside(target, "restore")?),
                restored: Some(FileDigest {
                    size: entry.size,
                    sha256: entry.sha256.clone(),
                }),
                phase: None,
            },
            Some(entry),
        ));
    }
    let mut current = BTreeSet::new();
    let mut in_root = Vec::new();
    collect_files(paths.root(), paths.root(), &mut in_root)?;
    current.extend(in_root);
    // External SQLite sidecars are part of the same snapshot as the database.
    // Keeping a newer WAL beside a restored database can replay post-backup data.
    for path in external {
        if !path.starts_with(paths.root()) && lexists(path)? {
            validate_regular_source(path)?;
            current.insert(path.clone());
        }
    }
    for target in destinations {
        current.remove(target);
    }
    for target in current {
        plan.push((
            RestoreJournalEntry {
                prior: Some(beside(&target, "rollback")?),
                target,
                staged: None,
                restored: None,
                phase: None,
            },
            None,
        ));
    }
    let (mut entries, mut sources) = (Vec::new(), Vec::new());
    plan.sort_by(|(a, _), (b, _)| sidecars_first(a, b));
    for (entry, source) in plan {
        entries.push(entry);
        sources.push(source);
    }
    Ok((
        RestoreJournal {
            format: RESTORE_JOURNAL_FORMAT,
            committed: false,
            entries,
        },
        sources,
    ))
}

/// Descending by path, so `x.db-wal` is handled before `x.db` in either
/// direction: a database that a restore or its undo has settled never has a
/// write-ahead log that is still to be replaced.
fn sidecars_first(a: &RestoreJournalEntry, b: &RestoreJournalEntry) -> std::cmp::Ordering {
    b.target.cmp(&a.target)
}

fn apply_restore(
    journal: &RestoreJournal,
    sources: &[Option<&DurableStateEntry>],
    bundle: &Path,
    after_step: &mut dyn FnMut(&Path) -> Result<()>,
) -> Result<()> {
    let mut directories = BTreeSet::new();
    // The slow part changes no live file.
    for (entry, source) in journal.entries.iter().zip(sources) {
        let parent = entry.target.parent().context("state path has no parent")?;
        directories.insert(parent.to_path_buf());
        if let (Some(staged), Some(source)) = (&entry.staged, source) {
            let (size, sha256, _) = secure_copy_and_digest(&bundle.join(&source.payload), staged)?;
            ensure!(
                entry.restored == Some(FileDigest { size, sha256 }),
                "backup payload changed while it was being restored"
            );
            set_mode(staged, source.mode)?;
            after_step(staged)?;
        }
    }
    for entry in &journal.entries {
        if let Some(prior) = &entry.prior {
            fs::rename(&entry.target, prior)
                .with_context(|| format!("stage rollback for {}", entry.target.display()))?;
            after_step(prior)?;
        }
    }
    // Every original is safe under its rollback name before anything takes its
    // place.
    sync_directories(&directories)?;
    for entry in &journal.entries {
        if let Some(staged) = &entry.staged {
            ensure!(
                !lexists(&entry.target)?,
                "{} appeared while the restore was running",
                entry.target.display()
            );
            fs::rename(staged, &entry.target)
                .with_context(|| format!("atomically restore {}", entry.target.display()))?;
            after_step(&entry.target)?;
        }
    }
    sync_directories(&directories)
}

/// Put back every file an uncommitted restore moved, and remove what it added.
/// Refuses, changing nothing, when that would lose a later change. Safe to run
/// again after it was itself interrupted.
fn undo_restore(
    journal: &mut RestoreJournal,
    interrupted_at: SystemTime,
    cleanup_file: &mut dyn FnMut(&Path) -> std::io::Result<()>,
    after_step: &mut dyn FnMut(&Path) -> Result<()>,
) -> Result<()> {
    let changed = changed_since_interruption(journal, interrupted_at)?;
    ensure!(
        changed.is_empty(),
        "these files changed after a restore was interrupted, and undoing the restore would lose that, so nothing was done: {}. Where such a file existed before the restore, that copy is beside it, named .NAME.labby-rollback-ID. To go back to the state from before the restore, move the listed files out of the way and run this again. To keep the installation as it is now, remove {RESTORE_JOURNAL} from the installation root",
        list_paths(&changed)
    );
    journal.entries.sort_by(sidecars_first);
    let mut errors = Vec::new();
    let mut directories = BTreeSet::new();
    for entry in &journal.entries {
        let parent = entry.target.parent().context("state path has no parent")?;
        let undone = match &entry.prior {
            Some(prior) if lexists(prior)? => Some(fs::rename(prior, &entry.target)),
            // Not moved yet, or already put back: this is the original.
            Some(_) => None,
            None if !entry.never_had_a_file() && lexists(&entry.target)? => {
                Some(fs::remove_file(&entry.target))
            }
            None => None,
        };
        if let Some(result) = undone {
            directories.insert(parent.to_path_buf());
            match result {
                Ok(()) => after_step(&entry.target)?,
                Err(error) => errors.push(format!("undo {}: {error}", entry.target.display())),
            }
        }
        if let Some(staged) = &entry.staged
            && lexists(staged)?
        {
            directories.insert(parent.to_path_buf());
            match cleanup_file(staged) {
                Ok(()) => after_step(staged)?,
                Err(error) => errors.push(format!("remove staged {}: {error}", staged.display())),
            }
        }
    }
    if let Err(error) = sync_directories(&directories) {
        errors.push(format!("{error:#}"));
    }
    ensure!(errors.is_empty(), "{}", errors.join("; "));
    Ok(())
}

/// Files that hold something undoing the restore would lose.
fn changed_since_interruption(
    journal: &RestoreJournal,
    interrupted_at: SystemTime,
) -> Result<Vec<PathBuf>> {
    let planned: BTreeSet<&Path> = journal
        .entries
        .iter()
        .map(|entry| entry.target.as_path())
        .collect();
    let written_since =
        |metadata: &fs::Metadata| metadata.modified().is_ok_and(|at| at > interrupted_at);
    let mut changed = Vec::new();
    for entry in &journal.entries {
        let moved = entry.prior.as_deref().map(lexists).transpose()?;
        if moved == Some(false) || entry.never_had_a_file() {
            continue; // Undoing leaves this file alone.
        }
        let live = match fs::symlink_metadata(&entry.target) {
            Ok(metadata) => Some(metadata),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(metadata) = &live {
            let as_restored = metadata.is_file()
                && match (&entry.staged, &entry.restored) {
                    _ if metadata.len() == 0 => true,
                    (Some(_), Some(restored)) => {
                        let (size, sha256) = digest_file(&entry.target)?;
                        *restored == FileDigest { size, sha256 }
                    }
                    (Some(_), None) => !written_since(metadata),
                    // The restore puts nothing here.
                    (None, _) => false,
                };
            if !as_restored {
                changed.push(entry.target.clone());
            }
        }
        if moved.is_none() && live.is_none() {
            continue;
        }
        // A new log holds transactions of the live database that is about to
        // be replaced. One that was there before the restore has its own entry,
        // except in a format 1 journal.
        for suffix in ["-wal", "-journal"] {
            let log = with_suffix(&entry.target, suffix);
            if !planned.contains(log.as_path())
                && let Ok(metadata) = fs::symlink_metadata(&log)
                && metadata.len() > 0
                && (journal.format > 1 || written_since(&metadata))
            {
                changed.push(log);
            }
        }
    }
    changed.sort();
    Ok(changed)
}

/// For a message: the first of `paths`, and how many are left out.
pub(crate) fn list_paths(paths: &[PathBuf]) -> String {
    const SHOWN: usize = 20;
    let mut list = paths
        .iter()
        .take(SHOWN)
        // Quoted, with control characters escaped.
        .map(|path| format!("{:?}", path.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > SHOWN {
        list.push_str(&format!(" and {} more", paths.len() - SHOWN));
    }
    list
}

fn persist_journal(paths: &InstallationPaths, journal: &RestoreJournal) -> Result<()> {
    let draft = paths.root().join(RESTORE_JOURNAL_DRAFT);
    remove_if_present(&draft)?;
    write_private(&draft, &serde_json::to_vec(journal)?)
        .and_then(|()| Ok(fs::rename(&draft, paths.root().join(RESTORE_JOURNAL))?))
        .and_then(|()| sync_directory(paths.root()))
        .context("write the restore journal")
}

fn remove_journal(paths: &InstallationPaths) -> Result<()> {
    remove_if_present(&paths.root().join(RESTORE_JOURNAL_DRAFT))?;
    remove_if_present(&paths.root().join(RESTORE_JOURNAL))?;
    sync_directory(paths.root())
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Whether a restore was interrupted between its first change and its commit.
/// The live files are then a mix of two states that nothing may build on. A
/// journal that cannot be read counts, because it cannot say otherwise.
pub(crate) fn restore_is_unfinished(paths: &InstallationPaths) -> bool {
    #[derive(Deserialize)]
    struct Outcome {
        committed: bool,
    }
    let path = paths.root().join(RESTORE_JOURNAL);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        _ => !fs::read(&path).is_ok_and(|raw| {
            serde_json::from_slice::<Outcome>(&raw).is_ok_and(|outcome| outcome.committed)
        }),
    }
}

/// Settle what an earlier restore left: undo it, or finish its clean-up if it
/// had committed. True if live files were put back.
fn recover_interrupted_restore(paths: &InstallationPaths) -> Result<bool> {
    recover_interrupted_restore_with_hook(paths, &mut |_| Ok(()))
}

fn recover_interrupted_restore_with_hook(
    paths: &InstallationPaths,
    after_step: &mut dyn FnMut(&Path) -> Result<()>,
) -> Result<bool> {
    let journal_path = paths.root().join(RESTORE_JOURNAL);
    if !lexists(&journal_path)? {
        remove_if_present(&paths.root().join(RESTORE_JOURNAL_DRAFT))?;
        return Ok(false);
    }
    validate_regular_source(&journal_path)?;
    let interrupted_at = fs::metadata(&journal_path)?.modified()?;
    let mut journal: RestoreJournal = serde_json::from_slice(&fs::read(&journal_path)?)
        .with_context(|| format!("parse restore journal {}", journal_path.display()))?;
    ensure!(
        journal.format <= RESTORE_JOURNAL_FORMAT,
        "restore journal {} was written by a newer Labby; use that version to settle it",
        journal_path.display()
    );
    let external = external_files_of_interrupted_restore(paths, &journal)?;
    for entry in &journal.entries {
        // After the commit only the restore's own copies are touched.
        ensure!(
            entry.target.starts_with(paths.root())
                || journal.committed
                || external.contains(&entry.target),
            "restore journal contains an untrusted destination: {}. If it is this installation's auth database or key, set {AUTH_DATABASE_ENV} or {AUTH_KEY_ENV} to it and run this again",
            entry.target.display()
        );
        ensure!(
            entry.target != paths.root().join("browser/browser.db.lock"),
            "restore journal targets browser ownership lock"
        );
        ensure!(
            !entry
                .target
                .strip_prefix(paths.root())
                .is_ok_and(rolling_control_path),
            "restore journal targets rolling-update admission control"
        );
        if entry.target.starts_with(paths.root()) {
            reject_symlinks_below(paths.root(), &entry.target)?;
        } else {
            reject_symlink_chain(&entry.target)?;
        }
        for (artifact, purpose) in [(&entry.prior, "rollback"), (&entry.staged, "restore")] {
            if let Some(artifact) = artifact {
                ensure_artifact_of(&entry.target, artifact, purpose)?;
                reject_symlink_chain(artifact)?;
            }
        }
    }
    let undo = !journal.committed;
    let result = if undo {
        undo_restore(
            &mut journal,
            interrupted_at,
            &mut |path| fs::remove_file(path),
            after_step,
        )
    } else {
        finish_cleanup(&journal, after_step)
    };
    result.context("an interrupted restore could not be settled")?;
    remove_journal(paths)?;
    Ok(undo)
}

fn finish_cleanup(
    journal: &RestoreJournal,
    after_step: &mut dyn FnMut(&Path) -> Result<()>,
) -> Result<()> {
    let mut directories = BTreeSet::new();
    for entry in &journal.entries {
        for artifact in entry.prior.iter().chain(&entry.staged) {
            if lexists(artifact)? {
                remove_if_present(artifact)?;
                directories.extend(artifact.parent().map(Path::to_path_buf));
                after_step(artifact)?;
            }
        }
    }
    sync_directories(&directories)
}

/// A journal may only name the copies a restore itself makes.
fn ensure_artifact_of(target: &Path, artifact: &Path, purpose: &str) -> Result<()> {
    let name = target.file_name().context("journal target has no name")?;
    let prefix = format!(".{}.labby-{purpose}-", name.to_string_lossy());
    ensure!(
        artifact.parent() == target.parent()
            && artifact
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(&prefix)),
        "restore journal artifact escaped destination parent"
    );
    Ok(())
}

/// Whether anything, a dangling link included, is at `path`.
fn lexists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    name.into()
}

/// What to do with a config or dotenv file that cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unreadable {
    Refuse,
    /// Restore is how such a file is repaired, so it counts as absent.
    Ignore,
}

/// The auth files that may live outside the installation root.
#[derive(Debug, Default)]
struct AuthFiles {
    database: Option<PathBuf>,
    key: Option<PathBuf>,
}

impl AuthFiles {
    fn from_process() -> Self {
        let read = |name| std::env::var(name).ok().map(PathBuf::from);
        Self {
            database: read(AUTH_DATABASE_ENV),
            key: read(AUTH_KEY_ENV),
        }
    }

    fn from_dotenv(path: &Path, unreadable: Unreadable) -> Result<Self> {
        let mut files = Self::default();
        if !path.is_file() {
            return Ok(files);
        }
        let mut read = || -> Result<()> {
            let describe =
                |error| anyhow::anyhow!(labby_runtime::dotenv::describe_file_error(path, &error));
            for item in dotenvy::from_path_iter(path).map_err(describe)? {
                let (key, value) = item.map_err(describe)?;
                match key.as_str() {
                    AUTH_DATABASE_ENV => files.database = Some(value.into()),
                    AUTH_KEY_ENV => files.key = Some(value.into()),
                    _ => {}
                }
            }
            Ok(())
        };
        match read() {
            Err(error) if unreadable == Unreadable::Refuse => Err(error),
            _ => Ok(files),
        }
    }

    fn from_config(path: &Path, unreadable: Unreadable) -> Result<Self> {
        #[derive(Default, Deserialize)]
        struct Config {
            #[serde(default)]
            auth: Auth,
        }
        #[derive(Default, Deserialize)]
        struct Auth {
            sqlite_path: Option<PathBuf>,
            key_path: Option<PathBuf>,
        }
        if !path.is_file() {
            return Ok(Self::default());
        }
        let read = || -> Result<Config> {
            let raw = fs::read_to_string(path)?;
            // The parser's own message quotes the file.
            toml::from_str(&raw).map_err(|_| {
                anyhow::anyhow!(
                    labby_runtime::gateway_config::describe_config_parse_error::<Config>(&raw)
                        .unwrap_or_else(|| "invalid TOML".to_owned())
                )
            })
        };
        let config = match read() {
            Err(error) if unreadable == Unreadable::Refuse => {
                return Err(error).with_context(|| format!("read {}", path.display()));
            }
            config => config.unwrap_or_default(),
        };
        Ok(Self {
            database: config.auth.sqlite_path,
            key: config.auth.key_path,
        })
    }

    fn or(self, fallback: Self) -> Self {
        Self {
            database: self.database.or(fallback.database),
            key: self.key.or(fallback.key),
        }
    }

    /// Canonical paths, with the database's sidecars.
    fn resolve(self, unreadable: Unreadable) -> Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        if let Some(database) = &self.database {
            files.extend(["-wal", "-shm"].map(|suffix| with_suffix(database, suffix)));
        }
        files.extend(self.database);
        files.extend(self.key);
        if unreadable == Unreadable::Ignore {
            files.retain(|path| path.is_absolute());
        }
        let mut files = files
            .iter()
            .map(|path| {
                ensure!(
                    path.is_absolute(),
                    "configured external auth/key path must be absolute: {}",
                    path.display()
                );
                canonicalize_external_allow_missing(path)
            })
            .collect::<Result<Vec<_>>>()?;
        files.sort();
        files.dedup();
        Ok(files)
    }
}

fn configured_external_files(
    paths: &InstallationPaths,
    unreadable: Unreadable,
) -> Result<Vec<PathBuf>> {
    configured_external_files_with_lock(paths, unreadable, None)
}

fn configured_external_files_with_lock(
    paths: &InstallationPaths,
    unreadable: Unreadable,
    config_lock: Option<&crate::config::host_write::HostConfigLock>,
) -> Result<Vec<PathBuf>> {
    if paths.config_toml().is_file() {
        let config = match config_lock {
            Some(lock) => crate::config::load_toml_from_held_lock(lock),
            None => crate::config::load_toml(&[paths.config_toml()]),
        };
        match config {
            Ok(config) if config.file_stash.root.is_some() => {
                let stash_root = crate::config::file_stash_root_path(&config)?;
                ensure!(
                    stash_root.starts_with(paths.root()),
                    "backup of an externally configured File Stash root is unsupported; move file_stash.root under the Labby installation root before exporting"
                );
            }
            Err(error) if unreadable == Unreadable::Refuse => return Err(error),
            _ => {}
        }
    }
    AuthFiles::from_process()
        .or(AuthFiles::from_dotenv(&paths.dotenv(), unreadable)?)
        .or(AuthFiles::from_config(&paths.config_toml(), unreadable)?)
        .resolve(unreadable)
}

/// The external files the installation will have once `bundle` is restored,
/// read from the config and dotenv the bundle holds. Their digests are part of
/// the authenticated manifest.
fn external_files_configured_by_bundle(
    paths: &InstallationPaths,
    bundle: &Path,
    manifest: &DurableStateManifest,
) -> Result<Vec<PathBuf>> {
    let payload_of = |source: PathBuf| {
        manifest
            .entries
            .iter()
            .find(|entry| entry.source == source)
            .map(|entry| bundle.join(&entry.payload))
    };
    let mut files = AuthFiles::from_process();
    if let Some(dotenv) = payload_of(paths.dotenv()) {
        files = files.or(AuthFiles::from_dotenv(&dotenv, Unreadable::Ignore)?);
    }
    if let Some(config) = payload_of(paths.config_toml()) {
        files = files.or(AuthFiles::from_config(&config, Unreadable::Ignore)?);
    }
    files.resolve(Unreadable::Ignore)
}

/// Every external file the restore could have been given. The live config and
/// dotenv may themselves be moved or half restored, so their copies count too.
fn external_files_of_interrupted_restore(
    paths: &InstallationPaths,
    journal: &RestoreJournal,
) -> Result<BTreeSet<PathBuf>> {
    let mut dotenvs = vec![paths.dotenv()];
    let mut configs = vec![paths.config_toml()];
    for entry in &journal.entries {
        let copies = entry.prior.iter().chain(&entry.staged).cloned();
        if entry.target == paths.dotenv() {
            dotenvs.extend(copies);
        } else if entry.target == paths.config_toml() {
            configs.extend(copies);
        }
    }
    let mut named = vec![AuthFiles::from_process()];
    for dotenv in dotenvs {
        named.push(AuthFiles::from_dotenv(&dotenv, Unreadable::Ignore)?);
    }
    for config in configs {
        named.push(AuthFiles::from_config(&config, Unreadable::Ignore)?);
    }
    let mut files = BTreeSet::new();
    for auth in named {
        files.extend(auth.resolve(Unreadable::Ignore)?);
    }
    Ok(files)
}

/// Refuse the bundle folder that `option` names when it is, or leads into, the
/// installation root.
fn check_bundle_location(option: &str, bundle: &Path, paths: &InstallationPaths) -> Result<()> {
    ensure_bundle_outside_installation_root(bundle, paths)
        .map_err(|error| path_input_error(option, bundle, error))
}

fn ensure_bundle_outside_installation_root(bundle: &Path, paths: &InstallationPaths) -> Result<()> {
    reject_symlink_chain(bundle)?;
    // Already canonical, and absent on a host that is being restored.
    let root = paths.root();
    let absolute = if bundle.is_absolute() {
        bundle.to_path_buf()
    } else {
        std::env::current_dir()?.join(bundle)
    };
    let mut cursor = absolute.as_path();
    let mut missing = Vec::new();
    while !cursor.exists() {
        missing.push(cursor.file_name().context("bundle path has no file name")?);
        cursor = cursor
            .parent()
            .context("bundle path has no existing ancestor")?;
    }
    let mut resolved = fs::canonicalize(cursor).context("canonicalize bundle ancestor")?;
    for component in missing.into_iter().rev() {
        resolved.push(component);
    }
    ensure!(
        !resolved.starts_with(root),
        "backup bundle must be stored outside the Labby installation root"
    );
    Ok(())
}

fn canonicalize_external_allow_missing(path: &Path) -> Result<PathBuf> {
    let mut existing = path;
    let mut missing = Vec::new();
    while !existing.exists() {
        missing.push(
            existing
                .file_name()
                .context("external state path has no name")?,
        );
        existing = existing
            .parent()
            .context("external state path has no parent")?;
    }
    let mut resolved = fs::canonicalize(existing)?;
    resolved.extend(missing.into_iter().rev());
    Ok(resolved)
}

fn trusted_restore_destinations(
    paths: &InstallationPaths,
    manifest: &DurableStateManifest,
    external: &[PathBuf],
) -> Result<Vec<PathBuf>> {
    let allowed_external: BTreeSet<_> = external.iter().cloned().collect();
    let mut destinations = Vec::with_capacity(manifest.entries.len());
    for entry in &manifest.entries {
        let destination = if let Ok(relative) =
            entry.source.strip_prefix(&manifest.installation_root)
        {
            ensure!(
                safe_relative(relative)
                    && relative != Path::new("browser/browser.db.lock")
                    && !rolling_control_path(relative),
                "unsafe installation-relative restore path"
            );
            paths.root().join(relative)
        } else {
            ensure!(
                allowed_external.contains(&entry.source),
                "manifest targets an unconfigured external state path: {}. If it is this installation's auth database or key, set {AUTH_DATABASE_ENV} or {AUTH_KEY_ENV} to it and restore again",
                entry.source.display()
            );
            entry.source.clone()
        };
        ensure!(
            !destination
                .strip_prefix(paths.root())
                .is_ok_and(rolling_control_path),
            "restore destination targets rolling-update admission control"
        );
        if destination.starts_with(paths.root()) {
            reject_symlinks_below(paths.root(), &destination)?;
        }
        destinations.push(destination);
    }
    let mut sorted = destinations.clone();
    sorted.sort();
    for pair in sorted.windows(2) {
        ensure!(
            pair[0] != pair[1] && !pair[1].starts_with(&pair[0]),
            "restore destination collision"
        );
    }
    Ok(destinations)
}

fn collect_files(root: &Path, path: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(path).with_context(|| format!("read {}", path.display()))? {
        let path = entry?.path();
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            !metadata.file_type().is_symlink(),
            "durable state contains symlink: {}",
            path.display()
        );
        let relative = path.strip_prefix(root)?;
        // The local drain socket and quarantine fence are control-plane state,
        // not durable data. A stopped/crashed daemon may leave a stale socket.
        // Never export, remove or restore those exact reserved paths.
        if rolling_control_path(relative) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
                let correct_kind = if relative == Path::new("rolling-update.sock") {
                    metadata.file_type().is_socket()
                } else {
                    metadata.is_file() && metadata.nlink() == 1
                };
                ensure!(
                    correct_kind
                        && metadata.uid() == nix::unistd::Uid::effective().as_raw()
                        && metadata.mode() & 0o077 == 0,
                    "insecure rolling-update control path"
                );
                continue;
            }
            #[cfg(not(unix))]
            bail!("rolling-update control path is unsupported on this platform");
        }
        if metadata.is_dir() {
            validate_secure_metadata(&path, &metadata)?;
            if !is_recreated(relative) {
                collect_files(root, &path, out)?;
            }
        } else {
            validate_regular_source(&path)?;
            if relative != Path::new("lifecycle.lock")
                && relative != Path::new("browser/browser.db.lock")
                && relative != Path::new(RESTORE_JOURNAL)
                && relative != Path::new(RESTORE_JOURNAL_DRAFT)
            {
                out.push(path);
            }
        }
    }
    Ok(())
}

fn rolling_control_path(relative: &Path) -> bool {
    relative == Path::new("rolling-update.sock")
        || relative == Path::new("rolling-update-quarantine.json")
        || relative == Path::new(crate::installation::bridge_lock::ADMISSION_FILE)
        || relative == Path::new(crate::installation::bridge_lock::STORE_FILE)
        || relative == Path::new(crate::installation::bridge_lock::LOCAL_CLI_FILE)
}

/// Folders whose content is not durable state: agents' working files, logs, and
/// caches that are built again. They can hold the links that durable state
/// refuses, so export and restore leave them alone.
fn is_recreated(relative: &Path) -> bool {
    relative == Path::new(AGENT_WORKSPACES)
        || relative == Path::new(SKILL_SOURCES)
        || relative == Path::new(LOGS)
        // Each Codex account's home has a `tmp` with links to helper programs,
        // and a `.tmp` with a checkout of the plugins Codex offers.
        || relative
            .strip_prefix("agent-host/codex")
            .is_ok_and(|home| {
                let folder = home.file_name().and_then(std::ffi::OsStr::to_str);
                home.components().count() == 2 && matches!(folder, Some("tmp" | ".tmp"))
            })
}

fn validate_regular_source(path: &Path) -> Result<()> {
    reject_symlink_chain(path)?;
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "not a regular file: {}",
        path.display()
    );
    validate_secure_metadata(path, &metadata)
}
fn validate_secure_metadata(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        ensure!(
            metadata.mode() & 0o022 == 0,
            "insecure group/world-writable state: {}",
            path.display()
        );
        ensure!(
            !metadata.is_file() || metadata.nlink() == 1,
            "hard-linked durable state rejected: {}",
            path.display()
        );
    }
    #[cfg(not(unix))]
    let _ = (path, metadata);
    Ok(())
}

fn validate_recovery_key_metadata(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        ensure!(
            metadata.uid() == nix::unistd::Uid::effective().as_raw()
                && metadata.mode().trailing_zeros() >= 6,
            "recovery authentication key must be an owner-only file owned by the current user: {}",
            path.display()
        );
    }
    #[cfg(not(unix))]
    let _ = (path, metadata);
    Ok(())
}
fn reject_symlink_chain(path: &Path) -> Result<()> {
    let mut components = path.components();
    let mut current = if path.is_absolute() {
        let root = components.next().context("absolute path has no root")?;
        let first = components
            .next()
            .context("path must extend beyond the platform root")?;
        let mut platform_prefix = PathBuf::from(root.as_os_str());
        platform_prefix.push(first.as_os_str());
        fs::canonicalize(platform_prefix)?
    } else {
        fs::canonicalize(".")?
    };
    for component in components {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                bail!("symlink path rejected: {}", current.display());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn reject_symlinks_below(anchor: &Path, path: &Path) -> Result<()> {
    let relative = path
        .strip_prefix(anchor)
        .context("path is outside trusted anchor")?;
    let mut current = anchor.to_path_buf();
    reject_symlink_chain(&current)?;
    for component in relative.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                bail!("symlink path rejected: {}", current.display());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
fn safe_relative(path: &Path) -> bool {
    !path.is_absolute() && path.components().all(|c| matches!(c, Component::Normal(_)))
}
fn digest_file(path: &Path) -> Result<(u64, String)> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; 65_536];
    let mut size = 0;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((size, hex::encode(hash.finalize())))
}
fn secure_copy_and_digest(source: &Path, target: &Path) -> Result<(u64, String, u32)> {
    validate_regular_source(source)?;
    if let Some(parent) = target.parent() {
        private_dir(parent)?;
    }
    let mut input = fs::File::open(source)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut output = options.open(target)?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    let mut size = 0;
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        output.write_all(&buffer[..n])?;
        hash.update(&buffer[..n]);
        size += n as u64;
    }
    output.sync_all()?;
    let mode = file_mode(source)?;
    Ok((size, hex::encode(hash.finalize()), mode))
}
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}
fn private_dir(path: &Path) -> Result<()> {
    reject_symlink_chain(path)?;
    if path.exists() {
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_dir() && !metadata.file_type().is_symlink(),
            "unsafe directory: {}",
            path.display()
        );
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)?;
    sync_parent(path)?;
    Ok(())
}
#[cfg(unix)]
fn file_mode(path: &Path) -> Result<u32> {
    use std::os::unix::fs::MetadataExt as _;
    Ok(fs::metadata(path)?.mode() & 0o777)
}
#[cfg(not(unix))]
fn file_mode(_: &Path) -> Result<u32> {
    Ok(0)
}
#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))?;
    Ok(())
}
#[cfg(not(unix))]
fn set_mode(_: &Path, _: u32) -> Result<()> {
    Ok(())
}
fn ensure_version_compatible(producer: &str) -> Result<()> {
    ensure_compatible(producer, env!("CARGO_PKG_VERSION"))
}

fn ensure_compatible(producer: &str, current: &str) -> Result<()> {
    let version = crate::self_update::version(producer).context("invalid backup Labby version")?;
    let running = crate::self_update::version(current)?;
    ensure!(
        version.base[0] == running.base[0] && !crate::self_update::newer(version, running),
        "backup was created by incompatible Labby {producer}; this is Labby {current}"
    );
    Ok(())
}

#[cfg(windows)]
fn ensure_supported_platform() -> Result<()> {
    bail!(
        "durable-state recovery is unavailable on Windows until owner-only ACL enforcement is implemented"
    )
}

#[cfg(not(windows))]
fn ensure_supported_platform() -> Result<()> {
    Ok(())
}

fn sync_parent(path: &Path) -> Result<()> {
    sync_directory(path.parent().context("path has no parent directory")?)
}

fn sync_directories(directories: &BTreeSet<PathBuf>) -> Result<()> {
    directories
        .iter()
        .try_for_each(|directory| sync_directory(directory))
}

fn sync_directory(directory: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(directory)
        .and_then(|directory| directory.sync_all())
        .with_context(|| format!("sync directory {}", directory.display()))?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

#[cfg(test)]
mod tests;

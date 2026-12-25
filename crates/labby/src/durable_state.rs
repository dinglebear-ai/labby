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

use crate::installation::{InstallationLifecycleLock, InstallationPaths};

const MANIFEST_VERSION: u32 = 1;
const RECOVERY_KEY_ENV: &str = "LABBY_RECOVERY_KEY_PATH";
/// Agent sessions' working folders, relative to the installation root. They
/// hold whatever an agent builds, links included, and are not durable state.
const AGENT_WORKSPACES: &str = "agent-host/workspaces";
/// The git skill source cache, fetched again from the configured sources.
const SKILL_SOURCES: &str = "skill-sources";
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
    let destination = &absolute_bundle_path(destination)?;
    ensure_bundle_outside_installation_root(destination, &paths)?;
    let _locks = lock_for_recovery(&paths)?;
    let undid_interrupted_restore = recover_interrupted_restore(&paths)?;
    let export = || {
        create_new_bundle(destination)?;
        let result = sync_parent(destination)
            .and_then(|()| private_dir(&destination.join("payload")))
            .and_then(|()| export_locked(&paths, destination))
            .and_then(|manifest| {
                write_bundle_authentication(destination, &paths)?;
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

fn absolute_bundle_path(bundle: &Path) -> Result<PathBuf> {
    std::path::absolute(bundle).context("bundle path is not usable")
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
    Option<labby_browser::BrowserStorageLock>,
)> {
    let lifecycle = InstallationLifecycleLock::acquire_recovery(paths)?;
    let database = paths.root().join("browser/browser.db");
    let browser = labby_browser::BrowserStorageLock::acquire_existing(&database)
        .with_context(|| format!("lock browser storage {}", database.display()))?;
    Ok((lifecycle, browser))
}

fn export_locked(paths: &InstallationPaths, destination: &Path) -> Result<DurableStateManifest> {
    let mut sources = Vec::new();
    collect_files(paths.root(), paths.root(), &mut sources)?;
    for external in configured_external_files(paths, Unreadable::Refuse)? {
        if external.exists() && !external.starts_with(paths.root()) {
            validate_regular_source(&external)?;
            sources.push(external);
        }
    }
    sources.sort();
    sources.dedup();
    let mut entries = Vec::new();
    for (index, source) in sources.into_iter().enumerate() {
        if source == paths.lifecycle_lock() {
            continue;
        }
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
    let bundle = &absolute_bundle_path(bundle)?;
    ensure_bundle_outside_installation_root(bundle, &paths)?;
    let _locks = lock_for_recovery(&paths)?;
    verify_bundle_authentication(bundle, &paths)?;
    verify_bundle_locked(bundle, None)
}

fn verify_bundle_locked(
    bundle: &Path,
    expected_root: Option<&Path>,
) -> Result<DurableStateManifest> {
    reject_symlink_chain(bundle)?;
    validate_secure_metadata(bundle, &fs::symlink_metadata(bundle)?)?;
    validate_regular_source(&bundle.join("manifest.json"))?;
    let canonical_payload_root = fs::canonicalize(bundle.join("payload"))?;
    let raw = fs::read(bundle.join("manifest.json")).context("read durable-state manifest")?;
    let manifest: DurableStateManifest =
        serde_json::from_slice(&raw).context("parse durable-state manifest")?;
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

/// Restore a bundle. `confirm` sees what will happen after everything has been
/// verified and before anything is changed; its error stops the restore.
pub fn restore_bundle(
    bundle: &Path,
    confirm: &mut dyn FnMut(&RestorePreview) -> Result<()>,
) -> Result<DurableStateRestore> {
    ensure_supported_platform()?;
    let paths = InstallationPaths::resolve()?;
    let bundle = &absolute_bundle_path(bundle)?;
    ensure_bundle_outside_installation_root(bundle, &paths)?;
    let _locks = lock_for_recovery(&paths)?;
    let undone = recover_interrupted_restore(&paths)?;
    let mut restore = || {
        verify_bundle_authentication(bundle, &paths)?;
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

fn recovery_key(paths: &InstallationPaths, bundle: &Path) -> Result<Vec<u8>> {
    let path = std::env::var_os(RECOVERY_KEY_ENV)
        .map(PathBuf::from)
        .context(
            "LABBY_RECOVERY_KEY_PATH must name the separately stored recovery authentication key",
        )?;
    ensure!(
        path.is_absolute(),
        "recovery authentication key path must be absolute"
    );
    ensure!(
        !path.starts_with(paths.root()) && !path.starts_with(bundle),
        "recovery authentication key must be stored outside Labby state and the backup bundle"
    );
    validate_regular_source(&path)?;
    validate_recovery_key_metadata(&path)?;
    let key = fs::read(&path).context("read recovery authentication key")?;
    ensure!(
        key.len() >= 32,
        "recovery authentication key must contain at least 32 bytes"
    );
    Ok(key)
}

fn write_bundle_authentication(bundle: &Path, paths: &InstallationPaths) -> Result<()> {
    let key = recovery_key(paths, bundle)?;
    let manifest = fs::read(bundle.join("manifest.json"))?;
    let tag = authentication_tag(&key, &manifest)?;
    write_private(&bundle.join("manifest.hmac"), hex::encode(tag).as_bytes())?;
    sync_parent(&bundle.join("manifest.hmac"))
}

fn verify_bundle_authentication(bundle: &Path, paths: &InstallationPaths) -> Result<()> {
    let key = recovery_key(paths, bundle)?;
    validate_regular_source(&bundle.join("manifest.hmac"))?;
    let signature = fs::read_to_string(bundle.join("manifest.hmac"))?;
    let signature = hex::decode(signature.trim()).context("invalid recovery authentication tag")?;
    let manifest = fs::read(bundle.join("manifest.json"))?;
    verify_authentication(&key, &manifest, &signature)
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
        .map(|path| format!("{path:?}"))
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
            // The error names the line, never what the file holds.
            let describe = |error| {
                anyhow::anyhow!(labby_runtime::dotenv::describe_file_error(path, &error))
            };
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
            Err(error) if unreadable == Unreadable::Refuse => {
                Err(error).with_context(|| format!("read {}", path.display()))
            }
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
        let read = || -> Result<Config> { Ok(toml::from_str(&fs::read_to_string(path)?)?) };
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
    if paths.config_toml().is_file() {
        match crate::config::load_toml(&[paths.config_toml()]) {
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
                safe_relative(relative) && relative != Path::new("browser/browser.db.lock"),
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
        if metadata.is_dir() {
            validate_secure_metadata(&path, &metadata)?;
            if !is_recreated(path.strip_prefix(root)?) {
                collect_files(root, &path, out)?;
            }
        } else {
            validate_regular_source(&path)?;
            let relative = path.strip_prefix(root)?;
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

/// Folders whose content is not durable state: agents' working files, and
/// caches that are built again. They can hold the links that durable state
/// refuses, so export and restore leave them alone.
fn is_recreated(relative: &Path) -> bool {
    relative == Path::new(AGENT_WORKSPACES)
        || relative == Path::new(SKILL_SOURCES)
        // Each Codex account's home has a `tmp` with links to helper programs.
        || relative
            .strip_prefix("agent-host/codex")
            .is_ok_and(|home| home.components().count() == 2 && home.ends_with("tmp"))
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

fn validate_recovery_key_metadata(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.uid() == nix::unistd::Uid::effective().as_raw()
                && metadata.mode().trailing_zeros() >= 6,
            "recovery authentication key must be an owner-only file owned by the current user: {}",
            path.display()
        );
    }
    #[cfg(not(unix))]
    let _ = path;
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
mod tests {
    use super::*;

    fn rewrite_manifest(bundle: &Path, mutate: impl FnOnce(&mut DurableStateManifest)) {
        let path = bundle.join("manifest.json");
        let mut manifest: DurableStateManifest =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        mutate(&mut manifest);
        fs::write(path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    }

    #[test]
    fn external_file_discovery_ignores_unrelated_dotenv_values() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        let external_db = temp.path().join("auth.db");
        write_private(&external_db, b"auth").unwrap();
        write_private(
            &root.join(".env"),
            format!(
                "LABBY_BIND_ADDR=127.0.0.1:3030\nUNRELATED_ABSOLUTE='{}'\nLABBY_AUTH_SQLITE_PATH='{}'\n",
                temp.path().join("unrelated").display(),
                external_db.display()
            )
            .as_bytes(),
        )
        .unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();

        let files = configured_external_files(&paths, Unreadable::Refuse).unwrap();

        assert!(files.contains(&fs::canonicalize(&external_db).unwrap()));
        assert!(!files.contains(&temp.path().join("unrelated")));
    }

    #[cfg(unix)]
    #[test]
    fn bundle_location_rejects_direct_and_symlinked_installation_descendants() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let direct = root.join("backup");
        assert!(
            ensure_bundle_outside_installation_root(&direct, &paths)
                .unwrap_err()
                .to_string()
                .contains("outside")
        );

        let alias = temp.path().join("installation-alias");
        symlink(&root, &alias).unwrap();
        assert!(ensure_bundle_outside_installation_root(&alias.join("backup"), &paths).is_err());
        ensure_bundle_outside_installation_root(&temp.path().join("backup"), &paths).unwrap();
    }

    #[test]
    fn browser_ownership_lock_is_neither_exported_nor_restorable() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        private_dir(&root.join("browser")).unwrap();
        let lock = root.join("browser/browser.db.lock");
        write_private(&lock, b"owner").unwrap();
        let mut files = Vec::new();
        collect_files(&root, &root, &mut files).unwrap();
        assert!(!files.contains(&lock));
        let paths = InstallationPaths::from_root(&root).unwrap();
        let manifest = DurableStateManifest {
            manifest_version: MANIFEST_VERSION,
            labby_version: env!("CARGO_PKG_VERSION").to_string(),
            installation_root: root.clone(),
            entries: vec![DurableStateEntry {
                source: lock,
                payload: PathBuf::from("payload/lock"),
                size: 5,
                sha256: String::new(),
                mode: 0o600,
            }],
        };
        assert!(trusted_restore_destinations(&paths, &manifest, &[]).is_err());
    }

    #[test]
    fn full_state_and_external_auth_files_round_trip_with_integrity() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        let external_db = temp.path().join("external-auth.db");
        let external_key = temp.path().join("external-auth.pem");
        write_private(&external_db, b"auth-v1").unwrap();
        write_private(&external_key, b"key-v1").unwrap();
        write_private(&root.join("state.db"), b"state-v1").unwrap();
        private_dir(&root.join("snippets")).unwrap();
        write_private(&root.join("snippets/operator.ts"), b"durable").unwrap();
        let config = format!(
            "config_version = 1\n[auth]\nsqlite_path = {:?}\nkey_path = {:?}\n",
            external_db.display().to_string(),
            external_key.display().to_string()
        );
        write_private(&root.join("config.toml"), config.as_bytes()).unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let _lock = InstallationLifecycleLock::acquire_offline(&paths).unwrap();
        let bundle = temp.path().join("backup");
        private_dir(&bundle).unwrap();
        private_dir(&bundle.join("payload")).unwrap();
        let manifest = export_locked(&paths, &bundle).unwrap();
        assert!(
            manifest
                .entries
                .iter()
                .any(|entry| entry.source == fs::canonicalize(&external_db).unwrap())
        );
        assert!(
            !manifest
                .entries
                .iter()
                .any(|entry| entry.source == paths.lifecycle_lock())
        );

        fs::write(root.join("state.db"), b"broken").unwrap();
        fs::write(&external_db, b"broken").unwrap();
        let external_wal = external_db.with_extension("db-wal");
        let external_shm = external_db.with_extension("db-shm");
        write_private(&external_wal, b"post-backup WAL").unwrap();
        write_private(&external_shm, b"post-backup shared memory").unwrap();
        write_private(&root.join("post-backup"), b"remove-me").unwrap();
        restore_bundle_locked(&paths, &bundle).unwrap();
        assert_eq!(fs::read(root.join("state.db")).unwrap(), b"state-v1");
        assert_eq!(fs::read(external_db).unwrap(), b"auth-v1");
        assert!(!root.join("post-backup").exists());
        assert!(!external_wal.exists());
        assert!(!external_shm.exists());

        let payload = bundle.join(&manifest.entries[0].payload);
        fs::write(payload, b"tampered").unwrap();
        assert!(
            verify_bundle_locked(&bundle, None)
                .unwrap_err()
                .to_string()
                .contains("integrity mismatch")
        );
    }

    #[cfg(unix)]
    #[test]
    fn agent_session_folders_are_left_out_of_export_and_kept_by_restore() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root.join("agent-host")).unwrap();
        write_private(&root.join("agent-host/sessions.sqlite3"), b"index-v1").unwrap();
        let project = root.join("agent-host/workspaces/61");
        private_dir(&project.join("node_modules/.bin")).unwrap();
        let link = project.join("node_modules/.bin/x");
        symlink("../x.js", &link).unwrap();
        write_private(&project.join("main.rs"), b"before").unwrap();
        fs::hard_link(project.join("main.rs"), project.join("copy.rs")).unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let bundle = temp.path().join("backup");
        private_dir(&bundle.join("payload")).unwrap();

        let manifest = export_locked(&paths, &bundle).unwrap();
        let sources: Vec<_> = manifest.entries.iter().map(|entry| &entry.source).collect();
        assert_eq!(sources, [&root.join("agent-host/sessions.sqlite3")]);

        // Restore puts the index back and leaves live agent files alone,
        // including ones written after the backup.
        fs::write(root.join("agent-host/sessions.sqlite3"), b"broken").unwrap();
        fs::write(project.join("main.rs"), b"after").unwrap();
        restore_bundle_locked(&paths, &bundle).unwrap();
        assert_eq!(
            fs::read(root.join("agent-host/sessions.sqlite3")).unwrap(),
            b"index-v1"
        );
        assert_eq!(fs::read(project.join("main.rs")).unwrap(), b"after");
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("../x.js"));

        // Only that folder is left out: a link beside it, or in its place, is
        // refused and not followed.
        let beside = root.join("agent-host/link");
        symlink(&project, &beside).unwrap();
        let mut files = Vec::new();
        assert!(collect_files(&root, &root, &mut files).is_err());
        fs::remove_file(&beside).unwrap();
        fs::rename(
            root.join("agent-host/workspaces"),
            temp.path().join("moved"),
        )
        .unwrap();
        symlink(
            temp.path().join("moved"),
            root.join("agent-host/workspaces"),
        )
        .unwrap();
        let error = collect_files(&root, &root, &mut files).unwrap_err();
        assert!(error.to_string().contains("symlink"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn export_rejects_symlinked_state() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        write_private(&temp.path().join("secret"), b"secret").unwrap();
        symlink(temp.path().join("secret"), root.join("escape")).unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let bundle = temp.path().join("backup");
        private_dir(&bundle).unwrap();
        private_dir(&bundle.join("payload")).unwrap();
        assert!(
            export_locked(&paths, &bundle)
                .unwrap_err()
                .to_string()
                .contains("symlink")
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_ancestor_chain() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let actual = temp.path().join("actual");
        private_dir(&actual).unwrap();
        write_private(&actual.join("key"), &[7_u8; 32]).unwrap();
        let linked = temp.path().join("linked");
        symlink(&actual, &linked).unwrap();
        let error = reject_symlink_chain(&linked.join("key")).unwrap_err();
        assert!(error.to_string().contains("symlink path rejected"));
    }

    #[test]
    fn verification_rejects_schema_integrity_mode_and_payload_set_drift() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        write_private(&root.join("state"), b"value").unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let make = |name: &str| {
            let bundle = temp.path().join(name);
            private_dir(&bundle).unwrap();
            private_dir(&bundle.join("payload")).unwrap();
            export_locked(&paths, &bundle).unwrap();
            bundle
        };
        let schema = make("schema");
        rewrite_manifest(&schema, |m| m.manifest_version += 1);
        assert!(
            verify_bundle_locked(&schema, None)
                .unwrap_err()
                .to_string()
                .contains("unsupported")
        );
        let size = make("size");
        rewrite_manifest(&size, |m| m.entries[0].size += 1);
        assert!(
            verify_bundle_locked(&size, None)
                .unwrap_err()
                .to_string()
                .contains("integrity mismatch")
        );
        let mode = make("mode");
        rewrite_manifest(&mode, |m| m.entries[0].mode = 0o666);
        assert!(
            verify_bundle_locked(&mode, None)
                .unwrap_err()
                .to_string()
                .contains("insecure manifest mode")
        );
        let missing = make("missing");
        let manifest = verify_bundle_locked(&missing, None).unwrap();
        fs::remove_file(missing.join(&manifest.entries[0].payload)).unwrap();
        assert!(verify_bundle_locked(&missing, None).is_err());
        let extra = make("extra");
        write_private(&extra.join("payload/extra"), b"extra").unwrap();
        assert!(
            verify_bundle_locked(&extra, None)
                .unwrap_err()
                .to_string()
                .contains("extra payload")
        );
    }

    #[test]
    fn lifecycle_lock_contention_blocks_offline_dr() {
        let temp = tempfile::tempdir().unwrap();
        let paths = InstallationPaths::from_root(temp.path().join("installation")).unwrap();
        let _held = InstallationLifecycleLock::acquire_daemon(&paths).unwrap();
        assert!(
            InstallationLifecycleLock::acquire_offline(&paths)
                .unwrap_err()
                .to_string()
                .contains("already held")
        );
    }

    #[test]
    fn duplicate_external_destination_mapping_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        write_private(&root.join("state"), b"value").unwrap();
        let paths = InstallationPaths::from_root(root).unwrap();
        let bundle = temp.path().join("bundle");
        private_dir(&bundle).unwrap();
        private_dir(&bundle.join("payload")).unwrap();
        export_locked(&paths, &bundle).unwrap();
        let source_bundle = bundle.clone();
        rewrite_manifest(&bundle, |m| {
            let original = &m.entries[0];
            let payload = PathBuf::from("payload/duplicate");
            fs::copy(
                source_bundle.join(&original.payload),
                source_bundle.join(&payload),
            )
            .unwrap();
            m.entries.push(DurableStateEntry {
                source: original.source.clone(),
                payload,
                size: original.size,
                sha256: original.sha256.clone(),
                mode: original.mode,
            });
        });
        assert!(
            verify_bundle_locked(&bundle, None)
                .unwrap_err()
                .to_string()
                .contains("duplicate manifest source")
        );
    }

    #[test]
    fn restore_rejects_manifest_controlled_absolute_destination() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        write_private(&root.join("state"), b"value").unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let bundle = temp.path().join("bundle");
        private_dir(&bundle).unwrap();
        private_dir(&bundle.join("payload")).unwrap();
        export_locked(&paths, &bundle).unwrap();
        rewrite_manifest(&bundle, |manifest| {
            manifest.entries[0].source = temp.path().join("attacker-selected");
        });
        let error = restore_bundle_locked(&paths, &bundle).unwrap_err();
        assert!(format!("{error:#}").contains("unconfigured external"));
        assert!(!temp.path().join("attacker-selected").exists());
    }

    #[test]
    fn future_minor_backup_is_rejected() {
        assert!(ensure_version_compatible("1.999.0").is_err());
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn same_major_backup_restores_and_migrates_real_databases() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        let auth = root.join("auth.db");
        let access = root.join("access.db");
        let usage = root.join("usage.db");
        {
            let connection = rusqlite::Connection::open(&auth).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE registered_clients (
                       client_id TEXT PRIMARY KEY, redirect_uris TEXT NOT NULL,
                       created_at INTEGER NOT NULL
                     );
                     CREATE TABLE refresh_tokens (
                       refresh_token_hash TEXT PRIMARY KEY, client_id TEXT NOT NULL,
                       subject TEXT NOT NULL, resource TEXT NOT NULL DEFAULT '',
                       scope TEXT NOT NULL, provider_refresh_token TEXT,
                       created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL
                     );
                     INSERT INTO registered_clients VALUES ('n1','[\"http://127.0.0.1/callback\"]',1);
                     PRAGMA user_version = 3;",
                )
                .unwrap();
        }
        {
            let connection = rusqlite::Connection::open(&usage).unwrap();
            connection
                .execute_batch(
                    "PRAGMA user_version = 1;
                     CREATE TABLE upstream_calls (
                       id INTEGER PRIMARY KEY AUTOINCREMENT, ts_unix INTEGER NOT NULL,
                       upstream_name TEXT NOT NULL, tool_name TEXT NOT NULL,
                       actor TEXT NOT NULL DEFAULT 'unattributed', outcome TEXT NOT NULL,
                       elapsed_ms INTEGER NOT NULL
                     );
                     INSERT INTO upstream_calls
                       (ts_unix,upstream_name,tool_name,actor,outcome,elapsed_ms)
                       VALUES (1,'n1','probe','operator','ok',1);",
                )
                .unwrap();
        }
        {
            let connection = rusqlite::Connection::open(&access).unwrap();
            connection
                .execute_batch(crate::access::migration_fixture::V1_METADATA_SCHEMA)
                .unwrap();
            connection
                .execute_batch(crate::access::migration_fixture::DOMAIN_SCHEMA)
                .unwrap();
            connection
                .execute(
                    "INSERT INTO access_metadata(
                       singleton, schema_version, schema_fingerprint, global_revision, updated_at
                     ) VALUES(1, ?1, ?2, 9, 123)",
                    rusqlite::params![
                        crate::access::migration_fixture::V1_SCHEMA_VERSION,
                        crate::access::migration_fixture::V1_SCHEMA_FINGERPRINT
                    ],
                )
                .unwrap();
            connection
                .pragma_update(
                    None,
                    "application_id",
                    crate::access::migration_fixture::APPLICATION_ID,
                )
                .unwrap();
            connection
                .pragma_update(
                    None,
                    "user_version",
                    crate::access::migration_fixture::V1_SCHEMA_VERSION,
                )
                .unwrap();
        }
        #[cfg(unix)]
        for database in [&auth, &access, &usage] {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(database, fs::Permissions::from_mode(0o600)).unwrap();
        }

        let paths = InstallationPaths::from_root(&root).unwrap();
        let bundle = temp.path().join("bundle");
        private_dir(&bundle).unwrap();
        private_dir(&bundle.join("payload")).unwrap();
        export_locked(&paths, &bundle).unwrap();
        // Same major as this build, lowest minor/patch: the restore path must accept
        // any same-major producer, so the fixture must not pin a literal major.
        rewrite_manifest(&bundle, |manifest| {
            manifest.labby_version = format!("{}.0.0", env!("CARGO_PKG_VERSION_MAJOR"));
        });
        restore_bundle_locked(&paths, &bundle).unwrap();

        drop(
            labby_auth::sqlite::SqliteStore::open(auth.clone())
                .await
                .unwrap(),
        );
        // Restoring a same-major backup does not silently cross the access
        // store's ownership boundary: the restored legacy store is
        // checkpointed and approved, exactly as an operator would, and the
        // migration activates only against that approval.
        let evidence = crate::access::migration_fixture::approve_restored_store(
            &access,
            &temp.path().join("access-restore.checkpoint.db"),
            &temp.path().join("access-restore-approval.json"),
        );
        drop(
            crate::access::AccessStore::open_with_migration_evidence(access.clone(), evidence)
                .await
                .unwrap(),
        );
        drop(
            labby_gateway::usage::UsageStore::open(usage.clone())
                .await
                .unwrap(),
        );
        let auth_db = rusqlite::Connection::open(auth).unwrap();
        let access_db = rusqlite::Connection::open(access).unwrap();
        let usage_db = rusqlite::Connection::open(usage).unwrap();
        assert_eq!(
            auth_db
                .query_row(
                    "SELECT client_id FROM registered_clients WHERE client_id='n1'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "n1"
        );
        assert_eq!(
            usage_db
                .query_row(
                    "SELECT upstream_name FROM upstream_calls WHERE upstream_name='n1'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "n1"
        );
        assert!(
            auth_db
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap()
                > 3
        );
        assert!(
            access_db
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap()
                > crate::access::migration_fixture::V1_SCHEMA_VERSION
        );
        assert_eq!(
            access_db
                .query_row(
                    "SELECT global_revision FROM access_metadata WHERE singleton=1",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            9
        );
        assert!(
            usage_db
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap()
                > 1
        );
    }

    #[test]
    fn recovery_authentication_rejects_manifest_tamper_wrong_key_and_replayed_tag() {
        let key = [7_u8; 32];
        let wrong_key = [8_u8; 32];
        let original = br#"{"installation_root":"/trusted/a"}"#;
        let changed = br#"{"installation_root":"/trusted/b"}"#;
        let tag = authentication_tag(&key, original).unwrap();
        verify_authentication(&key, original, &tag).unwrap();
        assert!(verify_authentication(&key, changed, &tag).is_err());
        assert!(verify_authentication(&wrong_key, original, &tag).is_err());
        assert!(
            verify_authentication(&key, changed, &tag)
                .unwrap_err()
                .to_string()
                .contains("wrong key or modified manifest")
        );
    }

    /// The journal of releases that rewrote it at every step and recorded no
    /// digests. An installation can still hold one after an update.
    fn write_format_1_journal(
        paths: &InstallationPaths,
        committed: bool,
        target: &Path,
        prior: Option<&PathBuf>,
        staged: Option<&PathBuf>,
        phase: &str,
    ) {
        let entry = serde_json::json!({
            "target": target, "prior": prior, "staged": staged, "phase": phase,
        });
        let journal = serde_json::json!({ "committed": committed, "entries": [entry] });
        write_private(
            &paths.root().join("restore.journal.json"),
            journal.to_string().as_bytes(),
        )
        .unwrap();
    }

    #[test]
    fn fsynced_journal_recovers_an_interrupted_activation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let target = paths.root().join("state");
        let prior = paths.root().join(".state.labby-rollback-test");
        let staged = paths.root().join(".state.labby-restore-test");
        write_private(&prior, b"prior").unwrap();
        write_private(&target, b"replacement").unwrap();
        write_private(&staged, b"staged").unwrap();
        write_format_1_journal(
            &paths,
            false,
            &target,
            Some(&prior),
            Some(&staged),
            "activated",
        );
        recover_interrupted_restore(&paths).unwrap();
        assert_eq!(fs::read(target).unwrap(), b"prior");
        assert!(!prior.exists());
        assert!(!staged.exists());
        assert!(!paths.root().join("restore.journal.json").exists());
    }

    #[test]
    fn planned_journal_recovery_never_removes_an_unmoved_existing_target() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let target = paths.root().join("state");
        let prior = paths.root().join(".state.labby-rollback-test");
        let staged = paths.root().join(".state.labby-restore-test");
        write_private(&target, b"original").unwrap();
        write_format_1_journal(
            &paths,
            false,
            &target,
            Some(&prior),
            Some(&staged),
            "planned",
        );
        recover_interrupted_restore(&paths).unwrap();
        assert_eq!(fs::read(target).unwrap(), b"original");
    }

    #[test]
    fn journal_recovery_is_safe_at_every_existing_and_new_target_boundary() {
        struct Case {
            name: &'static str,
            committed: bool,
            phase: &'static str,
            target: Option<&'static [u8]>,
            prior: Option<&'static [u8]>,
            staged: bool,
            expected: Option<&'static [u8]>,
        }
        let cases = [
            Case {
                name: "existing-planned",
                committed: false,
                phase: "planned",
                target: Some(b"old"),
                prior: None,
                staged: false,
                expected: Some(b"old"),
            },
            Case {
                name: "existing-renamed-before-phase",
                committed: false,
                phase: "planned",
                target: None,
                prior: Some(b"old"),
                staged: true,
                expected: Some(b"old"),
            },
            Case {
                name: "existing-prior-moved",
                committed: false,
                phase: "prior_moved",
                target: None,
                prior: Some(b"old"),
                staged: true,
                expected: Some(b"old"),
            },
            Case {
                name: "existing-activated",
                committed: false,
                phase: "activated",
                target: Some(b"new"),
                prior: Some(b"old"),
                staged: false,
                expected: Some(b"old"),
            },
            Case {
                name: "new-planned",
                committed: false,
                phase: "planned",
                target: None,
                prior: None,
                staged: true,
                expected: None,
            },
            Case {
                name: "new-planned-then-created-by-someone",
                committed: false,
                phase: "planned",
                target: Some(b"theirs"),
                prior: None,
                staged: true,
                expected: Some(b"theirs"),
            },
            Case {
                name: "new-prior-moved",
                committed: false,
                phase: "prior_moved",
                target: None,
                prior: None,
                staged: true,
                expected: None,
            },
            Case {
                name: "new-activated",
                committed: false,
                phase: "activated",
                target: Some(b"new"),
                prior: None,
                staged: false,
                expected: None,
            },
            Case {
                name: "committed-activated",
                committed: true,
                phase: "activated",
                target: Some(b"new"),
                prior: Some(b"old"),
                staged: false,
                expected: Some(b"new"),
            },
        ];
        for case in cases {
            let temp = tempfile::tempdir().unwrap();
            let paths = InstallationPaths::from_root(temp.path().join(case.name)).unwrap();
            private_dir(paths.root()).unwrap();
            let target = paths.root().join("state");
            let prior = paths.root().join(".state.labby-rollback-test");
            let staged = paths.root().join(".state.labby-restore-test");
            if let Some(bytes) = case.target {
                write_private(&target, bytes).unwrap();
            }
            if let Some(bytes) = case.prior {
                write_private(&prior, bytes).unwrap();
            }
            if case.staged {
                write_private(&staged, b"new").unwrap();
            }
            write_format_1_journal(
                &paths,
                case.committed,
                &target,
                // Both paths are recorded before anything exists there.
                (!case.name.starts_with("new-")).then_some(&prior),
                Some(&staged),
                case.phase,
            );
            recover_interrupted_restore(&paths).unwrap();
            assert_eq!(target.exists(), case.expected.is_some(), "{}", case.name);
            if let Some(expected) = case.expected {
                assert_eq!(fs::read(&target).unwrap(), expected, "{}", case.name);
            }
            assert!(!prior.exists(), "{} retained prior", case.name);
            assert!(!staged.exists(), "{} retained staged", case.name);
        }
    }

    #[test]
    fn new_target_activation_before_activated_phase_is_rolled_back() {
        let temp = tempfile::tempdir().unwrap();
        let paths = InstallationPaths::from_root(temp.path().join("installation")).unwrap();
        private_dir(paths.root()).unwrap();
        let target = paths.root().join("state");
        let staged = paths.root().join(".state.labby-restore-test");

        // Exact crash point: the staged file was renamed into place, but the
        // durable journal still records the preceding PriorMoved phase.
        write_private(&target, b"new").unwrap();
        write_format_1_journal(&paths, false, &target, None, Some(&staged), "prior_moved");

        recover_interrupted_restore(&paths).unwrap();

        assert!(!target.exists());
        assert!(!staged.exists());
        assert!(!paths.root().join("restore.journal.json").exists());
    }

    #[test]
    fn retained_journal_after_completed_rollback_preserves_original_target() {
        let temp = tempfile::tempdir().unwrap();
        let paths = InstallationPaths::from_root(temp.path().join("installation")).unwrap();
        private_dir(paths.root()).unwrap();
        for name in ["a", "b"] {
            write_private(&paths.root().join(name), b"backup").unwrap();
        }
        let bundle = temp.path().join("bundle");
        private_dir(&bundle).unwrap();
        private_dir(&bundle.join("payload")).unwrap();
        export_locked(&paths, &bundle).unwrap();
        for name in ["a", "b"] {
            fs::write(paths.root().join(name), b"current original").unwrap();
        }
        let mut moved = 0;
        let error = restore_bundle_locked_with_hooks(
            &paths,
            &bundle,
            &mut |path| {
                if path.exists() && path.to_string_lossy().contains(".labby-restore-") {
                    Err(std::io::Error::other("injected staged cleanup failure"))
                } else {
                    fs::remove_file(path)
                }
            },
            &mut |path| {
                if path.to_string_lossy().contains(".labby-rollback-") {
                    moved += 1;
                    ensure!(moved != 2, "injected failure after moving a second file");
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("injected staged cleanup failure"));
        assert!(paths.root().join("restore.journal.json").exists());
        recover_interrupted_restore(&paths).unwrap();
        for name in ["a", "b"] {
            assert_eq!(
                fs::read(paths.root().join(name)).unwrap(),
                b"current original"
            );
        }
        assert!(!paths.root().join("restore.journal.json").exists());
        assert_eq!(fs::read_dir(paths.root()).unwrap().count(), 2);
    }

    #[test]
    fn committed_journal_finishes_cleanup_without_rolling_back() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let target = paths.root().join("state");
        let prior = paths.root().join(".state.labby-rollback-test");
        write_private(&prior, b"prior").unwrap();
        write_private(&target, b"replacement").unwrap();
        write_format_1_journal(&paths, true, &target, Some(&prior), None, "activated");
        recover_interrupted_restore(&paths).unwrap();
        assert_eq!(fs::read(target).unwrap(), b"replacement");
        assert!(!prior.exists());
    }

    #[test]
    fn failure_after_moving_prior_restores_original_files() {
        for remove_extra in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("installation");
            private_dir(&root).unwrap();
            write_private(&root.join("state"), b"backup").unwrap();
            let paths = InstallationPaths::from_root(&root).unwrap();
            let bundle = temp.path().join("bundle");
            private_dir(&bundle).unwrap();
            private_dir(&bundle.join("payload")).unwrap();
            export_locked(&paths, &bundle).unwrap();
            fs::write(root.join("state"), b"current").unwrap();
            if remove_extra {
                write_private(&root.join("extra"), b"extra-current").unwrap();
            }
            let error = restore_bundle_locked_with_hooks(
                &paths,
                &bundle,
                &mut |path| fs::remove_file(path),
                &mut |path| {
                    ensure!(
                        !path.to_string_lossy().contains(".labby-rollback-"),
                        "injected failure before directory sync"
                    );
                    Ok(())
                },
            )
            .unwrap_err();
            assert!(format!("{error:#}").contains("prior files rolled back"));
            assert_eq!(fs::read(root.join("state")).unwrap(), b"current");
            if remove_extra {
                assert_eq!(fs::read(root.join("extra")).unwrap(), b"extra-current");
            }
            assert!(!root.join("restore.journal.json").exists());
            assert!(fs::read_dir(&root).unwrap().all(|entry| {
                !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".labby-")
            }));
        }
    }

    #[test]
    fn committed_restore_reports_deterministic_cleanup_failure() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        write_private(&root.join("state"), b"backup").unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let bundle = temp.path().join("bundle");
        private_dir(&bundle).unwrap();
        private_dir(&bundle.join("payload")).unwrap();
        export_locked(&paths, &bundle).unwrap();
        fs::write(root.join("state"), b"changed").unwrap();

        let mut cleanup = |path: &Path| {
            if path.to_string_lossy().contains(".labby-rollback-") {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected cleanup failure",
                ))
            } else {
                fs::remove_file(path)
            }
        };
        let outcome = restore_bundle_locked_with_cleanup(&paths, &bundle, &mut cleanup).unwrap();
        assert_eq!(fs::read(root.join("state")).unwrap(), b"backup");
        let warning = outcome
            .maintenance_warning
            .expect("committed cleanup warning");
        assert!(warning.contains("1 cleanup operation(s) failed"));
        assert!(!warning.contains("injected cleanup failure"));
        assert!(!warning.contains(root.to_string_lossy().as_ref()));
        assert!(!paths.root().join("restore.journal.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn export_rejects_hardlinked_state() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        write_private(&root.join("state"), b"value").unwrap();
        fs::hard_link(root.join("state"), root.join("alias")).unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let bundle = temp.path().join("bundle");
        private_dir(&bundle).unwrap();
        private_dir(&bundle.join("payload")).unwrap();
        assert!(
            format!("{:#}", export_locked(&paths, &bundle).unwrap_err()).contains("hard-linked")
        );
    }

    #[cfg(unix)]
    #[test]
    fn restore_rejects_symlinked_destination_ancestor() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        write_private(&root.join("state"), b"value").unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let bundle = temp.path().join("bundle");
        private_dir(&bundle).unwrap();
        private_dir(&bundle.join("payload")).unwrap();
        export_locked(&paths, &bundle).unwrap();
        fs::remove_file(root.join("state")).unwrap();
        private_dir(&temp.path().join("outside")).unwrap();
        symlink(temp.path().join("outside"), root.join("linked")).unwrap();
        rewrite_manifest(&bundle, |manifest| {
            manifest.entries[0].source = paths.root().join("linked/state");
        });
        let error = restore_bundle_locked(&paths, &bundle).unwrap_err();
        assert!(format!("{error:#}").contains("symlink"));
        assert!(!temp.path().join("outside/state").exists());
    }

    #[cfg(unix)]
    #[test]
    fn insecure_bundle_and_destination_symlink_are_rejected() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        write_private(&root.join("state"), b"value").unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let bundle = temp.path().join("bundle");
        private_dir(&bundle).unwrap();
        private_dir(&bundle.join("payload")).unwrap();
        export_locked(&paths, &bundle).unwrap();
        fs::set_permissions(&bundle, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            verify_bundle_locked(&bundle, None)
                .unwrap_err()
                .to_string()
                .contains("world-writable")
        );
        fs::set_permissions(&bundle, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_file(root.join("state")).unwrap();
        let outside = temp.path().join("outside");
        write_private(&outside, b"outside").unwrap();
        symlink(&outside, root.join("state")).unwrap();
        let error = restore_bundle_locked(&paths, &bundle).unwrap_err();
        assert!(format!("{error:#}").contains("symlink"));
        assert_eq!(fs::read(outside).unwrap(), b"outside");
    }

    #[cfg(unix)]
    #[test]
    fn mid_transaction_failure_restores_exact_prior_bytes_and_mode() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        let first = root.join("first");
        write_private(&first, b"prior").unwrap();
        fs::set_permissions(&first, fs::Permissions::from_mode(0o600)).unwrap();
        let blocker = root.join("blocker");
        write_private(&blocker, b"not-a-directory").unwrap();
        let bundle = temp.path().join("bundle");
        private_dir(&bundle).unwrap();
        private_dir(&bundle.join("payload")).unwrap();
        write_private(&bundle.join("payload/one"), b"replacement").unwrap();
        write_private(&bundle.join("payload/two"), b"unreachable").unwrap();
        let entry = |source: PathBuf, payload: &str, bytes: &[u8]| DurableStateEntry {
            source,
            payload: PathBuf::from(payload),
            size: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(bytes)),
            mode: 0o600,
        };
        let manifest = DurableStateManifest {
            manifest_version: MANIFEST_VERSION,
            labby_version: env!("CARGO_PKG_VERSION").into(),
            installation_root: root.clone(),
            entries: vec![
                entry(first.clone(), "payload/one", b"replacement"),
                entry(blocker.join("child"), "payload/two", b"unreachable"),
            ],
        };
        write_private(
            &bundle.join("manifest.json"),
            &serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let paths = InstallationPaths::from_root(root).unwrap();
        assert!(restore_bundle_locked(&paths, &bundle).is_err());
        assert_eq!(fs::read(&first).unwrap(), b"prior");
        assert_eq!(fs::metadata(first).unwrap().mode() & 0o777, 0o600);
    }

    /// A bundle of `backup` and an installation holding `live`, by relative path.
    fn installation_and_bundle(
        temp: &Path,
        backup: &[(&str, &str)],
        live: &[(&str, &str)],
    ) -> (InstallationPaths, PathBuf) {
        let root = temp.join("installation");
        private_dir(&root).unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let fill = |files: &[(&str, &str)]| {
            for (name, bytes) in files {
                let path = paths.root().join(name);
                private_dir(path.parent().unwrap()).unwrap();
                write_private(&path, bytes.as_bytes()).unwrap();
            }
        };
        fill(backup);
        let bundle = temp.join("bundle");
        private_dir(&bundle.join("payload")).unwrap();
        export_locked(&paths, &bundle).unwrap();
        for (name, _) in backup {
            fs::remove_file(paths.root().join(name)).unwrap();
        }
        fill(live);
        (paths, bundle)
    }

    /// Every file below `root` with its content.
    fn tree(root: &Path) -> std::collections::BTreeMap<String, String> {
        fn walk(root: &Path, path: &Path, out: &mut std::collections::BTreeMap<String, String>) {
            for entry in fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    out.insert(
                        path.strip_prefix(root).unwrap().display().to_string(),
                        String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned(),
                    );
                }
            }
        }
        let mut out = std::collections::BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    const BACKUP: &[(&str, &str)] = &[
        (".env", "TOKEN=backup"),
        ("access.db", "access backup"),
        ("access.db-wal", "wal backup"),
        ("only-in-backup", "backup"),
        ("snippets/a.ts", "a backup"),
    ];
    const LIVE: &[(&str, &str)] = &[
        (".env", "TOKEN=live"),
        ("access.db", "access live"),
        ("access.db-wal", "wal live"),
        ("newer", "newer live"),
        ("snippets/a.ts", "a live"),
        ("snippets/newer.ts", "newer snippet"),
    ];

    /// Run a restore whose process dies at its `at`th step. `None` when the
    /// restore has fewer steps and finished.
    fn die_at_step(paths: &InstallationPaths, bundle: &Path, at: usize) -> Option<()> {
        let mut step = 0;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            restore_bundle_locked_with_hooks(
                paths,
                bundle,
                &mut |path| fs::remove_file(path),
                &mut |_| {
                    step += 1;
                    assert_ne!(step, at, "process dies here");
                    Ok(())
                },
            )
            .unwrap();
        }));
        outcome.is_err().then_some(())
    }

    fn committed(paths: &InstallationPaths) -> bool {
        fs::read_to_string(paths.root().join("restore.journal.json"))
            .is_ok_and(|journal| journal.contains("\"committed\":true"))
    }

    #[test]
    fn recovery_keeps_changes_made_after_the_restore_was_interrupted() {
        let mut interrupted = 0;
        for at in 1.. {
            let temp = tempfile::tempdir().unwrap();
            let (paths, bundle) = installation_and_bundle(temp.path(), BACKUP, LIVE);
            if die_at_step(&paths, &bundle, at).is_none() {
                break;
            }
            interrupted += 1;
            // The installation is used again before anything settles the restore.
            for (name, _) in BACKUP.iter().chain(LIVE) {
                let path = paths.root().join(name);
                drop(fs::remove_file(&path));
                write_private(&path, b"written since").unwrap();
            }
            let changed = tree(paths.root());
            let outcome = recover_interrupted_restore(&paths);
            let after = tree(paths.root());
            for (name, _) in BACKUP.iter().chain(LIVE) {
                assert_eq!(
                    after.get(*name).map(String::as_str),
                    Some("written since"),
                    "step {at}: {name}"
                );
            }
            if let Err(error) = outcome {
                assert_eq!(after, changed, "step {at}: a refusal changes nothing");
                assert!(format!("{error:#}").contains("changed after"), "{error:#}");
            }
        }
        assert!(interrupted > 4, "{interrupted}");
    }

    #[test]
    fn a_new_write_ahead_log_counts_as_a_change_to_its_restored_database() {
        for at in 1.. {
            let temp = tempfile::tempdir().unwrap();
            let (paths, bundle) = installation_and_bundle(
                temp.path(),
                &[("access.db", "backup")],
                &[("access.db", "live")],
            );
            if die_at_step(&paths, &bundle, at).is_none() {
                assert!(at > 1);
                break;
            }
            let before = tree(paths.root());
            let settled = committed(&paths);
            let wal = paths.root().join("access.db-wal");
            write_private(&wal, b"committed since").unwrap();
            if recover_interrupted_restore(&paths).is_ok() {
                // Fine only while the database itself had not been touched, or
                // once it is there to stay.
                let database = before.get("access.db").map(String::as_str);
                assert!(
                    settled || database == Some("live"),
                    "step {at}: {database:?}"
                );
            }
            assert_eq!(fs::read(&wal).unwrap(), b"committed since", "step {at}");
        }
    }

    #[test]
    fn an_interrupted_restore_is_undone_when_nothing_else_changed() {
        let restored = BACKUP
            .iter()
            .map(|(name, bytes)| (name.to_string(), bytes.to_string()))
            .collect();
        for at in 1.. {
            let temp = tempfile::tempdir().unwrap();
            let (paths, bundle) = installation_and_bundle(temp.path(), BACKUP, LIVE);
            let before = tree(paths.root());
            if die_at_step(&paths, &bundle, at).is_none() {
                assert!(at > 5);
                break;
            }
            let expected = if committed(&paths) {
                &restored
            } else {
                &before
            };
            recover_interrupted_restore(&paths).unwrap();
            assert_eq!(tree(paths.root()), *expected, "step {at}");
        }
    }

    #[test]
    fn a_restore_that_fails_at_any_step_leaves_the_state_from_before_or_after() {
        for at in 1.. {
            let temp = tempfile::tempdir().unwrap();
            let (paths, bundle) = installation_and_bundle(temp.path(), BACKUP, LIVE);
            let before = tree(paths.root());
            let mut step = 0;
            let outcome = restore_bundle_locked_with_hooks(
                &paths,
                &bundle,
                &mut |path| fs::remove_file(path),
                &mut |_| {
                    step += 1;
                    ensure!(step != at, "injected failure");
                    Ok(())
                },
            );
            if outcome.is_ok() {
                assert!(at > 5);
                break;
            }
            if committed(&paths) {
                continue; // Only the clean-up is left, covered above.
            }
            assert_eq!(tree(paths.root()), before, "step {at}");
            assert!(!restore_is_unfinished(&paths), "step {at}");
        }
    }

    #[test]
    fn a_recovery_that_is_itself_interrupted_can_be_run_again() {
        for restore_dies_at in [4, 9, 12, 16] {
            for recovery_dies_at in 1.. {
                let temp = tempfile::tempdir().unwrap();
                let (paths, bundle) = installation_and_bundle(temp.path(), BACKUP, LIVE);
                let before = tree(paths.root());
                die_at_step(&paths, &bundle, restore_dies_at).unwrap();
                assert!(restore_is_unfinished(&paths));
                let mut step = 0;
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    recover_interrupted_restore_with_hook(&paths, &mut |_| {
                        step += 1;
                        assert_ne!(step, recovery_dies_at, "process dies here");
                        Ok(())
                    })
                    .unwrap();
                }));
                if outcome.is_err() {
                    assert!(restore_is_unfinished(&paths));
                    recover_interrupted_restore(&paths).unwrap();
                }
                assert_eq!(
                    tree(paths.root()),
                    before,
                    "{restore_dies_at} then {recovery_dies_at}"
                );
                if outcome.is_ok() {
                    assert!(recovery_dies_at > 1);
                    break;
                }
            }
        }
    }

    #[test]
    fn an_interrupted_restore_of_external_files_is_undone_without_the_live_config() {
        for at in 1.. {
            let temp = tempfile::tempdir().unwrap();
            let external = fs::canonicalize(temp.path()).unwrap().join("ext");
            private_dir(&external).unwrap();
            let (database, key) = (external.join("auth.db"), external.join("auth.pem"));
            write_private(&database, b"auth backup").unwrap();
            write_private(&key, b"key backup").unwrap();
            let config = format!("config_version = 1\n[auth]\nsqlite_path = {database:?}\n");
            let dotenv = format!("LABBY_AUTH_KEY_PATH={}\n", key.display());
            let files = [("config.toml", config.as_str()), (".env", dotenv.as_str())];
            let (paths, bundle) = installation_and_bundle(temp.path(), &files, &files);
            fs::write(&database, b"auth live").unwrap();
            fs::write(&key, b"key live").unwrap();
            write_private(&external.join("auth.db-wal"), b"wal live").unwrap();
            let before = tree(temp.path());
            if die_at_step(&paths, &bundle, at).is_none() {
                assert!(at > 5);
                assert_eq!(fs::read(&database).unwrap(), b"auth backup");
                assert!(!external.join("auth.db-wal").exists());
                break;
            }
            let settled = committed(&paths);
            recover_interrupted_restore(&paths).unwrap();
            assert!(settled || tree(temp.path()) == before, "step {at}");
        }
    }

    #[test]
    fn restore_never_overwrites_a_file_that_appears_while_it_runs() {
        let temp = tempfile::tempdir().unwrap();
        let (paths, bundle) = installation_and_bundle(temp.path(), BACKUP, LIVE);
        let target = paths.root().join("only-in-backup");
        let error = restore_bundle_locked_with_hooks(
            &paths,
            &bundle,
            &mut |path| fs::remove_file(path),
            &mut |_| {
                if !target.exists() {
                    write_private(&target, b"someone else's")?;
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("appeared"), "{error:#}");
        assert_eq!(fs::read(&target).unwrap(), b"someone else's");
    }

    #[test]
    fn recovery_keeps_changes_made_after_an_older_labbys_restore_was_interrupted() {
        let later = SystemTime::now() + std::time::Duration::from_secs(5);
        for name in ["state", "state-wal"] {
            let temp = tempfile::tempdir().unwrap();
            let paths = InstallationPaths::from_root(temp.path().join("installation")).unwrap();
            private_dir(paths.root()).unwrap();
            let target = paths.root().join("state");
            let prior = paths.root().join(".state.labby-rollback-test");
            write_private(&prior, b"prior").unwrap();
            write_private(&target, b"restored").unwrap();
            let staged = paths.root().join(".state.labby-restore-test");
            write_format_1_journal(
                &paths,
                false,
                &target,
                Some(&prior),
                Some(&staged),
                "activated",
            );
            let changed = paths.root().join(name);
            fs::write(&changed, b"written since").unwrap();
            let file = OpenOptions::new().write(true).open(&changed).unwrap();
            file.set_modified(later).unwrap();
            let error = recover_interrupted_restore(&paths).unwrap_err();
            assert!(format!("{error:#}").contains(name), "{error:#}");
            assert_eq!(fs::read(&changed).unwrap(), b"written since");
            assert_eq!(fs::read(&prior).unwrap(), b"prior");
        }
    }

    #[test]
    fn a_journal_that_is_foreign_or_from_a_newer_labby_is_not_acted_on() {
        let temp = tempfile::tempdir().unwrap();
        let paths = InstallationPaths::from_root(temp.path().join("installation")).unwrap();
        private_dir(paths.root()).unwrap();
        let live = paths.root().join("state");
        write_private(&live, b"live").unwrap();
        let entry = |target: &Path, prior: &Path| serde_json::json!({ "target": target, "prior": prior, "staged": null });
        let outside = temp.path().join("outside");
        let copy = temp.path().join(".outside.labby-rollback-test");
        for (format, entry, message) in [
            (3, entry(&live, &live), "newer Labby"),
            (2, entry(&live, &live), "escaped destination parent"),
            (2, entry(&outside, &copy), "untrusted destination"),
        ] {
            let journal = serde_json::json!({
                "format": format, "committed": false, "entries": [entry],
            });
            let path = paths.root().join("restore.journal.json");
            drop(fs::remove_file(&path));
            write_private(&path, journal.to_string().as_bytes()).unwrap();
            let error = recover_interrupted_restore(&paths).unwrap_err();
            assert!(format!("{error:#}").contains(message), "{error:#}");
            assert!(restore_is_unfinished(&paths));
            assert_eq!(fs::read(&live).unwrap(), b"live");
        }
    }

    #[test]
    fn restore_writes_its_journal_once_before_the_first_change() {
        let temp = tempfile::tempdir().unwrap();
        let (paths, bundle) = installation_and_bundle(temp.path(), BACKUP, LIVE);
        let mut seen = BTreeSet::new();
        restore_bundle_locked_with_hooks(
            &paths,
            &bundle,
            &mut |path| fs::remove_file(path),
            &mut |_| {
                let journal = fs::read_to_string(paths.root().join("restore.journal.json"))?;
                // The one other write records the commit, before the clean-up.
                if !journal.contains("\"committed\":true") {
                    seen.insert(journal);
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(seen.len(), 1, "{seen:#?}");
        for (name, _) in BACKUP.iter().chain(LIVE) {
            assert!(seen.first().unwrap().contains(name), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn caches_that_labby_recreates_are_left_out_of_export_and_kept_by_restore() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        let account = root.join("agent-host/codex/0b0c");
        let checkout = root.join("skill-sources/team/checkouts/abc");
        private_dir(&account.join("tmp/arg0-linux")).unwrap();
        private_dir(&checkout).unwrap();
        write_private(&account.join("auth.json"), b"login").unwrap();
        symlink("/bin/true", account.join("tmp/arg0-linux/applypatch")).unwrap();
        write_private(&checkout.join("AGENTS.md"), b"skill").unwrap();
        symlink("AGENTS.md", checkout.join("CLAUDE.md")).unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let bundle = temp.path().join("bundle");
        private_dir(&bundle.join("payload")).unwrap();

        let manifest = export_locked(&paths, &bundle).unwrap();
        let sources: Vec<_> = manifest.entries.iter().map(|entry| &entry.source).collect();
        assert_eq!(sources, [&account.join("auth.json")]);

        fs::write(account.join("auth.json"), b"newer login").unwrap();
        restore_bundle_locked(&paths, &bundle).unwrap();
        assert_eq!(fs::read(account.join("auth.json")).unwrap(), b"login");
        assert!(checkout.join("CLAUDE.md").is_file());
        assert!(account.join("tmp/arg0-linux/applypatch").is_file());

        // A link anywhere else in an account's home is still refused.
        symlink("/etc/passwd", account.join("link")).unwrap();
        let mut files = Vec::new();
        let error = collect_files(&root, &root, &mut files).unwrap_err();
        assert!(error.to_string().contains("symlink"), "{error}");
    }

    #[test]
    fn restore_replaces_a_damaged_config_and_dotenv() {
        for (name, damaged) in [("config.toml", "[mcp"), (".env", "FOO=\"unterminated")] {
            let temp = tempfile::tempdir().unwrap();
            let (paths, bundle) = installation_and_bundle(
                temp.path(),
                &[("config.toml", "config_version = 1\n"), (".env", "A=b\n")],
                &[("config.toml", "config_version = 1\n"), (".env", "A=b\n")],
            );
            let live = paths.root().join(name);
            fs::write(&live, damaged).unwrap();
            // Export cannot tell which external files belong to the state.
            let refused = temp.path().join("refused");
            private_dir(&refused.join("payload")).unwrap();
            let error = export_locked(&paths, &refused).unwrap_err();
            assert!(format!("{error:#}").contains(name), "{error:#}");

            restore_bundle_locked(&paths, &bundle).unwrap();
            assert_ne!(fs::read_to_string(&live).unwrap(), damaged, "{name}");
        }
    }

    #[test]
    fn a_fresh_host_restores_the_external_files_its_bundle_configures() {
        let temp = tempfile::tempdir().unwrap();
        let external = fs::canonicalize(temp.path()).unwrap().join("ext/labby");
        private_dir(&external).unwrap();
        write_private(&external.join("auth.db"), b"auth").unwrap();
        write_private(&external.join("auth.pem"), b"key").unwrap();
        let config = format!(
            "config_version = 1\n[auth]\nsqlite_path = {:?}\n",
            external.join("auth.db")
        );
        let dotenv = format!(
            "LABBY_AUTH_KEY_PATH={}\n",
            external.join("auth.pem").display()
        );
        let backup = [("config.toml", config.as_str()), (".env", dotenv.as_str())];
        let (paths, bundle) = installation_and_bundle(temp.path(), &backup, &[]);
        fs::remove_dir_all(temp.path().join("ext")).unwrap();

        restore_bundle_locked(&paths, &bundle).unwrap();

        assert_eq!(fs::read(external.join("auth.db")).unwrap(), b"auth");
        assert_eq!(fs::read(external.join("auth.pem")).unwrap(), b"key");
    }

    #[test]
    fn only_bundles_of_the_same_major_that_are_not_newer_are_compatible() {
        for (producer, current, compatible) in [
            ("3.0.0-dev.3", "3.0.0-dev.3", true),
            ("3.0.0-dev.2", "3.0.0-dev.10", true),
            ("3.0.0-dev.3", "3.0.0", true),
            ("3.0.0", "3.1.0-dev.1", true),
            ("3.0.0-dev.3", "3.0.0-dev.1", false),
            ("3.0.0", "3.0.0-dev.1", false),
            ("3.0.1-dev.1", "3.0.0", false),
            ("2.11.0", "3.0.0", false),
            ("3.0.0-other", "3.0.0", false),
        ] {
            assert_eq!(
                ensure_compatible(producer, current).is_ok(),
                compatible,
                "{producer} on {current}"
            );
        }
    }
}

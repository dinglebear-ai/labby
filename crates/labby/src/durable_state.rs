//! Offline, lifecycle-locked disaster-recovery bundles for one installation.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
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
pub struct DurableStateRestore {
    pub manifest: DurableStateManifest,
    pub maintenance_warning: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct RestoreJournal {
    committed: bool,
    entries: Vec<RestoreJournalEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct RestoreJournalEntry {
    target: PathBuf,
    prior: Option<PathBuf>,
    staged: Option<PathBuf>,
    phase: RestorePhase,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum RestorePhase {
    Planned,
    PriorMoved,
    Activated,
}

pub fn export_bundle(destination: &Path) -> Result<DurableStateManifest> {
    ensure_supported_platform()?;
    let paths = InstallationPaths::resolve()?;
    ensure_bundle_outside_installation_root(destination, &paths)?;
    let _lock = InstallationLifecycleLock::acquire_offline(&paths)?;
    let _browser_lock = labby_browser::BrowserStorageLock::acquire_existing(
        paths.root().join("browser/browser.db"),
    )?;
    recover_interrupted_restore(&paths)?;
    ensure!(!destination.exists(), "backup destination already exists");
    private_dir(destination)?;
    private_dir(&destination.join("payload"))?;
    let result = export_locked(&paths, destination);
    let result = result.and_then(|manifest| {
        write_bundle_authentication(destination, &paths)?;
        Ok(manifest)
    });
    if result.is_err() {
        drop(fs::remove_dir_all(destination));
    }
    result
}

fn export_locked(paths: &InstallationPaths, destination: &Path) -> Result<DurableStateManifest> {
    let mut sources = Vec::new();
    collect_files(paths.root(), paths.root(), &mut sources)?;
    for external in configured_external_files(paths)? {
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

pub fn verify_bundle(bundle: &Path) -> Result<DurableStateManifest> {
    ensure_supported_platform()?;
    let paths = InstallationPaths::resolve()?;
    ensure_bundle_outside_installation_root(bundle, &paths)?;
    let _lock = InstallationLifecycleLock::acquire_offline(&paths)?;
    let _browser_lock = labby_browser::BrowserStorageLock::acquire_existing(
        paths.root().join("browser/browser.db"),
    )?;
    recover_interrupted_restore(&paths)?;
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

pub fn restore_bundle(bundle: &Path) -> Result<DurableStateRestore> {
    ensure_supported_platform()?;
    let paths = InstallationPaths::resolve()?;
    ensure_bundle_outside_installation_root(bundle, &paths)?;
    let _lock = InstallationLifecycleLock::acquire_offline(&paths)?;
    let _browser_lock = labby_browser::BrowserStorageLock::acquire_existing(
        paths.root().join("browser/browser.db"),
    )?;
    recover_interrupted_restore(&paths)?;
    verify_bundle_authentication(bundle, &paths)?;
    restore_bundle_locked(&paths, bundle)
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

fn restore_bundle_locked(paths: &InstallationPaths, bundle: &Path) -> Result<DurableStateRestore> {
    restore_bundle_locked_with_cleanup(paths, bundle, &mut |path| fs::remove_file(path))
}

fn restore_bundle_locked_with_cleanup(
    paths: &InstallationPaths,
    bundle: &Path,
    cleanup_file: &mut dyn FnMut(&Path) -> std::io::Result<()>,
) -> Result<DurableStateRestore> {
    restore_bundle_locked_with_hooks(paths, bundle, cleanup_file, &mut |_| Ok(()))
}

fn restore_bundle_locked_with_hooks(
    paths: &InstallationPaths,
    bundle: &Path,
    cleanup_file: &mut dyn FnMut(&Path) -> std::io::Result<()>,
    after_prior_moved: &mut dyn FnMut(&Path) -> Result<()>,
) -> Result<DurableStateRestore> {
    let manifest = verify_bundle_locked(bundle, None)?;
    ensure!(
        manifest.installation_root == paths.root(),
        "backup targets a different installation root"
    );
    let external = configured_external_files(paths)?;
    let destinations = trusted_restore_destinations(paths, &manifest, &external)?;
    let transaction_id = format!("{}-{}", std::process::id(), ulid::Ulid::new());
    let journal_path = paths.root().join("restore.journal.json");
    let mut journal = RestoreJournal {
        committed: false,
        entries: Vec::new(),
    };
    persist_journal(&journal_path, &journal)?;
    let mut installed: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let result = (|| -> Result<()> {
        let expected: BTreeSet<_> = destinations.iter().cloned().collect();
        let mut current = Vec::new();
        collect_files(paths.root(), paths.root(), &mut current)?;
        // External SQLite sidecars are part of the same snapshot as the database.
        // Keeping a newer WAL beside a restored database can replay post-backup data.
        for path in &external {
            if !path.starts_with(paths.root()) && path.exists() {
                validate_regular_source(path)?;
                current.push(path.clone());
            }
        }
        current.sort();
        current.dedup();
        for extra in current.into_iter().filter(|path| !expected.contains(path)) {
            let name = extra
                .file_name()
                .context("state path has no name")?
                .to_string_lossy();
            let prior = extra
                .parent()
                .context("state path has no parent")?
                .join(format!(".{name}.labby-rollback-{transaction_id}"));
            journal.entries.push(RestoreJournalEntry {
                target: extra.clone(),
                prior: Some(prior.clone()),
                staged: None,
                phase: RestorePhase::Planned,
            });
            persist_journal(&journal_path, &journal)?;
            fs::rename(&extra, &prior)?;
            installed.push((extra.clone(), Some(prior)));
            after_prior_moved(&extra)?;
            sync_parent(&extra)?;
            journal.entries.last_mut().unwrap().phase = RestorePhase::PriorMoved;
            persist_journal(&journal_path, &journal)?;
        }
        for (entry, destination) in manifest.entries.iter().zip(&destinations) {
            reject_symlink_chain(destination)?;
            let parent = destination.parent().context("state path has no parent")?;
            private_dir(parent)?;
            let name = entry
                .source
                .file_name()
                .context("state path has no name")?
                .to_string_lossy();
            let staged = parent.join(format!(".{name}.labby-restore-{transaction_id}"));
            let prior = parent.join(format!(".{name}.labby-rollback-{transaction_id}"));
            let backup = destination.exists().then_some(prior.clone());
            journal.entries.push(RestoreJournalEntry {
                target: destination.clone(),
                prior: backup.clone(),
                staged: Some(staged.clone()),
                phase: RestorePhase::Planned,
            });
            persist_journal(&journal_path, &journal)?;
            secure_copy_and_digest(&bundle.join(&entry.payload), &staged)?;
            if destination.exists() {
                validate_regular_source(destination)?;
                fs::rename(destination, &prior)
                    .with_context(|| format!("stage rollback for {}", destination.display()))?;
                installed.push((destination.clone(), Some(prior)));
                after_prior_moved(destination)?;
                sync_parent(destination)?;
            } else {
                installed.push((destination.clone(), None));
            }
            journal.entries.last_mut().unwrap().phase = RestorePhase::PriorMoved;
            persist_journal(&journal_path, &journal)?;
            fs::rename(&staged, destination)
                .with_context(|| format!("atomically restore {}", destination.display()))?;
            set_mode(destination, entry.mode)?;
            sync_parent(destination)?;
            journal.entries.last_mut().unwrap().phase = RestorePhase::Activated;
            persist_journal(&journal_path, &journal)?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let mut rollback_errors = Vec::new();
        for (target, prior) in installed.into_iter().rev() {
            if let Err(rollback) = fs::remove_file(&target) {
                if rollback.kind() != std::io::ErrorKind::NotFound {
                    rollback_errors.push(format!("remove {}: {rollback}", target.display()));
                }
            }
            if let Some(prior) = prior {
                if let Err(rollback) = fs::rename(&prior, &target) {
                    rollback_errors.push(format!("restore {}: {rollback}", target.display()));
                } else if let Err(rollback) = sync_parent(&target) {
                    rollback_errors.push(format!("sync {}: {rollback}", target.display()));
                }
            }
        }
        for staged in journal
            .entries
            .iter()
            .filter_map(|entry| entry.staged.as_ref())
        {
            if let Err(cleanup) = cleanup_file(staged) {
                if cleanup.kind() != std::io::ErrorKind::NotFound {
                    rollback_errors.push(format!("remove staged {}: {cleanup}", staged.display()));
                }
            } else if let Err(cleanup) = sync_parent(staged) {
                rollback_errors.push(format!("sync staged {}: {cleanup}", staged.display()));
            }
        }
        if rollback_errors.is_empty() {
            fs::remove_file(&journal_path)?;
            sync_parent(&journal_path)?;
            return Err(error.context("restore failed; prior files rolled back"));
        }
        bail!(
            "restore failed: {error:#}; rollback was incomplete: {}",
            rollback_errors.join("; ")
        );
    }
    journal.committed = true;
    persist_journal(&journal_path, &journal)?;
    let mut cleanup_failure_count = 0_usize;
    for (_, prior) in installed {
        if let Some(prior) = prior {
            if cleanup_file(&prior).is_err() || sync_parent(&prior).is_err() {
                cleanup_failure_count += 1;
            }
        }
    }
    if cleanup_file(&journal_path).is_err() || sync_parent(&journal_path).is_err() {
        cleanup_failure_count += 1;
    }
    Ok(DurableStateRestore {
        manifest,
        maintenance_warning: (cleanup_failure_count > 0).then(|| {
            format!(
                "restore committed, but {cleanup_failure_count} cleanup operation(s) failed; inspect the installation root for retained rollback or journal artifacts"
            )
        }),
    })
}

fn persist_journal(path: &Path, journal: &RestoreJournal) -> Result<()> {
    let parent = path.parent().context("restore journal has no parent")?;
    private_dir(parent)?;
    let temporary = parent.join(format!(".restore-journal-{}.tmp", ulid::Ulid::new()));
    write_private(&temporary, &serde_json::to_vec(journal)?)?;
    fs::rename(&temporary, path)?;
    sync_parent(path)
}

fn recover_interrupted_restore(paths: &InstallationPaths) -> Result<()> {
    let journal_path = paths.root().join("restore.journal.json");
    if !journal_path.exists() {
        return Ok(());
    }
    validate_regular_source(&journal_path)?;
    let journal: RestoreJournal = serde_json::from_slice(&fs::read(&journal_path)?)?;
    let committed = journal.committed;
    let external: BTreeSet<_> = configured_external_files(paths)?.into_iter().collect();
    let mut errors = Vec::new();
    for entry in journal.entries.into_iter().rev() {
        ensure!(
            entry.target.starts_with(paths.root()) || external.contains(&entry.target),
            "restore journal contains an untrusted destination"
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
        let parent = entry
            .target
            .parent()
            .context("journal target has no parent")?;
        for artifact in entry.prior.iter().chain(entry.staged.iter()) {
            ensure!(
                artifact.parent() == Some(parent),
                "restore journal artifact escaped destination parent"
            );
            reject_symlink_chain(artifact)?;
        }
        let uncommitted_new_target_activation = entry.phase == RestorePhase::PriorMoved
            && entry.prior.is_none()
            && entry.target.exists();
        // In-process rollback may already have moved the prior back before a
        // later cleanup/sync failure retained this journal. Without a remaining
        // prior, an existing target can be the only surviving original copy.
        let can_replace_target = entry.prior.as_ref().is_none_or(|prior| prior.exists());
        if !committed
            && (entry.phase == RestorePhase::Activated || uncommitted_new_target_activation)
            && can_replace_target
            && entry.target.exists()
        {
            if let Err(error) = fs::remove_file(&entry.target) {
                errors.push(format!("remove {}: {error}", entry.target.display()));
            }
        }
        if let Some(prior) = entry.prior {
            if prior.exists() {
                let result = if committed {
                    fs::remove_file(&prior)
                } else if entry.phase != RestorePhase::Planned || !entry.target.exists() {
                    fs::rename(&prior, &entry.target)
                } else {
                    Ok(())
                };
                if let Err(error) = result {
                    errors.push(format!("reconcile {}: {error}", entry.target.display()));
                }
            }
        }
        if let Some(staged) = entry.staged {
            if staged.exists() {
                if let Err(error) = fs::remove_file(&staged) {
                    errors.push(format!("remove {}: {error}", staged.display()));
                }
            }
        }
        if let Err(error) = sync_parent(&entry.target) {
            errors.push(format!("sync {}: {error}", entry.target.display()));
        }
    }
    ensure!(
        errors.is_empty(),
        "interrupted restore recovery incomplete: {}",
        errors.join("; ")
    );
    fs::remove_file(&journal_path)?;
    sync_parent(&journal_path)
}

fn configured_external_files(paths: &InstallationPaths) -> Result<Vec<PathBuf>> {
    let mut values = std::collections::HashMap::new();
    if paths.dotenv().is_file() {
        let dotenv = paths.dotenv();
        let describe =
            |error| anyhow::anyhow!(labby_runtime::dotenv::describe_file_error(&dotenv, &error));
        for item in dotenvy::from_path_iter(&dotenv).map_err(describe)? {
            let (key, value) = item.map_err(describe)?;
            if matches!(
                key.as_str(),
                "LABBY_AUTH_SQLITE_PATH" | "LABBY_AUTH_KEY_PATH"
            ) {
                values.insert(key, value);
            }
        }
    }
    for key in ["LABBY_AUTH_SQLITE_PATH", "LABBY_AUTH_KEY_PATH"] {
        if let Ok(value) = std::env::var(key) {
            values.insert(key.to_owned(), value);
        }
    }
    if paths.config_toml().is_file() {
        let config: crate::config::LabConfig = crate::config::load_toml(&[paths.config_toml()])?;
        if config.file_stash.root.is_some() {
            let stash_root = crate::config::file_stash_root_path(&config)?;
            ensure!(
                stash_root.starts_with(paths.root()),
                "backup of an externally configured File Stash root is unsupported; move file_stash.root under the Labby installation root before exporting"
            );
        }
        if let Some(auth) = config.auth {
            if let Some(path) = auth.sqlite_path {
                values
                    .entry("LABBY_AUTH_SQLITE_PATH".into())
                    .or_insert_with(|| path.display().to_string());
            }
            if let Some(path) = auth.key_path {
                values
                    .entry("LABBY_AUTH_KEY_PATH".into())
                    .or_insert_with(|| path.display().to_string());
            }
        }
    }
    let sqlite_path = values.get("LABBY_AUTH_SQLITE_PATH").map(PathBuf::from);
    let mut files: Vec<PathBuf> = values
        .into_values()
        .map(PathBuf::from)
        .map(|path| {
            ensure!(
                path.is_absolute(),
                "configured external auth/key path must be absolute: {}",
                path.display()
            );
            canonicalize_external_allow_missing(&path)
        })
        .collect::<Result<_>>()?;
    if let Some(database) = sqlite_path {
        for suffix in ["-wal", "-shm"] {
            let sidecar = PathBuf::from(format!("{}{suffix}", database.display()));
            files.push(canonicalize_external_allow_missing(&sidecar)?);
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn ensure_bundle_outside_installation_root(bundle: &Path, paths: &InstallationPaths) -> Result<()> {
    reject_symlink_chain(bundle)?;
    let root = fs::canonicalize(paths.root()).context("canonicalize installation root")?;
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
        !resolved.starts_with(&root),
        "backup bundle must be stored outside the Labby installation root"
    );
    Ok(())
}

fn canonicalize_external_allow_missing(path: &Path) -> Result<PathBuf> {
    if path.exists() {
        return Ok(fs::canonicalize(path)?);
    }
    let parent = path.parent().context("external state path has no parent")?;
    let name = path
        .file_name()
        .context("external state path has no name")?;
    Ok(fs::canonicalize(parent)?.join(name))
}

fn trusted_restore_destinations(
    paths: &InstallationPaths,
    manifest: &DurableStateManifest,
    external: &[PathBuf],
) -> Result<Vec<PathBuf>> {
    let allowed_external: BTreeSet<_> = external.iter().cloned().collect();
    let mut destinations = Vec::with_capacity(manifest.entries.len());
    for entry in &manifest.entries {
        let destination =
            if let Ok(relative) = entry.source.strip_prefix(&manifest.installation_root) {
                ensure!(
                    safe_relative(relative) && relative != Path::new("browser/browser.db.lock"),
                    "unsafe installation-relative restore path"
                );
                paths.root().join(relative)
            } else {
                ensure!(
                    allowed_external.contains(&entry.source),
                    "manifest targets an unconfigured external state path: {}",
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
                && relative != Path::new("restore.journal.json")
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
    #[cfg(unix)]
    {
        let parent = path.parent().context("path has no parent directory")?;
        fs::File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests;

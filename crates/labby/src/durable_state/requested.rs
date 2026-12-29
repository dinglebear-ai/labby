//! Backups a running gateway is asked for.
//!
//! A backup has to be taken while nothing writes, and a running gateway writes
//! all the time. So it only keeps the request, and makes the bundle at its next
//! start: after it has the installation to itself and before it opens anything.
//! A bundle that exists already can be read at any time, because it lies
//! outside the installation.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};

use super::{
    DurableStateManifest, RECOVERY_KEY_ENV, check_bundle_location, private_dir, read_recovery_key,
    require_bundle, verify_bundle_authentication, verify_bundle_locked, write_bundle,
};
use crate::installation::{InstallationLifecycleLock, InstallationPaths};

#[cfg(test)]
mod tests;

const REQUEST: &str = "backup.request.json";
const LAST: &str = "backup.last.json";
const NAME_START: &str = "labby-";

/// A backup the next start makes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct BackupRequest {
    pub requested_at: jiff::Timestamp,
}

/// How the last requested backup went.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct BackupOutcome {
    pub at: jiff::Timestamp,
    /// Name of the bundle, when it was made.
    pub name: Option<String>,
    /// Why it was not made.
    pub problem: Option<String>,
}

/// One folder that looks like a bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredBackup {
    pub name: String,
    pub path: PathBuf,
    pub made_at: Option<jiff::Timestamp>,
    pub version: Option<String>,
    pub files: usize,
    pub bytes: u64,
    /// Whether it was written to the end.
    pub complete: bool,
}

fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

pub(crate) fn request(paths: &InstallationPaths) -> Option<BackupRequest> {
    read(&paths.root().join(REQUEST))
}

pub(crate) fn last(paths: &InstallationPaths) -> Option<BackupOutcome> {
    read(&paths.root().join(LAST))
}

pub(crate) fn ask(paths: &InstallationPaths) -> Result<BackupRequest> {
    if let Some(waiting) = request(paths) {
        return Ok(waiting);
    }
    let request = BackupRequest {
        requested_at: jiff::Timestamp::now(),
    };
    replace(&paths.root().join(REQUEST), &serde_json::to_vec(&request)?)?;
    Ok(request)
}

/// Whether a request was waiting.
pub(crate) fn cancel(paths: &InstallationPaths) -> Result<bool> {
    match fs::remove_file(paths.root().join(REQUEST)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("withdraw the requested backup"),
    }
}

fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("path has no parent directory")?;
    let mut draft = tempfile::NamedTempFile::new_in(parent)?;
    std::io::Write::write_all(&mut draft, bytes)?;
    draft.as_file().sync_all()?;
    draft.persist(path)?;
    Ok(())
}

/// Make the backup that was asked for, if any. `lock` proves that nothing else
/// uses the installation. A failure is recorded and never stops the start.
pub(crate) fn make_requested(
    lock: &InstallationLifecycleLock,
    folder: Option<&Path>,
    key: Option<&Path>,
) -> Option<BackupOutcome> {
    let paths = lock.paths();
    request(paths)?;
    let at = jiff::Timestamp::now();
    // Gone before the bundle is written: a restore must not bring the request
    // back, and a start that dies here must not try the same again and again.
    let made = cancel(paths).and_then(|_| {
        let folder = folder.context("no backup folder is set")?;
        let key = key.context("no recovery key is set")?;
        make(paths, folder, key, at)
    });
    let outcome = BackupOutcome {
        at,
        name: made.as_ref().ok().cloned(),
        problem: made.err().map(|error| format!("{error:#}")),
    };
    if let Err(error) = serde_json::to_vec(&outcome)
        .map_err(Into::into)
        .and_then(|raw| replace(&paths.root().join(LAST), &raw))
    {
        tracing::warn!(error = %format!("{error:#}"), "could not record how the backup went");
    }
    Some(outcome)
}

fn make(
    paths: &InstallationPaths,
    folder: &Path,
    key: &Path,
    at: jiff::Timestamp,
) -> Result<String> {
    super::ensure_supported_platform()?;
    let name = format!("{NAME_START}{}", at.strftime("%Y-%m-%d-%H%M%S"));
    let bundle = folder.join(&name);
    check_bundle_location("backup.folder", &bundle, paths)?;
    check_private_location(paths, folder)?;
    let key = read_recovery_key(key, paths, &bundle)?;
    let database = paths.root().join("browser/browser.db");
    let _browser = labby_browser::BrowserStorageLock::acquire_existing(&database)
        .with_context(|| format!("lock browser storage {}", database.display()))?;
    write_bundle(paths, &bundle, &key)?;
    Ok(name)
}

/// The bundles in `folder`, newest first.
pub(crate) fn stored(folder: &Path) -> Result<Vec<StoredBackup>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("read {}", folder.display()));
        }
    };
    let mut found: Vec<StoredBackup> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let path = entry.path();
            let looks_right = entry.file_type().ok()?.is_dir()
                && (path.join("manifest.json").is_file() || name.starts_with(NAME_START));
            looks_right.then(|| describe(name, path))
        })
        .collect();
    found.sort_by(|a, b| (b.made_at, &b.name).cmp(&(a.made_at, &a.name)));
    Ok(found)
}

fn describe(name: String, path: PathBuf) -> StoredBackup {
    let manifest: Option<DurableStateManifest> = read(&path.join("manifest.json"));
    // The tag is the last thing an export writes.
    let tag = path.join("manifest.hmac");
    let made_at = [&tag, &path]
        .into_iter()
        .find_map(|path| fs::metadata(path).ok()?.modified().ok())
        .and_then(|time| jiff::Timestamp::try_from(time).ok());
    StoredBackup {
        complete: manifest.is_some() && tag.is_file(),
        files: manifest.as_ref().map_or(0, |found| found.entries.len()),
        bytes: manifest.as_ref().map_or(0, |found| {
            found.entries.iter().map(|entry| entry.size).sum()
        }),
        version: manifest.map(|found| found.labby_version),
        name,
        path,
        made_at,
    }
}

/// Check every file of one bundle against its manifest and the manifest
/// against the recovery key. The installation is not touched.
pub(crate) fn check(
    paths: &InstallationPaths,
    folder: &Path,
    name: &str,
    key: &Path,
) -> Result<DurableStateManifest> {
    super::ensure_supported_platform()?;
    let plain = Path::new(name).components().count() == 1
        && Path::new(name).file_name().is_some_and(|file| file == name);
    ensure!(plain, "a backup is named by its folder alone");
    let bundle = folder.join(name);
    require_bundle(&bundle)?;
    check_bundle_location("name", &bundle, paths)?;
    check_private_location(paths, folder)?;
    let key = read_recovery_key(key, paths, &bundle)?;
    verify_bundle_authentication(&bundle, &key)?;
    verify_bundle_locked(&bundle, None)
}

/// Whether `key` can be used for a bundle in `folder`.
pub(crate) fn try_key(paths: &InstallationPaths, folder: &Path, key: &Path) -> Result<()> {
    read_recovery_key(key, paths, folder).map(drop)
}

/// Recheck at startup because the directory served by the console can change
/// between choosing the folder and writing a backup.
pub(crate) fn check_private_location(paths: &InstallationPaths, folder: &Path) -> Result<()> {
    let folder = super::canonicalize_external_allow_missing(folder)?;
    let config = crate::config::load_toml_from_fixed_root(&[paths.config_toml()])?;
    for served in std::env::var_os("LABBY_WEB_ASSETS_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain(config.web.assets_dir)
        .filter(|path| !path.as_os_str().is_empty())
    {
        let served = super::canonicalize_external_allow_missing(&std::path::absolute(served)?)?;
        ensure!(
            !folder.starts_with(served),
            "Choose another folder: Labby shows the files in this one to browsers."
        );
    }
    Ok(())
}

/// Whether bundles can be written to `folder`; makes it when it is missing.
pub(crate) fn prepare_folder(paths: &InstallationPaths, folder: &Path) -> Result<()> {
    check_bundle_location("folder", folder, paths)?;
    private_dir(folder)?;
    drop(
        tempfile::tempfile_in(folder)
            .with_context(|| format!("Labby may not write to {}", folder.display()))?,
    );
    Ok(())
}

/// Make a recovery key next to, but outside, the installation. An existing one
/// is kept: without it the backups it signed could not be restored.
pub(crate) fn make_key(paths: &InstallationPaths) -> Result<PathBuf> {
    let parent = paths
        .root()
        .parent()
        .context("the installation has no parent directory")?;
    let directory = parent.join("labby-recovery-key");
    let path = directory.join("recovery.key");
    check_private_location(paths, &directory)?;
    if path.exists() {
        read_recovery_key(&path, paths, &directory.join("no-bundle"))?;
        return Ok(path);
    }
    private_dir(&directory)?;
    let mut key = [0_u8; 32];
    getrandom::fill(&mut key).map_err(|error| anyhow::anyhow!("make a random key: {error}"))?;
    super::write_private(&path, hex::encode(key).as_bytes())?;
    super::sync_parent(&path)?;
    Ok(path)
}

/// Name of the setting that says where the recovery key is.
pub(crate) const KEY_SETTING: &str = RECOVERY_KEY_ENV;

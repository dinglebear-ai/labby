//! `backups.*`: ask for a backup, see and check the ones there are, and the
//! steps to restore one.
//!
//! A bundle holds every password and signing key in plain form, so it is never
//! sent to a browser or an agent. Restoring replaces the files of the running
//! gateway, so that is told in steps instead of done.

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Serialize;

use crate::config::LabConfig;
use crate::dispatch::error::ToolError;
use crate::durable_state::requested::{self, StoredBackup};
use crate::installation::InstallationPaths;

use super::settings::suggest::SettingsChoice;

#[cfg(test)]
mod tests;

/// Setting that says where backups are kept.
pub(super) const FOLDER_KEY: &str = "backup.folder";
const MOST_LISTED: usize = 50;

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct Backup {
    pub name: String,
    pub path: String,
    pub made_at: Option<String>,
    /// Labby version that made it.
    pub version: Option<String>,
    pub files: usize,
    pub bytes: u64,
    /// Whether it was written to the end; one that was not cannot be restored.
    pub complete: bool,
    /// What to do, in order, to put it back.
    pub restore: Vec<BackupStep>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct BackupStep {
    pub says: String,
    /// Command to run on the machine Labby runs on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct LastBackup {
    pub at: String,
    pub name: Option<String>,
    /// Why it was not made.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct Backups {
    /// Where backups are kept; `None` until a folder is chosen.
    pub folder: Option<String>,
    /// Where the key that proves a backup is genuine is kept.
    pub key: Option<String>,
    /// Whether a backup can be asked for.
    pub ready: bool,
    /// What is missing, in one sentence, while `ready` is false.
    pub missing: Option<String>,
    /// When a backup was asked for that the next start makes.
    pub requested_at: Option<String>,
    pub last: Option<LastBackup>,
    pub backups: Vec<Backup>,
    /// Whether there are more than are listed.
    pub more: bool,
    /// How to take a backup to another machine.
    pub take_elsewhere: Vec<BackupStep>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct BackupCheck {
    pub name: String,
    pub ok: bool,
    /// What was found, in one sentence.
    pub says: String,
    pub files: usize,
}

/// Where backups go and the key that signs them, as the next start sees them.
#[derive(Debug, Clone, Default)]
pub(super) struct Place {
    pub folder: Option<PathBuf>,
    pub key: Option<PathBuf>,
}

impl Place {
    pub fn of(config: &LabConfig, env: &dyn Fn(&str) -> Option<String>) -> Self {
        Self {
            folder: config.backup.folder.clone(),
            key: env(requested::KEY_SETTING)
                .filter(|path| !path.trim().is_empty())
                .map(PathBuf::from),
        }
    }

    /// Both paths, once they can be used.
    fn usable(&self, paths: &InstallationPaths) -> Result<(&Path, &Path), String> {
        let folder = self
            .folder
            .as_deref()
            .ok_or("Choose a folder for backups first.")?;
        let key = self
            .key
            .as_deref()
            .ok_or("The key that proves a backup is genuine has not been made yet.")?;
        requested::try_key(paths, folder, key)
            .map_err(|error| format!("The recovery key cannot be used: {error:#}."))?;
        Ok((folder, key))
    }
}

pub(super) fn list(paths: &InstallationPaths, place: &Place) -> Result<Backups, ToolError> {
    let stored = place
        .folder
        .as_deref()
        .map_or_else(|| Ok(Vec::new()), requested::stored)
        .map_err(failed)?;
    let missing = place.usable(paths).err();
    Ok(Backups {
        folder: place
            .folder
            .as_ref()
            .map(|folder| folder.display().to_string()),
        key: place.key.as_ref().map(|key| key.display().to_string()),
        ready: missing.is_none(),
        missing,
        requested_at: requested::request(paths).map(|asked| asked.requested_at.to_string()),
        last: requested::last(paths).map(|last| LastBackup {
            at: last.at.to_string(),
            name: last.name,
            problem: last.problem,
        }),
        more: stored.len() > MOST_LISTED,
        take_elsewhere: take_elsewhere(stored.first()),
        backups: stored
            .into_iter()
            .take(MOST_LISTED)
            .map(|stored| Backup {
                restore: restore_steps(&stored),
                made_at: stored.made_at.map(|at| at.to_string()),
                path: stored.path.display().to_string(),
                name: stored.name,
                version: stored.version,
                files: stored.files,
                bytes: stored.bytes,
                complete: stored.complete,
            })
            .collect(),
    })
}

/// Ask for a backup at the next start.
pub(super) fn request(paths: &InstallationPaths, place: &Place) -> Result<Backups, ToolError> {
    place.usable(paths).map_err(|missing| ToolError::Sdk {
        sdk_kind: "not_ready".into(),
        message: missing,
    })?;
    requested::ask(paths).map_err(failed)?;
    list(paths, place)
}

/// Withdraw the request, if one waits.
pub(super) fn cancel(paths: &InstallationPaths, place: &Place) -> Result<Backups, ToolError> {
    requested::cancel(paths).map_err(failed)?;
    list(paths, place)
}

pub(super) fn check(
    paths: &InstallationPaths,
    place: &Place,
    name: &str,
) -> Result<BackupCheck, ToolError> {
    let (folder, key) = place.usable(paths).map_err(|missing| ToolError::Sdk {
        sdk_kind: "not_ready".into(),
        message: missing,
    })?;
    if !requested::stored(folder)
        .map_err(failed)?
        .iter()
        .any(|stored| stored.name == name)
    {
        return Err(ToolError::Sdk {
            sdk_kind: "not_found".into(),
            message: format!("there is no backup named `{name}`; backups.list names them"),
        });
    }
    Ok(match requested::check(paths, folder, name, key) {
        Ok(manifest) => BackupCheck {
            name: name.to_owned(),
            ok: true,
            says: format!(
                "All {} files are there and unchanged.",
                manifest.entries.len()
            ),
            files: manifest.entries.len(),
        },
        Err(error) => BackupCheck {
            name: name.to_owned(),
            ok: false,
            says: format!("It cannot be restored: {error:#}."),
            files: 0,
        },
    })
}

/// A shell word that means exactly `path`.
fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

fn step(says: impl Into<String>) -> BackupStep {
    BackupStep {
        says: says.into(),
        command: None,
    }
}

fn run(says: impl Into<String>, command: String) -> BackupStep {
    BackupStep {
        says: says.into(),
        command: Some(command),
    }
}

fn restore_steps(backup: &StoredBackup) -> Vec<BackupStep> {
    if !backup.complete {
        return Vec::new();
    }
    let bundle = quoted(&backup.path);
    vec![
        step(
            "Stop Labby. Restoring replaces its files, so everything changed since the backup is lost.",
        ),
        run(
            "Check the backup.",
            format!("labby state verify --bundle {bundle}"),
        ),
        run(
            "Put it back. Labby lists what it will remove and asks first.",
            format!("labby state restore --bundle {bundle}"),
        ),
        step("Start Labby again."),
    ]
}

fn take_elsewhere(newest: Option<&StoredBackup>) -> Vec<BackupStep> {
    let Some((folder, backup)) = newest.and_then(|found| Some((found.path.parent()?, found)))
    else {
        return Vec::new();
    };
    vec![
        run(
            "A backup holds every password and key Labby has, so lock it before it leaves this machine.",
            format!(
                "tar -C {} -c {} | gpg --symmetric --output {}.tar.gpg",
                quoted(folder),
                quoted(Path::new(&backup.name)),
                quoted(&backup.path)
            ),
        ),
        step(
            "Copy the .tar.gpg file to the other machine, and keep the recovery key somewhere else than the backup.",
        ),
    ]
}

/// The folder and key a first backup needs. Choosing where secrets are written
/// is for whoever runs this Labby.
pub(super) struct Prepared {
    pub folder: PathBuf,
    /// Set when the key was made now, so the setting has to be saved.
    pub new_key: Option<PathBuf>,
}

pub(super) fn prepare(
    paths: &InstallationPaths,
    place: &Place,
    folder: Option<&str>,
) -> Result<Prepared, ToolError> {
    let folder = folder
        .map(str::trim)
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
        .or_else(|| place.folder.clone())
        .or_else(|| usual_folder(paths))
        .ok_or_else(|| ToolError::MissingParam {
            message: "`folder` is needed: this installation has no folder above it".into(),
            param: "folder".into(),
        })?;
    let (ok, says) = try_folder_in(paths, &folder);
    if !ok {
        return Err(ToolError::InvalidParam {
            message: says,
            param: "folder".into(),
        });
    }
    requested::prepare_folder(paths, &folder).map_err(|error| ToolError::InvalidParam {
        message: format!("the folder cannot be used: {error:#}"),
        param: "folder".into(),
    })?;
    let new_key = match &place.key {
        Some(key) => {
            requested::try_key(paths, &folder, key).map_err(|error| ToolError::InvalidParam {
                message: format!(
                    "{} names a key that cannot be used: {error:#}",
                    requested::KEY_SETTING
                ),
                param: requested::KEY_SETTING.into(),
            })?;
            None
        }
        None => Some(requested::make_key(paths).map_err(failed)?),
    };
    Ok(Prepared { folder, new_key })
}

fn usual_folder(paths: &InstallationPaths) -> Option<PathBuf> {
    Some(paths.root().parent()?.join("labby-backups"))
}

/// Folders to offer before anybody types one.
pub(super) fn folder_choices() -> Vec<SettingsChoice> {
    InstallationPaths::resolve()
        .ok()
        .and_then(|paths| usual_folder(&paths))
        .map(|folder| {
            let path = folder.display().to_string();
            SettingsChoice {
                value: path.clone().into(),
                label: "Next to Labby's own folder".to_owned(),
                detail: Some(path),
                group: Some("Usual"),
                recommended: true,
                current: false,
            }
        })
        .into_iter()
        .collect()
}

/// Whether backups can go to `path`, and why not. Nothing is made.
pub(super) fn try_folder(path: &str) -> (bool, String) {
    match InstallationPaths::resolve() {
        Ok(paths) => try_folder_in(&paths, Path::new(path)),
        Err(_) => (false, "Labby's own folder could not be found.".to_owned()),
    }
}

fn try_folder_in(paths: &InstallationPaths, folder: &Path) -> (bool, String) {
    if !folder.is_absolute() {
        return (false, "Give the whole path, starting with /.".to_owned());
    }
    if folder.starts_with(paths.root()) {
        return (
            false,
            "Choose a folder outside Labby's own: a backup in there would be lost with it."
                .to_owned(),
        );
    }
    // Everything in that folder is handed to whoever opens the console.
    let served = std::env::var_os("LABBY_WEB_ASSETS_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain(
            crate::config::load_toml(&[paths.config_toml()])
                .ok()
                .and_then(|config| config.web.assets_dir),
        )
        .any(|served| folder.starts_with(served));
    if served {
        return (
            false,
            "Choose another folder: Labby shows the files in this one to browsers.".to_owned(),
        );
    }
    if folder.is_file() {
        return (false, "That is a file, not a folder.".to_owned());
    }
    if folder.is_dir() {
        (true, "Backups can go there.".to_owned())
    } else {
        (true, "Labby makes this folder.".to_owned())
    }
}

fn failed(error: anyhow::Error) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: format!("{error:#}"),
    }
}

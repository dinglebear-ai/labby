//! Folders on this machine to pick from, and files of a wanted kind. Names only.

use std::path::{Path, PathBuf};

use super::{SettingsFolder, SettingsFolders};

const MOST_FOLDERS: usize = 200;

/// The folders in `path`. An unfinished name lists what it could become, and
/// nothing at all lists the home folder of the account Labby runs as.
pub(in crate::dispatch::setup) fn folders(path: &str) -> SettingsFolders {
    let listed = listed(path, &[]);
    SettingsFolders {
        path: listed.path,
        parent: listed.parent,
        folders: listed.folders,
        more: listed.more,
        problem: listed.problem,
    }
}

#[derive(Debug, Default)]
pub(super) struct Listed {
    pub path: String,
    pub parent: Option<String>,
    pub folders: Vec<SettingsFolder>,
    /// Only those that end in one of the wanted endings.
    pub files: Vec<SettingsFolder>,
    pub more: bool,
    pub problem: Option<String>,
}

pub(super) fn listed(path: &str, endings: &[&str]) -> Listed {
    let (folder, prefix) = place(path.trim());
    let mut answer = Listed {
        path: folder.display().to_string(),
        parent: folder.parent().map(|parent| parent.display().to_string()),
        ..Listed::default()
    };
    let entries = match std::fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(error) => {
            answer.problem = Some(match error.kind() {
                std::io::ErrorKind::NotFound => format!("There is no folder {}.", answer.path),
                std::io::ErrorKind::PermissionDenied => {
                    format!("Labby may not look into {}.", answer.path)
                }
                _ => format!("{} is not a folder Labby can read.", answer.path),
            });
            return answer;
        }
    };
    let prefix = prefix.to_lowercase();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.to_lowercase().starts_with(&prefix)
            || (name.starts_with('.') && !prefix.starts_with('.'))
        {
            continue;
        }
        let ending = path.extension().and_then(|ending| ending.to_str());
        let list = if path.is_dir() {
            &mut answer.folders
        } else if ending.is_some_and(|ending| endings.contains(&ending)) {
            &mut answer.files
        } else {
            continue;
        };
        list.push(SettingsFolder {
            path: path.display().to_string(),
            name,
        });
    }
    for list in [&mut answer.folders, &mut answer.files] {
        list.sort_by_key(|entry| entry.name.to_lowercase());
        answer.more |= list.len() > MOST_FOLDERS;
        list.truncate(MOST_FOLDERS);
    }
    answer
}

/// The folder to list and what the names in it have to start with.
fn place(path: &str) -> (PathBuf, String) {
    let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    if path.is_empty() || path == "~" {
        return (home, String::new());
    }
    let full = path
        .strip_prefix("~/")
        .map_or_else(|| Path::new("/").join(path), |rest| home.join(rest));
    if full.is_dir() {
        return (full, String::new());
    }
    match (full.parent(), full.file_name()) {
        (Some(parent), Some(name)) if parent.is_dir() => {
            (parent.to_path_buf(), name.to_string_lossy().into_owned())
        }
        _ => (full, String::new()),
    }
}

//! What is known of the folders sessions work in, for the list of sessions:
//! the project each belongs to, and how much in it differs from its last
//! commit. `server/upkeep.rs` looks at them.
//!
//! It is kept for each owner's folder and not for each session, since many
//! sessions share one.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use ahp_types::state::ProjectInfo;
use serde_json::{Value, json};

use super::{Core, SessionEntry};
use crate::OwnerId;
use crate::host::Chore;

/// What a look at a folder counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::host) enum Changes {
    /// The folder is in no repository.
    NoRepository,
    Counted {
        /// The folder, free of links, and the top of its repository.
        folder: PathBuf,
        top: PathBuf,
        files: i64,
        additions: i64,
        deletions: i64,
    },
}

#[derive(Default)]
pub(super) struct Folder {
    /// `None` until it was looked up.
    project: Option<ProjectInfo>,
    /// `None` when it is not known, as before the first look.
    changes: Option<Changes>,
    /// A look goes on, or the pause after one.
    counting: bool,
    /// Another is wanted after that.
    again: bool,
}

/// The folders of each owner, by their URI.
pub(super) type Folders = HashMap<OwnerId, HashMap<String, Folder>>;

impl Core {
    /// Look up the projects of a session's folders that nobody has yet.
    pub(super) fn find_projects(&mut self, session: &str) {
        let entry = self.sessions.get(session);
        let Some(entry) = entry.filter(|entry| entry.parent.is_none()) else {
            return;
        };
        let known = self.folders.entry(entry.owner.clone()).or_default();
        let mut new = Vec::new();
        for directory in entry.state.working_directories.iter().flatten() {
            known.entry(directory.clone()).or_insert_with(|| {
                new.push(directory.clone());
                Folder::default()
            });
        }
        if !new.is_empty() {
            let owner = entry.owner.clone();
            self.chore(Chore::Projects(owner, new));
        }
    }

    /// A turn of `chat` ended: count what is changed in its session's folders.
    pub(super) fn count_changes(&mut self, chat: &str) {
        // As for changesets.
        if cfg!(not(unix)) {
            return;
        }
        let Some(session) = self.session_of(chat).map(|uri| self.shown_in(&uri)) else {
            return;
        };
        let Some(entry) = self.sessions.get(&session) else {
            return;
        };
        let owner = entry.owner.clone();
        let Some(known) = self.folders.get_mut(&owner) else {
            return;
        };
        let mut due = Vec::new();
        for directory in entry.state.working_directories.iter().flatten() {
            if let Some(folder) = known.get_mut(directory) {
                if folder.counting {
                    folder.again = true;
                } else {
                    folder.counting = true;
                    due.push(directory.clone());
                }
            }
        }
        for directory in due {
            self.chore(Chore::Count(owner.clone(), directory));
        }
    }

    /// The pause after a look is over. Whether another was wanted meanwhile.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(in crate::host) fn count_again(&mut self, owner: &OwnerId, directory: &str) -> bool {
        let folder = self.folder_mut(owner, directory);
        folder.is_some_and(|folder| {
            folder.counting = std::mem::take(&mut folder.again);
            folder.counting
        })
    }

    pub(in crate::host) fn project_found(
        &mut self,
        owner: &OwnerId,
        directory: &str,
        project: ProjectInfo,
    ) {
        self.know(owner, directory, |folder| {
            folder.project.replace(project.clone()) != Some(project)
        });
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub(in crate::host) fn changes_counted(
        &mut self,
        owner: &OwnerId,
        directory: &str,
        changes: Option<Changes>,
    ) {
        self.know(owner, directory, |folder| {
            let news = folder.changes != changes;
            folder.changes = changes;
            news
        });
    }

    fn folder_mut(&mut self, owner: &OwnerId, directory: &str) -> Option<&mut Folder> {
        self.folders.get_mut(owner)?.get_mut(directory)
    }

    /// Note what `learn` adds about a folder, and tell of it if that is news.
    fn know(&mut self, owner: &OwnerId, directory: &str, learn: impl FnOnce(&mut Folder) -> bool) {
        if !self.folder_mut(owner, directory).is_some_and(learn) {
            return;
        }
        let lists = |entry: &SessionEntry| {
            let mut listed = entry.state.working_directories.iter().flatten();
            entry.owner == *owner && listed.any(|listed| listed == directory)
        };
        let sessions = self.sessions.iter();
        let sessions = sessions.filter(|(_, entry)| entry.parent.is_none() && lists(entry));
        let sessions: Vec<String> = sessions.map(|(uri, _)| uri.clone()).collect();
        for session in sessions {
            self.publish_summary(&session);
        }
    }

    /// Forget the folders of an owner that no session lists any more.
    pub(super) fn forget_folders(&mut self, owner: &OwnerId) {
        let Some(mut known) = self.folders.remove(owner) else {
            return;
        };
        let own = self.sessions.values().filter(|entry| entry.owner == *owner);
        let listed: HashSet<&String> = own
            .flat_map(|entry| entry.state.working_directories.iter().flatten())
            .collect();
        known.retain(|directory, _| listed.contains(directory));
        if !known.is_empty() {
            self.folders.insert(owner.clone(), known);
        }
    }

    /// The project of a session: that of its first folder.
    pub(super) fn project_in(&self, entry: &SessionEntry) -> Option<&ProjectInfo> {
        let first = entry.state.working_directories.as_ref()?.first()?;
        self.folders.get(&entry.owner)?.get(first)?.project.as_ref()
    }

    /// What is changed in all of a session's folders. `None` when that is not
    /// known of each of them, or none is in a repository.
    pub(super) fn changes_in(&self, entry: &SessionEntry) -> Option<Value> {
        let known = self.folders.get(&entry.owner)?;
        let mut counted = Vec::new();
        for directory in entry.state.working_directories.iter().flatten() {
            if let Changes::Counted {
                folder,
                top,
                files,
                additions,
                deletions,
            } = known.get(directory)?.changes.as_ref()?
            {
                counted.push((folder, top, [files, additions, deletions]));
            }
        }
        if counted.is_empty() {
            return None;
        }
        counted.sort_unstable();
        counted.dedup_by_key(|(folder, ..)| *folder);
        // What is in a folder of the same repository around it is counted there.
        let around = |inner: &PathBuf, of: &PathBuf| {
            let mut others = counted.iter();
            others
                .any(|(folder, top, _)| *top == of && *folder != inner && inner.starts_with(folder))
        };
        let [files, additions, deletions] = counted
            .iter()
            .filter(|(folder, top, _)| !around(folder, top))
            .fold([0; 3], |sum, (_, _, counts)| {
                [sum[0] + counts[0], sum[1] + counts[1], sum[2] + counts[2]]
            });
        Some(json!({"files": files, "additions": additions, "deletions": deletions}))
    }

    /// The first folders of an owner's sessions, the last used first.
    pub(in crate::host) fn recent_folders(&self, owner: &OwnerId, most: usize) -> Vec<String> {
        let own = self.sessions.iter();
        let own = own.filter(|(_, entry)| entry.owner == *owner && entry.parent.is_none());
        let mut own: Vec<_> = own
            .filter_map(|(uri, entry)| {
                let first = entry.state.working_directories.as_ref()?.first()?;
                Some((std::cmp::Reverse(entry.modified_at()), uri, first))
            })
            .collect();
        own.sort_unstable();
        let mut folders: Vec<String> = Vec::new();
        for (_, _, folder) in own {
            if folders.len() < most && !folders.contains(folder) {
                folders.push(folder.clone());
            }
        }
        folders
    }
}

//! Changesets as AHP channels: which ones a session has, who may see one, and
//! what its channel shows.
//!
//! A session has one for each of its working directories. What is in it comes
//! from `host/resources/changesets.rs`, which looks at the folder while a client is
//! subscribed. A list can be megabytes long, so it stays out of the replay
//! ring, and a client that missed a change gets snapshots when it reconnects.

#![cfg_attr(not(unix), allow(dead_code))]

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ahp_types::errors::{ahp_error_codes as ahp_codes, json_rpc_error_codes as rpc_codes};
use ahp_types::state::{ChangesetFile, ChangesetOperationStatus, ChangesetState, ChangesetStatus};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::folders::Changes;
use super::watches::Grant;
use super::{ConnId, Core, RpcError, action, not_found, notification, rpc_error};
use crate::OwnerId;
use crate::host::dispatchable::{Kind, changeset_uri, kind_of, new_changeset_uri, uri_path};
use crate::host::window::Pushed;

/// With more files different than this, the whole list is sent again.
const MAX_SINGLE: usize = 32;

/// The one operation.
pub(in crate::host) const REVERT: &str = "revert";

/// Where a changeset's files are.
#[derive(Debug, Clone)]
pub(in crate::host) struct Source {
    /// The changeset's channel.
    pub(in crate::host) uri: String,
    /// Which one of that channel.
    inc: u64,
    /// The working directory it is about, and nothing else.
    pub(in crate::host) grant: Grant,
    /// Wakes the task that watches it.
    pub(in crate::host) look: Arc<Notify>,
}

pub(super) struct ChangesetEntry {
    pub(super) inc: u64,
    pub(super) owner: OwnerId,
    session: String,
    /// The working directory, as the session lists it.
    directory: String,
    pub(super) state: ChangesetState,
    pub(super) subs: HashSet<ConnId>,
    /// The serverSeq of its last change.
    pub(super) changed: u64,
    /// A task looks at its folder.
    followed: bool,
    look: Arc<Notify>,
    /// Held by the operation that runs.
    turn: Arc<tokio::sync::Mutex<()>>,
}

fn new_state() -> ChangesetState {
    serde_json::from_value(json!({
        "status": "computing",
        "files": [],
        "operations": [{
            "id": REVERT,
            "label": "Discard changes",
            "description": "Put the file back as it was in the last commit. A staged version of it goes too",
            "scopes": ["resource"],
            // One question for all files, and clients show it as it is.
            "confirmation": "Discard the uncommitted changes in this file? This cannot be undone. A staged version goes too, also one that differs from the file, and a new file is deleted for good.",
            "icon": "discard",
            "status": "idle",
        }],
    }))
    .expect("changeset state literal")
}

impl Core {
    /// Give a session a changeset for each of its working directories, and
    /// close those of the ones it no longer has. `announce` is for a session that
    /// clients can already have seen.
    pub(super) fn sync_changesets(&mut self, session: &str, announce: bool) {
        self.find_projects(session);
        // Reading a changeset needs Unix file access.
        if cfg!(not(unix)) {
            return;
        }
        let Some(entry) = self.sessions.get(session) else {
            return;
        };
        // The folders are those of the session that shows this one's chats.
        if entry.parent.is_some() {
            return;
        }
        let owner = entry.owner.clone();
        // Without any it need not look for its own among those of all sessions.
        let had_some = entry.state.changesets.is_some();
        let mut directories = entry.state.working_directories.clone().unwrap_or_default();
        directories.retain(|directory| uri_path(directory).is_some());
        let mut uris: HashMap<String, String> = HashMap::new();
        if had_some {
            self.close_changesets(|changeset| {
                changeset.session == session && !directories.contains(&changeset.directory)
            });
            let own = self.changesets.iter();
            uris.extend(
                own.filter(|(_, changeset)| changeset.session == session)
                    .map(|(uri, changeset)| (changeset.directory.clone(), uri.clone())),
            );
        }
        for directory in &directories {
            if uris.contains_key(directory) {
                continue;
            }
            let uri = new_changeset_uri();
            let inc = self.next_inc();
            self.changesets.insert(
                uri.clone(),
                ChangesetEntry {
                    inc,
                    owner: owner.clone(),
                    session: session.to_owned(),
                    directory: directory.clone(),
                    state: new_state(),
                    subs: HashSet::new(),
                    changed: self.seq,
                    followed: false,
                    look: Arc::default(),
                    turn: Arc::default(),
                },
            );
            uris.insert(directory.clone(), uri);
        }
        let several = directories.len() > 1;
        let catalogue: Vec<Value> = directories
            .iter()
            .map(|directory| {
                let folder = uri_path(directory).unwrap_or_default();
                let label = match folder.file_name().filter(|_| several) {
                    Some(name) => format!("Uncommitted changes in {}", name.to_string_lossy()),
                    None => "Uncommitted changes".to_owned(),
                };
                json!({
                    "label": label,
                    "uriTemplate": uris[directory],
                    "description": folder.to_string_lossy(),
                    "changeKind": "uncommitted",
                    "capabilities": {"review": {}},
                })
            })
            .collect();
        let had = self.sessions[session].state.changesets.as_ref();
        if had.map_or(json!([]), super::to_value) == json!(catalogue) {
            return;
        }
        let mut change = json!({"type": "session/changesetsChanged"});
        if !catalogue.is_empty() {
            change["changesets"] = json!(catalogue);
        }
        if announce {
            self.commit_internal(session, action(change));
            self.forget_folders(&owner);
        } else if let Some(entry) = self.sessions.get_mut(session) {
            entry.state.changesets = serde_json::from_value(json!(catalogue)).ok();
        }
    }

    /// Whether a changeset changed after `floor`.
    pub(super) fn missed_changeset(&self, uri: &str, floor: u64) -> bool {
        let changeset = self.changesets.get(uri);
        changeset.is_some_and(|changeset| changeset.changed > floor)
    }

    /// Close the changesets of a session that ends.
    pub(super) fn close_changesets_of(&mut self, session: &str) {
        self.close_changesets(|changeset| changeset.session == session);
    }

    fn close_changesets(&mut self, picked: impl Fn(&ChangesetEntry) -> bool) {
        let closing: Vec<String> = self
            .changesets
            .iter()
            .filter(|(_, changeset)| picked(changeset))
            .map(|(uri, _)| uri.clone())
            .collect();
        for uri in closing {
            let Some(changeset) = self.changesets.remove(&uri) else {
                continue;
            };
            // Not through the reducer, to which clearing an empty list is
            // nothing: it is how subscribers hear of the end.
            self.seq += 1;
            let envelope = json!({
                "channel": uri,
                "action": {"type": "changeset/cleared"},
                "serverSeq": self.seq,
            });
            let message = Arc::new(notification("action", envelope));
            for conn in changeset.subs {
                // The resource is gone, but the window still owes the client
                // its terminal clear. Retire only its resource subscription now;
                // the ordinary-close notice drains under existing credit.
                let Some(entry) = self.conns.get_mut(&conn) else {
                    continue;
                };
                entry.subs.remove(&uri);
                entry.incoming.remove(&uri);
                match entry
                    .windows
                    .finish(&uri, &message, self.limits.replay_bytes)
                {
                    Pushed::Ordinary => self.tell(conn, Arc::clone(&message)),
                    Pushed::Waits => {}
                    Pushed::Overflow => self.fell_behind(conn),
                }
            }
            // Its task then sees that it is gone.
            changeset.look.notify_one();
        }
    }

    fn changeset_source(&self, uri: &str) -> Option<Source> {
        let changeset = self.changesets.get(uri)?;
        Some(Source {
            uri: uri.to_owned(),
            inc: changeset.inc,
            grant: self.directory_grant(&changeset.session, &changeset.directory)?,
            look: Arc::clone(&changeset.look),
        })
    }

    /// Any changeset of the owner's about a working directory.
    pub(in crate::host) fn source_of_folder(
        &self,
        owner: &OwnerId,
        directory: &str,
    ) -> Option<Source> {
        let (uri, _) = self
            .changesets
            .iter()
            .find(|(_, one)| one.owner == *owner && one.directory == directory)?;
        self.changeset_source(uri)
    }

    /// Keep what a look for a watched changeset counted, for the list of
    /// sessions.
    pub(in crate::host) fn changeset_counted(&mut self, source: &Source, changes: Option<Changes>) {
        if let Some(changeset) = self.same_changeset(source) {
            let (owner, directory) = (changeset.owner.clone(), changeset.directory.clone());
            self.changes_counted(&owner, &directory, changes);
        }
    }

    /// The changesets that somebody watches and no task looks after yet. The
    /// caller starts one for each.
    pub(in crate::host) fn unfollowed_changesets(&mut self) -> Vec<Source> {
        let new: Vec<String> = self
            .changesets
            .iter()
            .filter(|(_, changeset)| !changeset.followed && !changeset.subs.is_empty())
            .map(|(uri, _)| uri.clone())
            .collect();
        new.into_iter()
            .filter_map(|uri| {
                let source = self.changeset_source(&uri)?;
                self.changesets.get_mut(&uri)?.followed = true;
                Some(source)
            })
            .collect()
    }

    /// Whether anybody still watches a changeset. When not, its task ends.
    pub(in crate::host) fn changeset_watched(&mut self, source: &Source) -> bool {
        let Some(changeset) = self.same_changeset(source) else {
            return false;
        };
        if !changeset.subs.is_empty() {
            return true;
        }
        changeset.followed = false;
        // Whoever comes next is not to take the old list for a new one.
        if changeset.state.status == ChangesetStatus::Ready {
            self.commit_internal(
                &source.uri,
                action(json!({"type": "changeset/statusChanged", "status": "recomputing"})),
            );
        }
        false
    }

    /// The subscribers with more than `most` messages yet to take, or whose
    /// window is full.
    pub(in crate::host) fn changeset_behind(&self, source: &Source, most: usize) -> Vec<ConnId> {
        let subs = self.changesets.get(&source.uri).map(|c| c.subs.iter());
        let behind = |conn: &ConnId| {
            let window = self.conns.get(conn).map(|entry| &entry.windows);
            window.is_some_and(|windows| windows.waits(&source.uri))
                || self.waiting(*conn).is_some_and(|n| n > most)
        };
        subs.into_iter().flatten().copied().filter(behind).collect()
    }

    fn same_changeset(&mut self, source: &Source) -> Option<&mut ChangesetEntry> {
        self.changesets
            .get_mut(&source.uri)
            .filter(|changeset| changeset.inc == source.inc)
    }

    /// A look at a changeset's folder found `outcome`: its files, or why there
    /// are none.
    pub(in crate::host) fn changeset_looked(
        &mut self,
        source: &Source,
        outcome: Result<Vec<Value>, Value>,
    ) {
        let Some(changeset) = self.same_changeset(source) else {
            return;
        };
        let files = match outcome {
            Ok(files) => files,
            Err(error) => {
                let had = changeset.state.error.as_ref().map(super::to_value);
                if had.as_ref() != Some(&error) {
                    self.commit_internal(
                        &source.uri,
                        action(json!({
                            "type": "changeset/statusChanged", "status": "error", "error": error,
                        })),
                    );
                }
                return;
            }
        };
        let files: Vec<ChangesetFile> = files
            .into_iter()
            .filter_map(|file| serde_json::from_value(file).ok())
            .collect();
        let old: HashMap<&str, &ChangesetFile> = changeset
            .state
            .files
            .iter()
            .map(|file| (file.id.as_str(), file))
            .collect();
        let mut new = Vec::new();
        let mut kept = HashSet::new();
        let mut all = Vec::with_capacity(files.len());
        for mut file in files {
            let had = old.get(file.id.as_str());
            // Reviewed is what was looked at, not what came after it.
            if let Some(had) = had.filter(|had| had.nonce == file.nonce) {
                file.reviewed = had.reviewed;
            }
            if had.is_none_or(|had| **had != file) {
                new.push(super::to_value(&file));
            }
            kept.insert(file.id.clone());
            all.push(super::to_value(&file));
        }
        let gone: Vec<String> = old
            .keys()
            .filter(|id| !kept.contains(**id))
            .map(|id| (*id).to_owned())
            .collect();
        let first = changeset.state.status == ChangesetStatus::Computing;
        let ready = changeset.state.status == ChangesetStatus::Ready;
        if first || new.len() + gone.len() > MAX_SINGLE {
            if !all.is_empty() || !gone.is_empty() {
                self.commit_internal(
                    &source.uri,
                    action(json!({"type": "changeset/contentChanged", "files": all})),
                );
            }
        } else {
            for id in gone {
                self.commit_internal(
                    &source.uri,
                    action(json!({"type": "changeset/fileRemoved", "fileId": id})),
                );
            }
            for file in new {
                self.commit_internal(
                    &source.uri,
                    action(json!({"type": "changeset/fileSet", "file": file})),
                );
            }
        }
        if !ready {
            self.commit_internal(
                &source.uri,
                action(json!({"type": "changeset/statusChanged", "status": "ready"})),
            );
        }
    }

    /// The changeset `uri`, when `conn` may see it.
    fn visible_changeset(&self, conn: ConnId, uri: &str) -> Result<&ChangesetEntry, RpcError> {
        self.visible_inc(conn, uri)
            .filter(|_| kind_of(uri) == Some(Kind::Changeset))
            .and_then(|_| self.changesets.get(uri))
            .ok_or_else(|| not_found(uri))
    }

    /// What an operation on a changeset holds while it runs.
    pub(in crate::host) fn changeset_turn(
        &self,
        conn: ConnId,
        uri: &str,
    ) -> Result<Arc<tokio::sync::Mutex<()>>, RpcError> {
        self.visible_changeset(conn, uri)
            .map(|changeset| Arc::clone(&changeset.turn))
    }

    /// Check that a changeset offers an operation for this scope.
    pub(in crate::host) fn changeset_operation(
        &self,
        conn: ConnId,
        uri: &str,
        operation: &str,
        scope: &str,
    ) -> Result<Source, RpcError> {
        let changeset = self.visible_changeset(conn, uri)?;
        let invalid = |message: String| rpc_error(rpc_codes::INVALID_PARAMS, message);
        let offered = changeset.state.operations.iter().flatten();
        let offered = offered
            .into_iter()
            .find(|offered| offered.id == operation)
            .ok_or_else(|| invalid(format!("this changeset has no operation {operation:?}")))?;
        if offered.status == ChangesetOperationStatus::Disabled {
            return Err(rpc_error(ahp_codes::CONFLICT, "the operation is disabled"));
        }
        let scopes = super::to_value(&offered.scopes);
        if !scopes
            .as_array()
            .is_some_and(|scopes| scopes.contains(&json!(scope)))
        {
            return Err(invalid(format!(
                "{operation:?} works on one whole file at a time, not on a {scope}"
            )));
        }
        self.changeset_source(uri).ok_or_else(|| not_found(uri))
    }

    /// The nonce last sent for a changed file.
    pub(in crate::host) fn changeset_nonce(&self, uri: &str, file: &str) -> Option<String> {
        let files = &self.changesets.get(uri)?.state.files;
        files.iter().find(|f| f.id == file)?.nonce.clone()
    }

    /// An operation started.
    pub(in crate::host) fn changeset_running(&mut self, source: &Source, operation: &str) {
        self.operation_status(source, operation, json!({"status": "running"}));
    }

    /// An operation ended, with an error if it failed.
    pub(in crate::host) fn changeset_ran(
        &mut self,
        source: &Source,
        operation: &str,
        error: Option<Value>,
    ) {
        let status = match error {
            Some(error) => json!({"status": "error", "error": error}),
            None => json!({"status": "idle"}),
        };
        self.operation_status(source, operation, status);
    }

    fn operation_status(&mut self, source: &Source, operation: &str, mut change: Value) {
        if self.same_changeset(source).is_some() {
            change["type"] = json!("changeset/operationStatusChanged");
            change["operationId"] = json!(operation);
            self.commit_internal(&source.uri, action(change));
        }
    }

    /// The changeset with this id that lists `content` as what a file was
    /// before, when `conn` may see it.
    pub(in crate::host) fn changeset_of_blob(
        &self,
        conn: ConnId,
        id: &str,
        content: &str,
    ) -> Option<Source> {
        let uri = changeset_uri(id);
        let changeset = self.visible_changeset(conn, &uri).ok()?;
        let listed = changeset.state.files.iter().any(|file| {
            let before = file.edit.before.as_ref();
            before.is_some_and(|before| before.content.uri == content)
        });
        listed.then(|| self.changeset_source(&uri)).flatten()
    }

    #[cfg(test)]
    pub(in crate::host) fn seed_changeset_for_test(&mut self, uri: &str, state: ChangesetState) {
        let entry = ChangesetEntry {
            inc: 1,
            owner: OwnerId::new("fixture"),
            session: String::new(),
            directory: String::new(),
            state,
            subs: HashSet::new(),
            changed: 0,
            followed: false,
            look: Arc::default(),
            turn: Arc::default(),
        };
        self.changesets.insert(uri.to_owned(), entry);
    }

    #[cfg(test)]
    pub(in crate::host) fn changesets_open(&self) -> usize {
        self.changesets.len()
    }

    #[cfg(test)]
    pub(in crate::host) fn changeset_state(&self, uri: &str) -> Option<Value> {
        self.changesets.get(uri).map(|c| super::to_value(&c.state))
    }
}

#[cfg(test)]
#[path = "changesets_closing_tests.rs"]
mod closing_tests;

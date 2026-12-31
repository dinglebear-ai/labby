//! File watches as AHP channels: who may subscribe to one, and when it ends.
//!
//! A watch lives as long as someone is subscribed to it. The watcher itself
//! belongs to its own task (`host/resources/watch.rs`), which ends when the
//! [`Watch`] here is dropped.

#![cfg_attr(not(unix), allow(dead_code))]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ahp_types::errors::ahp_error_codes as ahp_codes;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{ConnId, Core, RpcError, notification, rpc_error};
use crate::OwnerId;
use crate::host::dispatchable;
use crate::host::server::workspace_of;

/// Most watches at once, for one owner and for the whole host. Each holds one
/// of the few watchers (128 on many Linux hosts) an OS user may have.
const OWNER_WATCHES: usize = 16;
const HOST_WATCHES: usize = 64;

/// Messages waiting for one subscriber before a watch holds its changes back
/// and merges them.
const BEHIND: usize = 64;

/// A folder that one of an owner's sessions gives them access to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::host) struct Grant {
    session: String,
    /// The working directory, as the session lists it. `None` for the
    /// session's own folder.
    listed: Option<String>,
    pub(in crate::host) folder: PathBuf,
}

impl Grant {
    /// The folder of a Code Mode run, for an artifact that is shown from it.
    pub(in crate::host) fn of_run(folder: PathBuf) -> Self {
        Self {
            session: String::new(),
            listed: Some(String::new()),
            folder,
        }
    }

    /// Whether this is a session's own folder, which Labby made.
    pub(in crate::host) const fn is_own(&self) -> bool {
        self.listed.is_none()
    }
}

pub(super) struct Watch {
    pub(super) owner: OwnerId,
    pub(super) state: Value,
    pub(super) subs: HashSet<ConnId>,
    /// Somebody subscribed once, so it ends with its last subscriber.
    pub(super) subscribed: bool,
    /// The connection that made it, which may still subscribe.
    creator: ConnId,
    grant: Grant,
    /// What it watches, free of links.
    real: PathBuf,
    /// Dropped with the watch, which ends the watcher's task.
    _stop: oneshot::Sender<()>,
}

impl Core {
    /// The folders `conn` may reach files in: the working directories of its
    /// owner's sessions, and the own folder of each session without one.
    pub(in crate::host) fn grants(&self, conn: ConnId, workspaces: Option<&Path>) -> Vec<Grant> {
        let Some(owner) = self.owner_of(conn) else {
            return Vec::new();
        };
        let mut grants = Vec::new();
        // What a session's other chats use is the session's.
        let shown = |entry: &&super::SessionEntry| entry.owner == owner && entry.parent.is_none();
        for (uri, entry) in self.sessions.iter().filter(|(_, s)| shown(s)) {
            let listed = entry.state.working_directories.as_deref();
            let listed = listed.unwrap_or_default();
            for directory in listed {
                if let Some(folder) = dispatchable::uri_path(directory) {
                    grants.push(Grant {
                        session: uri.clone(),
                        listed: Some(directory.clone()),
                        folder,
                    });
                }
            }
            // Not before its agent started once: until then the folder may still
            // hold what an earlier session with that id left.
            if listed.is_empty()
                && entry.record.is_some()
                && let Some(folder) = workspaces.and_then(|root| workspace_of(root, &entry.id))
            {
                grants.push(Grant {
                    session: uri.clone(),
                    listed: None,
                    folder,
                });
            }
        }
        grants
    }

    /// The folders that the agent of `channel` works in, the one it runs in
    /// first. `channel` is a chat, or a session for its first chat.
    pub(in crate::host) fn folders_of(
        &self,
        conn: ConnId,
        channel: &str,
        workspaces: Option<&Path>,
    ) -> Vec<Grant> {
        let visible = self.visible_inc(conn, channel).is_some();
        let Some(own) = self.session_of(channel).filter(|_| visible) else {
            return Vec::new();
        };
        let shown = self.shown_in(&own);
        let folders = self.agent_folders(&own);
        let listed = folders
            .iter()
            .filter_map(|folder| self.directory_grant(&shown, folder));
        let listed: Vec<Grant> = listed.collect();
        if !listed.is_empty() {
            return listed;
        }
        let mut all = self.grants(conn, workspaces);
        all.retain(|grant| grant.is_own() && grant.session == shown);
        all
    }

    /// One working directory of a session, while the session lists it.
    pub(super) fn directory_grant(&self, session: &str, directory: &str) -> Option<Grant> {
        let entry = self.sessions.get(session)?;
        let listed = entry.state.working_directories.as_deref()?;
        let listed = listed.iter().find(|listed| *listed == directory)?;
        Some(Grant {
            session: session.to_owned(),
            listed: Some(listed.clone()),
            folder: dispatchable::uri_path(listed)?,
        })
    }

    /// Whether one of the owner's sessions, not only the one it was made
    /// through, still gives access to what `watch` watches.
    fn still_grants(&self, watch: &Watch) -> bool {
        let Grant {
            session,
            listed,
            folder,
        } = &watch.grant;
        if listed.is_none() {
            return self.sessions.get(session).is_some_and(|entry| {
                let listed = entry.state.working_directories.as_deref();
                entry.owner == watch.owner && listed.unwrap_or_default().is_empty()
            });
        }
        self.sessions
            .values()
            .filter(|entry| entry.owner == watch.owner && entry.parent.is_none())
            .flat_map(|entry| entry.state.working_directories.iter().flatten())
            .filter_map(|directory| dispatchable::uri_path(directory))
            // `real` has no links in it, so what it is in by name holds it.
            .any(|open| open == *folder || watch.real.starts_with(open))
    }

    /// Whether `conn` may add a watch.
    pub(in crate::host) fn watch_room(&self, conn: ConnId) -> Result<OwnerId, RpcError> {
        let owner = self
            .owner_of(conn)
            .filter(|_| self.is_open(conn))
            .ok_or_else(|| rpc_error(ahp_codes::NOT_FOUND, "connection closed"))?;
        let own = self.watches.values().filter(|w| w.owner == owner).count();
        if own >= OWNER_WATCHES || self.watches.len() >= HOST_WATCHES {
            return Err(rpc_error(
                ahp_codes::CONFLICT,
                "too many file watches are open; unsubscribe from one first",
            ));
        }
        Ok(owner)
    }

    /// Add a watch for `conn` to subscribe to.
    pub(in crate::host) fn add_watch(
        &mut self,
        conn: ConnId,
        uri: String,
        (grant, real): (Grant, PathBuf),
        state: Value,
        stop: oneshot::Sender<()>,
    ) -> Result<(), RpcError> {
        let owner = self.watch_room(conn)?;
        self.watches.insert(
            uri,
            Watch {
                owner,
                state,
                subs: HashSet::new(),
                subscribed: false,
                creator: conn,
                grant,
                real,
                _stop: stop,
            },
        );
        Ok(())
    }

    /// End the watches nobody is subscribed to any more, those that `gone`
    /// made and never subscribed to, and those whose folder is open to
    /// none of the owner's sessions any more.
    pub(super) fn release_watches(&mut self, gone: Option<ConnId>) {
        let over = |watch: &Watch| {
            let unused = watch.subs.is_empty() && (watch.subscribed || Some(watch.creator) == gone);
            unused || !self.still_grants(watch)
        };
        let over: Vec<String> = self
            .watches
            .iter()
            .filter(|(_, watch)| over(watch))
            .map(|(uri, _)| uri.clone())
            .collect();
        for uri in over {
            self.end_watch(&uri);
        }
    }

    pub(in crate::host) fn end_watch(&mut self, uri: &str) {
        for conn in self.watches.remove(uri).into_iter().flat_map(|w| w.subs) {
            if let Some(entry) = self.conns.get_mut(&conn) {
                entry.forget(uri);
            }
        }
    }

    /// Whether changes should be kept and merged for now: nobody subscribed
    /// yet, or a subscriber has much waiting.
    pub(in crate::host) fn watch_is_behind(&self, uri: &str) -> bool {
        self.watches.get(uri).is_some_and(|watch| {
            !watch.subscribed
                || watch.subs.iter().any(|conn| {
                    let window = self.conns.get(conn).map(|entry| &entry.windows);
                    window.is_some_and(|windows| windows.waits(uri))
                        || self.waiting(*conn).is_some_and(|n| n > BEHIND)
                })
        })
    }

    /// Messages waiting to be written to `conn`; `None` once it is closed.
    pub(in crate::host) fn waiting(&self, conn: ConnId) -> Option<usize> {
        let tx = self.conns.get(&conn)?.tx.as_ref()?;
        (!tx.is_closed()).then(|| tx.max_capacity() - tx.capacity())
    }

    /// Send changes to a watch's subscribers. They are not kept for replay: a
    /// watch does not outlive its connections. Returns whether the watch is
    /// still there; it ends once no session has the folder.
    pub(in crate::host) fn watch_changed(&mut self, uri: &str, changes: &[Value]) -> bool {
        self.release_watches(None);
        let Some(watch) = self.watches.get(uri) else {
            return false;
        };
        let subscribers: Vec<ConnId> = watch.subs.iter().copied().collect();
        if subscribers.is_empty() {
            return true;
        }
        self.seq += 1;
        let message = Arc::new(notification(
            "action",
            json!({
                "channel": uri,
                "action": {"type": "resourceWatch/changed", "changes": {"items": changes}},
                "serverSeq": self.seq,
            }),
        ));
        for conn in subscribers {
            self.send_on(conn, uri, Arc::clone(&message), None);
        }
        true
    }

    #[cfg(test)]
    pub(in crate::host) fn watch_count(&self) -> usize {
        self.watches.len()
    }
}

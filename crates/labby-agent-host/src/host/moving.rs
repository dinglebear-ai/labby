//! Moving a session to another Labby, as the same session.
//!
//! The two hosts never talk to each other. A caller that is connected to both
//! as the session's owner goes through these requests, on the session's
//! channel:
//!
//! | | On the host the session leaves | On the host it goes to |
//! | --- | --- | --- |
//! | 1 | `offer`: stop the agent, hold the session, list its files | |
//! | 2 | | `receive`: check that it can run here |
//! | 3 | `read` each file in parts | `write` them to a waiting folder |
//! | 4 | | `check` them |
//! | 5 | `commit`: take the history away from the agent, remove the session | |
//! | 6 | | `finish`: put the history in place, list the session |
//!
//! Only one agent may ever go on with a session, so the session is given up
//! here (5) before anything can start it there (6). Until 5 a move that stops
//! has changed nothing: `cancel`, a lost connection or [`QUIET`] without a
//! request lets the session go on here. After 5 it cannot be cancelled, only
//! finished: `offer` then answers with the move to `finish`.
//!
//! `commit` answers with a `CONFLICT` only when the session stayed. After any
//! other error, or none at all, it may be given up, and the copy must stay.

mod files;

pub(super) use files::private_folder;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ahp_types::errors::{ahp_error_codes as ahp_codes, json_rpc_error_codes as rpc_codes};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::server::{
    Inner, discard_workspace, params, restore, resume_refused, stop_adapter, workspace_of,
};
use super::state::{ConnId, RpcError, rpc_error};
use super::{Job, Mapper, dispatchable};
use crate::{
    AccountId, AccountResolver, AgentHistory, AgentHostError, OwnerId, ProviderKind,
    ProviderRuntime, SessionExtras, SessionId, SessionRecord, SessionStore,
};
use files::{Entry, Outcome, Place, Transcript};

/// What the requests of a move start with.
const METHODS: &str = "_labby/move/";
/// The largest part of a file in one message, which stays under the 4 MiB the
/// route takes once it is base64.
pub const PART_BYTES: usize = 2 * 1024 * 1024;
/// How long a held session waits for the next request.
const QUIET: Duration = Duration::from_secs(120);
/// How long an agent that closed a session may take to end its process.
const ENDING: Duration = Duration::from_secs(5);
/// How long a session may take to come to rest, and to be gone.
const SETTLE: Duration = Duration::from_secs(40);

/// Moves under way on this host.
#[derive(Default)]
pub(super) struct Moves {
    /// Sessions held to leave, by URI.
    leaving: Mutex<HashMap<String, Leaving>>,
    /// Sessions being received, by URI.
    coming: Mutex<HashMap<String, Coming>>,
    /// Sessions whose agent did not say that it closed them, by URI.
    unclosed: Mutex<HashSet<String>>,
    /// Held by a step that gives up, takes or clears away a session, so that
    /// two callers with one session cannot do so at once.
    turn: tokio::sync::Mutex<()>,
}

impl Moves {
    /// Note whether the agent of a session that stopped has let go of it.
    pub(super) fn closed<T>(&self, uri: &str, outcome: &crate::Result<T>) {
        let mut unclosed = lock(&self.unclosed);
        match outcome {
            Ok(_) => drop(unclosed.remove(uri)),
            // It says nothing about an earlier close.
            Err(AgentHostError::NotFound(_)) => {}
            Err(_) => drop(unclosed.insert(uri.to_owned())),
        }
    }

    /// The session is gone from this host.
    pub(super) fn disposed(&self, uri: &str) {
        lock(&self.unclosed).remove(uri);
    }
}

/// A session that is being received.
struct Coming {
    conn: ConnId,
    /// Once there is a place for it.
    waiting: Option<Arc<Waiting>>,
}

/// A session that is held while its files are read.
struct Leaving {
    conn: ConnId,
    id: String,
    files: Vec<PathBuf>,
    entries: Vec<Entry>,
    record: SessionRecord,
    extras: SessionExtras,
    agent_session: String,
    history: AgentHistory,
    transcript: Transcript,
    /// The private folder that moves along.
    workspace: Option<PathBuf>,
    last: Instant,
    /// Dropped to let the session's queue go on.
    _hold: oneshot::Sender<()>,
}

/// What a session is, for the host it goes to.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    /// This move, so that a copy left by another one is never taken for it.
    #[serde(rename = "move")]
    id: String,
    provider: String,
    agent_session: String,
    title: Option<String>,
    created_at: jiff::Timestamp,
    updated_at: jiff::Timestamp,
    folders: Vec<Folder>,
    files: Vec<Entry>,
}

/// A working directory on the host the session leaves.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Folder {
    path: String,
    /// The same below the user's home folder, when it is in there.
    home: Option<String>,
}

/// A received session, waiting for its `finish`.
#[derive(Serialize, Deserialize)]
struct Waiting {
    manifest: Manifest,
    record: SessionRecord,
}

/// Kept for a session that left, so that a move that broke off after its
/// commit can be finished.
#[derive(Serialize, Deserialize)]
struct Left {
    #[serde(rename = "move")]
    id: String,
    owner: OwnerId,
    agent_session: String,
    from: Transcript,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn refused(message: impl Into<String>) -> RpcError {
    rpc_error(ahp_codes::CONFLICT, message)
}

fn failed(message: impl Into<String>) -> RpcError {
    rpc_error(rpc_codes::INTERNAL_ERROR, message)
}

fn from_host(error: AgentHostError) -> RpcError {
    match error {
        AgentHostError::HeldElsewhere | AgentHostError::Conflict(_) => refused(error.to_string()),
        AgentHostError::InvalidRequest(_) | AgentHostError::NotFound(_) => {
            rpc_error(rpc_codes::INVALID_PARAMS, error.to_string())
        }
        _ => failed(format!("the agent host failed: {}", error.kind())),
    }
}

/// Run file work off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Outcome<T> + Send + 'static,
) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| failed("moving the session's files failed"))?
        .map_err(refused)
}

/// Whether `method` is one of a move.
pub(super) fn serves(method: &str) -> bool {
    method.starts_with(METHODS)
}

/// Answer one request of a move.
pub(super) async fn command<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    method: &str,
    raw: &Value,
) -> Result<Value, RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let uri = raw["channel"].as_str().unwrap_or_default();
    let Some(session) = dispatchable::session_id_of(uri).map(SessionId::new) else {
        return Err(rpc_error(
            rpc_codes::INVALID_PARAMS,
            "channel must be an ahp-session URI",
        ));
    };
    let owner = inner
        .dispatcher
        .lock()
        .owner_of(conn)
        .ok_or_else(|| failed("connection closed"))?;
    let caller = Caller {
        inner,
        conn,
        owner,
        uri,
        session,
    };
    match method.strip_prefix(METHODS).unwrap_or_default() {
        "offer" => caller.offer().await,
        "read" => caller.read(params(raw)?).await,
        "receive" => caller.receive(params(raw)?).await,
        "write" => caller.write(params(raw)?).await,
        "check" => caller.check(params(raw)?).await,
        "commit" => caller.commit(params(raw)?).await,
        "finish" => caller.finish(params(raw)?).await,
        "cancel" => caller.cancel(params(raw)?).await,
        _ => Err(rpc_error(
            rpc_codes::METHOD_NOT_FOUND,
            format!("method not found: {method}"),
        )),
    }
}

/// The connection is gone: what it was moving stays here, and what it was
/// receiving goes, unless that is complete and may have been given up there.
pub(super) async fn connection_ended<S, P, A, M>(inner: &Arc<Inner<S, P, A, M>>, conn: ConnId)
where
    S: SessionStore,
{
    lock(&inner.moves.leaving).retain(|_, leaving| leaving.conn != conn);
    let coming: Vec<String> = lock(&inner.moves.coming)
        .iter()
        .filter(|(_, coming)| coming.conn == conn)
        .map(|(uri, _)| uri.clone())
        .collect();
    for uri in coming {
        if let Some(id) = dispatchable::session_id_of(&uri) {
            forget_received(inner, &SessionId::new(id)).await;
        }
        lock(&inner.moves.coming).remove(&uri);
    }
}

/// Remove a received copy that nothing can need any more, with the settings
/// that came with it.
async fn forget_received<S, P, A, M>(inner: &Arc<Inner<S, P, A, M>>, session: &SessionId)
where
    S: SessionStore,
{
    let Ok(folder) = waiting_folder(inner, session) else {
        return;
    };
    // They have no session row; one with a row is not being received.
    if matches!(inner.store.get_session(session).await, Ok(None)) {
        // Before the folder, without which nobody would know of them, and
        // another session could get this id and them with it.
        if let Err(error) = inner.store.delete_session(session).await {
            tracing::warn!(
                surface = "agent_host",
                kind = error.kind(),
                "could not remove the settings of a session that did not arrive"
            );
            return;
        }
        let uri = dispatchable::session_uri(session.as_str());
        let is_here = inner.dispatcher.lock().sessions.contains_key(&uri);
        if !is_here
            && let Some(root) = inner.workspaces.get()
            && let Some(private) = workspace_of(root, session)
        {
            discard_workspace(&private).await;
        }
    }
    if let Err(error) = crate::remove_tree(&folder).await {
        tracing::warn!(surface = "agent_host", kind = ?error.kind(), "could not remove a session that did not arrive");
    }
}

/// Clear away copies that a restart interrupted. A complete one stays: the
/// other side may have given the session up.
async fn sweep<S, P, A, M>(inner: &Arc<Inner<S, P, A, M>>)
where
    S: SessionStore,
{
    let Ok(root) = state_folder(inner).map(|state| state.join("incoming")) else {
        return;
    };
    let broken = blocking(move || {
        let folders = std::fs::read_dir(root).into_iter().flatten().flatten();
        Ok(folders
            .map(|folder| folder.path())
            .filter(|folder| is_broken(folder))
            .map(|folder| {
                let note = read_json::<Waiting>(&folder.join("session.json"));
                (folder, note.ok().flatten().map(|waiting| waiting.record.id))
            })
            .collect::<Vec<_>>())
    });
    for (folder, session) in broken.await.unwrap_or_default() {
        let Some(session) = session else {
            drop(crate::remove_tree(&folder).await);
            continue;
        };
        let uri = dispatchable::session_uri(session.as_str());
        // In this order: a copy is complete before it is no longer coming.
        let is_coming = lock(&inner.moves.coming).contains_key(&uri);
        if !is_coming && is_broken(&folder) {
            forget_received(inner, &session).await;
        }
    }
}

/// Whether a waiting copy is surely not complete.
fn is_broken(folder: &Path) -> bool {
    matches!(folder.join("complete").try_exists(), Ok(false))
}

/// Whether a move has this session id: a copy waits under it, or the session
/// left and its old history is kept for it. A new session cannot have it.
pub(super) async fn is_taken<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    session: &SessionId,
) -> bool {
    let (Ok(waiting), Ok(note)) = (waiting_folder(inner, session), left_file(inner, session))
    else {
        return false;
    };
    let is_noted = blocking(move || Ok(waiting.exists() || note.exists())).await;
    let uri = dispatchable::session_uri(session.as_str());
    is_noted.unwrap_or(true) || lock(&inner.moves.coming).contains_key(&uri)
}

/// `agent-host/`, the folder the sessions' private folders are in.
fn state_folder<S, P, A, M>(inner: &Inner<S, P, A, M>) -> Result<&Path, RpcError> {
    inner
        .workspaces
        .get()
        .and_then(|root| root.parent())
        .ok_or_else(|| failed("this host has no folder to move sessions with"))
}

fn waiting_folder<S, P, A, M>(
    inner: &Inner<S, P, A, M>,
    session: &SessionId,
) -> Result<PathBuf, RpcError> {
    workspace_of(&state_folder(inner)?.join("incoming"), session).ok_or_else(|| {
        rpc_error(
            rpc_codes::INVALID_PARAMS,
            "the session's id is too long to move it",
        )
    })
}

fn left_file<S, P, A, M>(
    inner: &Inner<S, P, A, M>,
    session: &SessionId,
) -> Result<PathBuf, RpcError> {
    let name = workspace_of(&state_folder(inner)?.join("moved"), session).ok_or_else(|| {
        rpc_error(
            rpc_codes::INVALID_PARAMS,
            "the session's id is too long to move it",
        )
    })?;
    Ok(name.with_extension("json"))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Outcome<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| "what this Labby noted about the move cannot be read".to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "could not read what this Labby noted about the move: {}",
            error.kind()
        )),
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Outcome<()> {
    let bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    files::write_whole(path, &bytes).map_err(|error| {
        format!(
            "could not note the move on this machine's disk: {}",
            error.kind()
        )
    })
}

/// Whether a Claude Code that this host did not start has the session open.
fn held_elsewhere(history: &AgentHistory, id: &str) -> Outcome<()> {
    match history {
        AgentHistory::Claude(config) if crate::provider::held_elsewhere(config, id, None) => {
            Err(AgentHostError::HeldElsewhere.to_string())
        }
        _ => Ok(()),
    }
}

/// Hold a session's queue: stop its agent, say so, and wait until the move is
/// over one way or the other. Nothing else in the queue runs meanwhile, so no
/// message can start the agent.
pub(super) async fn hold<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    session: &SessionId,
    held: oneshot::Sender<Result<(), String>>,
    released: oneshot::Receiver<()>,
) where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    // What was queued before this may have started a turn.
    let ready = {
        let mut core = inner.dispatcher.lock();
        core.at_rest(uri).map(|()| core.let_go(uri))
    };
    if ready == Ok(true) {
        stop_adapter(inner, uri, session).await;
    }
    // Also when it was stopped before this, and did not say so then.
    let stopped = ready.and_then(|_| {
        if lock(&inner.moves.unclosed).contains(uri) {
            return Err(
                "its agent did not say that it closed the session; restart Labby first".to_owned(),
            );
        }
        Ok(())
    });
    let holds = stopped.is_ok();
    if held.send(stopped).is_err() || !holds {
        return;
    }
    // Ends when the sender is dropped, wherever that happens.
    drop(released.await);
}

/// One request, by whom and about what.
struct Caller<'a, S, P, A, M> {
    inner: &'a Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    owner: OwnerId,
    uri: &'a str,
    session: SessionId,
}

#[derive(Deserialize)]
struct Read {
    #[serde(rename = "move")]
    id: String,
    file: usize,
    offset: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receive {
    manifest: Manifest,
    extras: SessionExtras,
    /// `file:` URIs of folders here, instead of the ones worked out.
    working_directories: Option<Vec<String>>,
    account: Option<String>,
}

#[derive(Deserialize)]
struct Write {
    #[serde(rename = "move")]
    id: String,
    file: usize,
    offset: u64,
    data: String,
}

#[derive(Deserialize)]
struct Named {
    #[serde(rename = "move")]
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Finish {
    #[serde(rename = "move")]
    id: String,
    /// As in the manifest, to tell the session from another one of its id.
    agent_session: String,
    /// Instead of the account it came for, which may be gone.
    account: Option<String>,
}

impl<S, P, A, M> Caller<'_, S, P, A, M>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    async fn offer(&self) -> Result<Value, RpcError> {
        // The caller may be here for the first time since a restart.
        restore(self.inner, self.conn).await?;
        let turn = self.inner.moves.turn.lock().await;
        if let Some(left) = self.left().await? {
            self.remove().await;
            drop(turn);
            self.gone().await;
            return Ok(json!({"committed": left.id, "agentSession": left.agent_session}));
        }
        drop(turn);
        if lock(&self.inner.moves.leaving).contains_key(self.uri) {
            return Err(refused("the session is already being moved"));
        }
        let (tell, held) = oneshot::channel();
        let (hold, released) = oneshot::channel();
        {
            let mut core = self.inner.dispatcher.lock();
            core.has_started(self.conn, self.uri)?;
            core.at_rest(self.uri).map_err(refused)?;
            core.enqueue(
                self.uri,
                Job::Hold {
                    held: tell,
                    released,
                },
            );
        }
        match tokio::time::timeout(SETTLE, held).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(why))) => return Err(refused(format!("the session cannot move now: {why}"))),
            Ok(Err(_)) => return Err(failed("the session is gone")),
            Err(_) => {
                return Err(refused(
                    "the session cannot move now: its agent is still busy",
                ));
            }
        }
        // From here `hold` lets the session go again when it is dropped.
        let (record, extras) = {
            let mut core = self.inner.dispatcher.lock();
            let record = core.refreshed_record(self.uri);
            let entry = core.sessions.get(self.uri);
            let extras = entry.map(|entry| (entry.extras.clone(), entry.extras_unread));
            record
                .zip(extras)
                .ok_or_else(|| refused("the session has not started yet"))?
        };
        let (extras, unread) = extras;
        if unread {
            return Err(refused(
                "this session's settings and instructions could not be read back, so they would be lost; restart Labby first",
            ));
        }
        let agent_session = record
            .provider_session_id
            .clone()
            .ok_or_else(|| refused("the session has not started yet"))?;
        let launch = self
            .inner
            .accounts
            .resolve(&self.owner, record.provider, record.account.as_ref())
            .await
            .map_err(from_host)?;
        let history = self
            .inner
            .provider
            .history(record.provider, &launch)
            .ok_or_else(|| cannot_move(record.provider))?;
        let workspace = if record.working_directories.is_empty() {
            self.workspace()
        } else {
            None
        };
        let (place, id, private) = (history.clone(), agent_session.clone(), workspace.clone());
        // The adapter answers a close before its Claude Code is gone.
        let deadline = Instant::now() + ENDING;
        loop {
            let (place, id) = (place.clone(), id.clone());
            match blocking(move || held_elsewhere(&place, &id)).await {
                Err(_) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                looked => break looked?,
            }
        }
        let (transcript, entries, paths, skipped) = blocking(move || {
            let transcript = files::find(&place, &id)?
                .ok_or("the agent has no history of this session in the place Labby knows")?;
            let (entries, paths, skipped) = files::list(&transcript, private.as_deref())?;
            Ok((transcript, entries, paths, skipped))
        })
        .await?;
        let home = std::env::home_dir();
        let manifest = Manifest {
            id: uuid::Uuid::new_v4().to_string(),
            provider: record.provider.as_str().to_owned(),
            agent_session: agent_session.clone(),
            title: record.title.clone(),
            created_at: record.created_at,
            updated_at: record.updated_at,
            folders: record
                .working_directories
                .iter()
                .map(|folder| Folder {
                    path: folder.to_string_lossy().into_owned(),
                    home: home.as_deref().and_then(|home| below(home, folder)),
                })
                .collect(),
            files: entries.clone(),
        };
        let offer = json!({"manifest": manifest, "extras": extras, "skipped": skipped});
        {
            let mut leaving = lock(&self.inner.moves.leaving);
            // The client may have gone while this was read, and with it the
            // clean-up after it.
            if !self.inner.dispatcher.lock().is_open(self.conn) {
                return Err(failed("connection closed"));
            }
            leaving.insert(
                self.uri.to_owned(),
                Leaving {
                    conn: self.conn,
                    id: manifest.id,
                    files: paths,
                    entries,
                    record,
                    extras,
                    agent_session,
                    history,
                    transcript,
                    workspace,
                    last: Instant::now(),
                    _hold: hold,
                },
            );
        }
        self.watch();
        Ok(offer)
    }

    /// Let the session go on here when the caller falls silent.
    fn watch(&self) {
        let (weak, uri) = (Arc::downgrade(self.inner), self.uri.to_owned());
        tokio::spawn(async move {
            loop {
                let due = {
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    let mut leaving = lock(&inner.moves.leaving);
                    let Some(held) = leaving.get(&uri) else {
                        return;
                    };
                    let due = held.last + QUIET;
                    if due <= Instant::now() {
                        leaving.remove(&uri);
                        return;
                    }
                    due
                };
                tokio::time::sleep_until(due).await;
            }
        });
    }

    async fn read(&self, asked: Read) -> Result<Value, RpcError> {
        let path = {
            let mut leaving = lock(&self.inner.moves.leaving);
            let held = leaving
                .get_mut(self.uri)
                .filter(|held| held.conn == self.conn && held.id == asked.id)
                .ok_or_else(not_moving)?;
            held.last = Instant::now();
            held.files.get(asked.file).cloned()
        };
        let path = path.ok_or_else(|| rpc_error(rpc_codes::INVALID_PARAMS, "no such file"))?;
        let part = blocking(move || {
            files::read_part(&path, asked.offset, PART_BYTES)
                .map_err(|error| format!("could not read the session's files: {}", error.kind()))
        })
        .await?;
        Ok(json!({"data": BASE64.encode(part)}))
    }

    async fn commit(&self, asked: Named) -> Result<Value, RpcError> {
        let turn = self.inner.moves.turn.lock().await;
        let held = {
            let mut leaving = lock(&self.inner.moves.leaving);
            if leaving
                .get(self.uri)
                .is_some_and(|held| held.conn == self.conn && held.id == asked.id)
            {
                leaving.remove(self.uri)
            } else {
                None
            }
        };
        let Some(held) = held else {
            // Asked again, after an answer that got lost.
            return match self.left().await? {
                Some(left) if left.id == asked.id => {
                    self.remove().await;
                    drop(turn);
                    self.gone().await;
                    Ok(Value::Null)
                }
                _ => Err(not_moving()),
            };
        };
        let from = held.transcript.clone();
        let kept = from.kept(&held.agent_session);
        let note = left_file(self.inner, &self.session)?;
        // Left from when the session came here or was here before. The copy
        // would bring it back to life here.
        let kept_files = self.kept_files()?;
        let old = [
            &waiting_folder(self.inner, &self.session)?,
            &kept_files,
            &kept.beside,
        ];
        for old in old {
            crate::remove_tree(old).await.map_err(|error| {
                refused(format!("could not make room for the old history: {error}"))
            })?;
        }
        let left = Left {
            id: held.id.clone(),
            owner: self.owner.clone(),
            agent_session: held.agent_session.clone(),
            from: from.clone(),
        };
        let (history, id) = (held.history.clone(), held.agent_session.clone());
        let (workspace, entries) = (held.workspace.clone(), held.entries.clone());
        let now_at = from.clone();
        blocking(move || {
            // Another program may have gone on with the session, or put a file
            // in its folder: what was copied is then not all of it.
            let (now, ..) = files::list(&now_at, workspace.as_deref())?;
            if now != entries {
                return Err("the session changed while it was being moved; try again".to_owned());
            }
            // After that reading, which can take a while.
            held_elsewhere(&history, &id)?;
            // First, so that whatever happens next can be told apart.
            write_json(&note, &left)
        })
        .await?;
        let (taken_from, taken_to) = (from.clone(), kept.clone());
        let taken = blocking(move || files::take_away(&taken_from, &taken_to)).await;
        let removed = taken.map_err(|error| error.message).and_then(|()| {
            let mut core = self.inner.dispatcher.lock();
            // A message or a change can have come in for as long as the session
            // was listed.
            core.at_rest(self.uri)?;
            let same = core.refreshed_record(self.uri).is_some_and(|now| {
                now.title == held.record.title
                    && now.account == held.record.account
                    && now.provider_session_id == held.record.provider_session_id
                    && now.working_directories == held.record.working_directories
            }) && core
                .sessions
                .get(self.uri)
                .is_some_and(|entry| entry.extras == held.extras);
            if !same {
                return Err("its title, account or settings changed".to_owned());
            }
            core.dispose_session(self.conn, self.uri)
                .map_err(|error| error.message)
        });
        if let Err(why) = removed {
            blocking(move || files::give_back(&from, &kept))
                .await
                .map_err(|error| failed(error.message))?;
            return Err(refused(format!("the session was used meanwhile: {why}")));
        }
        // Before the disposal, which would delete it.
        self.keep_workspace().await;
        tracing::info!(
            surface = "agent_host",
            action = "session.moved_away",
            session = %held.record.id,
            "a session left for another Labby"
        );
        // Its queue goes on, to the disposal. The session is given up, however
        // long its row takes to go.
        drop(held);
        drop(turn);
        self.gone().await;
        Ok(Value::Null)
    }

    /// Where the private folder of a session that left is kept.
    fn kept_files(&self) -> Result<PathBuf, RpcError> {
        left_file(self.inner, &self.session).map(|note| note.with_extension("files"))
    }

    /// Put the private folder of a session that leaves with its old history.
    async fn keep_workspace(&self) {
        let (Some(private), Ok(kept)) = (self.workspace(), self.kept_files()) else {
            return;
        };
        if let Err(error) = tokio::fs::rename(private, kept).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(surface = "agent_host", kind = ?error.kind(), "could not keep the folder of a session that left");
        }
    }

    /// Remove the session that left, if a restart brought it back because its
    /// row was still there.
    async fn remove(&self) {
        let back = self.inner.dispatcher.lock().sessions.contains_key(self.uri);
        if back {
            self.keep_workspace().await;
            let mut core = self.inner.dispatcher.lock();
            drop(core.dispose_session(self.conn, self.uri));
        }
    }

    /// Wait a while for the row of a session that left to go. One that stays
    /// longer has no history to go on with.
    async fn gone(&self) {
        let deadline = Instant::now() + SETTLE;
        while self.inner.dispatcher.lock().is_disposing(self.uri) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// The note about this session, when it left and has not come back.
    async fn left(&self) -> Result<Option<Left>, RpcError> {
        let note = left_file(self.inner, &self.session)?;
        let owner = self.owner.clone();
        let here = self.agent_session();
        blocking(move || {
            let Some(left) = read_json::<Left>(&note)? else {
                return Ok(None);
            };
            let kept = left.from.kept(&left.agent_session);
            let another = here.is_some_and(|here| here != left.agent_session);
            if another || left.owner != owner || !files::is_away(&left.from, &kept)? {
                return Ok(None);
            }
            files::take_rest(&left.from, &kept)?;
            Ok(Some(left))
        })
        .await
        .map_err(|error| failed(error.message))
    }

    /// The agent session of the session that the caller has here under this id.
    fn agent_session(&self) -> Option<String> {
        let mut core = self.inner.dispatcher.lock();
        core.has_started(self.conn, self.uri).ok()?;
        core.refreshed_record(self.uri)?.provider_session_id
    }

    /// The private folder of a session without a working directory.
    fn workspace(&self) -> Option<PathBuf> {
        workspace_of(self.inner.workspaces.get()?, &self.session)
    }

    async fn receive(&self, asked: Receive) -> Result<Value, RpcError> {
        let Receive {
            manifest,
            mut extras,
            working_directories,
            account,
        } = asked;
        if uuid::Uuid::try_parse(&manifest.id).is_err() {
            return Err(rpc_error(rpc_codes::INVALID_PARAMS, "not a move"));
        }
        let provider = self
            .inner
            .dispatcher
            .lock()
            .agents()
            .iter()
            .find(|agent| agent.provider == manifest.provider)
            .and_then(|agent| ProviderKind::from_name(&agent.provider).ok())
            .ok_or_else(|| {
                rpc_error(
                    ahp_codes::PROVIDER_NOT_FOUND,
                    format!("this Labby has no agent {:?}", manifest.provider),
                )
            })?;
        crate::provider::check_agent_options(provider, &extras.agent_options).map_err(from_host)?;
        let _turn = self.inner.moves.turn.lock().await;
        sweep(self.inner).await;
        self.is_free(provider, &manifest.agent_session).await?;
        let launch = self
            .inner
            .accounts
            .resolve(&self.owner, provider, account.map(AccountId::new).as_ref())
            .await
            .map_err(from_host)?;
        let history = self
            .inner
            .provider
            .history(provider, &launch)
            .ok_or_else(|| cannot_move(provider))?;
        let waiting = waiting_folder(self.inner, &self.session)?;
        let private = self.workspace();
        let named = working_directories
            .map(|folders| {
                folders
                    .iter()
                    .map(|uri| dispatchable::uri_path(uri))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| {
                        rpc_error(
                            rpc_codes::INVALID_PARAMS,
                            "working directories must be local file: URIs",
                        )
                    })
            })
            .transpose()?;
        {
            let mut coming = lock(&self.inner.moves.coming);
            if coming.contains_key(self.uri) {
                return Err(refused("the session is already being received"));
            }
            coming.insert(
                self.uri.to_owned(),
                Coming {
                    conn: self.conn,
                    waiting: None,
                },
            );
        }
        // Between the look before and the claim, which `createSession` heeds.
        let known = self.inner.dispatcher.lock().sessions.contains_key(self.uri);
        if known {
            lock(&self.inner.moves.coming).remove(self.uri);
            return Err(rpc_error(
                ahp_codes::SESSION_ALREADY_EXISTS,
                "this Labby already has the session",
            ));
        }
        // What is here for this session is from a move of the same owner that
        // broke off.
        if let Some(private) = &private {
            discard_workspace(private).await;
        }
        let begun = async {
            crate::remove_tree(&waiting)
                .await
                .map_err(|error| failed(format!("could not make room: {}", error.kind())))?;
            let (owner, session) = (self.owner.clone(), self.session.clone());
            let received = blocking(move || {
                let folders = folders_here(&manifest.folders, named)?;
                let cwd = working_folder(&folders, private.as_deref())?;
                let there = check_names(&manifest, &history, &cwd, folders.is_empty())?;
                if files::find(&history, &manifest.agent_session)?.is_some() || there.is_taken()? {
                    return Err("this machine's agent already has the session".to_owned());
                }
                private_folder(&waiting).map_err(|error| {
                    format!("could not make a folder for the session: {}", error.kind())
                })?;
                let record = SessionRecord {
                    id: session,
                    owner,
                    provider,
                    account: Some(launch.account_id),
                    provider_session_id: Some(manifest.agent_session.clone()),
                    working_directories: folders.clone(),
                    title: manifest.title.clone(),
                    created_at: manifest.created_at,
                    updated_at: manifest.updated_at,
                };
                let note = Waiting { manifest, record };
                write_json(&waiting.join("session.json"), &note)?;
                Ok(note)
            })
            .await?;
            // The agent here has not been told of an archive.
            extras.agent_archived = false;
            // That was for the tools of the other Labby.
            extras.approve_mcp_servers = None;
            // Not in the note: what a client gave the session can hold
            // secrets, and the store seals them.
            self.inner
                .store
                .put_extras(&self.session, &extras)
                .await
                .map_err(from_host)?;
            Ok(received)
        }
        .await;
        match begun {
            Ok(received) => {
                let folders: Vec<String> = received
                    .record
                    .working_directories
                    .iter()
                    .map(|folder| dispatchable::file_uri(folder))
                    .collect();
                if let Some(coming) = lock(&self.inner.moves.coming).get_mut(self.uri) {
                    coming.waiting = Some(Arc::new(received));
                }
                Ok(json!({"workingDirectories": folders}))
            }
            Err(error) => {
                forget_received(self.inner, &self.session).await;
                lock(&self.inner.moves.coming).remove(self.uri);
                Err(error)
            }
        }
    }

    /// Refuse a session that this host has, or whose agent session it has, or
    /// whose id a move of another owner has.
    async fn is_free(&self, provider: ProviderKind, agent_session: &str) -> Result<(), RpcError> {
        let store = &self.inner.store;
        let known = {
            let core = self.inner.dispatcher.lock();
            core.sessions.contains_key(self.uri) || core.is_disposing(self.uri)
        };
        let (waiting, note) = (
            waiting_folder(self.inner, &self.session)?,
            left_file(self.inner, &self.session)?,
        );
        let owner = self.owner.clone();
        let foreign = blocking(move || {
            let waiting = read_json::<Waiting>(&waiting.join("session.json"))?;
            let left = read_json::<Left>(&note)?;
            Ok(waiting.is_some_and(|waiting| waiting.record.owner != owner)
                || left.is_some_and(|left| left.owner != owner))
        })
        .await?;
        if known
            || foreign
            || store
                .get_session(&self.session)
                .await
                .map_err(from_host)?
                .is_some()
        {
            return Err(rpc_error(
                ahp_codes::SESSION_ALREADY_EXISTS,
                "this Labby already has the session",
            ));
        }
        match store
            .find_by_provider_session(provider, agent_session)
            .await
            .map_err(from_host)?
        {
            Some(held) => Err(resume_refused(
                agent_session,
                &dispatchable::session_uri(held.id.as_str()),
                held.owner == self.owner,
            )),
            None => Ok(()),
        }
    }

    /// The waiting copy of move ID, if this connection is receiving it.
    fn receiving(&self, id: &str) -> Result<(PathBuf, Arc<Waiting>), RpcError> {
        let waiting = lock(&self.inner.moves.coming)
            .get(self.uri)
            .filter(|coming| coming.conn == self.conn)
            .and_then(|coming| coming.waiting.clone())
            .filter(|waiting| waiting.manifest.id == id)
            .ok_or_else(not_moving)?;
        Ok((waiting_folder(self.inner, &self.session)?, waiting))
    }

    async fn write(&self, asked: Write) -> Result<Value, RpcError> {
        let (folder, waiting) = self.receiving(&asked.id)?;
        let invalid = |why: &str| rpc_error(rpc_codes::INVALID_PARAMS, why);
        let entry = waiting
            .manifest
            .files
            .get(asked.file)
            .ok_or_else(|| invalid("no such file"))?;
        let part = BASE64
            .decode(&asked.data)
            .map_err(|_| invalid("data must be base64"))?;
        if asked.offset.saturating_add(part.len() as u64) > entry.size {
            return Err(invalid("a file is longer than it was said to be"));
        }
        blocking(move || {
            files::append_part(&folder.join(asked.file.to_string()), asked.offset, &part)
        })
        .await?;
        Ok(Value::Null)
    }

    async fn check(&self, asked: Named) -> Result<Value, RpcError> {
        let (folder, waiting) = self.receiving(&asked.id)?;
        // Since it was asked first, no other session can have come in between:
        // the copy that waits has taken the id.
        self.is_free(waiting.record.provider, &waiting.manifest.agent_session)
            .await?;
        blocking(move || {
            let mut received = Vec::with_capacity(waiting.manifest.files.len());
            for (at, entry) in waiting.manifest.files.iter().enumerate() {
                let file = folder.join(at.to_string());
                if !files::is_same(&file, entry) {
                    return Err("a file of the session did not arrive whole".to_owned());
                }
                received.push(file);
            }
            files::keep(&received)
                .and_then(|()| files::write_whole(&folder.join("complete"), asked.id.as_bytes()))
                .map_err(|error| format!("could not keep the session's files: {}", error.kind()))
        })
        .await?;
        // From now on it outlives the connection: the other side may give the
        // session up at any moment.
        lock(&self.inner.moves.coming).remove(self.uri);
        Ok(Value::Null)
    }

    async fn finish(&self, asked: Finish) -> Result<Value, RpcError> {
        let _turn = self.inner.moves.turn.lock().await;
        restore(self.inner, self.conn).await?;
        let folder = waiting_folder(self.inner, &self.session)?;
        if self.agent_session().as_ref() == Some(&asked.agent_session) {
            // Asked again, after an answer that got lost.
            drop(crate::remove_tree(&folder).await);
            return Ok(Value::Null);
        }
        let from = folder.clone();
        let (waiting, complete) = blocking(move || {
            let complete = std::fs::read(from.join("complete")).unwrap_or_default();
            Ok((read_json::<Waiting>(&from.join("session.json"))?, complete))
        })
        .await?;
        let waiting = waiting
            .filter(|waiting| {
                waiting.manifest.id == asked.id
                    && complete == asked.id.as_bytes()
                    && waiting.record.owner == self.owner
            })
            .ok_or_else(|| {
                refused(
                    "this Labby has no such session waiting; it may have gone to another machine, or on from here",
                )
            })?;
        let mut record = waiting.record;
        if let Some(account) = asked.account.map(AccountId::new)
            && record.account.as_ref() != Some(&account)
        {
            self.is_not_put(&record, &waiting.manifest.agent_session)
                .await?;
            record.account = Some(account);
        }
        self.is_free(record.provider, &waiting.manifest.agent_session)
            .await?;
        let launch = self
            .inner
            .accounts
            .resolve(&self.owner, record.provider, record.account.as_ref())
            .await
            .map_err(from_host)?;
        let history = self
            .inner
            .provider
            .history(record.provider, &launch)
            .ok_or_else(|| cannot_move(record.provider))?;
        record.account = Some(launch.account_id);
        let private = self.workspace();
        let (from, manifest) = (folder.clone(), waiting.manifest);
        let note = left_file(self.inner, &self.session)?;
        let folders = record.working_directories.clone();
        let old = blocking(move || {
            let cwd = working_folder(&folders, private.as_deref())?;
            let mut transcript = None;
            for (at, entry) in manifest.files.iter().enumerate() {
                if entry.place == Place::Transcript {
                    let there = files::place(&history, &manifest.agent_session, &entry.name, &cwd)?;
                    transcript = Some((at, entry, there));
                }
            }
            let (at_main, main, there) =
                transcript.ok_or("the session came without its history")?;
            for (at, entry) in manifest.files.iter().enumerate() {
                let target = match entry.place {
                    Place::Transcript => continue,
                    Place::Beside => there.beside.join(files::inside(&entry.name)?),
                    Place::Workspace => cwd.join(files::inside(&entry.name)?),
                };
                files::put(&from.join(at.to_string()), entry, &target)?;
            }
            // Last: with it the agent has the session.
            files::put(&from.join(at_main.to_string()), main, &there.main)?;
            // It may have left from here once. Before the session is listed:
            // with that note the next move would take it for gone.
            let left = read_json::<Left>(&note)?
                .filter(|left| left.agent_session == manifest.agent_session);
            if left.is_some() {
                std::fs::remove_file(&note).map_err(|error| {
                    format!("could not forget an earlier move: {}", error.kind())
                })?;
            }
            Ok(left)
        })
        .await?;
        self.inner
            .store
            .put_session(&record)
            .await
            .map_err(from_host)?;
        drop(crate::remove_tree(&folder).await);
        // It is back, so what was kept is out of date.
        if let Some(left) = old {
            let kept = left.from.kept(&left.agent_session);
            drop(crate::remove_tree(&kept.beside).await);
            drop(crate::remove_tree(&self.kept_files()?).await);
            drop(tokio::fs::remove_file(&kept.main).await);
        }
        restore(self.inner, self.conn).await?;
        tracing::info!(
            surface = "agent_host",
            action = "session.moved_here",
            session = %record.id,
            "a session arrived from another Labby"
        );
        Ok(Value::Null)
    }

    /// Refuse another account when an earlier `finish` got as far as putting
    /// the history in place for the first one, or two would have it.
    async fn is_not_put(&self, record: &SessionRecord, id: &str) -> Result<(), RpcError> {
        let accounts = &self.inner.accounts;
        let Ok(launch) = accounts
            .resolve(&self.owner, record.provider, record.account.as_ref())
            .await
        else {
            return Ok(());
        };
        let Some(history) = self.inner.provider.history(record.provider, &launch) else {
            return Ok(());
        };
        let id = id.to_owned();
        blocking(move || match files::find(&history, &id)? {
            None => Ok(()),
            Some(_) => Err("the session's history is with the first account already; finish the move without naming another".to_owned()),
        })
        .await
    }

    /// Give up a move that is not committed, on either side.
    async fn cancel(&self, asked: Named) -> Result<Value, RpcError> {
        {
            let mut leaving = lock(&self.inner.moves.leaving);
            if leaving
                .get(self.uri)
                .is_some_and(|held| held.conn == self.conn && held.id == asked.id)
            {
                leaving.remove(self.uri);
                return Ok(Value::Null);
            }
        }
        let _turn = self.inner.moves.turn.lock().await;
        // Also one that is complete: the caller knows that it was not given up.
        let folder = waiting_folder(self.inner, &self.session)?;
        let owner = self.owner.clone();
        let ours = blocking(move || {
            let waiting = read_json::<Waiting>(&folder.join("session.json"))?;
            Ok(waiting.is_some_and(|waiting| {
                waiting.manifest.id == asked.id && waiting.record.owner == owner
            }))
        })
        .await?;
        if ours {
            forget_received(self.inner, &self.session).await;
            lock(&self.inner.moves.coming).remove(self.uri);
        }
        Ok(Value::Null)
    }
}

fn not_moving() -> RpcError {
    refused("this session is not being moved by this connection; start the move again")
}

fn cannot_move(provider: ProviderKind) -> RpcError {
    refused(format!(
        "sessions of {} cannot move: Labby does not know where this agent keeps them",
        provider.as_str()
    ))
}

/// FOLDER's path below HOME, with `/` between its parts.
fn below(home: &Path, folder: &Path) -> Option<String> {
    let rest = folder.strip_prefix(home).ok()?;
    let parts: Option<Vec<&str>> = rest.iter().map(|part| part.to_str()).collect();
    parts.map(|parts| parts.join("/"))
}

/// The folders here that a session's folders there stand for: those the caller
/// NAMED, else the same path below the home folder, else the same path. Each
/// must exist: a session in an empty folder would look like it lost its work.
fn folders_here(there: &[Folder], named: Option<Vec<PathBuf>>) -> Outcome<Vec<PathBuf>> {
    if let Some(named) = named {
        if there.is_empty() != named.is_empty() {
            return Err(if there.is_empty() {
                "this session runs in a folder of its own and takes it along; name no other".into()
            } else {
                "name at least one folder for the session".to_owned()
            });
        }
        for folder in &named {
            if !folder.is_absolute() || !folder.is_dir() {
                return Err(format!(
                    "the folder {} does not exist on the other machine",
                    folder.display()
                ));
            }
        }
        return Ok(named);
    }
    let home = std::env::home_dir();
    there
        .iter()
        .map(|folder| {
            let same = PathBuf::from(&folder.path);
            let at_home = match (&home, folder.home.as_deref()) {
                (Some(home), Some("")) => Some(home.clone()),
                (Some(home), Some(rest)) => Some(home.join(files::inside(rest)?)),
                _ => None,
            };
            at_home
                .iter()
                .chain([&same])
                .find(|folder| folder.is_absolute() && folder.is_dir())
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "the folder {} does not exist on the other machine; make it there first, or name another one",
                        at_home.as_ref().unwrap_or(&same).display()
                    )
                })
        })
        .collect()
}

/// The folder the agent works in: the first of FOLDERS, else the PRIVATE one,
/// which is made.
fn working_folder(folders: &[PathBuf], private: Option<&Path>) -> Outcome<PathBuf> {
    if let Some(folder) = folders.first() {
        return Ok(folder.clone());
    }
    let private = private.ok_or("a working directory is required")?;
    private_folder(private)
        .map_err(|error| format!("could not make the session's folder: {}", error.kind()))?;
    Ok(private.to_owned())
}

/// Refuse before anything is copied what `finish` would refuse when it is too
/// late. Returns where the history will be.
fn check_names(
    manifest: &Manifest,
    history: &AgentHistory,
    cwd: &Path,
    is_private: bool,
) -> Outcome<Transcript> {
    let bytes = manifest
        .files
        .iter()
        .fold(0_u64, |sum, entry| sum.saturating_add(entry.size));
    files::within_limits(manifest.files.len(), bytes)?;
    let mut seen = HashSet::new();
    let mut transcripts = Vec::new();
    for entry in &manifest.files {
        // Most disks of these systems do not tell such names apart.
        let name = if cfg!(any(target_os = "macos", windows)) {
            entry.name.to_lowercase()
        } else {
            entry.name.clone()
        };
        if !seen.insert((entry.place == Place::Workspace, name)) {
            return Err("the session has two files with one name".to_owned());
        }
        match entry.place {
            Place::Transcript => transcripts.push(files::place(
                history,
                &manifest.agent_session,
                &entry.name,
                cwd,
            )?),
            Place::Workspace if !is_private => {
                return Err("the session's own files have no folder here".to_owned());
            }
            Place::Beside | Place::Workspace => drop(files::inside(&entry.name)?),
        }
    }
    match <[Transcript; 1]>::try_from(transcripts) {
        Ok([transcript]) => Ok(transcript),
        Err(_) => Err("the session must come with its history".to_owned()),
    }
}

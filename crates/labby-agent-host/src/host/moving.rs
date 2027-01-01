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
//! A session's other chats run in agent sessions of their own, and move with it
//! as one: all are held, copied and given up, or none.
//!
//! `offer` also says which account each chat runs on, and `receive` takes one for
//! each. The host that gets them cannot know another one's accounts, so it uses
//! what it is told, or the owner's default where it is told nothing: the caller
//! has to compare the two and ask the person before it names another.
//!
//! `finish` can be given other accounts, for those that are gone meanwhile:
//! `accounts` by agent for the chats that cannot use theirs any more, or
//! `account` for all of the session's own agent. An error about an account names
//! it in its data, with the `provider`.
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
    Inner, agent_options, discard_workspace, params, restore, resume_refused, stop_adapter,
    workspace_of,
};
use super::state::{ConnId, RpcError, rpc_error};
use super::{Job, Mapper, dispatchable};
use crate::accounts::chatgpt;
use crate::{
    AccountId, AccountLaunch, AccountResolver, AgentHistory, AgentHostError, OwnerId, ProviderKind,
    ProviderRuntime, SessionExtras, SessionId, SessionRecord, SessionStore, StoredSession,
};
use files::{Entry, Outcome, Place, Source, There, Transcript};

/// What the requests of a move start with.
const METHODS: &str = "_labby/move/";
/// The largest part of a file in one message, which stays under the 4 MiB the
/// route takes once it is base64.
pub const PART_BYTES: usize = 2 * 1024 * 1024;
/// The longest offer, for the same reason. The other side gets it back.
const OFFER_BYTES: usize = 3 * 1024 * 1024;
/// How long a held session waits for the next request.
const QUIET: Duration = Duration::from_secs(120);
/// How long an agent that closed a session may take to end its process.
const ENDING: Duration = Duration::from_secs(5);
/// How long a session may take to come to rest, and to be gone.
const SETTLE: Duration = Duration::from_secs(40);

/// Why a chat stays.
const NEEDED: &str = "a fork of this chat here still needs it; move or delete the fork first";

/// Moves under way on this host.
#[derive(Default)]
pub(super) struct Moves {
    /// Sessions held to leave, by URI.
    leaving: Mutex<HashMap<String, Leaving>>,
    /// Sessions being received, by URI.
    coming: Mutex<HashMap<String, Coming>>,
    /// Sessions whose agent did not say that it closed them, by URI.
    unclosed: Mutex<HashSet<String>>,
    /// Chats that had left when Labby stopped, with their owner. The index can
    /// still have them. Locked while their rows go.
    gone: tokio::sync::Mutex<HashMap<SessionId, OwnerId>>,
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
    /// The session's own first.
    chats: Vec<LeavingChat>,
    last: Instant,
    /// Dropped to let the queues go on.
    _holds: Vec<oneshot::Sender<()>>,
}

/// One agent session of a session that is held.
struct LeavingChat {
    uri: String,
    record: SessionRecord,
    extras: SessionExtras,
    agent_session: String,
    history: AgentHistory,
    /// `None` for a chat without a message, of which the agent keeps nothing.
    transcript: Option<Transcript>,
    /// Those it goes on from, as a fork, with how much of each it needs. They
    /// stay here too.
    originals: Vec<(PathBuf, u64)>,
    /// Older ones, with accounts that it ran under before.
    copies: Vec<(AgentHistory, Transcript)>,
    /// The private folder that moves along.
    workspace: Option<PathBuf>,
}

impl LeavingChat {
    /// Where its files are.
    fn source(&self) -> Source {
        Source {
            transcript: self.transcript.clone(),
            originals: self.originals.clone(),
            workspace: self.workspace.clone(),
        }
    }
}

/// What a session is, for the host it goes to.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    /// This move, so that a copy left by another one is never taken for it.
    #[serde(rename = "move")]
    id: String,
    /// The session's own first.
    chats: Vec<Chat>,
    files: Vec<Entry>,
}

/// One agent session of a session that moves.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chat {
    /// The id that Labby has for it.
    session: SessionId,
    provider: String,
    agent_session: String,
    title: Option<String>,
    created_at: jiff::Timestamp,
    updated_at: jiff::Timestamp,
    /// Its agent may change nothing, as in one that a webhook started. Not
    /// optional, so that no Labby takes such a chat for another.
    read_only: bool,
    folders: Vec<Folder>,
    /// The folder that Labby made for it, when it has no other.
    workspace: Option<PathBuf>,
    /// It runs on a ChatGPT login that Labby renews.
    #[serde(default)]
    chatgpt: bool,
}

/// A working directory on the host the session leaves.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Folder {
    path: String,
    /// The same below the user's home folder, when it is in there.
    home: Option<String>,
    /// It is the folder that Labby made for the session.
    #[serde(default)]
    private: bool,
}

/// A received session, waiting for its `finish`.
#[derive(Serialize, Deserialize)]
struct Waiting {
    manifest: Manifest,
    /// One for each of the manifest's chats.
    records: Vec<SessionRecord>,
}

impl Waiting {
    fn is_of(&self, owner: &OwnerId) -> bool {
        self.records.iter().all(|record| record.owner == *owner)
    }
}

/// Kept for a session that left, so that a move that broke off after its
/// commit can be finished.
#[derive(Clone, Serialize, Deserialize)]
struct Left {
    #[serde(rename = "move")]
    id: String,
    owner: OwnerId,
    agent_session: String,
    /// Whether every history was taken away. Until then the session is not
    /// given up, and a restart gives back what was taken.
    taken: bool,
    /// The ids that Labby had for the session and its other chats.
    chats: Vec<SessionId>,
    /// The histories, by agent session: those of the chats, then older copies.
    histories: Vec<(String, Transcript)>,
}

impl Left {
    /// Where each history was, and where it is kept.
    fn places(&self) -> Vec<(Transcript, Transcript)> {
        let places = self.histories.iter();
        places
            .map(|(id, from)| (from.clone(), from.kept(id)))
            .collect()
    }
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

/// What the other side sent, as this Labby knows it. Anything it does not know
/// would be lost here and then deleted there, so it is refused.
fn known<T: Serialize + serde::de::DeserializeOwned>(sent: &Value) -> Result<T, RpcError> {
    serde_json::from_value::<T>(sent.clone())
        .ok()
        .filter(|read| serde_json::to_value(read).is_ok_and(|read| is_all(&read, sent)))
        .ok_or_else(|| {
            refused(
                "this Labby does not know all that comes with the session, and would lose it; update Labby here first",
            )
        })
}

/// Whether READ has everything in SENT that says anything.
fn is_all(read: &Value, sent: &Value) -> bool {
    match (read, sent) {
        (Value::Object(read), Value::Object(sent)) => sent.iter().all(|(key, sent)| {
            read.get(key)
                .map_or_else(|| is_blank(sent), |read| is_all(read, sent))
        }),
        (Value::Array(read), Value::Array(sent)) => {
            read.len() == sent.len() && read.iter().zip(sent).all(|(read, sent)| is_all(read, sent))
        }
        _ => read == sent,
    }
}

/// Whether this is what a setting is that nobody set.
fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::Bool(true) => false,
        Value::Number(number) => number.as_f64() == Some(0.0),
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
    }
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
    let note = folder.join("session.json");
    let noted = blocking(move || read_json::<Waiting>(&note)).await;
    let mut chats: Vec<SessionId> = noted.ok().flatten().map_or_else(Vec::new, |waiting| {
        waiting.records.into_iter().map(|one| one.id).collect()
    });
    if !chats.contains(session) {
        chats.push(session.clone());
    }
    for chat in &chats {
        // They have no session row; one with a row is not being received.
        if !matches!(inner.store.get_session(chat).await, Ok(None)) {
            continue;
        }
        // Before the folder, without which nobody would know of them, and
        // another session could get this id and them with it.
        if let Err(error) = inner.store.delete_session(chat).await {
            tracing::warn!(
                surface = "agent_host",
                kind = error.kind(),
                "could not remove the settings of a session that did not arrive"
            );
            return;
        }
        let uri = dispatchable::session_uri(chat.as_str());
        let is_here = inner.dispatcher.lock().sessions.contains_key(&uri);
        if !is_here
            && let Some(root) = inner.workspaces.get()
            && let Some(private) = workspace_of(root, chat)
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
                let own = |waiting: Waiting| Some(waiting.records.first()?.id.clone());
                (folder, note.ok().flatten().and_then(own))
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

/// The session of which a chat with this id waits below ROOT.
fn waits_in(root: &Path, id: &SessionId) -> Option<SessionId> {
    let folders = std::fs::read_dir(root).into_iter().flatten().flatten();
    folders
        .filter_map(|folder| read_json::<Waiting>(&folder.path().join("session.json")).ok()?)
        .find(|waiting| waiting.records.iter().any(|record| record.id == *id))
        .and_then(|waiting| Some(waiting.records.first()?.id.clone()))
}

/// What an agent of OWNER under this account would start with. None starts, so
/// a login that is borrowed from another Labby goes back at once.
pub(super) async fn placed<A: AccountResolver>(
    accounts: &A,
    owner: &OwnerId,
    provider: ProviderKind,
    account: Option<&AccountId>,
) -> Result<AccountLaunch, RpcError> {
    if let Some(picked) = accounts.runs_under(owner, provider, account).await {
        let launch = accounts.resolve_to_look(owner, provider, &picked).await;
        accounts.look_over(owner, &picked);
        if let Ok(launch) = launch {
            return Ok(launch);
        }
    }
    // It says what is wrong, or falls back as the start of a session does.
    accounts
        .resolve(owner, provider, account)
        .await
        .map_err(from_host)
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
    let (root, id) = (waiting.parent().map(Path::to_owned), session.clone());
    let is_noted = blocking(move || {
        let as_chat = || root.is_some_and(|root| waits_in(&root, &id).is_some());
        Ok(waiting.exists() || note.exists() || as_chat())
    })
    .await;
    let uri = dispatchable::session_uri(session.as_str());
    is_noted.unwrap_or(true) || lock(&inner.moves.coming).contains_key(&uri)
}

/// The session that a move brings here with the agent session ID, or with the
/// beginning of it for a fork. Nobody may resume that before it is in place.
pub(super) async fn comes_with<S, P, A, M>(
    inner: &Inner<S, P, A, M>,
    provider: ProviderKind,
    id: &str,
) -> Option<SessionRecord> {
    let (root, id) = (state_folder(inner).ok()?.join("incoming"), id.to_owned());
    let found = blocking(move || {
        let folders = std::fs::read_dir(root).into_iter().flatten().flatten();
        let notes = folders
            .filter_map(|folder| read_json::<Waiting>(&folder.path().join("session.json")).ok()?);
        let is_it = |(record, chat): (&SessionRecord, &Chat)| {
            record.provider == provider && chat.agent_session == id
        };
        Ok(notes.into_iter().find_map(|waiting| {
            let manifest = &waiting.manifest;
            let mut originals = (manifest.files.iter()).filter(|one| one.place == Place::Original);
            let comes = waiting.records.iter().zip(&manifest.chats).any(is_it)
                || provider == ProviderKind::Codex
                    && originals.any(|one| files::rollout_id(&one.name).as_ref() == Ok(&id));
            comes.then(|| waiting.records.into_iter().next()).flatten()
        }))
    });
    found.await.ok().flatten()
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

/// Give back every history that a commit took, which then never was.
fn undo(note: &Path, mut left: Left) -> Outcome<()> {
    // Not given up, before the agent has it again.
    left.taken = false;
    write_json(note, &left)?;
    // Each that can be, also when another cannot.
    let mut outcome = Ok(());
    for (from, kept) in left.places().iter().rev() {
        outcome = outcome.and(files::give_back(from, kept));
    }
    outcome?;
    std::fs::remove_file(note)
        .map_err(|error| format!("could not forget the move: {}", error.kind()))
}

/// Give back what a commit had taken when Labby stopped halfway through it, and
/// note what had left by then. STATE is the host's folder.
pub(super) fn after_restart(moves: &Moves, state: &Path) {
    let notes = std::fs::read_dir(state.join("moved"));
    for note in notes.into_iter().flatten().flatten() {
        let note = note.path();
        if note.extension().is_none_or(|kind| kind != "json") {
            continue;
        }
        let Ok(Some(left)) = read_json::<Left>(&note) else {
            continue;
        };
        if left.taken {
            if is_away(&left) == Ok(true) {
                let chats = left.chats.into_iter();
                // Nobody else has it before the first connection.
                if let Ok(mut gone) = moves.gone.try_lock() {
                    gone.extend(chats.map(|chat| (chat, left.owner.clone())));
                }
            }
        } else if let Err(error) = undo(&note, left) {
            tracing::warn!(
                surface = "agent_host",
                error,
                "could not give a session's history back after a move that broke off"
            );
        }
    }
}

/// Whether the history is still where the move put it. By hand, it can have
/// been given back to the agent.
fn is_away(left: &Left) -> Outcome<bool> {
    let places = left.places();
    places
        .first()
        .map_or(Ok(true), |(_, kept)| files::is_kept(kept))
}

/// RECORDS without the chats that had left when Labby stopped: an agent would
/// begin them anew, without their history. Their rows go now.
pub(super) async fn without_gone<S, P, A, M>(
    inner: &Inner<S, P, A, M>,
    records: Vec<SessionRecord>,
) -> Vec<SessionRecord>
where
    S: SessionStore,
{
    let gone = inner.moves.gone.lock().await;
    let (left, here): (Vec<_>, Vec<_>) = records
        .into_iter()
        .partition(|record| gone.get(&record.id) == Some(&record.owner));
    for record in left {
        keep_workspace(inner, &record.id).await;
        // Read again, and tried again, should this fail.
        if let Err(error) = inner.store.delete_session(&record.id).await {
            tracing::warn!(
                surface = "agent_host",
                session = %record.id,
                kind = error.kind(),
                "could not remove a session that left for another Labby"
            );
        } else {
            // Who read the index before this can still have its row.
            inner.dispatcher.lock().disposals += 1;
        }
    }
    here
}

/// Where the private folder of a session that left is kept.
fn kept_files<S, P, A, M>(
    inner: &Inner<S, P, A, M>,
    chat: &SessionId,
) -> Result<PathBuf, RpcError> {
    left_file(inner, chat).map(|note| note.with_extension("files"))
}

/// Put the private folder of a session that leaves with its old history.
async fn keep_workspace<S, P, A, M>(inner: &Inner<S, P, A, M>, chat: &SessionId) {
    let private = inner.workspaces.get();
    let private = private.and_then(|root| workspace_of(root, chat));
    let (Some(private), Ok(kept)) = (private, kept_files(inner, chat)) else {
        return;
    };
    if let Err(error) = tokio::fs::rename(private, kept).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(surface = "agent_host", kind = ?error.kind(), "could not keep the folder of a session that left");
    }
}

fn original_id(file: &Path) -> String {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    files::rollout_id(&name).unwrap_or_default()
}

/// Agent sessions that `finish` takes, so that no client resumes one of them
/// meanwhile. Dropped, it lets go of them.
struct Claim<'a, S, P, A, M> {
    inner: &'a Inner<S, P, A, M>,
    keys: Vec<(ProviderKind, String)>,
}

impl<S, P, A, M> Drop for Claim<'_, S, P, A, M> {
    fn drop(&mut self) {
        let mut core = self.inner.dispatcher.lock();
        for key in &self.keys {
            core.resumed.remove(key);
        }
    }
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
    // The offer took it out of the agent's archive.
    inner.dispatcher.lock().settle_archive(uri);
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
    /// A [`Manifest`].
    manifest: Value,
    /// [`SessionExtras`], one for each of the manifest's chats.
    extras: Value,
    /// `file:` URIs of folders here, instead of the ones worked out.
    working_directories: Option<Vec<String>>,
    /// For the chats of the session's own agent.
    account: Option<String>,
    /// One for each of the manifest's chats, before `account`.
    accounts: Option<Vec<String>>,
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
    /// For the chats of the session's own agent, instead of the account they
    /// came for.
    account: Option<String>,
    /// By agent, for the chats whose account cannot be used any more.
    #[serde(default)]
    accounts: HashMap<String, AccountId>,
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
        restore(self.inner, Some(self.owner.clone())).await?;
        let turn = self.inner.moves.turn.lock().await;
        if let Some(left) = self.left().await? {
            self.remove(&left).await;
            drop(turn);
            self.gone(&left.chats).await;
            return Ok(json!({"committed": left.id, "agentSession": left.agent_session}));
        }
        drop(turn);
        if lock(&self.inner.moves.leaving).contains_key(self.uri) {
            return Err(refused("the session is already being moved"));
        }
        // From here the queues go on again when `holds` is dropped.
        let (chats, holds) = self.hold_all().await?;
        let mut leaving = Vec::with_capacity(chats.len());
        for uri in &chats {
            leaving.push(self.leaving_chat(uri).await?);
        }
        self.look_around(&mut leaving).await?;
        let own = leaving[0].workspace.clone();
        let sources: Vec<_> = leaving.iter().map(LeavingChat::source).collect();
        let (entries, paths, skipped) = blocking(move || files::list(&sources)).await?;
        if !entries.iter().any(|entry| entry.place == Place::Transcript) {
            return Err(refused(
                "the session has no message yet, so there is nothing to move; start a new one there",
            ));
        }
        let home = std::env::home_dir();
        let manifest = Manifest {
            id: uuid::Uuid::new_v4().to_string(),
            chats: leaving
                .iter()
                .map(|chat| Chat {
                    session: chat.record.id.clone(),
                    provider: chat.record.provider.as_str().to_owned(),
                    agent_session: chat.agent_session.clone(),
                    title: chat.record.title.clone(),
                    created_at: chat.record.created_at,
                    updated_at: chat.record.updated_at,
                    read_only: chat.record.read_only || chat.extras.read_only,
                    folders: (chat.record.working_directories.iter())
                        .map(|folder| Folder {
                            path: folder.to_string_lossy().into_owned(),
                            home: home.as_deref().and_then(|home| below(home, folder)),
                            private: own.as_ref() == Some(folder),
                        })
                        .collect(),
                    workspace: chat.workspace.clone(),
                    chatgpt: is_chatgpt(&chat.history),
                })
                .collect(),
            files: entries.clone(),
        };
        let extras = leaving.iter().map(|chat| SessionExtras {
            // An older Labby refuses what it does not know, and this can be
            // learnt again.
            own_names: crate::OwnNames::default(),
            ..chat.extras.clone()
        });
        let extras: Vec<_> = extras.collect();
        let accounts: Vec<_> = leaving.iter().map(|chat| &chat.record.account).collect();
        let offer = json!({
            "manifest": manifest, "extras": extras, "skipped": skipped, "accounts": accounts,
        });
        if offer.to_string().len() > OFFER_BYTES {
            return Err(refused(
                "the list of the session's files and settings is too long to send",
            ));
        }
        {
            let mut held = lock(&self.inner.moves.leaving);
            // The client may have gone while this was read, and with it the
            // clean-up after it.
            if !self.inner.dispatcher.lock().is_open(self.conn) {
                return Err(failed("connection closed"));
            }
            held.insert(
                self.uri.to_owned(),
                Leaving {
                    conn: self.conn,
                    id: manifest.id,
                    files: paths,
                    entries,
                    chats: leaving,
                    last: Instant::now(),
                    _holds: holds,
                },
            );
        }
        self.watch();
        Ok(offer)
    }

    /// Hold the queues of all of the session's chats. Returns their URIs, the
    /// session's own first, and what holds them.
    async fn hold_all(&self) -> Result<(Vec<String>, Vec<oneshot::Sender<()>>), RpcError> {
        let (mut holds, mut answers) = (Vec::new(), Vec::new());
        let chats = {
            let mut core = self.inner.dispatcher.lock();
            core.has_started(self.conn, self.uri)?;
            let chats = core.chats_to_move(self.uri).map_err(refused)?;
            for uri in &chats {
                let (held, answer) = oneshot::channel();
                let (hold, released) = oneshot::channel();
                core.enqueue(uri, Job::Hold { held, released });
                holds.push(hold);
                answers.push(answer);
            }
            chats
        };
        let all = async {
            for answer in answers {
                answer
                    .await
                    .map_err(|_| failed("the session is gone"))?
                    .map_err(|why| refused(format!("the session cannot move now: {why}")))?;
            }
            Ok::<_, RpcError>(())
        };
        tokio::time::timeout(SETTLE, all)
            .await
            .map_err(|_| refused("the session cannot move now: its agent is still busy"))??;
        Ok((chats, holds))
    }

    /// What there is of the held chat at `uri`.
    async fn leaving_chat(&self, uri: &str) -> Result<LeavingChat, RpcError> {
        let (record, mut extras, unread) = {
            let mut core = self.inner.dispatcher.lock();
            let record = core.refreshed_record(uri);
            let entry = core.sessions.get(uri);
            record
                .zip(entry)
                .map(|(record, entry)| (record, entry.extras.clone(), entry.extras_unread))
                .ok_or_else(|| refused("the session has not started yet"))?
        };
        if unread {
            return Err(refused(
                "this session's settings and instructions could not be read back, so they would be lost; restart Labby first",
            ));
        }
        let agent_session = record
            .provider_session_id
            .clone()
            .ok_or_else(|| refused("the session has not started yet"))?;
        let account = record.account.as_ref();
        let launch = placed(&self.inner.accounts, &self.owner, record.provider, account).await?;
        let history = self
            .inner
            .provider
            .history(record.provider, &launch)
            .ok_or_else(|| cannot_move(record.provider))?;
        // The adapter answers a close before its Claude Code is gone.
        let deadline = Instant::now() + ENDING;
        loop {
            let (place, id) = (history.clone(), agent_session.clone());
            match blocking(move || held_elsewhere(&place, &id)).await {
                Err(_) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                looked => break looked?,
            }
        }
        let (place, id) = (history.clone(), agent_session.clone());
        let mut transcript = blocking(move || files::find(&place, &id)).await?;
        if transcript
            .as_ref()
            .is_some_and(|there| files::is_archived(&history, there))
        {
            // Codex notes where it is. Should it come back, it is not there.
            if extras.agent_archived {
                // First, so that a Labby that stops now archives it again.
                extras.agent_archived = false;
                self.inner.dispatcher.lock().agent_archived(uri, false);
                let store = &self.inner.store;
                store
                    .put_extras(&record.id, &extras)
                    .await
                    .map_err(from_host)?;
            }
            let session = StoredSession {
                provider: record.provider,
                account: &launch,
                options: &agent_options(self.inner, uri),
                id: &agent_session,
            };
            let taken = self.inner.provider.set_archived(session, false).await;
            taken.map_err(|error| {
                refused(format!(
                    "the agent could not take the session out of its archive: {}",
                    error.with_advice()
                ))
            })?;
            let (place, id) = (history.clone(), agent_session.clone());
            transcript = blocking(move || files::find(&place, &id)).await?;
        }
        if transcript.is_none() && !extras.unprompted && !extras.first_closed {
            return Err(refused(
                "the agent has no history of this session in the place Labby knows",
            ));
        }
        let workspace = if record.working_directories.is_empty() {
            self.workspace(&record.id)
        } else {
            None
        };
        Ok(LeavingChat {
            uri: uri.to_owned(),
            record,
            extras,
            agent_session,
            history,
            transcript,
            originals: Vec::new(),
            copies: Vec::new(),
            workspace,
        })
    }

    /// Find what else there is of the chats that leave, and refuse to take one
    /// away from a fork that stays.
    async fn look_around(&self, leaving: &mut [LeavingChat]) -> Result<(), RpcError> {
        let going: Vec<_> = leaving
            .iter()
            .map(|chat| chat.agent_session.clone())
            .collect();
        for chat in leaving.iter_mut() {
            let Some(transcript) = chat.transcript.clone() else {
                continue;
            };
            let history = chat.history.clone();
            chat.originals = blocking(move || files::originals(&history, &transcript)).await?;
            let Some(account) = &chat.record.account else {
                continue;
            };
            let provider = chat.record.provider;
            let accounts = &self.inner.accounts;
            let copies = accounts
                .copies(&self.owner, provider, account, &chat.agent_session, &going)
                .await
                .map_err(|error| match error {
                    AgentHostError::Conflict(_) => refused(NEEDED),
                    error => from_host(error),
                })?;
            for launch in copies {
                let Some(history) = self.inner.provider.history(provider, &launch) else {
                    continue;
                };
                let id = chat.agent_session.clone();
                chat.copies.extend(
                    blocking(move || {
                        Ok(files::find_copy(&history, &id)?.map(|copy| (history, copy)))
                    })
                    .await?,
                );
            }
        }
        self.leave_needed(leaving).await?;
        // Each once, as much as is needed of it, and not one that moves itself.
        let mut wanted: HashMap<String, (u64, usize)> = HashMap::new();
        for (at, chat) in leaving.iter().enumerate() {
            for (file, size) in &chat.originals {
                let known = wanted.entry(original_id(file)).or_insert((*size, at));
                if known.0 < *size {
                    *known = (*size, at);
                }
            }
        }
        for (at, chat) in leaving.iter_mut().enumerate() {
            chat.originals.retain(|(file, _)| {
                let id = original_id(file);
                !going.contains(&id) && wanted[&id].1 == at
            });
        }
        Ok(())
    }

    /// Leave each old copy where a fork that stays needs it, with that one's
    /// own original, and refuse when it is the chat itself.
    async fn leave_needed(&self, leaving: &mut [LeavingChat]) -> Result<(), RpcError> {
        loop {
            let mut taken: Vec<(usize, Option<usize>, AgentHistory, String)> = Vec::new();
            for (at, chat) in leaving.iter().enumerate() {
                let id = &chat.agent_session;
                if chat.transcript.is_some() {
                    taken.push((at, None, chat.history.clone(), id.clone()));
                }
                for (nth, (history, _)) in chat.copies.iter().enumerate() {
                    taken.push((at, Some(nth), history.clone(), id.clone()));
                }
            }
            let needed = blocking(move || {
                for (at, nth, history, id) in &taken {
                    let there = taken.iter().filter(|one| one.2 == *history);
                    let going: Vec<_> = there.map(|one| one.3.clone()).collect();
                    if files::is_needed(history, id, &going)? {
                        return Ok(Some((*at, *nth)));
                    }
                }
                Ok(None)
            });
            match needed.await? {
                None => return Ok(()),
                Some((_, None)) => return Err(refused(NEEDED)),
                Some((at, Some(nth))) => drop(leaving[at].copies.remove(nth)),
            }
        }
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
            held.files
                .get(asked.file)
                .cloned()
                .zip(held.entries.get(asked.file))
                .map(|(path, entry)| (path, entry.size.saturating_sub(asked.offset), entry.folder))
        };
        let (path, rest, folder) =
            path.ok_or_else(|| rpc_error(rpc_codes::INVALID_PARAMS, "no such file"))?;
        let part = blocking(move || {
            if folder {
                return Ok(Vec::new());
            }
            // Of an original only a part is wanted.
            let length = usize::try_from(rest).map_or(PART_BYTES, |rest| rest.min(PART_BYTES));
            files::read_part(&path, asked.offset, length)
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
                    self.remove(&left).await;
                    drop(turn);
                    self.gone(&left.chats).await;
                    Ok(Value::Null)
                }
                _ => Err(not_moving()),
            };
        };
        let left = Left {
            id: held.id.clone(),
            owner: self.owner.clone(),
            agent_session: held.chats[0].agent_session.clone(),
            taken: false,
            chats: (held.chats.iter())
                .map(|chat| chat.record.id.clone())
                .collect(),
            histories: (held.chats.iter())
                .filter_map(|chat| Some((chat.agent_session.clone(), chat.transcript.clone()?)))
                .chain(held.chats.iter().flat_map(|chat| {
                    let copies = chat.copies.iter();
                    copies.map(|(_, copy)| (chat.agent_session.clone(), copy.clone()))
                }))
                .collect(),
        };
        let (places, chats) = (left.places(), left.chats.clone());
        let note = left_file(self.inner, &self.session)?;
        // Left from when the session came here or was here before. The copy
        // would bring it back to life here.
        let mut old = Vec::new();
        for chat in &held.chats {
            old.push(waiting_folder(self.inner, &chat.record.id)?);
            old.push(kept_files(self.inner, &chat.record.id)?);
        }
        for (_, kept) in &places {
            old.extend([kept.beside.clone(), kept.main.clone()]);
        }
        for old in old {
            crate::remove_tree(&old).await.map_err(|error| {
                refused(format!("could not make room for the old history: {error}"))
            })?;
        }
        // The originals stay, and may go on.
        let sources: Vec<_> = (held.chats.iter())
            .map(|chat| Source {
                originals: Vec::new(),
                ..chat.source()
            })
            .collect();
        let agents: Vec<_> = (held.chats.iter())
            .map(|chat| (chat.history.clone(), chat.agent_session.clone()))
            .collect();
        let forked = agents.clone();
        let mut entries = held.entries.clone();
        entries.retain(|entry| entry.place != Place::Original);
        let (at, noted) = (note.clone(), left.clone());
        blocking(move || {
            // Another program may have gone on with the session, or put a file
            // in its folder: what was copied is then not all of it.
            let (now, ..) = files::list(&sources)?;
            if now != entries {
                return Err("the session changed while it was being moved; try again".to_owned());
            }
            // After that reading, which can take a while.
            for (history, id) in &agents {
                held_elsewhere(history, id)?;
            }
            // First, so that whatever happens next can be told apart.
            write_json(&at, &noted)
        })
        .await?;
        let (at, mut noted) = (note.clone(), left.clone());
        let taken = blocking(move || {
            for (from, kept) in noted.places() {
                files::take_away(&from, &kept)?;
            }
            // One can have been made since the offer, but from now on none.
            for (history, id) in &forked {
                if files::is_needed(history, id, &[])? {
                    return Err(NEEDED.to_owned());
                }
            }
            noted.taken = true;
            write_json(&at, &noted)
        })
        .await;
        let removed = taken
            .map_err(|error| error.message)
            .and_then(|()| self.give_up(&held));
        if let Err(why) = removed {
            blocking(move || undo(&note, left))
                .await
                .map_err(|error| failed(error.message))?;
            return Err(refused(format!("the session was used meanwhile: {why}")));
        }
        // Before the disposal, which would delete them.
        for chat in &held.chats {
            keep_workspace(self.inner, &chat.record.id).await;
        }
        tracing::info!(
            surface = "agent_host",
            action = "session.moved_away",
            session = %self.session,
            chats = held.chats.len(),
            files = held.entries.len(),
            "a session left for another Labby"
        );
        // Its queues go on, to the disposal. The session is given up, however
        // long its row takes to go.
        drop(held);
        drop(turn);
        self.gone(&chats).await;
        Ok(Value::Null)
    }

    /// Remove the session with its chats, unless one was used since the offer.
    fn give_up(&self, held: &Leaving) -> Outcome<()> {
        let mut core = self.inner.dispatcher.lock();
        // A message or a change can have come in for as long as the session
        // was listed.
        let now = core.chats_to_move(self.uri)?;
        if !now.iter().eq(held.chats.iter().map(|chat| &chat.uri)) {
            return Err("its chats changed".to_owned());
        }
        for chat in &held.chats {
            let same = core.refreshed_record(&chat.uri).is_some_and(|now| {
                now.title == chat.record.title
                    && now.account == chat.record.account
                    && now.provider_session_id == chat.record.provider_session_id
                    && now.working_directories == chat.record.working_directories
            }) && core
                .sessions
                .get(&chat.uri)
                .is_some_and(|entry| entry.extras == chat.extras);
            if !same {
                return Err("its title, account, settings or draft changed".to_owned());
            }
        }
        core.dispose_session(self.conn, self.uri)
            .map(drop)
            .map_err(|error| error.message)
    }

    /// Remove what a restart brought back of the session that LEFT, because its
    /// row was still there. A chat whose session's row went first is then
    /// listed as a session of its own.
    async fn remove(&self, left: &Left) {
        for chat in &left.chats {
            let uri = dispatchable::session_uri(chat.as_str());
            let is_back = self.inner.dispatcher.lock().sessions.contains_key(&uri);
            if is_back {
                keep_workspace(self.inner, chat).await;
            }
        }
        let mut core = self.inner.dispatcher.lock();
        // The session's own is the first, and takes the others along.
        for chat in &left.chats {
            let uri = dispatchable::session_uri(chat.as_str());
            if core.sessions.contains_key(&uri) {
                drop(core.dispose_session(self.conn, &uri));
            }
        }
    }

    /// Wait a while for the rows of the CHATS that left to go. One that stays
    /// longer has no history to go on with.
    async fn gone(&self, chats: &[SessionId]) {
        let uris: Vec<_> = (chats.iter())
            .map(|chat| dispatchable::session_uri(chat.as_str()))
            .collect();
        let deadline = Instant::now() + SETTLE;
        let is_going = || {
            let core = self.inner.dispatcher.lock();
            uris.iter().any(|uri| core.is_disposing(uri))
        };
        while is_going() && Instant::now() < deadline {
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
            let another = here.is_some_and(|here| here != left.agent_session);
            if another || left.owner != owner {
                return Ok(None);
            }
            if !left.taken {
                // Labby stopped, or could not write, halfway.
                undo(&note, left)?;
                return Ok(None);
            }
            Ok(is_away(&left)?.then_some(left))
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
    fn workspace(&self, chat: &SessionId) -> Option<PathBuf> {
        workspace_of(self.inner.workspaces.get()?, chat)
    }

    async fn receive(&self, asked: Receive) -> Result<Value, RpcError> {
        let Receive {
            manifest,
            extras,
            working_directories,
            account,
            accounts,
        } = asked;
        let manifest: Manifest = known(&manifest)?;
        let mut extras: Vec<SessionExtras> = known(&extras)?;
        if uuid::Uuid::try_parse(&manifest.id).is_err() {
            return Err(rpc_error(rpc_codes::INVALID_PARAMS, "not a move"));
        }
        self.check_chats(&manifest, &extras)?;
        let accounts: Option<Vec<_>> =
            accounts.map(|named| named.into_iter().map(AccountId::new).collect());
        if accounts
            .as_ref()
            .is_some_and(|named| named.len() != manifest.chats.len())
        {
            return Err(rpc_error(
                rpc_codes::INVALID_PARAMS,
                "name one account for each chat",
            ));
        }
        // It may have left from here, and a restart brought some of it back.
        restore(self.inner, Some(self.owner.clone())).await?;
        let turn = self.inner.moves.turn.lock().await;
        let left = self.left().await?;
        if let Some(left) = &left {
            self.remove(left).await;
        }
        drop(turn);
        if let Some(left) = &left {
            self.gone(&left.chats).await;
        }
        let _turn = self.inner.moves.turn.lock().await;
        sweep(self.inner).await;
        let account = account.map(AccountId::new);
        let own = self.provider(&manifest.chats[0].provider)?;
        let mut places = Vec::with_capacity(manifest.chats.len());
        for (at, (chat, extras)) in manifest.chats.iter().zip(&extras).enumerate() {
            let provider = self.provider(&chat.provider)?;
            crate::provider::check_agent_options(provider, &extras.agent_options)
                .map_err(from_host)?;
            self.is_free(&chat.session, provider, &chat.agent_session)
                .await?;
            // One of another agent cannot have the account that was named.
            let account = match &accounts {
                Some(named) => Some(&named[at]),
                None => account.as_ref().filter(|_| provider == own),
            };
            // So that the caller can ask for another one.
            let of_account = |mut error: RpcError| {
                if account.is_some() {
                    error.data = Some(json!({"accountOfChat": at}));
                }
                error
            };
            let launch = placed(&self.inner.accounts, &self.owner, provider, account)
                .await
                .map_err(of_account)?;
            let history = self
                .inner
                .provider
                .history(provider, &launch)
                .ok_or_else(|| cannot_move(provider))?;
            goes_on_with(chat, &history).map_err(of_account)?;
            places.push(ChatPlace {
                provider,
                account: launch.account_id,
                history,
                private: self.workspace(&chat.session),
            });
        }
        let privates: Vec<PathBuf> = places
            .iter()
            .filter_map(|place| place.private.clone())
            .collect();
        let waiting = waiting_folder(self.inner, &self.session)?;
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
        for private in &privates {
            discard_workspace(private).await;
        }
        let mut dropped = 0;
        let begun = async {
            crate::remove_tree(&waiting)
                .await
                .map_err(|error| failed(format!("could not make room: {}", error.kind())))?;
            let owner = self.owner.clone();
            let received = blocking(move || {
                let (records, moved) = records_here(&manifest, places, named, &owner)?;
                private_folder(&waiting).map_err(|error| {
                    format!("could not make a folder for the session: {}", error.kind())
                })?;
                files::try_names(&waiting.join("names"), &manifest.files)?;
                let note = Waiting { manifest, records };
                write_json(&waiting.join("session.json"), &note)?;
                Ok((note, moved))
            })
            .await?;
            let (received, moved) = received;
            for (record, extras) in received.records.iter().zip(&mut extras) {
                let comments = extras.annotations.len();
                extras.annotations.retain_mut(|comment| {
                    let here = uri_here(&comment.resource, &moved);
                    here.map(|here| comment.resource = here).is_some()
                });
                dropped += comments - extras.annotations.len();
                // The agent here has not been told of an archive.
                extras.agent_archived = false;
                // That was for the tools of the other Labby.
                extras.approve_mcp_servers = None;
                // Not in the note: what a client gave the session can hold
                // secrets, and the store seals them.
                self.inner
                    .store
                    .put_extras(&record.id, extras)
                    .await
                    .map_err(from_host)?;
            }
            Ok(received)
        }
        .await;
        match begun {
            Ok(received) => {
                let accounts: Vec<_> = received
                    .records
                    .iter()
                    .map(|record| &record.account)
                    .collect();
                let accounts = json!(accounts);
                let folders: Vec<String> = received.records[0]
                    .working_directories
                    .iter()
                    .map(|folder| dispatchable::file_uri(folder))
                    .collect();
                if let Some(coming) = lock(&self.inner.moves.coming).get_mut(self.uri) {
                    coming.waiting = Some(Arc::new(received));
                }
                Ok(json!({
                    "workingDirectories": folders, "droppedComments": dropped, "accounts": accounts,
                }))
            }
            Err(error) => {
                forget_received(self.inner, &self.session).await;
                // Also of chats that no note names yet.
                for private in &privates {
                    discard_workspace(private).await;
                }
                lock(&self.inner.moves.coming).remove(self.uri);
                Err(error)
            }
        }
    }

    fn provider(&self, name: &str) -> Result<ProviderKind, RpcError> {
        let core = self.inner.dispatcher.lock();
        let agents = core.agents();
        agents
            .iter()
            .find(|agent| agent.provider == name)
            .and_then(|agent| ProviderKind::from_name(&agent.provider).ok())
            .ok_or_else(|| {
                rpc_error(
                    ahp_codes::PROVIDER_NOT_FOUND,
                    format!("this Labby has no agent {name:?}"),
                )
            })
    }

    /// Refuse chats that are not this session and others of its own.
    fn check_chats(&self, manifest: &Manifest, extras: &[SessionExtras]) -> Result<(), RpcError> {
        let (mut ids, mut agents) = (HashSet::new(), HashSet::new());
        let fits = manifest.chats.len() == extras.len()
            && manifest.chats.first().map(|own| &own.session) == Some(&self.session)
            && manifest
                .chats
                .iter()
                .zip(extras)
                .enumerate()
                .all(|(at, (chat, extras))| {
                    let parent = (at > 0).then_some(self.uri);
                    extras.parent.as_deref() == parent
                        && ids.insert(&chat.session)
                        && agents.insert((&chat.provider, &chat.agent_session))
                });
        if fits {
            Ok(())
        } else {
            Err(rpc_error(
                rpc_codes::INVALID_PARAMS,
                "these are not the chats of one session",
            ))
        }
    }

    /// Refuse a chat that this host has, or whose agent session it has, or
    /// whose id another move has.
    async fn is_free(
        &self,
        chat: &SessionId,
        provider: ProviderKind,
        agent_session: &str,
    ) -> Result<(), RpcError> {
        let store = &self.inner.store;
        let uri = dispatchable::session_uri(chat.as_str());
        let (known, resumed) = {
            let core = self.inner.dispatcher.lock();
            let resumed = core.resumed.get(&(provider, agent_session.to_owned()));
            (
                core.sessions.contains_key(&uri) || core.is_disposing(&uri),
                resumed.filter(|(by, _)| *by != uri).cloned(),
            )
        };
        // By a client, and not in the index yet.
        if let Some((by, owner)) = resumed {
            return Err(resume_refused(agent_session, &by, owner == self.owner));
        }
        let (waiting, note) = (
            waiting_folder(self.inner, chat)?,
            left_file(self.inner, chat)?,
        );
        let (owner, session, id) = (self.owner.clone(), self.session.clone(), chat.clone());
        let foreign = blocking(move || {
            let root = waiting.parent().map(Path::to_owned);
            // It comes with another session.
            if root
                .and_then(|root| waits_in(&root, &id))
                .is_some_and(|of| of != session)
            {
                return Ok(true);
            }
            let waiting = read_json::<Waiting>(&waiting.join("session.json"))?;
            let left = read_json::<Left>(&note)?;
            Ok(waiting.is_some_and(|waiting| !waiting.is_of(&owner))
                || left.is_some_and(|left| left.owner != owner))
        })
        .await?;
        if known || foreign || store.get_session(chat).await.map_err(from_host)?.is_some() {
            return Err(rpc_error(
                ahp_codes::SESSION_ALREADY_EXISTS,
                "this Labby already has the session",
            ));
        }
        // Another person's chat, also after Labby let go of it.
        let former = store.former_owner(provider, agent_session).await;
        if (former.map_err(from_host)?).is_some_and(|former| former != self.owner) {
            return Err(resume_refused(agent_session, "", false));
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

    /// [`Self::is_free`] for everything that waits.
    async fn are_free(&self, waiting: &Waiting) -> Result<(), RpcError> {
        for (record, chat) in waiting.records.iter().zip(&waiting.manifest.chats) {
            self.is_free(&record.id, record.provider, &chat.agent_session)
                .await?;
        }
        Ok(())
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
        // The copy that waits has taken the ids, but not the agent sessions.
        self.are_free(&waiting).await?;
        let mut histories = Vec::with_capacity(waiting.records.len());
        for record in &waiting.records {
            histories.push(self.history_of(record).await?.1);
        }
        let (at, checked) = (folder.clone(), Arc::clone(&waiting));
        let lacking = blocking(move || {
            let (folder, waiting) = (at, checked);
            let mut lacking = Vec::new();
            let mut received = Vec::with_capacity(waiting.manifest.files.len());
            for (at, entry) in waiting.manifest.files.iter().enumerate() {
                let file = folder.join(at.to_string());
                if !files::is_same(&file, entry) {
                    return Err("a file of the session did not arrive whole".to_owned());
                }
                if matches!(entry.place, Place::Transcript | Place::Original)
                    && let There::Less(_) = files::there(&histories[entry.chat], entry, &file)?
                    && entry.place == Place::Original
                {
                    lacking.push((entry.chat, files::rollout_id(&entry.name)?));
                }
                received.push(file);
            }
            files::keep(&received)
                .map_err(|error| format!("could not keep the session's files: {}", error.kind()))?;
            Ok(lacking)
        })
        .await?;
        // `finish` replaces their files, which an agent here must not have open.
        for (chat, id) in lacking {
            let provider = waiting.records[chat].provider;
            let store = &self.inner.store;
            let known = store.find_by_provider_session(provider, &id).await;
            let former = store.former_owner(provider, &id).await;
            if (former.map_err(from_host)?).is_some_and(|former| former != self.owner) {
                return Err(resume_refused(&id, "", false));
            }
            let resumed = (self.inner.dispatcher.lock().resumed).contains_key(&(provider, id));
            if resumed || known.map_err(from_host)?.is_some() {
                return Err(refused(
                    "the chat that this one was forked from is open here, without the last messages before the fork",
                ));
            }
        }
        blocking(move || {
            files::write_whole(&folder.join("complete"), asked.id.as_bytes())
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
        restore(self.inner, Some(self.owner.clone())).await?;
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
                    && waiting.is_of(&self.owner)
            })
            .ok_or_else(|| {
                refused(
                    "this Labby has no such session waiting; it may have gone to another machine, or on from here",
                )
            })?;
        let mut waiting = waiting;
        let mut claim = self.claim(&waiting)?;
        self.are_free(&waiting).await?;
        let mut is_changed = false;
        let picks = asked.accounts;
        let asked = asked.account.map(AccountId::new);
        let own = waiting.records[0].provider;
        let mut places = Vec::with_capacity(waiting.records.len());
        let chats = waiting.records.iter_mut().zip(&waiting.manifest.chats);
        for (at, (record, chat)) in chats.enumerate() {
            let mut found = self.place_of(record, chat).await;
            let other = match asked.as_ref().filter(|_| record.provider == own) {
                Some(named) => Some(named).filter(|named| record.account.as_ref() != Some(*named)),
                None if found.is_err() => picks.get(record.provider.as_str()),
                None => None,
            };
            if let Some(account) = other {
                let mut files = waiting.manifest.files.iter();
                let main = files.find(|entry| entry.chat == at && entry.place == Place::Transcript);
                self.is_not_put(record, main).await?;
                record.account = Some(account.clone());
                is_changed = true;
                found = self.place_of(record, chat).await;
            }
            let (account, history) = found?;
            record.account = Some(account);
            places.push((history, self.workspace(&chat.session)));
        }
        if is_changed {
            // Should this stop halfway, the next try goes on with that account.
            let (note, noted) = (folder.join("session.json"), serde_json::to_value(&waiting));
            let noted = noted.map_err(|error| failed(error.to_string()))?;
            blocking(move || write_json(&note, &noted)).await?;
        }
        let from = folder.clone();
        let (manifest, mut records) = (waiting.manifest, waiting.records);
        for (record, chat) in records.iter_mut().zip(&manifest.chats) {
            // What only reads here stays so, whatever the other Labby knows.
            let store = &self.inner.store;
            let only_reads = store.only_reads(&chat.agent_session).await;
            record.read_only |= only_reads.map_err(from_host)?;
        }
        let note = left_file(self.inner, &self.session)?;
        let (there, theirs) = (manifest.clone(), records.clone());
        let old = blocking(move || {
            put_all(&from, &there, &theirs, &places)?;
            // It may have left from here once. Before the session is listed:
            // with that note the next move would take it for gone.
            // Also under another agent session, which going back to an earlier
            // point gives it.
            let left = read_json::<Left>(&note)?;
            if left.is_some() {
                std::fs::remove_file(&note).map_err(|error| {
                    format!("could not forget an earlier move: {}", error.kind())
                })?;
            }
            Ok(left)
        })
        .await?;
        {
            let mut gone = self.inner.moves.gone.lock().await;
            for record in &records {
                gone.remove(&record.id);
            }
        }
        self.inner
            .store
            .put_sessions(&records)
            .await
            .map_err(from_host)?;
        // They stay claimed, as those that a client resumed do: who read the
        // index before this looks there next.
        claim.keys.clear();
        drop(crate::remove_tree(&folder).await);
        // They are back, so what was kept of them is out of date.
        for chat in &manifest.chats {
            drop(crate::remove_tree(&kept_files(self.inner, &chat.session)?).await);
        }
        for (id, from) in old.into_iter().flat_map(|left| left.histories) {
            if manifest.chats.iter().any(|chat| chat.agent_session == id) {
                let kept = from.kept(&id);
                drop(crate::remove_tree(&kept.beside).await);
                drop(crate::remove_tree(&kept.main).await);
            }
        }
        restore(self.inner, Some(self.owner.clone())).await?;
        tracing::info!(
            surface = "agent_host",
            action = "session.moved_here",
            session = %self.session,
            chats = records.len(),
            files = manifest.files.len(),
            "a session arrived from another Labby"
        );
        Ok(Value::Null)
    }

    /// Refuse another account when an earlier `finish` got as far as putting
    /// the history in place for the first one, or two would have it.
    async fn is_not_put(
        &self,
        record: &SessionRecord,
        main: Option<&Entry>,
    ) -> Result<(), RpcError> {
        let (Ok((_, history)), Some(main)) = (self.history_of(record).await, main.cloned()) else {
            return Ok(());
        };
        let id = record.provider_session_id.clone().unwrap_or_default();
        blocking(move || match files::find(&history, &id)? {
            // A shorter one was there before this move.
            Some(there) if files::is_same(&there.main, &main) => Err("the session's history is with the first account already; finish the move without naming another".to_owned()),
            _ => Ok(()),
        })
        .await
    }

    /// [`Self::history_of`] a chat that waits, or an error that names its
    /// account.
    async fn place_of(
        &self,
        record: &SessionRecord,
        chat: &Chat,
    ) -> Result<(AccountId, AgentHistory), RpcError> {
        let found = self.history_of(record).await;
        let fits = found.and_then(|found| goes_on_with(chat, &found.1).map(|()| found));
        fits.map_err(|mut error| {
            let provider = record.provider.as_str();
            error.data = Some(json!({"provider": provider, "account": record.account}));
            error
        })
    }

    /// The account that a chat runs under here, and where its agent then keeps
    /// it.
    async fn history_of(
        &self,
        record: &SessionRecord,
    ) -> Result<(AccountId, AgentHistory), RpcError> {
        let (provider, account) = (record.provider, record.account.as_ref());
        let launch = placed(&self.inner.accounts, &self.owner, provider, account).await?;
        let history = self.inner.provider.history(provider, &launch);
        let history = history.ok_or_else(|| cannot_move(provider))?;
        Ok((launch.account_id, history))
    }

    /// Take the agent sessions of what waits, unless a client is resuming one.
    fn claim(&self, waiting: &Waiting) -> Result<Claim<'_, S, P, A, M>, RpcError> {
        let mut claim = Claim {
            inner: self.inner,
            keys: Vec::new(),
        };
        for (record, chat) in waiting.records.iter().zip(&waiting.manifest.chats) {
            let key = (record.provider, chat.agent_session.clone());
            let uri = dispatchable::session_uri(record.id.as_str());
            let mut core = self.inner.dispatcher.lock();
            if let Some((held, by)) = core.resumed.get(&key) {
                let refused = resume_refused(&key.1, held, *by == self.owner);
                // Before the claim is dropped, which locks it too.
                drop(core);
                return Err(refused);
            }
            core.resumed.insert(key.clone(), (uri, self.owner.clone()));
            drop(core);
            claim.keys.push(key);
        }
        Ok(claim)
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
            Ok(waiting
                .is_some_and(|waiting| waiting.manifest.id == asked.id && waiting.is_of(&owner)))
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

fn is_chatgpt(history: &AgentHistory) -> bool {
    matches!(history, AgentHistory::Codex(home) if chatgpt::is_home(home))
}

/// Refuse an account whose kind of login Codex would not go on with.
fn goes_on_with(chat: &Chat, history: &AgentHistory) -> Result<(), RpcError> {
    match (chat.chatgpt, is_chatgpt(history)) {
        (true, false) => Err(refused(
            "this chat runs on a ChatGPT login that Labby renews, and Codex goes on with it only under such an account; pick one of those there",
        )),
        (false, true) => Err(refused(
            "this chat runs on Codex's own login, and Codex does not go on with it under an account whose ChatGPT login Labby renews; pick another account there",
        )),
        _ => Ok(()),
    }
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

/// The `file:` URI of a comment, for the folder here that its folder there has
/// become in MOVED. `None` when it is in none of them. Other URIs stay.
fn uri_here(uri: &str, moved: &[(PathBuf, PathBuf)]) -> Option<String> {
    if !uri.starts_with("file:") {
        return Some(uri.to_owned());
    }
    let path = dispatchable::uri_path(uri)?;
    let steps_out = |part| matches!(part, std::path::Component::ParentDir);
    if path.components().any(steps_out) {
        return None;
    }
    let (there, here) = (moved.iter())
        .filter(|(there, _)| path.starts_with(there))
        .max_by_key(|(there, _)| there.components().count())?;
    // Without a slash at the end for the folder itself.
    let here: PathBuf = (here.components())
        .chain(path.strip_prefix(there).ok()?.components())
        .collect();
    Some(dispatchable::file_uri(&here))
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

/// Where a chat that comes goes on.
struct ChatPlace {
    provider: ProviderKind,
    account: AccountId,
    history: AgentHistory,
    /// The folder it gets when it has none.
    private: Option<PathBuf>,
}

/// The index rows of a session that comes, once it is sure that `finish` can
/// put every history in its PLACE, and what each folder there has become. NAMED
/// are the folders the caller chose.
fn records_here(
    manifest: &Manifest,
    places: Vec<ChatPlace>,
    named: Option<Vec<PathBuf>>,
    owner: &OwnerId,
) -> Outcome<(Vec<SessionRecord>, Vec<(PathBuf, PathBuf)>)> {
    check_files(manifest)?;
    let own = &manifest.chats[0];
    let private = places[0].private.clone();
    let session_folders = folders_here(&own.folders, named)?;
    let mut moved: Vec<_> = (own.folders.iter())
        .map(|folder| PathBuf::from(&folder.path))
        .zip(session_folders.iter().cloned())
        .collect();
    let mut records = Vec::with_capacity(places.len());
    for (at, (chat, place)) in manifest.chats.iter().zip(places).enumerate() {
        let mut folders = if at == 0 {
            session_folders.clone()
        } else {
            Vec::new()
        };
        for folder in chat.folders.iter().filter(|_| at > 0) {
            let is_same = |one: &Folder| one.path == folder.path;
            let here = if folder.private {
                private.clone().ok_or("a working directory is required")?
            } else if let Some(nth) = own.folders.iter().position(is_same) {
                // The caller can have named fewer.
                session_folders[nth.min(session_folders.len() - 1)].clone()
            } else {
                let here = folders_here(std::slice::from_ref(folder), None)?.remove(0);
                moved.push((PathBuf::from(&folder.path), here.clone()));
                here
            };
            if !folders.contains(&here) {
                folders.push(here);
            }
        }
        let cwd = working_folder(&folders, place.private.as_deref())?;
        moved.extend(chat.workspace.clone().map(|there| (there, cwd.clone())));
        check_place(manifest, at, &place.history, &cwd, folders.is_empty())?;
        records.push(SessionRecord {
            id: chat.session.clone(),
            owner: owner.clone(),
            provider: place.provider,
            account: Some(place.account),
            provider_session_id: Some(chat.agent_session.clone()),
            working_directories: folders,
            title: chat.title.clone(),
            created_at: chat.created_at,
            updated_at: chat.updated_at,
            read_only: chat.read_only,
        });
    }
    Ok((records, moved))
}

/// Put the files that wait in FROM where they belong. PLACES has each chat's
/// history and private folder.
fn put_all(
    from: &Path,
    manifest: &Manifest,
    records: &[SessionRecord],
    places: &[(AgentHistory, Option<PathBuf>)],
) -> Outcome<()> {
    let mut transcripts = Vec::new();
    for (at, (record, (history, private))) in records.iter().zip(places).enumerate() {
        let cwd = working_folder(&record.working_directories, private.as_deref())?;
        let id = &manifest.chats[at].agent_session;
        let files = manifest.files.iter().enumerate();
        let files: Vec<_> = files.filter(|(_, entry)| entry.chat == at).collect();
        let main = files.iter().find(|(_, one)| one.place == Place::Transcript);
        let there = main
            .map(|(_, main)| files::place(history, id, &main.name, &cwd))
            .transpose()?;
        for (nth, entry) in &files {
            let target = match (entry.place, &there) {
                (Place::Transcript, _) => continue,
                (Place::Original, _) => {
                    let id = files::rollout_id(&entry.name)?;
                    let there = files::place(history, &id, &entry.name, &cwd)?;
                    put_transcript(&from.join(nth.to_string()), entry, history, &there.main)?;
                    continue;
                }
                (Place::Beside, Some(there)) => there.beside.join(files::inside(&entry.name)?),
                (Place::Beside, None) => return Err("a chat came without its history".to_owned()),
                (Place::Workspace, _) => cwd.join(files::inside(&entry.name)?),
            };
            files::put(&from.join(nth.to_string()), entry, &target)?;
        }
        if let Some(((nth, main), there)) = main.zip(there) {
            transcripts.push((*nth, *main, history, there.main));
        }
    }
    // Last: with them the agents have the session.
    for (nth, main, history, target) in transcripts {
        put_transcript(&from.join(nth.to_string()), main, history, &target)?;
    }
    Ok(())
}

/// Put a transcript in place, or what the agent lacks of it.
fn put_transcript(
    received: &Path,
    entry: &Entry,
    history: &AgentHistory,
    target: &Path,
) -> Outcome<()> {
    match files::there(history, entry, received)? {
        There::Nothing => files::put(received, entry, target),
        There::Enough => Ok(()),
        There::Less(there) => files::put_over(received, entry, &there),
    }
}

/// Refuse more than one move copies, and files of no chat.
fn check_files(manifest: &Manifest) -> Outcome<()> {
    let bytes = manifest
        .files
        .iter()
        .fold(0_u64, |sum, entry| sum.saturating_add(entry.size));
    files::within_limits(manifest.files.len(), bytes)?;
    if (manifest.files.iter()).any(|entry| entry.chat >= manifest.chats.len()) {
        return Err("the session has a file of no chat".to_owned());
    }
    let is_history = |entry: &Entry| entry.place == Place::Transcript;
    if !manifest.files.iter().any(is_history) {
        return Err("the session must come with its history".to_owned());
    }
    Ok(())
}

/// Refuse before anything is copied what `finish` would refuse for the chat
/// that is the manifest's nth, AT, when it is too late.
fn check_place(
    manifest: &Manifest,
    at: usize,
    history: &AgentHistory,
    cwd: &Path,
    is_private: bool,
) -> Outcome<()> {
    let id = &manifest.chats[at].agent_session;
    let mut transcripts = Vec::new();
    let mut beside = 0;
    for entry in manifest.files.iter().filter(|entry| entry.chat == at) {
        match entry.place {
            Place::Transcript | Place::Original if entry.folder => {
                return Err("the session's history has an unexpected file name".to_owned());
            }
            Place::Transcript => {
                let there = files::place(history, id, &entry.name, cwd)?;
                transcripts.push((there, entry.size));
            }
            Place::Original => {
                if !matches!(history, AgentHistory::Codex(_)) {
                    return Err("only a Codex chat can come with its original".to_owned());
                }
                let id = files::rollout_id(&entry.name)?;
                files::place(history, &id, &entry.name, cwd)?;
            }
            Place::Workspace if !is_private => {
                return Err("the session's own files have no folder here".to_owned());
            }
            Place::Beside => {
                beside += 1;
                files::inside(&entry.name)?;
            }
            Place::Workspace => drop(files::inside(&entry.name)?),
        }
    }
    let known = files::find(history, id)?;
    let is_there = match (transcripts.as_slice(), history) {
        // It has no message yet.
        ([], _) if beside == 0 => known.is_some(),
        // A fork that came before can have brought its beginning. Whether it
        // did shows once all is here.
        ([(_, size)], AgentHistory::Codex(_)) => known.is_some_and(|known| {
            let about = std::fs::metadata(known.main);
            about.map_or(true, |about| about.len() > *size)
        }),
        ([(there, _)], AgentHistory::Claude(_)) => there.is_taken()? || known.is_some(),
        _ => return Err("the session must come with its history".to_owned()),
    };
    if is_there {
        return Err("this machine's agent already has the session".to_owned());
    }
    Ok(())
}

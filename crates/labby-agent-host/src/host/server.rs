//! The host's connections, JSON-RPC commands, per-session queues, the
//! provider event pump and the idle reaper.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Instant;

use ahp_types::actions::{ChatTruncatedAction, StateAction};
use ahp_types::commands::{
    CompletionItemKind, CompletionsParams, CreateChatParams, CreateSessionParams, FetchTurnsParams,
    InitializeParams, MoveChatParams, ReconnectParams, ResolveSessionConfigParams,
    ResolveSessionConfigResult, SessionConfigCompletionsParams, SubscribeParams,
};
use ahp_types::errors::{ahp_error_codes as ahp_codes, json_rpc_error_codes as rpc_codes};
use ahp_types::state::{
    AgentInfo, ChatState, MultipleWorkingDirectoriesCapability, RootConfigState,
    SessionConfigPropertySchema, SessionState,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

pub(super) mod automations;
mod history_search;
mod import;
mod looks;
mod upkeep;

pub use import::{ChatPage, ImportedChat, ListedChat, MAX_CHATS, Skipped};

use super::dispatchable::{self, Cuts, session_id_of};
use super::mentions;
use super::owners::{Limits, StormBreaker};
use super::state::{ConnId, Core, RpcError, Unnamed, canvases, library, plugins, rpc_error};
use super::window::{Outbound, Windows};
use super::{
    GoBack, HELD_ELSEWHERE, Job, MapContext, Mapper, NotStarted, OpenChat, Reopen, Rewind,
};
use crate::library::{Library, LibraryOffer, LibraryUser};
use crate::mcp_token::McpTokens;
use crate::summary::notices;
use crate::usage::{Event, EventKind, Place, Reason, Usage};
use crate::{
    AccountId, AccountResolver, ForkPoint, OwnerId, ProviderEvent, ProviderKind, ProviderRuntime,
    SessionExtras, SessionId, SessionRecord, SessionStore, StartSession, StoredSession,
    WaitingInput,
};
use labby_runtime::work::{self, Work};

/// One client's socket, as the host sees it: send each text frame the client
/// sends into `inbound`, and write each message from `outbound` to the
/// client. Dropping `inbound` ends the connection; `outbound` closes when the
/// host drops a client that fell too far behind.
#[derive(Debug)]
pub struct Connection {
    /// Text frames from the client.
    pub inbound: mpsc::Sender<String>,
    /// JSON-RPC messages for the client.
    pub outbound: Outbound,
    /// Why the host ended the connection, if it did for a reason of its own. Set
    /// before `outbound` closes.
    pub dropped: Arc<OnceLock<String>>,
}

/// Opens connections for an owner without naming the host's types. The second
/// argument is the person's `actor_key`, which stands for them in the log.
pub type Connector = Arc<dyn Fn(OwnerId, Option<Arc<str>>, Rights) -> Connection + Send + Sync>;

/// What a connection may do beside what its owner may.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rights {
    /// Answer an agent's question for this time.
    Once,
    /// Also for good, as only a person who signed in may: that makes an
    /// [approval rule](crate::approvals).
    ForGood,
}

/// Dispatches server actions and reads state. Cheap to clone.
#[derive(Clone)]
pub struct Dispatcher {
    core: Arc<Mutex<Core>>,
}

impl std::fmt::Debug for Dispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Dispatcher")
    }
}

impl Dispatcher {
    pub(super) fn lock(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Apply a server action to a channel and send it to its subscribers.
    /// Returns its serverSeq, or why it was not applied (an unknown channel,
    /// an action for another kind of channel, or one that changes nothing).
    pub fn dispatch(&self, channel: &str, action: StateAction) -> Result<u64, String> {
        self.lock().dispatch_server(channel, action)
    }

    /// The AHP URI of a host session.
    #[must_use]
    pub fn session_uri(&self, session: &SessionId) -> String {
        dispatchable::session_uri(session.as_str())
    }

    /// A copy of a session's state.
    #[must_use]
    pub fn session_state(&self, uri: &str) -> Option<SessionState> {
        self.lock().session_state(uri)
    }

    /// What the sessions of `owner`, or of everyone, do now.
    #[must_use]
    pub fn live(&self, owner: Option<&OwnerId>) -> super::Live {
        self.lock().live(owner)
    }

    /// The sessions of `owner`, or of everyone, that run a further chat of
    /// another one, which is the one people see.
    #[must_use]
    pub fn further_chats(&self, owner: Option<&OwnerId>) -> HashSet<String> {
        self.lock().further_chats(owner)
    }

    /// A copy of the state clients see of the session that has this one's chat.
    pub(crate) fn shown_session(&self, session: &SessionId) -> Option<SessionState> {
        let core = self.lock();
        core.session_state(&core.shown_in(&self.session_uri(session)))
    }

    /// Whether the host still has a session.
    pub(crate) fn has_session(&self, uri: &str) -> bool {
        self.lock().sessions.contains_key(uri)
    }

    /// Let `record` note what an agent said it used in a turn of `chat`, if
    /// use is recorded. Not to be called under the mapper's lock.
    pub(crate) fn record_usage(
        &self,
        chat: &str,
        turn: Option<&str>,
        record: impl FnOnce(&Usage, &Place<'_>),
    ) {
        self.lock().record_usage(chat, turn, record);
    }

    /// Whether a client had the host approve the calls to `server`. Only
    /// Labby's own MCP server can be, by the name that only it has: not one that
    /// the client brought as `labby`, and not one of the agent's configuration.
    pub(crate) fn approves_mcp_server(&self, uri: &str, server: &str) -> bool {
        let core = self.lock();
        let Some(entry) = core.sessions.get(uri) else {
            return false;
        };
        entry.own_server.as_deref() == Some(server) && approves_own(&entry.extras)
    }

    /// What people allowed agents for good.
    pub(crate) fn approvals(&self) -> Option<crate::approvals::Approvals> {
        self.lock().approvals.clone()
    }

    /// Whose session a question came from, and how it runs. `None` for one
    /// whose agent has no folder.
    pub(crate) fn asker(&self, session: &SessionId) -> Option<crate::map::Asker> {
        let uri = self.session_uri(session);
        let core = self.lock();
        let entry = core.sessions.get(&uri)?;
        Some(crate::map::Asker {
            owner: entry.owner.clone(),
            provider: entry.provider,
            read_only: entry.extras.read_only,
            folder: entry.agent_folder.clone()?,
        })
    }

    #[cfg(test)]
    pub(crate) fn set_read_only(&self, session: &SessionId) {
        let uri = self.session_uri(session);
        self.lock().sessions.get_mut(&uri).unwrap().extras.read_only = true;
    }

    /// What a session's agent knows Labby's own MCP server as.
    #[cfg(test)]
    pub(crate) fn own_server(&self, uri: &str) -> Option<String> {
        self.lock().sessions.get(uri)?.own_server.clone()
    }

    /// The name only Labby's own MCP server has for the agent about to start,
    /// if it gets one.
    fn own_server_given(&self, session: &SessionId, name: Option<String>) {
        let uri = self.session_uri(session);
        if let Some(entry) = self.lock().sessions.get_mut(&uri) {
            entry.own_server = name;
        }
    }

    /// The folder a session's agent runs in, once one was started.
    pub(crate) fn agent_runs_in(&self, session: &SessionId) -> Option<PathBuf> {
        let uri = self.session_uri(session);
        self.lock().sessions.get(&uri)?.agent_folder.clone()
    }

    /// The folder of the agent about to start.
    fn agent_folder_given(&self, session: &SessionId, folder: &Path) {
        let uri = self.session_uri(session);
        if let Some(entry) = self.lock().sessions.get_mut(&uri) {
            entry.agent_folder = Some(folder.to_owned());
        }
    }

    /// Whether a chat shows a turn, running or ended.
    pub(crate) fn has_turn(&self, chat: &str, turn_id: &str) -> bool {
        self.lock().has_turn(chat, turn_id)
    }

    /// The turn above `turn_id` in a chat: `None` when the chat does not show
    /// `turn_id`, and `Some(None)` when it is the first.
    pub(crate) fn turn_before(&self, chat: &str, turn_id: &str) -> Option<Option<String>> {
        self.lock().turn_before(chat, turn_id)
    }

    /// Apply the actions `edit` makes from a chat's state, with nothing in
    /// between.
    pub(crate) fn edit_chat(&self, chat: &str, edit: impl FnOnce(&ChatState) -> Vec<StateAction>) {
        self.lock().edit_chat(chat, edit);
    }

    /// Where a session's agent can go back to now.
    pub(crate) fn set_cuts(&self, uri: &str, cuts: Cuts) {
        self.lock().set_cuts(uri, cuts);
    }

    /// The agent answered a [`Rewind`], so another may follow.
    pub fn rewind_over(&self, uri: &str) {
        self.lock().rewind_over(uri);
    }

    /// Start a chat's next queued message, if nothing runs in it.
    pub(crate) fn consume_queued(&self, chat: &str) {
        self.lock().consume_queued(chat);
    }

    /// The agent says the session's title.
    pub(crate) fn agent_titled(&self, uri: &str, title: &str, replayed: bool) {
        self.lock().agent_titled(uri, title, replayed);
    }

    /// The chat shows all that its agent has.
    pub(crate) fn shows_all(&self, uri: &str) {
        self.lock().set_partial(uri, false);
    }

    /// Whether the session's agent is going back to where a client cut it.
    pub(crate) fn is_rewinding(&self, uri: &str) -> bool {
        self.lock().is_rewinding(uri)
    }

    /// Whether a client's title for the session has yet to reach its agent.
    #[cfg(test)]
    pub(crate) fn is_renaming(&self, uri: &str) -> bool {
        self.lock().is_renaming(uri)
    }

    #[cfg(test)]
    pub(crate) fn continue_run_for_test(&self, uri: &str, text: &str) {
        self.lock().continue_run_for_test(uri, text);
    }

    /// The session's agent is sent a message.
    pub(crate) fn prompted(&self, uri: &str) {
        self.lock().prompted(uri);
    }

    /// The message of the turn `turn_id` goes to the session's agent.
    pub(crate) fn message_sent(&self, uri: &str, turn_id: &str) {
        self.lock().message_sent(uri, turn_id);
    }

    /// The comments clients left on files in the session that shows what the
    /// entry `uri` runs, with their channel.
    pub(crate) fn annotations(&self, uri: &str) -> (String, Vec<ahp_types::state::Annotation>) {
        let core = self.lock();
        let shown = core.shown_in(uri);
        (
            dispatchable::annotations_uri(&shown),
            core.annotations(&shown),
        )
    }

    /// What was said in the chats that a message in `chat` attaches.
    pub(crate) fn attached_chats(
        &self,
        chat: &str,
        message: &ahp_types::state::Message,
    ) -> Vec<crate::AttachedChat> {
        self.lock().attached_chats(chat, message)
    }

    /// What the person had Labby remember that fits their `message`, which
    /// starts `turn`, for its agent. The same again when it is sent again, and
    /// nothing that the agent has read already.
    pub(crate) async fn remembered(
        &self,
        session: &SessionId,
        chat: &str,
        turn: &str,
        message: &Value,
    ) -> Option<String> {
        let uri = self.session_uri(session);
        {
            let core = self.lock();
            if let Some(facts) = core.sessions.get(&uri)?.told.with(turn) {
                return crate::remembered::block(facts);
            }
        }
        let open = self.has_open(chat, turn);
        let facts = self.recalled(session, message).await?;
        if open && !self.has_open(chat, turn) {
            // Stopped in the meantime: the agent gets none of it.
            return None;
        }
        let facts = self.lock().told(&uri, chat, turn, None, facts);
        crate::remembered::block(&facts)
    }

    /// Whether `turn` of `chat` is the one that runs or waits for its agent.
    pub(crate) fn has_open(&self, chat: &str, turn: &str) -> bool {
        let active = self.chat_state(chat).and_then(|state| state.active_turn);
        active.is_some_and(|active| active.id == turn)
    }

    /// Every fact that fits the person's `message`. The chat can change
    /// while this looks, and nothing that other sessions wait for may.
    pub(crate) async fn recalled(
        &self,
        session: &SessionId,
        message: &Value,
    ) -> Option<Vec<String>> {
        let said = crate::remembered::asked(message)?;
        let uri = self.session_uri(session);
        let (recaller, owner) = {
            let core = self.lock();
            let owner = core.sessions.get(&uri)?.owner.clone();
            (core.recaller.clone()?, owner)
        };
        let recalled = recaller.recall(&owner, said);
        let Ok(facts) = tokio::time::timeout(crate::remembered::WAIT, recalled).await else {
            tracing::warn!(
                subsystem = "agent_host",
                session = session.as_str(),
                "memory took too long, so the message goes without it"
            );
            return None;
        };
        Some(facts)
    }

    /// The `facts` to send with the message `steer` into the open turn of
    /// `chat`, without those that the agent has read already.
    pub(crate) fn remembered_into_turn(
        &self,
        session: &SessionId,
        chat: &str,
        steer: &str,
        facts: Vec<String>,
    ) -> Option<String> {
        let uri = self.session_uri(session);
        let turn = self.chat_state(chat)?.active_turn?.id;
        let facts = self.lock().told(&uri, chat, &turn, Some(steer), facts);
        crate::remembered::block(&facts)
    }

    /// The agent did not take the message `steer`, nor what went along.
    pub(crate) fn steer_not_taken(&self, session: &SessionId, steer: &str) {
        let uri = self.session_uri(session);
        if let Some(entry) = self.lock().sessions.get_mut(&uri) {
            entry.told.not_taken(steer);
        }
    }

    /// The message `steer` opens `turn`, so its facts go when that turn does.
    pub(crate) fn steer_opens(&self, session: &SessionId, steer: &str, turn: &str) {
        let uri = self.session_uri(session);
        if let Some(entry) = self.lock().sessions.get_mut(&uri) {
            entry.told.opens(steer, turn);
        }
    }

    /// The agent has only a summary now of what it read before.
    pub(crate) fn compacted(&self, session: &SessionId) {
        let uri = self.session_uri(session);
        if let Some(entry) = self.lock().sessions.get_mut(&uri) {
            entry.told = crate::remembered::Told::default();
        }
    }

    /// The agent no longer has the prompt with the session's instructions.
    pub(crate) fn instructions_due(&self, uri: &str) {
        self.lock().instructions_due(uri);
    }

    /// The steering message for the turn that just started in `chat`, and whether
    /// the agent has it already.
    pub(crate) fn waiting_steer(
        &self,
        chat: &str,
    ) -> Option<(ahp_types::state::PendingMessage, bool)> {
        self.lock().waiting_steer(chat)
    }

    /// The agent has the steering message `id` that `chat` still shows.
    pub(crate) fn steer_taken(&self, chat: &str, id: &str) {
        self.lock().steer_taken(chat, id);
    }

    /// Labby is stopping: end every running reply, saying so. Call it before
    /// the agents are stopped. The future ends once those are written down.
    pub fn end_sessions(&self) -> impl Future<Output = ()> + use<> {
        let ended = self.lock().end_all();
        async move {
            for written in ended {
                // A failure was reported, and an error means the session is gone.
                drop(written.await);
            }
        }
    }

    /// Whether the agent of `chat` counts cached input as input too.
    pub(crate) fn counts_cached_as_input(&self, chat: &str) -> bool {
        self.lock().counts_cached_as_input(chat)
    }

    /// Give a session's replayed turns what they used. `said` has the agent's
    /// ids of the messages it sent in each.
    pub(crate) fn restore_use(
        &self,
        uri: &str,
        turns: &mut [ahp_types::state::Turn],
        said: &HashMap<String, Vec<String>>,
    ) {
        self.lock().restore_use(uri, turns, said);
    }

    /// The session's turns are on screen, so what they used is not looked up
    /// again.
    pub(crate) fn forget_use(&self, uri: &str) {
        self.lock().set_past_use(uri, Vec::new());
    }

    /// Give a session's replayed turns the words that its agent does not have.
    pub(crate) fn restore_replies(&self, uri: &str, turns: &mut [ahp_types::state::Turn]) {
        self.lock().restore_replies(uri, turns);
    }

    /// A copy of a chat's state.
    #[must_use]
    pub fn chat_state(&self, uri: &str) -> Option<ChatState> {
        self.lock().chat_state(uri)
    }

    /// What `look` finds in a chat's state, without a copy of it.
    pub(crate) fn look_at<T>(
        &self,
        uri: &str,
        look: impl FnOnce(&ChatState) -> Option<T>,
    ) -> Option<T> {
        self.lock().look_at(uri, look)
    }

    /// Replace a session's config: its schema and values. AHP has no action
    /// for a schema, so subscribers see it on their next subscribe; the values
    /// go out as `session/configChanged` from the caller. `pending` names keys
    /// whose value the agent has not confirmed.
    pub fn set_session_config(
        &self,
        uri: &str,
        config: ahp_types::state::SessionConfigState,
        pending: &HashSet<String>,
    ) {
        self.lock().set_session_config(uri, config, pending);
    }

    /// Change a session's `_meta` in one step and send it to its subscribers.
    pub fn update_meta(
        &self,
        uri: &str,
        change: impl FnOnce(&mut serde_json::Map<String, Value>),
    ) -> Result<u64, String> {
        self.lock().update_meta(uri, change)
    }

    /// Send clients an adapter message as it came, and the notice in it.
    pub(crate) fn pass_through(&self, uri: &str, acp: Value) -> Result<u64, String> {
        self.lock().pass_through(uri, acp)
    }

    /// Show a notice that no chat has a place for.
    pub(crate) fn notify(&self, uri: &str, notice: &notices::Notice) {
        self.lock().notify(uri, notice);
    }

    /// Apply `actions` to a chat if no turn runs in it; says whether it did.
    pub fn dispatch_if_idle(&self, chat: &str, actions: Vec<StateAction>) -> bool {
        self.lock().dispatch_if_idle(chat, actions)
    }

    /// Add a subagent's chat to a session when `add` is set, or update it.
    pub(crate) fn set_worker_chat(
        &self,
        session: &str,
        chat: &str,
        worker: super::state::WorkerChat,
        add: bool,
    ) {
        self.lock().set_worker_chat(session, chat, worker, add);
    }

    /// Remember settings the agent confirmed; a restarted agent is set back
    /// to them.
    pub fn keep_settings(&self, uri: &str, settings: &serde_json::Map<String, Value>) {
        self.lock().keep_settings(uri, settings);
    }

    /// What the session's agent calls the values it was asked for.
    pub(crate) fn own_names(&self, uri: &str) -> crate::OwnNames {
        let core = self.lock();
        let entry = core.sessions.get(uri);
        entry.map_or_else(Default::default, |entry| entry.extras.own_names.clone())
    }

    /// Keep them for this host's next start.
    pub(crate) fn keep_own_names(&self, uri: &str, names: crate::OwnNames) {
        self.lock().keep_own_names(uri, names);
    }

    /// Stop keeping the settings `gone` picks.
    pub fn forget_settings(&self, uri: &str, gone: impl Fn(&str) -> bool) {
        self.lock().forget_settings(uri, gone);
    }

    /// The agent answered a client's change of the setting `key`. `settled`
    /// when it took it, or when the person is told otherwise that it did not.
    pub fn change_answered(&self, uri: &str, key: &str, settled: bool) {
        self.lock().change_answered(uri, key, settled);
    }

    /// The settings kept for the session's next start.
    #[cfg(test)]
    pub(crate) fn kept_settings(&self, uri: &str) -> serde_json::Map<String, Value> {
        self.lock()
            .sessions
            .get(uri)
            .map(|entry| entry.extras.settings.clone())
            .unwrap_or_default()
    }
}

/// How many agents may run at once only to read a session's history, so opening
/// many chats leaves the slots to messages.
const MAX_READERS: usize = 2;
/// Longest wait, once such an agent has read a history out, for it to say how
/// full its context is. Claude and Codex do so just after they answer the load.
const CONTEXT_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// Longest wait of a message for the history of a chat it attaches.
const READ_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

pub(super) struct Inner<S, P, A, M> {
    pub(super) dispatcher: Dispatcher,
    limits: Limits,
    pub(super) store: S,
    pub(super) provider: P,
    pub(super) accounts: A,
    pub(super) mapper: M,
    storm: StormBreaker,
    starting: AtomicUsize,
    /// Permits to run an agent only to read a session's history.
    readers: Arc<Semaphore>,
    /// Held while an import adds chats.
    importing: tokio::sync::Mutex<()>,
    topic_root: OnceLock<PathBuf>,
    topic_model: OnceLock<Option<crate::topic_model::Model>>,
    search_slot: Semaphore,
    history_search: OnceLock<history_search::Search>,
    mcp_tokens: OnceLock<Arc<dyn McpTokens>>,
    library: OnceLock<Arc<dyn Library>>,
    pub(super) workspaces: OnceLock<PathBuf>,
    automations: OnceLock<automations::Automations>,
    /// Wakes the look at what agents offer.
    look_soon: Arc<Notify>,
    private: OnceLock<PathBuf>,
    /// For each owner, held by a file request that looks at a file and then
    /// changes it. One owner's slow disk does not hold up the others.
    #[cfg(unix)]
    file_writes: Mutex<HashMap<OwnerId, Arc<Mutex<()>>>>,
    /// For each owner, held by the look for their
    /// [folder to start in](upkeep::default_directory).
    start_looks: Mutex<HashMap<OwnerId, Arc<tokio::sync::Mutex<()>>>>,
    /// The files that a message can name.
    #[cfg(unix)]
    file_lists: Arc<super::resources::mentions::Lists>,
    /// Sessions on their way to or from another Labby.
    pub(super) moves: super::moving::Moves,
}

impl<S, P, A, M> Inner<S, P, A, M> {
    /// The session's adapter stopped: its Labby MCP token stops working.
    pub(super) fn revoke_mcp(&self, session: &SessionId) {
        if let Some(tokens) = self.mcp_tokens.get() {
            tokens.revoke(session);
        }
    }

    fn start_look(&self, owner: &OwnerId) -> Arc<tokio::sync::Mutex<()>> {
        let mut looks = self
            .start_looks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(looks.entry(owner.clone()).or_default())
    }
}

/// The AHP host. Cheap to clone; every clone serves the same state.
pub struct Host<S, P, A, M> {
    inner: Arc<Inner<S, P, A, M>>,
}

impl<S, P, A, M> Clone for Host<S, P, A, M> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

#[cfg(test)]
impl<S, P, A, M> Host<S, P, A, M> {
    pub(super) fn start_look(&self, owner: &OwnerId) -> Arc<tokio::sync::Mutex<()>> {
        self.inner.start_look(owner)
    }
}

/// The two agents this host runs, as AHP advertises them.
#[must_use]
pub fn default_agents() -> Vec<AgentInfo> {
    [
        agent_info(
            ProviderKind::Claude,
            "Claude",
            "Claude Code through claude-agent-acp",
        ),
        agent_info(ProviderKind::Codex, "Codex", "Codex through codex-acp"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// One agent as AHP advertises it, for adding agents beyond the defaults.
#[must_use]
pub fn agent_info(
    provider: ProviderKind,
    display_name: &str,
    description: &str,
) -> Option<AgentInfo> {
    let mut info: AgentInfo = serde_json::from_value(json!({
        "provider": provider.as_str(),
        "displayName": display_name,
        "description": description,
        "models": [],
        "capabilities": {"multipleChats": {"fork": true, "sideChat": true}},
    }))
    .ok()?;
    // Another agent says so once it runs.
    if matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        let can = info.capabilities.get_or_insert_default();
        can.multiple_working_directories = Some(fixed_first_folder());
    }
    Some(info)
}

/// An agent that takes more folders keeps the first one, as ACP has it.
pub(super) fn fixed_first_folder() -> MultipleWorkingDirectoriesCapability {
    MultipleWorkingDirectoriesCapability {
        immutable_primary: Some(true),
        primary_replacement: None,
    }
}

impl<S, P, A, M> Host<S, P, A, M>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    /// A host advertising the default agents. Start the provider event pump
    /// with [`Self::run_provider_events`] and the reaper with
    /// [`Self::run_reaper`].
    pub fn new(limits: Limits, store: S, provider: P, accounts: A, mapper: M) -> Self {
        Self::with_agents(limits, default_agents(), store, provider, accounts, mapper)
    }

    /// A host advertising `agents`; each agent's `provider` must be one the
    /// provider runtime is configured to start.
    pub fn with_agents(
        limits: Limits,
        agents: Vec<AgentInfo>,
        store: S,
        provider: P,
        accounts: A,
        mapper: M,
    ) -> Self {
        let core = Arc::new(Mutex::new(Core::new(limits.clone(), agents)));
        Self {
            inner: Arc::new(Inner {
                dispatcher: Dispatcher { core },
                limits,
                store,
                provider,
                accounts,
                mapper,
                storm: StormBreaker::default(),
                starting: AtomicUsize::new(0),
                readers: Arc::new(Semaphore::new(MAX_READERS)),
                importing: tokio::sync::Mutex::default(),
                topic_root: OnceLock::new(),
                topic_model: OnceLock::new(),
                search_slot: Semaphore::new(1),
                history_search: OnceLock::new(),
                mcp_tokens: OnceLock::new(),
                library: OnceLock::new(),
                workspaces: OnceLock::new(),
                automations: OnceLock::new(),
                look_soon: Arc::default(),
                private: OnceLock::new(),
                #[cfg(unix)]
                file_writes: Mutex::default(),
                #[cfg(unix)]
                file_lists: Arc::default(),
                start_looks: Mutex::default(),
                moves: super::moving::Moves::default(),
            }),
        }
    }

    /// Let clients change settings of the host itself, the root state's `config`.
    /// `apply` gets each change after the last one is done, and may block. One
    /// that fails is taken back. Must be called inside a Tokio runtime.
    pub fn set_settings(
        &self,
        settings: RootConfigState,
        apply: impl Fn(&serde_json::Map<String, Value>) -> Result<(), String> + Send + Sync + 'static,
    ) {
        let mut kept = settings.values.clone();
        let mut changes = self.inner.dispatcher.lock().set_settings(settings);
        let core = Arc::downgrade(&self.inner);
        let apply = Arc::new(apply);
        tokio::spawn(async move {
            while let Some((source, change)) = changes.recv().await {
                let applied = if source == super::state::Source::Client {
                    let (apply, asked) = (Arc::clone(&apply), change.clone());
                    let applied = tokio::task::spawn_blocking(move || apply(&asked)).await;
                    applied.unwrap_or_else(|_| Err("it panicked".to_owned()))
                } else {
                    Ok(())
                };
                let names: Vec<&String> = change.keys().collect();
                match applied {
                    Ok(()) if source != super::state::Source::Client => kept.extend(change),
                    Ok(()) => {
                        tracing::info!(surface = "agent_host", settings = ?names, "a client changed settings of the agent host");
                        kept.extend(change);
                    }
                    Err(error) => {
                        tracing::error!(surface = "agent_host", settings = ?names, %error, "settings of the agent host could not be changed; they stay as they were");
                    }
                }
                let Some(inner) = core.upgrade() else {
                    return;
                };
                let mut core = inner.dispatcher.lock();
                // Changes come in under this lock, and each has its say first.
                if changes.is_empty() {
                    core.show_settings(&kept);
                }
            }
        });
    }

    /// Show clients that settings of the host itself are these now, which took
    /// effect without their asking.
    pub fn settings_changed(&self, change: serde_json::Map<String, Value>) {
        self.inner.dispatcher.lock().settings_changed(change);
    }

    /// Select the installation's verified local embedding cache. Does not download.
    pub fn set_topic_root(&self, root: PathBuf) {
        drop(self.inner.topic_root.set(root));
    }

    /// Enable explicit, ephemeral chat topic search against the configured TEI endpoint.
    pub fn set_history_search(&self, endpoint: &str) {
        if let Some(search) = history_search::Search::new(endpoint) {
            drop(self.inner.history_search.set(search));
        }
    }

    /// Have clients sign in to the agent `provider` with AHP's `authenticate`.
    pub fn set_sign_in(&self, provider: ProviderKind, spec: crate::SignInSpec) {
        self.inner.dispatcher.lock().set_sign_in(provider, spec);
    }

    /// Hand a copy of each artifact that agents make to `keeper`, from now on.
    pub fn set_keeper(&self, keeper: Arc<dyn super::Keeper>) {
        let keeping = super::keeping::Keeping::start(keeper);
        self.inner.dispatcher.lock().keeping = Some(keeping);
    }

    /// Tell agents what `recaller` finds for each message, from now on.
    pub fn set_recaller(&self, recaller: Arc<dyn crate::Recaller>) {
        self.inner.dispatcher.lock().recaller = Some(recaller);
    }

    /// Give every agent session a Labby MCP endpoint from `tokens`. Set once,
    /// before the first connection; a later call is ignored.
    pub fn set_mcp_tokens(&self, tokens: Arc<dyn McpTokens>) {
        if self.inner.mcp_tokens.set(tokens).is_ok() {
            let own = crate::mcp_token::LABBY_MCP_SERVER.to_owned();
            self.inner.dispatcher.lock().own_server = Some(own);
        }
    }

    /// Give every agent the plugins of `library`. Set once, before the first
    /// connection; a later call is ignored.
    pub fn set_library(&self, library: Arc<dyn Library>) {
        drop(self.inner.library.set(library));
    }

    /// Start a session that names no working directory in its own folder
    /// under `root`, made on first use and kept for its restarts. Without it
    /// such a session is refused. Set once; a later call is ignored.
    pub fn set_session_workspaces(&self, root: PathBuf) {
        if let Some(state) = root.parent() {
            super::moving::after_restart(&self.inner.moves, state);
        }
        drop(self.inner.workspaces.set(root));
    }

    /// Keep file requests out of `folder`, which holds Labby's own state,
    /// except for a session's own folder in it. Set once; a later call is
    /// ignored.
    pub fn set_private_folder(&self, folder: PathBuf) {
        #[cfg(unix)]
        {
            super::resources::changesets::git::clear_left_behind(&folder);
            super::terminal::integration::clear_left_behind(&folder);
        }
        drop(self.inner.private.set(folder));
    }

    /// Look at `approvals` before a person is asked, from now on.
    pub fn set_approvals(&self, approvals: crate::approvals::Approvals) {
        self.inner.dispatcher.lock().approvals = Some(approvals);
    }

    /// Record what every turn from now on uses in `usage`.
    pub fn set_usage(&self, usage: Usage) {
        self.inner.dispatcher.lock().usage = Some(usage);
    }

    /// Dispatches server actions on this host.
    #[must_use]
    pub fn dispatcher(&self) -> Dispatcher {
        self.inner.dispatcher.clone()
    }

    /// Open a connection for `owner`. Must be called inside a Tokio runtime.
    pub fn connect(&self, owner: OwnerId) -> Connection {
        self.connect_as(owner, None, Rights::Once)
    }

    fn connect_as(&self, owner: OwnerId, actor: Option<Arc<str>>, rights: Rights) -> Connection {
        let (inbound, inbound_rx) = mpsc::channel(64);
        let dropped = Arc::<OnceLock<String>>::default();
        let (outbound_tx, outbound) = mpsc::channel(self.inner.limits.outbound_queue);
        let windows = Arc::new(Windows::default());
        let conn = self.inner.dispatcher.lock().add_conn(
            owner,
            outbound_tx,
            Arc::clone(&windows),
            Arc::clone(&dropped),
        );
        self.inner.dispatcher.lock().name_actor(conn, actor);
        if rights == Rights::ForGood {
            self.inner.dispatcher.lock().let_keep_rules(conn);
        }
        upkeep::start(&self.inner);
        self.inner.look_soon.notify_one();
        tokio::spawn(run_connection(Arc::clone(&self.inner), conn, inbound_rx));
        Connection {
            inbound,
            outbound: Outbound::new(outbound, windows),
            dropped,
        }
    }

    /// A [`Connector`] for this host, for surfaces that should not name its
    /// type parameters.
    #[must_use]
    pub fn connector(&self) -> Connector {
        let host = self.clone();
        Arc::new(move |owner, actor, rights| host.connect_as(owner, actor, rights))
    }

    /// Read the events the provider runtime writes until the runtime drops
    /// its sender.
    pub fn run_provider_events(&self, mut events: mpsc::Receiver<ProviderEvent>) -> JoinHandle<()> {
        let weak = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let session = match &event {
                    ProviderEvent::Notification { session_id, .. }
                    | ProviderEvent::Request { session_id, .. }
                    | ProviderEvent::Exited { session_id, .. } => session_id.clone(),
                };
                let uri = dispatchable::session_uri(session.as_str());
                if let ProviderEvent::Exited { reason, .. } = &event {
                    let provider = inner.dispatcher.lock().provider_of(&uri);
                    tracing::warn!(
                        surface = "agent_host",
                        action = "agent_exit",
                        %session,
                        provider = provider.map(ProviderKind::as_str),
                        reason,
                        "agent exited"
                    );
                    // First: ending the turn can start the next message, and
                    // with it an agent that has a token of its own.
                    inner.revoke_mcp(&session);
                    inner.dispatcher.lock().exited(&uri, reason);
                }
                if matches!(&event, ProviderEvent::Notification { method, .. }
                    if method == crate::provider::INSTRUCTIONS_IN_PROMPT_METHOD)
                {
                    instructions_delivered(&inner, &uri);
                }
                if let ProviderEvent::Notification { method, params, .. } = &event
                    && [
                        "session/update",
                        crate::provider::AGENT_STATE_METHOD,
                        crate::provider::RATE_LIMITED_METHOD,
                    ]
                    .contains(&method.as_str())
                {
                    let account = inner.dispatcher.lock().account_of(&uri);
                    if let Some((account, began)) = account {
                        inner.accounts.note_update(&account, began, params);
                        if method != "session/update" && crate::accounts::refused_at_limit(params) {
                            // Before the turn ends, so that a message which
                            // waits for that starts in the next account.
                            let mut core = inner.dispatcher.lock();
                            if !core.of_subagent(&uri, params) {
                                core.record_event(
                                    &uri,
                                    Some(&account),
                                    Event {
                                        reason: Some(Reason::Limit),
                                        ..Event::new(EventKind::AtLimit)
                                    },
                                );
                                core.enqueue(&uri, Job::AtLimit(account, began));
                            }
                        }
                    }
                    if method == crate::provider::RATE_LIMITED_METHOD {
                        // The turn's own error tells the client.
                        continue;
                    }
                }
                if let Some((request, asked)) = shows_artifact(&event) {
                    // It looks at files, which must not hold up other agents.
                    tokio::spawn(async move {
                        let workspaces = inner.workspaces.get().map(PathBuf::as_path);
                        let shown = canvases::show(&inner.dispatcher, &uri, workspaces, &asked);
                        let answer = json!({"result": shown.await});
                        let sent = inner.provider.respond(&session, request, Ok(answer)).await;
                        if let Err(error) = sent {
                            tracing::warn!(surface = "agent_host", %session, kind = error.kind(), "an agent did not get the answer to an artifact it shows");
                        }
                    });
                    continue;
                }
                let event = name_refused_login(&inner, &uri, event).await;
                let event = name_limited_account(&inner, &uri, event).await;
                let context = MapContext {
                    provider: &inner.provider,
                    dispatcher: &inner.dispatcher,
                    session: &session,
                };
                inner.mapper.provider_event(context, event).await;
            }
        })
    }

    /// Stop adapters that have been idle past [`Limits::idle_timeout`], every
    /// [`Limits::reap_interval`], until the host is dropped.
    pub fn run_reaper(&self) -> JoinHandle<()> {
        let weak = Arc::downgrade(&self.inner);
        let interval = self.inner.limits.reap_interval;
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let mut core = inner.dispatcher.lock();
                core.close_unwatched_terminals();
                core.take_idle();
            }
        })
    }
}

/// One connection, as its messages are handled.
struct Client {
    conn: ConnId,
    /// Its file requests, which run in order beside its other messages.
    #[cfg(unix)]
    files: mpsc::Sender<super::resources::Call>,
    /// For the changesets it subscribes to.
    #[cfg(unix)]
    desk: super::resources::Files,
}

/// Wait until a client has taken most of its answers, so that those it does not
/// read do not pile up. False when its connection is over.
pub(super) async fn answers_taken(dispatcher: &Dispatcher, conn: ConnId) -> bool {
    loop {
        let takes = dispatcher.lock().takes_answers(conn);
        match takes {
            Some(false) => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
            takes => return takes.is_some(),
        }
    }
}

async fn run_connection<S, P, A, M>(
    inner: Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    mut inbound: mpsc::Receiver<String>,
) where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    #[cfg(unix)]
    let writes = inner
        .dispatcher
        .lock()
        .owner_of(conn)
        .map(|owner| {
            let mut writes = inner
                .file_writes
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Arc::clone(writes.entry(owner).or_default())
        })
        .unwrap_or_default();
    #[cfg(unix)]
    let desk = super::resources::Files {
        dispatcher: inner.dispatcher.clone(),
        workspaces: inner.workspaces.get().cloned(),
        private: inner.private.get().cloned(),
        writes,
        lists: Arc::clone(&inner.file_lists),
    };
    let client = Client {
        conn,
        #[cfg(unix)]
        files: super::resources::serve(desk.clone(), conn),
        #[cfg(unix)]
        desk,
    };
    while let Some(text) = inbound.recv().await {
        if !answers_taken(&inner.dispatcher, conn).await {
            break;
        }
        // An update of Labby waits until the message is dealt with, or has it
        // wait for the connection's end: then the client knows to send it again.
        let work = work::admit(work::Kind::Request).await;
        handle_message(&inner, &client, &text, work).await;
        if !inner.dispatcher.lock().is_open(conn) {
            break;
        }
    }
    let grace = inner.dispatcher.lock().remove_conn(conn);
    super::moving::connection_ended(&inner, conn).await;
    if let Some((key, generation)) = grace {
        let core = Arc::clone(&inner.dispatcher.core);
        let delay = inner.limits.active_client_grace;
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            core.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .grace_expired(&key, generation);
        });
    }
}

pub(super) fn reply(id: &Value, outcome: Result<Value, RpcError>) -> String {
    match outcome {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => {
            let mut body = json!({"code": error.code, "message": error.message});
            if let Some(data) = error.data {
                body["data"] = data;
            }
            json!({"jsonrpc": "2.0", "id": id, "error": body})
        }
    }
    .to_string()
}

pub(super) fn params<T: serde::de::DeserializeOwned>(raw: &Value) -> Result<T, RpcError> {
    serde_json::from_value(raw.clone()).map_err(|error| {
        rpc_error(
            rpc_codes::INVALID_PARAMS,
            format!("invalid params: {error}"),
        )
    })
}

async fn handle_message<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    client: &Client,
    text: &str,
    work: Work,
) where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let conn = client.conn;
    let Ok(message) = serde_json::from_str::<Value>(text) else {
        let error = rpc_error(rpc_codes::PARSE_ERROR, "invalid JSON");
        inner
            .dispatcher
            .lock()
            .send(conn, reply(&Value::Null, Err(error)));
        return;
    };
    if message.get("method").is_none()
        && (message.get("result").is_some() || message.get("error").is_some())
    {
        inner.dispatcher.lock().answered(conn, &message);
        return;
    }
    let method = message["method"].as_str().unwrap_or_default().to_owned();
    let raw = message.get("params").cloned().unwrap_or(Value::Null);
    let id = message.get("id").cloned();
    let Some(id) = id.filter(|_| !matches!(method.as_str(), "dispatchAction" | "unsubscribe"))
    else {
        let later = inner.dispatcher.lock().notified(conn, &method, &raw, text);
        match later {
            Some(later) if dispatchable::chat_id_of(&later.channel).is_some() => {
                until_read(&inner.dispatcher, conn, &later.action).await;
                let mut core = inner.dispatcher.lock();
                core.dispatch_client(conn, &later.channel, later.client_seq, &later.action);
            }
            Some(later) => automations::dispatch(inner, conn, &later).await,
            None => {}
        }
        return;
    };
    if method == "createTcpConnection" {
        let dispatcher = &inner.dispatcher;
        dispatcher.lock().create_tcp(dispatcher, conn, &id, &raw);
        return;
    }
    #[cfg(unix)]
    if super::resources::serves(&method) && inner.dispatcher.lock().is_ready(conn) {
        // That counts it once its turn comes, which a client that does not
        // read its answers can put off for long.
        drop(work);
        // Only fails once the connection's file task is gone, at its end.
        drop(
            client
                .files
                .send(super::resources::Call { id, method, raw })
                .await,
        );
        return;
    }
    if matches!(method.as_str(), "createChat" | "moveChat")
        || (method == "disposeSession" && (wants(&raw, "delete") || wants(&raw, "wait")))
    {
        // The agent may take a while, or have to start for it. The client's
        // other messages do not wait behind that.
        let inner = Arc::clone(inner);
        tokio::spawn(async move {
            let _work = work;
            let outcome = command(&inner, conn, &method, &raw).await;
            inner.dispatcher.lock().send(conn, reply(&id, outcome));
        });
        return;
    }
    if method == "completions"
        && let Some(word) = mentions::asked(&raw)
    {
        // It can look at many files.
        let inner = Arc::clone(inner);
        #[cfg(unix)]
        let desk = client.desk.clone();
        tokio::spawn(async move {
            let _work = work;
            let mut outcome = command(&inner, conn, &method, &raw).await;
            if let Ok(answer) = &mut outcome {
                let channel = raw["channel"].as_str().unwrap_or_default();
                let items = mentions::items(
                    &inner.dispatcher,
                    #[cfg(unix)]
                    &desk,
                    conn,
                    channel,
                    &word,
                );
                answer["items"] = json!(items.await);
            }
            inner.dispatcher.lock().send(conn, reply(&id, outcome));
        });
        return;
    }
    let outcome = command(inner, conn, &method, &raw).await;
    #[cfg(unix)]
    if matches!(method.as_str(), "initialize" | "reconnect" | "subscribe") {
        super::resources::changesets::follow(&client.desk);
    }
    let close =
        matches!(&outcome, Err(error) if error.code == ahp_codes::UNSUPPORTED_PROTOCOL_VERSION);
    let mut core = inner.dispatcher.lock();
    core.answer(conn, reply(&id, outcome));
    core.open_windows(conn);
    if close {
        core.close(conn);
    }
}

/// Wait while the history is read of the chats that a client's message attaches,
/// but not for long: what the client sends next waits behind it.
async fn until_read(dispatcher: &Dispatcher, conn: ConnId, action: &Value) {
    let read = async {
        while dispatcher.lock().is_reading_for(conn, action) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    // The message is then refused, saying so.
    let _late = tokio::time::timeout(READ_WAIT, read).await;
}

/// Answer a request. While the owner's index could not be read, it is read
/// again first for a request that needs it, and a session that is not known is
/// not said to be gone.
async fn command<S, P, A, M>(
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
    let unread = !matches!(method, "initialize" | "reconnect") && {
        let core = inner.dispatcher.lock();
        core.index_is_unread(conn) && (method == "listSessions" || core.names_unknown(raw))
    };
    let read = if unread {
        let owner = inner.dispatcher.lock().owner_of(conn);
        restore(inner, owner).await
    } else {
        Ok(())
    };
    let outcome = answer(inner, conn, method, raw).await;
    let partial = match &outcome {
        Ok(_) => method == "listSessions",
        Err(error) => matches!(
            error.code,
            ahp_codes::NOT_FOUND | ahp_codes::SESSION_NOT_FOUND
        ),
    };
    if partial { read.and(outcome) } else { outcome }
}

async fn answer<S, P, A, M>(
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
    match method {
        "initialize" => {
            let p: InitializeParams = params(raw)?;
            let version = ahp_types::negotiate_protocol_version(&p.protocol_versions)
                .map_err(|error| rpc_error(rpc_codes::INVALID_PARAMS, error))?
                .ok_or_else(|| RpcError {
                    data: Some(json!({
                        "supportedVersions": ahp_types::version::SUPPORTED_PROTOCOL_VERSIONS,
                    })),
                    ..rpc_error(
                        ahp_codes::UNSUPPORTED_PROTOCOL_VERSION,
                        "none of the offered protocol versions is supported",
                    )
                })?
                .to_owned();
            let owner = inner.dispatcher.lock().owner_of(conn);
            // It works without: what is not known is only left out.
            drop(restore(inner, owner.clone()).await);
            let start = match &owner {
                Some(owner) => upkeep::default_directory(inner, owner).await,
                None => None,
            };
            let initial = p.initial_subscriptions.unwrap_or_default();
            let mut core = inner.dispatcher.lock();
            core.hold_for_answer(conn);
            let mut answer = core.initialize(conn, &p.client_id, &version, &initial)?;
            let paths = if cfg!(windows) { "windows" } else { "posix" };
            answer["environment"] = json!({"pathStyle": paths});
            if let Some(start) = start {
                answer["defaultDirectory"] = json!(start);
            }
            Ok(answer)
        }
        "reconnect" => {
            let p: ReconnectParams = params(raw)?;
            let owner = inner.dispatcher.lock().owner_of(conn);
            let read = restore(inner, owner).await;
            // Its answer says which are gone, and these can still be there. The
            // client can go on with `initialize`.
            if !p
                .subscriptions
                .iter()
                .all(|uri| inner.dispatcher.lock().knows(uri))
            {
                read?;
            }
            let mut core = inner.dispatcher.lock();
            core.hold_for_answer(conn);
            core.reconnect(
                conn,
                &p.client_id,
                p.last_seen_server_seq,
                &p.subscriptions,
                p.windows.as_ref(),
            )
        }
        "ping" => Ok(Value::Null),
        _ => {
            if !inner.dispatcher.lock().is_ready(conn) {
                return Err(rpc_error(
                    rpc_codes::INVALID_REQUEST,
                    "initialize or reconnect first",
                ));
            }
            if matches!(method, "_labby/historySearchInfo" | "_labby/historySearch") {
                return history_search::command(inner, conn, method, raw).await;
            }
            if method == "resolveSessionConfig" {
                return resolve_session_config(inner, conn, raw).await;
            }
            if method == "sessionConfigCompletions" {
                return complete_session_config(inner, conn, raw).await;
            }
            if method == "disposeSession" && wants(raw, "delete") {
                let channel = raw["channel"].as_str().unwrap_or_default();
                return delete_session(inner, conn, channel)
                    .await
                    .map(|()| Value::Null);
            }
            if method == "disposeSession" && wants(raw, "wait") {
                let channel = raw["channel"].as_str().unwrap_or_default();
                return dispose_and_wait(inner, conn, channel)
                    .await
                    .map(|()| Value::Null);
            }
            if super::moving::serves(method) {
                return super::moving::command(inner, conn, method, raw).await;
            }
            if let Some(outcome) = automations::command(inner, conn, method, raw).await {
                return outcome;
            }
            if method == "createChat" {
                return create_chat(inner, conn, raw).await.map(|()| Value::Null);
            }
            if method == "moveChat" {
                let p: MoveChatParams = params(raw)?;
                let folders = inner.workspaces.get().map(PathBuf::as_path);
                let (session, kept) = inner.dispatcher.lock().move_chat(conn, &p, folders)?;
                if !kept.await.unwrap_or(false) {
                    return Err(rpc_error(
                        rpc_codes::INTERNAL_ERROR,
                        "the chat has moved, but Labby could not save that yet; it keeps trying, and a restart before then puts the chat back",
                    ));
                }
                return Ok(json!({"session": session}));
            }
            if method == "createTerminal" {
                let workspace =
                    |id: &str| workspace_of(inner.workspaces.get()?, &SessionId::new(id));
                let private = inner.private.get().cloned();
                return super::terminal::create(&inner.dispatcher, conn, raw, workspace, private)
                    .await
                    .map(|()| Value::Null);
            }
            if method == "createSession" {
                resume_is_free(inner, conn, raw).await?;
                let read_only = resume_only_reads(inner, raw).await?;
                return create_session(inner, conn, raw, read_only)
                    .await
                    .map(|()| Value::Null);
            }
            ready_command(inner, conn, method, raw)
        }
    }
}

/// Whether a `disposeSession` asks for `what`: `delete` the session with its
/// agent too, or `wait` until the agent has closed it.
fn wants(raw: &Value, what: &str) -> bool {
    raw["_meta"]["acp"][what] == true
}

/// How many of a chat's newest turns a `subscribe` asks for, if not for all.
fn view_turns(raw: &Value) -> Option<usize> {
    let turns = raw["view"]["turns"].as_i64()?;
    Some(usize::try_from(turns).unwrap_or(0))
}

fn ready_command<S, P, A, M>(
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
    let channel = raw["channel"].as_str().unwrap_or_default();
    match method {
        "subscribe" => {
            let p: SubscribeParams = params(raw)?;
            let mut core = inner.dispatcher.lock();
            core.hold_for_answer(conn);
            core.subscribe_as(conn, &p, view_turns(raw))
        }
        "disposeSession" => inner
            .dispatcher
            .lock()
            .dispose_session(conn, channel)
            .map(|_| Value::Null),
        "disposeChat" => inner
            .dispatcher
            .lock()
            .dispose_chat(conn, channel)
            .map(|()| Value::Null),
        "disposeTerminal" => inner
            .dispatcher
            .lock()
            .dispose_terminal(conn, channel)
            .map(|()| Value::Null),
        "listSessions" => inner.dispatcher.lock().list_sessions(
            conn,
            raw["limit"].as_i64(),
            raw["cursor"].as_str(),
        ),
        "completions" => completions(inner, conn, raw),
        "authenticate" => super::authenticate::authenticate(&inner.dispatcher, conn, raw),
        "fetchTurns" => {
            let p: FetchTurnsParams = params(raw)?;
            inner
                .dispatcher
                .lock()
                .fetch_turns(conn, &p.channel, p.cursor.as_deref())
                .map(|()| json!({}))
        }
        _ => Err(rpc_error(
            rpc_codes::METHOD_NOT_FOUND,
            format!("method not supported: {method}"),
        )),
    }
}

/// The agent's commands for what a client is typing, on a session or one of
/// its chats. [`mentions`] adds files and chats.
fn completions<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    raw: &Value,
) -> Result<Value, RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let p: CompletionsParams = params(raw)?;
    let offset = usize::try_from(p.offset)
        .ok()
        .filter(|offset| *offset <= p.text.encode_utf16().count())
        .ok_or_else(|| rpc_error(rpc_codes::INVALID_PARAMS, "offset is outside the text"))?;
    let session = inner
        .dispatcher
        .lock()
        .visible_session(conn, &p.channel)
        .ok_or_else(|| {
            rpc_error(
                ahp_codes::NOT_FOUND,
                format!("channel not found: {}", p.channel),
            )
        })?;
    let items = match p.kind {
        CompletionItemKind::UserMessage => inner.mapper.completions(&session, &p.text, offset),
        CompletionItemKind::Unknown(_) => Vec::new(),
    };
    Ok(json!({"items": items}))
}

/// The configured agent a client names, or the first one when it names none.
/// Only a configured agent's name becomes a kind.
fn pick_agent<'a>(
    agents: &'a [AgentInfo],
    name: Option<&str>,
) -> Result<(&'a AgentInfo, ProviderKind), RpcError> {
    let agent = match name {
        Some(name) => agents.iter().find(|agent| agent.provider == name),
        None => agents.first(),
    };
    agent
        .and_then(|agent| Some((agent, ProviderKind::from_name(&agent.provider).ok()?)))
        .ok_or_else(|| {
            rpc_error(
                ahp_codes::PROVIDER_NOT_FOUND,
                format!("unknown provider {:?}", name.unwrap_or_default()),
            )
        })
}

/// Refuse more folders than the agent works in.
fn one_directory(agent: &AgentInfo, directories: &[String]) -> Result<(), RpcError> {
    let multiple = agent
        .capabilities
        .as_ref()
        .is_some_and(|caps| caps.multiple_working_directories.is_some());
    if directories.len() > 1 && !multiple {
        return Err(rpc_error(
            rpc_codes::INVALID_PARAMS,
            format!(
                "provider {:?} accepts at most one working directory",
                agent.provider
            ),
        ));
    }
    Ok(())
}

/// The account a session's starting config names, which is not a setting of
/// its agent. `null` names none, as a missing one does. Anything else that is
/// not an id is refused, so that no session runs under an account that nobody
/// asked for.
fn take_account(
    config: &mut serde_json::Map<String, Value>,
) -> Result<Option<AccountId>, RpcError> {
    match config.remove(crate::accounts::ACCOUNT_CONFIG_KEY) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id)) if !id.is_empty() => Ok(Some(AccountId::new(id))),
        Some(_) => Err(rpc_error(
            rpc_codes::INVALID_PARAMS,
            "config.account must be the id of an account or a pool, as a non-empty string",
        )),
    }
}

async fn create_session<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    raw: &Value,
    read_only: bool,
) -> Result<(), RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let p: CreateSessionParams = params(raw)?;
    let ClientAcp {
        resume,
        fork,
        mut extras,
    } = client_acp(p.meta.as_ref())?;
    extras.read_only = read_only;
    let source = match fork {
        Some((uri, cursor)) => {
            let session = SessionId::new(session_id_of(&uri).unwrap_or(&uri));
            let instructed = inner.provider.instructed_in(&session);
            let core = inner.dispatcher.lock();
            Some(core.fork_source(conn, &uri, cursor, instructed.as_deref())?)
        }
        None => None,
    };
    let agents = inner.dispatcher.lock().agents();
    let named = p
        .provider
        .as_deref()
        .or_else(|| source.as_ref().map(|source| source.provider.as_str()));
    let (agent, provider) = pick_agent(&agents, named)?;
    crate::provider::check_agent_options(provider, &extras.agent_options)
        .map_err(|error| rpc_error(rpc_codes::INVALID_PARAMS, error.to_string()))?;
    let mut directories = p.working_directories.unwrap_or_default();
    one_directory(agent, &directories)?;
    let active_client = match p.active_client {
        None => None,
        Some(client) => {
            let caller = inner.dispatcher.lock().client_id(conn);
            if caller.as_deref() != Some(client.client_id.as_str()) {
                return Err(rpc_error(
                    rpc_codes::INVALID_PARAMS,
                    "activeClient.clientId must be the caller's clientId",
                ));
            }
            let lacks = inner.dispatcher.lock().lacks_client_tools(provider);
            if let Some(why) = dispatchable::client_offer_refusal(None, &client, lacks) {
                return Err(rpc_error(rpc_codes::INVALID_PARAMS, why));
            }
            let copies_reader = source
                .as_ref()
                .is_some_and(|source| source.extras.read_only);
            if (read_only || copies_reader)
                && let Some(why) = dispatchable::reader_refusal(&client)
            {
                return Err(rpc_error(rpc_codes::INVALID_PARAMS, why));
            }
            Some(serde_json::to_value(client).unwrap_or_default())
        }
    };
    let mut config = p.config.clone().unwrap_or_default();
    let mut account = take_account(&mut config)?;
    let fork = if let Some(source) = source {
        // A copy lives with the original: same agent, login and folders.
        if source.provider != provider
            || (account.is_some() && account != source.account)
            || (!directories.is_empty() && directories != source.directories)
        {
            return Err(rpc_error(
                rpc_codes::INVALID_PARAMS,
                "a fork keeps the provider, account and working directories of its session",
            ));
        }
        account = source.account;
        directories = source.directories;
        extras.chat_directories = source.extras.chat_directories;
        if extras.approve_mcp_servers.is_none() {
            extras.approve_mcp_servers = source.extras.approve_mcp_servers;
            // An older Labby also kept names of the client's own servers.
            if let Some(names) = &mut extras.approve_mcp_servers {
                names.retain(|name| name == crate::mcp_token::LABBY_MCP_SERVER);
            }
        }
        if extras.mcp_servers.is_empty() {
            extras.mcp_servers = source.extras.mcp_servers;
            extras.stopped_mcp_servers = source.extras.stopped_mcp_servers;
        } else {
            // The fork's own servers replace all but the host's.
            let stopped = source.extras.stopped_mcp_servers.into_iter();
            extras.stopped_mcp_servers = stopped
                .filter(|name| name == crate::mcp_token::LABBY_MCP_SERVER)
                .collect();
        }
        if extras.system_prompt.is_none() {
            extras.system_prompt = source.extras.system_prompt;
            extras.instructions_delivered = source.extras.instructions_delivered;
        }
        extras.context = source.extras.context;
        extras.own_names = source.extras.own_names;
        extras.read_only = source.extras.read_only;
        if extras.agent_options.is_empty() {
            extras.agent_options = source.extras.agent_options;
        }
        for (key, value) in source.extras.settings {
            config.entry(key).or_insert(value);
        }
        Some(source.point)
    } else {
        None
    };
    check_approved_servers(provider, &extras)?;
    let owner = inner.dispatcher.lock().owner_of(conn);
    let owner = owner.ok_or_else(|| rpc_error(rpc_codes::INTERNAL_ERROR, "connection closed"))?;
    let runs_under = looks::runs_under(inner, &owner, provider, account.as_ref()).await;
    // Last: what is before it can wait a while.
    id_is_free(inner, raw).await?;
    inner
        .storm
        .admit(&inner.limits)
        .map_err(|message| rpc_error(ahp_codes::CONFLICT, message))?;
    let jobs = inner.dispatcher.lock().create_session(
        conn,
        &p.channel,
        provider,
        directories,
        active_client,
        extras,
        runs_under.as_ref(),
        Job::Create {
            account,
            resume,
            fork,
            config,
            chat: None,
        },
    )?;
    if let Some(token) = p.progress_token {
        let mut core = inner.dispatcher.lock();
        core.start_progress(conn, &p.channel, token);
    }
    tokio::spawn(run_session(Arc::downgrade(inner), p.channel, jobs));
    Ok(())
}

/// AHP `createChat`: answers once the chat's own agent runs, since a chat that
/// is listed can be written to.
async fn create_chat<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    raw: &Value,
) -> Result<(), RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let mut p: CreateChatParams = params(raw)?;
    if p.initial_message.is_some() {
        let sent = json!({"type": "chat/turnStarted", "message": raw["initialMessage"]});
        if inner.dispatcher.lock().read_for(conn, &sent) {
            until_read(&inner.dispatcher, conn, &sent).await;
        }
    }
    let source = inner.dispatcher.lock().source_agent(&p);
    let instructed = source.and_then(|agent| inner.provider.instructed_in(&agent));
    let folder = inner.workspaces.get().and_then(|root| {
        let session = SessionId::new(session_id_of(&p.channel)?);
        workspace_of(root, &session)
    });
    let (opened, answer) = oneshot::channel();
    let (uri, jobs) = {
        let mut core = inner.dispatcher.lock();
        let mut chat = core.plan_chat(conn, &p, instructed.as_deref(), folder.as_deref())?;
        if let Some(message) = &mut p.initial_message {
            crate::map::models::asked_for(message);
            let attached = core.attach_to_new(conn, chat.only_reads(), message);
            chat.attach(attached.map_err(|why| rpc_error(rpc_codes::INVALID_PARAMS, why))?);
        }
        if let Some(provider) = chat.copies()
            && inner.provider.cannot_fork(provider)
        {
            return Err(rpc_error(
                rpc_codes::INVALID_PARAMS,
                format!("the {} agent cannot copy a chat", provider.as_str()),
            ));
        }
        inner
            .storm
            .admit(&inner.limits)
            .map_err(|message| rpc_error(ahp_codes::CONFLICT, message))?;
        core.start_chat(p, chat, opened)
    };
    tokio::spawn(run_session(Arc::downgrade(inner), uri, jobs));
    match answer.await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(why)) => Err(rpc_error(
            rpc_codes::INTERNAL_ERROR,
            format!("the chat did not start: {why}"),
        )),
        Err(_) => Err(rpc_error(
            rpc_codes::INTERNAL_ERROR,
            "the host stopped first",
        )),
    }
}

/// AHP `resolveSessionConfig`: what a new session can be configured with
/// before it starts: the account, and the modes, models and options its agent
/// said a new session has ([`looks`]), or those the owner's last session under
/// that account listed. A project folder or another model can offer others, so a
/// starting value for them goes in `createSession`'s `config` as is, and the
/// client's values come back unchanged.
async fn resolve_session_config<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    raw: &Value,
) -> Result<Value, RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let p: ResolveSessionConfigParams = params(raw)?;
    let (.., properties) =
        start_settings(inner, conn, p.provider.as_deref(), p.config.as_ref()).await?;
    let mut values = p.config.unwrap_or_default();
    let key = crate::accounts::ACCOUNT_CONFIG_KEY;
    if let Some(account) = properties.get(key) {
        let allowed = |value: &Value| {
            account
                .r#enum
                .as_ref()
                .is_some_and(|choices| choices.iter().any(|choice| choice == value))
        };
        if !values.get(key).is_some_and(allowed) {
            match &account.default {
                Some(default) => values.insert(key.to_owned(), default.clone()),
                None => values.remove(key),
            };
        }
    } else {
        // No account to pick: one named anyway would only fail at start.
        values.remove(key);
    }
    let result = ResolveSessionConfigResult {
        schema: ahp_types::state::SessionConfigSchema {
            r#type: "object".into(),
            properties,
            required: None,
        },
        values,
    };
    serde_json::to_value(result)
        .map_err(|error| rpc_error(rpc_codes::INTERNAL_ERROR, error.to_string()))
}

/// The properties a new session of an agent can be configured with, the
/// account under [`crate::accounts::ACCOUNT_CONFIG_KEY`] among them.
async fn start_settings<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    provider: Option<&str>,
    config: Option<&serde_json::Map<String, Value>>,
) -> Result<
    (
        OwnerId,
        ProviderKind,
        Option<AccountId>,
        HashMap<String, SessionConfigPropertySchema>,
    ),
    RpcError,
>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let (agents, owner) = {
        let core = inner.dispatcher.lock();
        (core.agents(), core.owner_of(conn))
    };
    let owner = owner.ok_or_else(|| rpc_error(rpc_codes::INTERNAL_ERROR, "connection closed"))?;
    let (_, provider) = pick_agent(&agents, provider)?;
    let account = inner
        .accounts
        .session_config(&owner, provider)
        .await
        .map_err(|error| {
            rpc_error(
                rpc_codes::INTERNAL_ERROR,
                format!("could not read the accounts: {}", error.kind()),
            )
        })?;
    let key = crate::accounts::ACCOUNT_CONFIG_KEY;
    // One that is not offered is passed over, as `resolveSessionConfig` does.
    let offered = |value: &&Value| {
        let choices = account.as_ref().and_then(|account| account.r#enum.as_ref());
        choices.is_some_and(|choices| choices.contains(value))
    };
    let picked = config
        .and_then(|config| config.get(key))
        .filter(offered)
        .and_then(Value::as_str)
        .map(AccountId::new);
    let runs_under = looks::runs_under(inner, &owner, provider, picked.as_ref()).await;
    let mut properties =
        inner
            .dispatcher
            .lock()
            .offered_settings(&owner, provider, runs_under.as_ref());
    // An agent's own option of that name never stands for the account.
    properties.remove(key);
    if let Some(account) = account {
        properties.insert(key.to_owned(), account);
    }
    Ok((owner, provider, runs_under, properties))
}

/// AHP `sessionConfigCompletions`: the values of one property that
/// [`resolve_session_config`] offers.
async fn complete_session_config<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    raw: &Value,
) -> Result<Value, RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let p: SessionConfigCompletionsParams = params(raw)?;
    let (owner, provider, runs_under, mut properties) =
        start_settings(inner, conn, p.provider.as_deref(), p.config.as_ref()).await?;
    let mut property = properties.remove(&p.property);
    if property
        .as_ref()
        .is_some_and(|property| property.enum_dynamic == Some(true))
    {
        let core = inner.dispatcher.lock();
        property = core
            .whole_setting(&owner, provider, runs_under.as_ref(), &p.property)
            .or(property);
    }
    super::settings_search::search(&p, property.as_ref())
}

/// What a client's `_meta.acp` asks of a new session.
#[derive(Default)]
struct ClientAcp {
    /// The agent's session to go on with.
    resume: Option<String>,
    /// The host session to copy, and the agent's cursor to copy up to.
    fork: Option<(String, Option<String>)>,
    extras: SessionExtras,
}

/// What a client asks of the agent's ACP session under `createSession`'s
/// `_meta.acp`: `sessionId` resumes that session instead of starting one, and
/// `mcpServers` and `systemPrompt` go to the agent as ACP defines them, and
/// `agentOptions` as its adapter does. `approveMcpServers` is for the host.
fn client_acp(meta: Option<&serde_json::Map<String, Value>>) -> Result<ClientAcp, RpcError> {
    let invalid = |message: &str| rpc_error(rpc_codes::INVALID_PARAMS, message);
    let Some(acp) = meta.and_then(|meta| meta.get("acp")) else {
        return Ok(ClientAcp::default());
    };
    let acp = acp
        .as_object()
        .ok_or_else(|| invalid("_meta.acp must be an object"))?;
    let resume = match acp.get("sessionId") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
        Some(_) => return Err(invalid("_meta.acp.sessionId must be a non-empty string")),
    };
    let fork = match acp.get("fork") {
        None | Some(Value::Null) => None,
        Some(fork) => {
            let source = fork["session"].as_str().map(str::to_owned);
            let cursor = match &fork["cursorId"] {
                Value::Null => Some(None),
                Value::String(id) => Some(Some(id.clone())),
                _ => None,
            };
            let (Some(source), Some(cursor)) = (source, cursor) else {
                return Err(invalid(
                    "_meta.acp.fork must be {session, cursorId?} with strings",
                ));
            };
            if resume.is_some() {
                return Err(invalid(
                    "_meta.acp.fork and _meta.acp.sessionId exclude each other",
                ));
            }
            Some((source, cursor))
        }
    };
    let mcp_servers = match acp.get("mcpServers") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(servers)) if servers.iter().all(Value::is_object) => servers.clone(),
        Some(_) => {
            return Err(invalid(
                "_meta.acp.mcpServers must be a list of ACP MCP servers",
            ));
        }
    };
    let system_prompt = match acp.get("systemPrompt") {
        None | Some(Value::Null) => None,
        Some(prompt @ Value::Object(_)) => Some(prompt.clone()),
        Some(_) => {
            return Err(invalid(
                "_meta.acp.systemPrompt must be an ACP systemPrompt object",
            ));
        }
    };
    let agent_options = match acp.get("agentOptions") {
        None | Some(Value::Null) => serde_json::Map::new(),
        Some(Value::Object(options)) => options.clone(),
        Some(_) => return Err(invalid("_meta.acp.agentOptions must be an object")),
    };
    let approve_mcp_servers = match acp.get("approveMcpServers") {
        None | Some(Value::Null) => None,
        Some(names) => Some(
            serde_json::from_value::<Vec<String>>(names.clone())
                .map_err(|_| invalid("_meta.acp.approveMcpServers must be a list of names"))?,
        ),
    };
    Ok(ClientAcp {
        resume,
        fork,
        extras: SessionExtras {
            mcp_servers,
            system_prompt,
            agent_options,
            approve_mcp_servers,
            ..SessionExtras::default()
        },
    })
}

/// Whether a client asked that the host approves the calls to Labby's own
/// server.
fn approves_own(extras: &SessionExtras) -> bool {
    let names = extras.approve_mcp_servers.as_deref().unwrap_or_default();
    names
        .iter()
        .any(|name| name == crate::mcp_token::LABBY_MCP_SERVER)
}

/// Refuse to approve calls to any server but Labby's own, or for an agent
/// that asks in another way.
fn check_approved_servers(provider: ProviderKind, extras: &SessionExtras) -> Result<(), RpcError> {
    let names = extras.approve_mcp_servers.as_deref().unwrap_or_default();
    if !names.is_empty() && provider != ProviderKind::Codex {
        return Err(rpc_error(
            rpc_codes::INVALID_PARAMS,
            "_meta.acp.approveMcpServers is for Codex sessions only",
        ));
    }
    let own = crate::mcp_token::LABBY_MCP_SERVER;
    match names.iter().find(|name| *name != own) {
        None => Ok(()),
        Some(name) => Err(rpc_error(
            rpc_codes::INVALID_PARAMS,
            format!(
                "_meta.acp.approveMcpServers names {name:?}, but only the calls to Labby's own server, {own:?}, can be approved without a client; leave {name:?} out, and clients are asked about its calls"
            ),
        )),
    }
}

/// Set the values a client gave `createSession` before the session is ready,
/// so its first prompt already runs under them. One the agent does not take
/// reaches clients under `_meta.acp`, and all of them stay under
/// `_meta.refusedConfig`, each with why. Returns those.
async fn apply_start_config<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    session: &SessionId,
    config: &serde_json::Map<String, Value>,
) -> serde_json::Map<String, Value>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let mut unset_config = serde_json::Map::new();
    if !config.is_empty() {
        let context = MapContext {
            provider: &inner.provider,
            dispatcher: &inner.dispatcher,
            session,
        };
        let refused = inner.mapper.apply_config(context, config).await;
        for unset in &refused {
            crate::map::pass_through(
                &inner.dispatcher,
                session,
                json!({"method": "createSession", "configId": unset.key, "error": unset.why}),
            );
        }
        if !refused.is_empty() {
            let refused: serde_json::Map<String, Value> = refused
                .into_iter()
                .map(|unset| (unset.key, json!(unset.why)))
                .collect();
            unset_config.clone_from(&refused);
            drop(inner.dispatcher.update_meta(uri, |meta| {
                meta.insert("refusedConfig".to_owned(), Value::Object(refused));
            }));
        }
    }
    let mut core = inner.dispatcher.lock();
    let values = core
        .session_state(uri)
        .and_then(|state| state.config)
        .map(|config| config.values)
        .unwrap_or_default();
    publish_values(&mut core, uri, &values);
    unset_config
}

/// How long a resume waits for a session disposed just before it to go.
const DISPOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long what a client types is gathered before it is written down.
const DRAFT_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// Refuse to resume an agent session that a host session already runs. The
/// index holds every owner's sessions, so another owner's is refused as not
/// found, also after it left Labby, and the caller's own is to be opened, not
/// copied. An agent session that never was in the index was started outside the
/// host, and the route's admin scope already gives the caller that machine's
/// agent sessions.
async fn resume_is_free<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    raw: &Value,
) -> Result<(), RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let Some(id) = raw.pointer("/_meta/acp/sessionId").and_then(Value::as_str) else {
        return Ok(());
    };
    let agents = inner.dispatcher.lock().agents();
    let name = raw.get("provider").and_then(Value::as_str);
    let (_, provider) = pick_agent(&agents, name)?;
    // A session disposed just before keeps its row until its adapter stops,
    // so a resume right after a dispose waits for that.
    let deadline = tokio::time::Instant::now() + DISPOSE_WAIT;
    let unread = |error: crate::AgentHostError| {
        rpc_error(
            rpc_codes::INTERNAL_ERROR,
            format!(
                "Labby could not read its list of sessions: {}",
                error.with_advice()
            ),
        )
    };
    let record = loop {
        let store = &inner.store;
        let held = store.find_by_provider_session(provider, id).await;
        let Some(record) = held.map_err(unread)? else {
            let former = store.former_owner(provider, id).await.map_err(unread)?;
            let own = inner.dispatcher.lock().owner_of(conn);
            if former.is_some_and(|former| own.as_ref() != Some(&former)) {
                return Err(resume_refused(id, "", false));
            }
            let Some(coming) = super::moving::comes_with(inner, provider, id).await else {
                return Ok(());
            };
            let uri = dispatchable::session_uri(coming.id.as_str());
            return Err(resume_refused(
                id,
                &uri,
                own.as_ref() == Some(&coming.owner),
            ));
        };
        let uri = dispatchable::session_uri(record.id.as_str());
        if !inner.dispatcher.lock().is_disposing(&uri) || tokio::time::Instant::now() >= deadline {
            break record;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };
    let core = inner.dispatcher.lock();
    if core.is_disposing(&dispatchable::session_uri(record.id.as_str())) {
        return Err(rpc_error(
            ahp_codes::CONFLICT,
            format!("agent session {id} is still closing; try again"),
        ));
    }
    // For a chat beside a session's first, the session that has it.
    let held = core.shown_in(&dispatchable::session_uri(record.id.as_str()));
    let own = core.owner_of(conn).as_ref() == Some(&record.owner);
    Err(resume_refused(id, &held, own))
}

/// Whether the agent session a client goes on with only read before. It still
/// holds what others wrote, so it changes nothing under a new session either.
async fn resume_only_reads<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    raw: &Value,
) -> Result<bool, RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let Some(id) = raw.pointer("/_meta/acp/sessionId").and_then(Value::as_str) else {
        return Ok(false);
    };
    inner.store.only_reads(id).await.map_err(|error| {
        rpc_error(
            rpc_codes::INTERNAL_ERROR,
            format!(
                "Labby could not read whether agent session {id} may only read: {}",
                error.with_advice()
            ),
        )
    })
}

/// Refuse resuming agent session ID, which HELD already has. Another owner
/// is told it does not exist, so ids of theirs are not disclosed.
pub(super) fn resume_refused(id: &str, held: &str, same_owner: bool) -> RpcError {
    if same_owner {
        rpc_error(
            ahp_codes::CONFLICT,
            format!("agent session {id} is already in {held}; open that session instead"),
        )
    } else {
        rpc_error(
            ahp_codes::NOT_FOUND,
            format!("agent session not found: {id}"),
        )
    }
}

/// Refuse a new session whose id the index already holds, whatever its
/// owner: another owner's sessions are only in memory once they connect,
/// and writing the new row would replace theirs.
async fn id_is_free<S, P, A, M>(inner: &Arc<Inner<S, P, A, M>>, raw: &Value) -> Result<(), RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let Some(id) = raw["channel"].as_str().and_then(session_id_of) else {
        return Ok(());
    };
    let id_of = SessionId::new(id);
    match inner.store.get_session(&id_of).await {
        Ok(None) if !super::moving::is_taken(inner, &id_of).await => Ok(()),
        Ok(_) => Err(rpc_error(
            ahp_codes::SESSION_ALREADY_EXISTS,
            format!("session already exists: {}", dispatchable::session_uri(id)),
        )),
        Err(error) => Err(rpc_error(
            rpc_codes::INTERNAL_ERROR,
            format!(
                "Labby could not read its list of sessions: {}",
                error.with_advice()
            ),
        )),
    }
}

/// A prompt carried a session's instructions: keep that, so a restarted host
/// does not send them again.
fn instructions_delivered<S, P, A, M>(inner: &Arc<Inner<S, P, A, M>>, uri: &str)
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let mut core = inner.dispatcher.lock();
    let Some(entry) = core.sessions.get_mut(uri) else {
        return;
    };
    if !std::mem::replace(&mut entry.extras.instructions_delivered, true) {
        // In the queue, where no older copy is written after a newer one.
        core.enqueue(uri, Job::PersistExtras(None));
    }
}

/// Write a session's extras beside the index. A failure costs only a
/// restart's copy, so it is logged and reaches clients, never fatal. A stored
/// copy that could not be read back is left as it is. Returns whether it did.
async fn keep_extras<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    session: &SessionId,
    extras: &SessionExtras,
) -> bool
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let uri = dispatchable::session_uri(session.as_str());
    // Whether the last try failed too, which the log and the clients then know.
    let failed = |failed: bool| {
        let mut core = inner.dispatcher.lock();
        let entry = core.sessions.get_mut(&uri);
        entry.is_some_and(|entry| std::mem::replace(&mut entry.extras_unsaved, failed))
    };
    let unread = {
        let core = inner.dispatcher.lock();
        let entry = core.sessions.get(&uri);
        entry.is_some_and(|entry| entry.extras_unread)
    };
    if unread {
        if failed(true) {
            return false;
        }
        tracing::warn!(
            surface = "agent_host",
            action = "keep_extras",
            %session,
            kind = "extras_unread",
            "did not save a session's settings over a copy that could not be read"
        );
        return false;
    }
    if let Err(error) = inner.store.put_extras(session, extras).await {
        note_saved(inner, &uri, true, false);
        if failed(true) {
            return false;
        }
        tracing::warn!(
            surface = "agent_host",
            action = "keep_extras",
            %session,
            kind = error.kind(),
            %error,
            "could not keep a session's MCP servers, instructions, settings, offered choices, archive state, annotations, cut off replies and waiting messages"
        );
        let why = format!(
            "this session's MCP servers, instructions, settings, archive state, annotations, cut off replies and waiting messages could not be saved. Labby keeps trying; until it can, a restart loses them. {}",
            error.with_advice()
        );
        crate::map::pass_through(
            &inner.dispatcher,
            session,
            json!({"method": "createSession", "error": why}),
        );
        return false;
    }
    failed(false);
    note_saved(inner, &uri, true, true);
    true
}

/// Note whether the store took a session's record or its extras, and have what
/// it refused saved later: the disk can have room again.
fn note_saved<S, P, A, M>(inner: &Arc<Inner<S, P, A, M>>, uri: &str, extras: bool, taken: bool)
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let Some(wait) = inner.dispatcher.lock().saved(uri, extras, taken) else {
        return;
    };
    let (weak, uri) = (Arc::downgrade(inner), uri.to_owned());
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        if let Some(inner) = weak.upgrade() {
            inner.dispatcher.lock().save_again(&uri);
        }
    });
}

/// Add the owner's stored sessions that this process does not hold yet. The
/// error is for a client, and the owner's index counts as unread until this
/// works.
pub(super) async fn restore<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    owner: Option<OwnerId>,
) -> Result<(), RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let Some(owner) = owner else {
        return Ok(());
    };
    // A disposal during the read makes the listing stale: read it again.
    let mut queues = None;
    let mut unreadable = Vec::new();
    for _ in 0..3 {
        let before = inner.dispatcher.lock().disposals;
        let records = match inner.store.list_sessions(&owner).await {
            Ok(records) => records,
            Err(error) => {
                // Once: it is read again at each request that needs it.
                if inner.dispatcher.lock().index_unread.insert(owner) {
                    tracing::warn!(
                        surface = "agent_host",
                        action = "restore",
                        kind = error.kind(),
                        %error,
                        "could not read the session index"
                    );
                }
                return Err(rpc_error(
                    rpc_codes::INTERNAL_ERROR,
                    format!(
                        "Labby could not read its list of sessions, so some may be missing: {}",
                        error.with_advice()
                    ),
                ));
            }
        };
        let records = super::moving::without_gone(inner, records).await;
        let new: Vec<SessionRecord> = {
            let core = inner.dispatcher.lock();
            let uri = |record: &SessionRecord| dispatchable::session_uri(record.id.as_str());
            (records.into_iter())
                .filter(|record| !core.sessions.contains_key(&uri(record)))
                .collect()
        };
        let ids = new.iter().map(|record| record.id.clone()).collect();
        let all = inner.store.get_all_extras(ids).await;
        let mut restored = Vec::with_capacity(new.len());
        unreadable.clear();
        for (record, extras) in new.into_iter().zip(all) {
            let extras = extras.unwrap_or_else(|error| {
                tracing::warn!(
                    surface = "agent_host",
                    action = "restore",
                    session = %record.id,
                    kind = error.kind(),
                    %error,
                    "could not read a session's MCP servers, instructions, settings and annotations"
                );
                unreadable.push(record.id.clone());
                SessionExtras::default()
            });
            restored.push((record, extras));
        }
        let mut core = inner.dispatcher.lock();
        if core.disposals == before {
            core.index_unread.remove(&owner);
            let added = core.hydrate(restored);
            for (uri, _) in &added {
                if let Some(entry) = core.sessions.get_mut(uri) {
                    entry.extras_unread = unreadable.contains(&entry.id);
                }
            }
            queues = Some(added);
            break;
        }
    }
    let Some(queues) = queues else {
        inner.dispatcher.lock().index_unread.insert(owner);
        return Err(rpc_error(
            rpc_codes::INTERNAL_ERROR,
            "sessions were removed each time Labby read its list of them; try again",
        ));
    };
    // Never silently drop what a client added: say so on the session.
    for session in &unreadable {
        if queues
            .iter()
            .any(|(uri, _)| uri == &dispatchable::session_uri(session.as_str()))
        {
            crate::map::pass_through(
                &inner.dispatcher,
                session,
                json!({"method": "restore", "error": "this session's MCP servers, instructions, comments on files and settings, such as its mode, could not be read back, so it starts without them and with the agent's own settings. The saved copy is kept: restart Labby to read it again. Until then, settings changed here are not saved and comments are refused. If this comes back after a restart, start a new session"}),
            );
        }
    }
    for (uri, jobs) in queues {
        tokio::spawn(run_session(Arc::downgrade(inner), uri, jobs));
    }
    Ok(())
}

/// Take a removed session out of the index, however long the index refuses.
async fn forget_session<S, P, A, M>(weak: Weak<Inner<S, P, A, M>>, uri: String, session: SessionId)
where
    S: SessionStore + 'static,
{
    for attempt in 1.. {
        let Some(inner) = weak.upgrade() else {
            return;
        };
        match inner.store.delete_session(&session).await {
            Ok(()) => {
                inner.dispatcher.lock().finish_dispose(&uri);
                tracing::info!(
                    surface = "agent_host",
                    action = "remove",
                    %session,
                    "session removed"
                );
                return;
            }
            Err(error) => tracing::warn!(
                surface = "agent_host",
                action = "remove",
                %session,
                kind = error.kind(),
                %error,
                attempt,
                "could not remove a session from the index; it is tried again"
            ),
        }
        drop(inner);
        tokio::time::sleep(crate::retry_delay(attempt)).await;
    }
}

/// Run one session's jobs in order until the session is removed.
async fn run_session<S, P, A, M>(
    weak: Weak<Inner<S, P, A, M>>,
    uri: String,
    mut jobs: mpsc::UnboundedReceiver<Box<Job>>,
) where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let session = SessionId::new(session_id_of(&uri).unwrap_or(&uri));
    // Only a weak reference while waiting, so the host can be dropped: its
    // core owns this queue's sender, and the queue then closes.
    while let Some(job) = jobs.recv().await {
        let Some(inner) = weak.upgrade() else {
            return;
        };
        // On its own, so that a session with nothing to do holds little: the
        // work of a job is large, and there can be very many sessions.
        Box::pin(run_job(&inner, &uri, &session, *job)).await;
    }
}

async fn run_job<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    session: &SessionId,
    job: Job,
) where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    match job {
        Job::Create {
            account,
            resume,
            fork,
            config,
            chat,
        } => {
            let copied = fork.is_some();
            let fresh = !copied && resume.is_none();
            let whole = fork.as_ref().is_some_and(|fork| fork.cursor_id.is_none());
            if resume.is_some() || fork.is_some() {
                inner.dispatcher.lock().set_partial(uri, true);
            }
            let outcome = attach(inner, uri, account, resume, fork, false, false).await;
            let mut outcome = outcome.map(|(record, _)| record);
            if chat.is_some() && whole && !inner.dispatcher.lock().source_is_unchanged(uri) {
                outcome = outcome.and(Err(
                    "the source chat went on while its agent copied it; try again".into(),
                ));
            }
            if outcome.is_ok() {
                let refused = apply_start_config(inner, uri, session, &config).await;
                if chat.is_some() && !refused.is_empty() {
                    // They can be what holds the source chat's agent back.
                    let refused = Value::Object(refused);
                    outcome = Err(format!(
                        "its agent did not take the source chat's settings: {refused}"
                    )
                    .into());
                } else if !refused.is_empty() && inner.dispatcher.lock().is_for_run(uri) {
                    // Nobody is there to see that a run goes on without them.
                    let refused = Value::Object(refused);
                    outcome =
                            Err(format!("the agent did not take session.config: {refused}; correct it in the automation, then run it again").into());
                }
            }
            if chat.is_some() && copied {
                // The history it copied comes before the first message.
                while !inner.mapper.caught_up(session).await {}
            }
            let failed = outcome.as_ref().err().map(|why| why.message.clone());
            let mut core = inner.dispatcher.lock();
            if let Some(usage) = core.usage.as_ref().filter(|_| fresh && failed.is_none()) {
                usage.fresh(session.as_str());
            }
            core.finish_create(uri, outcome);
            if let Some(OpenChat { opened, message }) = chat {
                let answer = match failed {
                    Some(why) => Err(why),
                    None if core.open_chat(uri, message) => Ok(()),
                    None => Err("its session was removed".to_owned()),
                };
                // The client may have gone.
                drop(opened.send(answer));
            }
        }
        Job::Dispose { attached, closed } => {
            inner.mapper.session_disposed(session);
            inner.provider.forget(session);
            inner.revoke_mcp(session);
            let outcome = match inner.provider.close(session).await {
                // Nothing ran it.
                Ok(()) | Err(crate::AgentHostError::NotFound(_)) => Ok(()),
                Err(error) => {
                    tracing::warn!(
                        surface = "agent_host",
                        %session,
                        kind = error.kind(),
                        %error,
                        "a disposed session may still run in its agent"
                    );
                    Err(error.with_advice())
                }
            };
            // No client may wait for it.
            drop(closed.send(outcome));
            if attached {
                inner.dispatcher.lock().stopped();
            }
            inner.moves.disposed(uri);
            // The session's own folder goes with it. A new session with
            // this id also discards any folder left behind (see
            // `session_workspace`), so a failure here inherits nothing.
            if let Some(folder) = inner
                .workspaces
                .get()
                .and_then(|root| workspace_of(root, session))
            {
                discard_workspace(&folder).await;
            }
            copy_plugins(inner, uri).await;
            // Keep the tombstone until the row is really gone, so restore
            // never brings back a session whose disposal was answered.
            tokio::spawn(forget_session(
                Arc::downgrade(inner),
                uri.to_owned(),
                session.clone(),
            ));
        }
        Job::Persist => {
            let record = inner.dispatcher.lock().refreshed_record(uri);
            if let Some(record) = record {
                let stored = inner.store.put_session(&record).await;
                if let Err(error) = &stored {
                    tracing::warn!(
                        surface = "agent_host",
                        action = "persist",
                        %session,
                        kind = error.kind(),
                        %error,
                        "could not update the session index; it is tried again"
                    );
                }
                note_saved(inner, uri, false, stored.is_ok());
            }
        }
        Job::PersistExtras(kept) => {
            let extras = inner.dispatcher.lock().extras_to_keep(uri);
            let written = match extras {
                Some(extras) => keep_extras(inner, session, &extras).await,
                None => false,
            };
            if let Some(kept) = kept {
                // The client may have gone.
                let _gone = kept.send(written);
            }
        }
        Job::PersistDraft => {
            let (weak, uri) = (Arc::downgrade(inner), uri.to_owned());
            tokio::spawn(async move {
                tokio::time::sleep(DRAFT_WAIT).await;
                if let Some(inner) = weak.upgrade() {
                    inner.dispatcher.lock().write_draft(&uri);
                }
            });
        }
        Job::Hold { held, released } => {
            super::moving::hold(inner, uri, session, held, released).await;
        }
        Job::EndHold => inner.dispatcher.lock().end_hold(uri),
        Job::Detach => {
            if !inner.dispatcher.lock().begin_detach(uri) {
                return;
            }
            stop_adapter(inner, uri, session).await;
            let mut core = inner.dispatcher.lock();
            if core
                .sessions
                .get(uri)
                .is_some_and(|entry| entry.extras_unsaved)
            {
                core.enqueue(uri, Job::PersistExtras(None));
            }
        }
        Job::AtLimit(account, began) => {
            switch_account(inner, uri, session, &account, began).await;
        }
        Job::LoginRefused(account, began) => {
            drop_login(inner, uri, session, &account, began).await;
        }
        Job::ReadHistory(permit) => read_history(inner, uri, session, permit).await,
        Job::Archive => sync_archive(inner, uri).await,
        Job::Asked(run) => automations::asked(inner, &run).await,
        Job::Rename => {
            let waits = {
                let core = inner.dispatcher.lock();
                let entry = core.sessions.get(uri);
                entry.is_some_and(|entry| {
                    !entry.attached && !inner.provider.knows_offers(entry.provider)
                })
            };
            if waits {
                // Whether it takes a title shows once it runs. That is no
                // reason to start it.
                return;
            }
            // Apart from the queue: a message need not wait for a title.
            let due = inner.dispatcher.lock().take_rename(uri, None);
            if let Some(due) = due {
                tokio::spawn(rename(Arc::clone(inner), uri.to_owned(), due));
            }
        }
        Job::Rewind(rewind) => {
            let attached = if rewind.how == GoBack::Rewind {
                let cut = StateAction::ChatTruncated(ChatTruncatedAction {
                    turn_id: rewind.kept.clone(),
                });
                ensure_attached(inner, uri, &rewind.chat, &cut).await
            } else {
                go_on_before(inner, uri, &rewind).await
            };
            let context = MapContext {
                provider: &inner.provider,
                dispatcher: &inner.dispatcher,
                session,
            };
            inner.mapper.rewind(context, rewind, attached).await;
        }
        Job::Reopen(reopen) => reopen_agent(inner, uri, session, reopen).await,
        // The agent hears of it through its own job.
        Job::Action { action, .. } if matches!(*action, StateAction::ChatTruncated(_)) => {}
        // Without an agent session yet, the next message starts one, with
        // these. A session started for them alone may not be there again.
        Job::Action { ref action, .. }
            if let StateAction::SessionConfigChanged(change) = &**action
                && inner.dispatcher.lock().starts_anew(uri) =>
        {
            inner.mapper.settings_kept(session, &change.config);
            inner.dispatcher.lock().keep_settings(uri, &change.config);
        }
        Job::Action { ref action, .. }
            if matches!(
                **action,
                StateAction::SessionActiveClientSet(_)
                    | StateAction::SessionActiveClientRemoved(_)
                    | StateAction::SessionCustomizationToggled(_)
            ) =>
        {
            lend(inner, uri, session).await;
        }
        Job::Lend => lend(inner, uri, session).await,
        Job::Action { channel, action } => {
            if matches!(*action, StateAction::ChatTurnStarted(_)) {
                copy_plugins(inner, uri).await;
            }
            if matches!(*action, StateAction::ChatTurnStarted(_))
                && let Some(method) = outdated(inner, uri, session)
                && inner.dispatcher.lock().begin_lending(uri)
            {
                let reopen = Reopen {
                    method: method.to_owned(),
                    server: None,
                    waited: false,
                };
                reopen_agent(inner, uri, session, reopen).await;
            }
            if ensure_attached(inner, uri, &channel, &action)
                .await
                .is_err()
            {
                return;
            }
            let context = MapContext {
                provider: &inner.provider,
                dispatcher: &inner.dispatcher,
                session,
            };
            inner.mapper.client_action(context, &channel, &action).await;
        }
    }
}

/// What an agent needs to change a session that it need not run.
async fn account_of<S, P, A: AccountResolver, M>(
    inner: &Inner<S, P, A, M>,
    record: &SessionRecord,
) -> crate::Result<crate::AccountLaunch> {
    let (owner, provider) = (&record.owner, record.provider);
    let account = inner
        .accounts
        .resolve(owner, provider, record.account.as_ref());
    let mut account = account.await?;
    let signed_in = inner.dispatcher.lock().signed_in(owner, provider);
    account.env.extend(signed_in);
    Ok(account)
}

/// What clients changed since the session's agent started that it only gets by
/// opening the session again, by the message that changed it.
fn outdated<S, P: ProviderRuntime, A, M>(
    inner: &Inner<S, P, A, M>,
    uri: &str,
    session: &SessionId,
) -> Option<&'static str> {
    let core = inner.dispatcher.lock();
    if core.misses_sign_in(uri) {
        return Some("authenticate");
    }
    let lent = core.misses_plugins(uri)
        || core.misses_library(uri)
        || inner.provider.misses_client_tools(session);
    lent.then_some("session/activeClientSet")
}

/// An agent's call of the host's own tool, which shows an artifact: the request
/// and what it asks. No client's tool has that name.
fn shows_artifact(event: &ProviderEvent) -> Option<(Value, Value)> {
    let ProviderEvent::Request {
        request_id,
        method,
        params,
        ..
    } = event
    else {
        return None;
    };
    let asked = &params["params"];
    if method != crate::provider::MESSAGE_METHOD || asked["name"] != canvases::TOOL {
        return None;
    }
    Some((request_id.clone(), asked.clone()))
}

/// Copy the plugins that clients brought to the session, for its next agent.
async fn copy_plugins<S, P, A, M>(inner: &Inner<S, P, A, M>, uri: &str) {
    let folder = inner
        .workspaces
        .get()
        .map(|root| root.join(plugins::FOLDER));
    let shown = inner.dispatcher.lock().shown_in(uri);
    plugins::copy(&inner.dispatcher, &shown, folder.as_deref()).await;
}

/// Hand the plugins of Labby's own library to an agent about to start.
async fn give_library<S, P, A, M>(
    inner: &Inner<S, P, A, M>,
    uri: &str,
    provider: ProviderKind,
    account: &crate::AccountLaunch,
    cwd: &Path,
    directories: &[PathBuf],
) -> library::Given {
    let Some(library) = inner.library.get().map(Arc::clone) else {
        return library::Given::default();
    };
    if matches!(provider, ProviderKind::Custom(_)) {
        return library::Given::default();
    }
    let codex_home = account.env.get(crate::accounts::CODEX_HOME_ENV);
    let codex_home = codex_home.map(|home| PathBuf::from(home.expose()));
    let mut folders = vec![cwd.to_owned()];
    folders.extend(directories.iter().skip(1).cloned());
    let offered = tokio::task::spawn_blocking(move || {
        library.offer(LibraryUser {
            provider,
            codex_home: codex_home.as_deref(),
            directories: &folders,
        })
    });
    let offered = offered.await.unwrap_or_else(|error| {
        tracing::error!(surface = "agent_host", session = uri, %error, "could not read Labby's own plugins, so the agent starts without them");
        LibraryOffer::default()
    });
    inner.dispatcher.lock().give_library(uri, &offered)
}

/// Tell a session's agent what tools its clients lend it now, and begin to copy
/// their plugins. The copy goes on beside the session's queue, where a client
/// could want to stop a turn, and its next message waits for it.
async fn lend<S, P, A, M>(inner: &Arc<Inner<S, P, A, M>>, uri: &str, session: &SessionId)
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let (copying, copied) = (Arc::clone(inner), uri.to_owned());
    tokio::spawn(async move { copy_plugins(&copying, &copied).await });
    let Some(state) = inner.dispatcher.shown_session(session) else {
        return;
    };
    let mut tools = crate::client_tools::descriptors(&state);
    let count = tools.len();
    // Clients read an artifact with file requests, which need Unix.
    if cfg!(unix) {
        tools.push(canvases::descriptor());
    }
    match inner.provider.set_client_tools(session, tools).await {
        Ok(()) => {
            tracing::debug!(surface = "agent_host", %session, count, "clients lend the session tools");
        }
        Err(error) => tracing::warn!(
            surface = "agent_host",
            %session,
            kind = error.kind(),
            %error,
            "an agent was not told of a change of the tools clients lend"
        ),
    }
}

/// Stop the adapter of a session that no longer counts as attached, and free
/// its slot.
pub(super) async fn stop_adapter<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    session: &SessionId,
) where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let archived = inner
        .dispatcher
        .lock()
        .sessions
        .get(uri)
        .is_some_and(|entry| entry.extras.archived);
    let closed = if archived {
        inner.provider.close_archived(session).await
    } else {
        inner.provider.close(session).await.map(|()| false)
    };
    inner.moves.closed(uri, &closed);
    if let Err(error) = &closed {
        tracing::debug!(
            surface = "agent_host",
            %session,
            kind = error.kind(),
            %error,
            "adapter close on idle"
        );
    }
    inner.mapper.session_detached(&inner.dispatcher, session);
    inner.revoke_mcp(session);
    let mut core = inner.dispatcher.lock();
    core.stopped();
    core.end_own_work(uri);
    if closed.unwrap_or(false) {
        core.agent_archived(uri, true);
    }
    core.settle_archive(uri);
}

/// Show the history of a restored session whose chat a client opened. Only its
/// agent has it, so the agent runs for as long as reading takes: one left
/// running would hold a slot, and keep a terminal from going on with the
/// session, for a chat someone only looks at. What was sent meanwhile starts it
/// again behind this, with the session's settings.
async fn read_history<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    session: &SessionId,
    permit: Option<OwnedSemaphorePermit>,
) where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    // Many chats can be opened at once, as when clients reconnect after a
    // restart. Waiting for a turn does not hold up the session's own queue.
    let permit = permit.or_else(|| Arc::clone(&inner.readers).try_acquire_owned().ok());
    let Some(_permit) = permit else {
        let (readers, dispatcher) = (Arc::clone(&inner.readers), inner.dispatcher.clone());
        let uri = uri.to_owned();
        tokio::spawn(async move {
            if let Ok(permit) = readers.acquire_owned().await {
                dispatcher
                    .lock()
                    .enqueue(&uri, Job::ReadHistory(Some(permit)));
            }
        });
        return;
    };
    let (record, unopened) = {
        let mut core = inner.dispatcher.lock();
        let Some(entry) = core.sessions.get_mut(uri) else {
            return;
        };
        // A message that came first has started the agent, which showed it.
        if !entry.unread {
            entry.reading = false;
            return;
        }
        let config = entry.state.config.clone();
        entry.kept_settings = Some(config.map(|config| config.values).unwrap_or_default());
        let read = (entry.record.clone(), entry.extras.unopened);
        // Why the last read failed says nothing of this one.
        let failed = |meta: &serde_json::Map<String, Value>| {
            meta.get("acp")
                .is_some_and(|acp| acp["method"] == "session/load")
        };
        let meta = entry.state.meta.as_ref();
        if meta.is_some_and(|meta| failed(meta) || notices::unread(meta)) {
            drop(core.update_meta(uri, |meta| {
                if failed(meta) {
                    meta.remove("acp");
                }
                notices::reading(meta);
            }));
        }
        read
    };
    // An agent that opens a chat writes to it. One from outside Labby stays as
    // it is until it has a message here, unless its adapter cannot read it so.
    let told = if unopened {
        replay(inner, uri, session).await
    } else {
        Ok(false)
    };
    let failed = match record {
        None => None,
        Some(record) => {
            let resume = record.provider_session_id;
            let folder = record.working_directories.first().cloned();
            let opened = match told {
                Ok(false) => {
                    Some(attach(inner, uri, record.account, resume, None, true, false).await)
                }
                _ => None,
            };
            let read = match opened {
                None => told.map(|_| ()).map_err(|error| error.with_advice()),
                Some(Ok(_)) => {
                    // All of the replay has to be here before the agent goes.
                    while !inner.mapper.caught_up(session).await {}
                    let context = async {
                        while inner.dispatcher.lock().lacks_context(uri) {
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        }
                    };
                    let _late = tokio::time::timeout(CONTEXT_WAIT, context).await;
                    if inner.dispatcher.lock().let_go(uri) {
                        stop_adapter(inner, uri, session).await;
                    }
                    Ok(())
                }
                Some(Err(NotStarted {
                    message,
                    unknown,
                    held_elsewhere,
                    ..
                })) => {
                    inner.dispatcher.lock().settle_archive(uri);
                    // One in the agent's archive or whose folder is gone can
                    // still be read. One that is open elsewhere goes on there,
                    // so it is read when an agent can open it.
                    let shut = unknown
                        || match folder {
                            Some(folder) => tokio::fs::metadata(folder).await.is_err(),
                            None => false,
                        };
                    let read = shut && !held_elsewhere;
                    if read && replay(inner, uri, session).await.unwrap_or(false) {
                        Ok(())
                    } else {
                        Err(message)
                    }
                }
            };
            match read {
                Ok(()) => {
                    let core = inner.dispatcher.lock();
                    let unread = core.sessions.get(uri).is_some_and(|entry| entry.unread);
                    let next = if unread {
                        "; a new message in this chat opens it, which can bring them back"
                    } else {
                        ""
                    };
                    core.shows_no_history(uri)
                        .then(|| format!("the agent gave no earlier messages{next}"))
                }
                Err(message) => Some(message),
            }
        }
    };
    {
        let mut core = inner.dispatcher.lock();
        let kept = core.sessions.get_mut(uri).and_then(|entry| {
            entry.reading = false;
            entry.kept_settings.take().filter(|kept| !kept.is_empty())
        });
        // What the agent started with is not what the session goes on with.
        let now = core.session_state(uri).and_then(|state| state.config);
        if let Some(kept) = kept
            && now.is_some_and(|now| now.values != kept)
        {
            publish_values(&mut core, uri, &kept);
        }
    }
    if let Some(message) = failed {
        crate::map::pass_through(
            &inner.dispatcher,
            session,
            json!({"method": "session/load", "error": message}),
        );
    }
}

/// Show the history of a session without its agent opening it. `false` when the
/// adapter cannot do that. One that tells of no messages has not been read.
async fn replay<S, P, A, M>(
    inner: &Inner<S, P, A, M>,
    uri: &str,
    session: &SessionId,
) -> crate::Result<bool>
where
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let record = {
        let core = inner.dispatcher.lock();
        core.sessions
            .get(uri)
            .and_then(|entry| entry.record.clone())
    };
    let Some((record, id)) =
        record.and_then(|record| Some((record.clone(), record.provider_session_id?)))
    else {
        return Ok(false);
    };
    let told = async {
        let account = inner
            .accounts
            .resolve(&record.owner, record.provider, record.account.as_ref())
            .await?;
        let stored = StoredSession {
            provider: record.provider,
            account: &account,
            options: &agent_options(inner, uri),
            id: &id,
        };
        inner.provider.replay(stored, session, &record.owner).await
    }
    .await;
    match &told {
        Ok(true) => {
            while !inner.mapper.caught_up(session).await {}
            let empty = inner.dispatcher.lock().shows_no_history(uri);
            if let Some(entry) = inner.dispatcher.lock().sessions.get_mut(uri) {
                entry.unread = empty;
            }
            tracing::info!(
                surface = "agent_host",
                %session,
                provider = record.provider.as_str(),
                empty,
                "read the history of a chat without opening it"
            );
        }
        Ok(false) => {}
        Err(error) => tracing::warn!(
            surface = "agent_host",
            %session,
            provider = record.provider.as_str(),
            kind = error.kind(),
            "could not read the history of a chat without opening it"
        ),
    }
    told
}

/// The options a session's agent runs with: those a client gave, and those that
/// hand it Labby's own library.
pub(super) fn agent_options<S, P, A, M>(
    inner: &Inner<S, P, A, M>,
    uri: &str,
) -> serde_json::Map<String, Value> {
    let core = inner.dispatcher.lock();
    let entry = core.sessions.get(uri);
    entry.map_or_else(Default::default, |entry| {
        let mut options = entry.extras.agent_options.clone();
        options.extend(entry.library_options.clone());
        options
    })
}

/// Tell a session's agent the title a client gave it, one title at a time, so
/// that the last one stays.
async fn rename<S, P, A, M>(
    inner: Arc<Inner<S, P, A, M>>,
    uri: String,
    due: (u64, SessionRecord, String),
) where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let mut due = Some(due);
    while let Some((inc, record, title)) = due {
        if let Some(agent_session) = &record.provider_session_id {
            let options = agent_options(&inner, &uri);
            let result = async {
                let account = account_of(&inner, &record).await?;
                inner
                    .provider
                    .set_title(
                        StoredSession {
                            provider: record.provider,
                            account: &account,
                            options: &options,
                            id: agent_session,
                        },
                        &title,
                    )
                    .await
            }
            .await;
            // A title the agent gave earlier can still be on its way here.
            inner.mapper.caught_up(&record.id).await;
            match result {
                // It takes no titles.
                Ok(None) => {}
                Ok(Some(stored)) => {
                    inner
                        .dispatcher
                        .lock()
                        .show_stored_title(&uri, inc, &title, &stored);
                }
                Err(error) => {
                    tracing::warn!(
                        surface = "agent_host",
                        session = %record.id,
                        kind = error.kind(),
                        %error,
                        "the agent did not take its session's title"
                    );
                    if !inner.dispatcher.lock().is_same(&uri, inc) {
                        return;
                    }
                    crate::map::pass_through(
                        &inner.dispatcher,
                        &record.id,
                        json!({"method": "session/titleChanged", "title": title, "error": error.with_advice()}),
                    );
                }
            }
        }
        due = inner.dispatcher.lock().take_rename(&uri, Some(inc));
    }
}

/// How long a client that disposes a session with `_meta.acp.wait` waits for
/// its agent, which may first have to finish starting.
const CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long the agent of a session that was removed may go on starting, so that
/// it can still close the session. Longer than [`CLOSE_WAIT`]: a client that
/// waits is told that the agent may have the session, not that it closed it.
const LATE_START: std::time::Duration = std::time::Duration::from_secs(35);

/// Remove a session and answer once its agent has closed it, so that something
/// else can go on with the agent's session.
async fn dispose_and_wait<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    uri: &str,
) -> Result<(), RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let closing = inner.dispatcher.lock().dispose_session(conn, uri)?;
    let all = async {
        for answer in closing {
            answer
                .await
                .unwrap_or_else(|_| Err("the host stopped first".to_owned()))?;
        }
        Ok(())
    };
    let why = match tokio::time::timeout(CLOSE_WAIT, all).await {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(why)) => why,
        Err(_) => format!("it took over {} seconds", CLOSE_WAIT.as_secs()),
    };
    Err(rpc_error(
        rpc_codes::INTERNAL_ERROR,
        format!("the session is removed here, but its agent may still have it open: {why}"),
    ))
}

/// Delete a session from its agent's own history, then here. One the agent
/// cannot delete stays as it is; the other chats deleted before it are gone.
async fn delete_session<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    uri: &str,
) -> Result<(), RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let entries = inner.dispatcher.lock().deletable(conn, uri)?;
    // Until it is done, or an agent refuses, no chat comes or goes.
    for (entry, inc, record) in entries {
        if let Err(error) = delete_entry(inner, &entry, record).await {
            inner.dispatcher.lock().set_deleting(uri, false);
            return Err(error);
        }
        inner.dispatcher.lock().dispose_deleted(&entry, inc);
    }
    Ok(())
}

/// Have an agent delete the session of this index row, if there is one.
async fn delete_entry<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    record: Option<SessionRecord>,
) -> Result<(), RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    if let Some((record, agent_session)) =
        record.and_then(|record| Some((record.clone(), record.provider_session_id?)))
    {
        let failed = |error: crate::AgentHostError| {
            tracing::warn!(
                surface = "agent_host",
                session = uri,
                account = record.account.as_ref().map(AccountId::as_str),
                kind = error.kind(),
                %error,
                "a session was not deleted from its agent"
            );
            rpc_error(
                rpc_codes::INTERNAL_ERROR,
                format!(
                    "the agent did not delete the session: {}",
                    error.with_advice()
                ),
            )
        };
        let account = account_of(inner, &record).await;
        let account = match (account, &record.account) {
            (Ok(account), _) => Some(account),
            // Its Codex home went with it, and the chat's file in there.
            (Err(crate::AgentHostError::NotFound(_)), Some(gone))
                if record.provider == ProviderKind::Codex
                    && !crate::accounts::is_machine_login(gone) =>
            {
                None
            }
            (Err(error @ crate::AgentHostError::NotFound(_)), Some(gone)) => {
                let provider = record.provider.as_str();
                let mut refused = failed(error);
                refused.message = if crate::accounts::is_machine_login(gone) {
                    format!(
                        "the chat is not deleted: its account, this machine's own {provider} login, was removed from Labby; add that login again under Settings, Agent accounts, or with `labby auth account add {provider} NAME --machine-login`, in the folder it had, and delete the chat then, or dispose it without _meta.acp.delete to remove it here only"
                    )
                } else {
                    format!(
                        "the chat is not deleted: its {provider} account was removed from Labby, and {provider} keeps the chat; dispose it without _meta.acp.delete to remove it here only"
                    )
                };
                return Err(refused);
            }
            (Err(error), _) => return Err(failed(error)),
        };
        // First what a move left with other accounts, so that a chat of which
        // something stays can be deleted again.
        let current = account.as_ref().map(|account| &account.account_id);
        let copies = match current.or(record.account.as_ref()) {
            Some(current) => inner
                .accounts
                .copies(&record.owner, record.provider, current, &agent_session, &[])
                .await
                .map_err(|error| match error {
                    crate::AgentHostError::Conflict(why) => rpc_error(ahp_codes::CONFLICT, why),
                    error => failed(error),
                })?,
            None => Vec::new(),
        };
        let options = agent_options(inner, uri);
        for copy in copies {
            let deleted = inner
                .provider
                .delete_session(StoredSession {
                    provider: record.provider,
                    account: &copy,
                    options: &options,
                    id: &agent_session,
                })
                .await;
            if let Err(error) = deleted {
                tracing::warn!(
                    surface = "agent_host",
                    session = uri,
                    account = %copy.account_id,
                    kind = error.kind(),
                    %error,
                    "could not delete a session's copy with an earlier account"
                );
                return Err(rpc_error(
                    rpc_codes::INTERNAL_ERROR,
                    format!(
                        "the chat is not deleted: its copy with account {}, where it was before, could not be deleted: {}. Try again, or remove that account",
                        copy.account_id,
                        error.with_advice()
                    ),
                ));
            }
        }
        let Some(account) = account else {
            return Ok(());
        };
        // ACP: the agent ends the session's work itself.
        let deleted = inner
            .provider
            .delete_session(StoredSession {
                provider: record.provider,
                account: &account,
                options: &options,
                id: &agent_session,
            })
            .await
            .map_err(failed)?;
        if !deleted {
            return Err(rpc_error(
                rpc_codes::INVALID_REQUEST,
                format!(
                    "the {} agent cannot delete a session; dispose it without _meta.acp.delete to remove it here only",
                    record.provider.as_str()
                ),
            ));
        }
    }
    Ok(())
}

/// Archive or unarchive a stopped session with its agent, as its clients did
/// here. One whose agent knows already, or that runs again, is left alone.
async fn sync_archive<S, P, A, M>(inner: &Arc<Inner<S, P, A, M>>, uri: &str)
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let (record, archived) = {
        let core = inner.dispatcher.lock();
        match core.sessions.get(uri) {
            Some(entry)
                if !entry.attached && entry.extras.archived != entry.extras.agent_archived =>
            {
                (entry.record.clone(), entry.extras.archived)
            }
            _ => return,
        }
    };
    let Some((record, agent_session)) =
        record.and_then(|record| Some((record.clone(), record.provider_session_id?)))
    else {
        return;
    };
    let result = async {
        let account = account_of(inner, &record).await?;
        inner
            .provider
            .set_archived(
                StoredSession {
                    provider: record.provider,
                    account: &account,
                    options: &agent_options(inner, uri),
                    id: &agent_session,
                },
                archived,
            )
            .await
    }
    .await;
    if result.is_ok() {
        // Also from an agent that keeps no archive: there is no more to tell.
        let mut core = inner.dispatcher.lock();
        core.agent_archived(uri, archived);
        // A client may have changed its mind meanwhile.
        core.settle_archive(uri);
    }
    if let Err(error) = result {
        tracing::warn!(
            surface = "agent_host",
            session = %record.id,
            kind = error.kind(),
            %error,
            archived,
            "the agent did not change its session's archive state"
        );
        crate::map::pass_through(
            &inner.dispatcher,
            &record.id,
            json!({"method": "session/isArchivedChanged", "archived": archived, "error": error.with_advice()}),
        );
    }
}

/// Resume a restored or reaped session before the mapper sees an action for
/// it, or say why that failed. A turn that cannot reach an agent ends with an
/// error.
async fn ensure_attached<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    channel: &str,
    action: &StateAction,
) -> Result<(), String>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let turn = match action {
        StateAction::ChatTurnStarted(start) => Some(&start.turn_id),
        StateAction::ChatTurnResume(resume) => Some(&resume.turn_id),
        _ => None,
    };
    let steer = match action {
        StateAction::ChatPendingMessageSet(pending)
            if pending.kind == ahp_types::state::PendingMessageKind::Steering =>
        {
            Some(pending)
        }
        _ => None,
    };
    let open_turn = || {
        inner
            .dispatcher
            .chat_state(channel)
            .and_then(|chat| chat.active_turn)
    };
    // A turn that was stopped, or ended with its agent, before it got here, or
    // a steering message that was taken back or edited.
    let ended = || {
        turn.is_some_and(|id| open_turn().is_none_or(|open| open.id != *id))
            || steer.is_some_and(|sent| {
                inner.dispatcher.chat_state(channel).is_none_or(|chat| {
                    dispatchable::pending(&chat, &sent.id, Some(&sent.kind))
                        .is_none_or(|now| now.message != sent.message)
                })
            })
    };
    let taken_back = || {
        if let Some(turn_id) = turn {
            // Its agent may have spoken into it already.
            let session = SessionId::new(session_id_of(uri).unwrap_or(uri));
            inner.mapper.turn_failed(&session, turn_id);
        }
        Err(TAKEN_BACK.to_owned())
    };
    if ended() {
        return taken_back();
    }
    let change = match action {
        StateAction::SessionConfigChanged(change) => Some(&change.config),
        _ => None,
    };
    if turn.is_some()
        || matches!(action, StateAction::ChatTruncated(_))
        || (steer.is_some() && open_turn().is_none())
    {
        let_go_if_held(inner, uri, channel).await;
    }
    let record = {
        let core = inner.dispatcher.lock();
        match core.sessions.get(uri) {
            None => return Err("the session is gone".to_owned()),
            Some(entry) if entry.attached => None,
            // Only a turn needs an agent, or going back to an earlier one; local
            // state changes such as a draft or a read mark must not start one.
            // A steering message with no turn running starts one, and so does a
            // config change on a session whose agent was stopped, since only the
            // agent can apply it. A session still being created has no record.
            Some(entry)
                if turn.is_none()
                    && steer.is_none()
                    && !matches!(action, StateAction::ChatTruncated(_))
                    && !(change.is_some() && entry.record.is_some()) =>
            {
                return Ok(());
            }
            Some(entry) => Some(entry.record.clone()),
        }
    };
    if let Some(record) = record {
        // It never started, so nothing says which account it was meant for,
        // and the owner's default would be a guess.
        let Some(record) = record else {
            let message = "the session never started; make a new one".to_owned();
            steer_failed(inner, uri, action, &message);
            return Err(message);
        };
        let (account, resume) = (record.account, record.provider_session_id);
        let asked = match attach(inner, uri, account, resume, None, false, false).await {
            Ok((_, asked)) => asked,
            Err(NotStarted {
                message,
                held_elsewhere,
                ..
            }) => {
                // The start may have taken it out of the agent's archive.
                inner.dispatcher.lock().settle_archive(uri);
                if let Some(turn_id) = turn {
                    let kind = if held_elsewhere {
                        HELD_ELSEWHERE
                    } else {
                        PROVIDER_UNAVAILABLE
                    };
                    fail_turn(inner, uri, channel, turn_id, kind, &message);
                }
                steer_failed(inner, uri, action, &message);
                // A config change was already applied to the state. Say why the
                // agent did not start, then let the mapper send it on: with no
                // agent the change is refused and goes back to the agent's value.
                if change.is_some() {
                    let session = SessionId::new(session_id_of(uri).unwrap_or(uri));
                    crate::map::pass_through(
                        &inner.dispatcher,
                        &session,
                        json!({"method": "session/configChanged", "error": message}),
                    );
                    return Ok(());
                }
                return Err(message);
            }
        };
        restore_settings(inner, uri, asked).await;
        if ended() {
            return taken_back();
        }
    }
    if let Some(change) = change {
        inner.dispatcher.lock().change_sent(uri, change);
    }
    if turn.is_none() && steer.is_none() {
        return Ok(());
    }
    // The agent runs with settings the person did not choose, perhaps one that
    // lets it do more: show that before it does anything.
    let starts = turn.is_some() || open_turn().is_none();
    let confirmed = inner
        .mapper
        .confirmed(&SessionId::new(session_id_of(uri).unwrap_or(uri)));
    let held = inner.dispatcher.lock().hold_back(uri, starts, &confirmed);
    let Some((why, first)) = held else {
        // A setting can have changed since the message was queued.
        let open = open_turn().filter(|_| turn.is_some());
        let message = open.map(|turn| turn.message);
        let message = message.or_else(|| steer.map(|sent| sent.message.clone()));
        let why = message.filter(|_| starts).and_then(|message| {
            let session = inner.dispatcher.session_state(uri);
            dispatchable::message_refusal(session.as_ref(), &message)
        });
        let Some(why) = why else {
            return Ok(());
        };
        if let Some(turn_id) = turn {
            fail_turn(inner, uri, channel, turn_id, MODEL_CHANGED, &why);
        }
        steer_failed(inner, uri, action, &why);
        return Err(why);
    };
    if let Some(turn_id) = turn {
        fail_turn(inner, uri, channel, turn_id, SETTINGS_LOST, &why);
    }
    steer_failed(inner, uri, action, &why);
    if first {
        inner.dispatcher.lock().enqueue(uri, Job::EndHold);
    }
    Err(why)
}

/// Have the agent let go of a session that another process has opened since.
/// The start that follows refuses it for as long as that lasts, and reads what
/// the other one wrote once it is free.
async fn let_go_if_held<S, P, A, M>(inner: &Arc<Inner<S, P, A, M>>, uri: &str, channel: &str)
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let session = SessionId::new(session_id_of(uri).unwrap_or(uri));
    if inner.provider.is_held_elsewhere(&session).await {
        let reason = crate::AgentHostError::HeldElsewhere.to_string();
        // The start that follows says what is wrong, if anything still is.
        drop(let_go(inner, uri, channel, HELD_ELSEWHERE, &reason).await);
    }
}

/// Wait for the end of a turn whose refusal got here before it. `false` when it
/// goes on after all; the next refusal tries again.
async fn turn_is_over<S, P, A, M>(inner: &Inner<S, P, A, M>, uri: &str, session: &SessionId) -> bool
where
    P: ProviderRuntime,
    M: Mapper<P>,
{
    for _ in 0..100 {
        if !inner.mapper.is_working(session) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    tracing::info!(
        surface = "agent_host",
        session = uri,
        "a session went on working after a refusal, so its account stays as it is now"
    );
    false
}

/// When a prompt failed because the provider refused the account's login, say in
/// its error which account that is and how to sign in to it again.
async fn name_refused_login<S, P, A, M>(
    inner: &Inner<S, P, A, M>,
    uri: &str,
    mut event: ProviderEvent,
) -> ProviderEvent
where
    P: ProviderRuntime,
    A: AccountResolver,
    M: Mapper<P>,
{
    let ProviderEvent::Notification {
        session_id,
        method,
        params,
    } = &mut event
    else {
        return event;
    };
    if method != crate::map::PROMPT_RESULT_METHOD {
        return event;
    }
    // ACP v2 has the reason in an answer that is no error itself.
    let why = match params[crate::map::LOGIN_REFUSED].as_str() {
        Some(why) => Some(why.to_owned()),
        None => params
            .pointer("/result/error")
            .and_then(|error| crate::accounts::login_refused(&error.to_string())),
    };
    let Some(why) = why else {
        return event;
    };
    let turn = params["turnId"].as_str().unwrap_or_default();
    if !inner.mapper.is_on_turn(session_id, turn) {
        return event;
    }
    let running = {
        let core = inner.dispatcher.lock();
        let owner = core.sessions.get(uri).and_then(|entry| {
            let record = entry.record.as_ref()?;
            Some(record.owner.clone())
        });
        owner.zip(core.account_of(uri))
    };
    let Some((owner, (account, began))) = running else {
        return event;
    };
    inner.dispatcher.lock().sign_in_refused(uri);
    let Some(told) = inner.accounts.login_refused(&owner, &account, &why).await else {
        return event;
    };
    tracing::warn!(
        surface = "agent_host",
        session = uri,
        account = %account,
        "a turn ended because its account has to be signed in to again"
    );
    match params.pointer_mut("/result/error/message") {
        Some(message) => *message = json!(told),
        None => params["error"] = json!(told),
    }
    // In line before the turn ends, as for a limit.
    let job = Job::LoginRefused(account, began);
    inner.dispatcher.lock().enqueue(uri, job);
    event
}

/// When a prompt was refused because its account is at a limit, say in its error
/// which account that is: a person can have several, and a session that moved
/// can be under another one than those they look at.
async fn name_limited_account<S, P, A, M>(
    inner: &Inner<S, P, A, M>,
    uri: &str,
    mut event: ProviderEvent,
) -> ProviderEvent
where
    A: AccountResolver,
{
    let ProviderEvent::Notification { method, params, .. } = &mut event else {
        return event;
    };
    // ACP v2 has the reason in an answer that is no error itself.
    let is_refused = |params: &Value| {
        params[crate::map::AT_LIMIT] == json!(true)
            || crate::accounts::refused_at_limit(&params["result"])
    };
    if method != crate::map::PROMPT_RESULT_METHOD || !is_refused(params) {
        return event;
    }
    let running = {
        let core = inner.dispatcher.lock();
        let record = core
            .sessions
            .get(uri)
            .and_then(|entry| entry.record.as_ref());
        record.and_then(|record| Some((record.owner.clone(), record.account.clone()?)))
    };
    let Some((owner, account)) = running else {
        return event;
    };
    let Some(label) = inner.accounts.label_of(&owner, &account).await else {
        return event;
    };
    let place = match params.pointer_mut("/result/error/message") {
        Some(message) => message,
        None => &mut params["error"],
    };
    if let Some(said) = place.as_str() {
        let said = said.trim_end_matches('.');
        *place = json!(format!("{said}. This chat runs on your account `{label}`"));
    }
    event
}

/// Stop the agent of a session whose login the provider refused: it read that
/// login when it started, so signing in again would not reach it. Other chats
/// of the account go on until they are refused too.
async fn drop_login<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    session: &SessionId,
    account: &AccountId,
    began: Instant,
) where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    if !turn_is_over(inner, uri, session).await {
        return;
    }
    let chat = {
        let core = inner.dispatcher.lock();
        // Not one that has started again since, or that could not go on.
        core.sessions
            .get(uri)
            .filter(|entry| entry.reopens && !entry.rewinding)
            .filter(|_| core.account_of(uri).as_ref() == Some(&(account.clone(), began)))
            .map(|entry| entry.state.default_chat.clone().unwrap_or_default())
    };
    let Some(chat) = chat else {
        return;
    };
    inner.provider.retire_login(session);
    let why = "the chat's account has to be signed in to again";
    // It logs a failure itself. The next refusal tries again.
    drop(let_go(inner, uri, &chat, PROVIDER_UNAVAILABLE, why).await);
    inner.dispatcher.lock().settle_archive(uri);
}

/// Move a session whose turn was refused at a limit of `account` to the next
/// account of its pool, if the pool does that, and say so in the chat. Its next
/// message starts the agent there. The refused one is not sent again: part of
/// what it asked for may be done.
async fn switch_account<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    session: &SessionId,
    account: &AccountId,
    began: Instant,
) where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    if !turn_is_over(inner, uri, session).await {
        return;
    }
    // Another turn's refusal can have moved it already.
    let Some(record) = inner.dispatcher.lock().begin_move(uri, account) else {
        return;
    };
    let moved = async {
        let Some(limit) = inner
            .accounts
            .after_limit(&record.owner, account, began)
            .await?
        else {
            return Ok(None);
        };
        let mut title = format!("{} has reached its limit", limit.account);
        let Some((to, name)) = limit.next else {
            let then = match limit.first_free {
                Some((name, at)) => format!(
                    "The first one to try again is {name}, from {}.",
                    at.strftime("%b %-d, %H:%M UTC")
                ),
                None => "It is not known when one can. The settings show what is left in each."
                    .to_owned(),
            };
            let more = format!(
                "No other account in the pool {} can take this chat now. {then}",
                limit.pool
            );
            return Ok(Some((title, more)));
        };
        if inner.mapper.is_working(session) {
            // It began something by itself meanwhile, which would be lost.
            return Ok(None);
        }
        if to == *account {
            title = format!("{name} was signed in to again");
        }
        let more = match move_session(inner, uri, &record, to.clone()).await {
            Ok(()) => format!(
                "This chat goes on under {name}, from the pool {}. The message that was refused is not sent again.",
                limit.pool
            ),
            Err(error) => {
                let event = Event {
                    reason: Some(Reason::of("", &error.with_advice())),
                    to_account: Some(&to),
                    ..Event::new(EventKind::AccountMoveFailed)
                };
                let core = inner.dispatcher.lock();
                core.record_event(uri, Some(account), event);
                drop(core);
                tracing::warn!(
                    surface = "agent_host",
                    session = uri,
                    from = %account,
                    %to,
                    kind = error.kind(),
                    %error,
                    "could not move a session to another account"
                );
                format!(
                    "This chat could not move to {name}, so it stays here: {}",
                    error.with_advice()
                )
            }
        };
        Ok::<_, crate::AgentHostError>(Some((title, more)))
    };
    let moved = moved.await;
    inner.dispatcher.lock().end_move(uri);
    let (title, description) = match moved {
        Ok(None) => return,
        Ok(Some(said)) => said,
        Err(error) => {
            tracing::warn!(
                surface = "agent_host",
                session = uri,
                %account,
                kind = error.kind(),
                %error,
                "could not look for another account"
            );
            let title = "Could not look for another account in the pool".to_owned();
            (title, error.with_advice())
        }
    };
    let notice = ProviderEvent::Notification {
        session_id: session.clone(),
        method: "session/update".to_owned(),
        params: json!({"update": {
            "sessionUpdate": "notice", "severity": "warning",
            "title": title, "description": description,
        }}),
    };
    let context = MapContext {
        provider: &inner.provider,
        dispatcher: &inner.dispatcher,
        session,
    };
    inner.mapper.provider_event(context, notice).await;
}

/// Move a session to the account `to`. Its next message starts the agent there.
/// Where this fails, the session is still under its old account.
async fn move_session<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    record: &SessionRecord,
    to: AccountId,
) -> crate::Result<()>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let from = inner
        .accounts
        .resolve(&record.owner, record.provider, record.account.as_ref())
        .await?;
    let chat = {
        let core = inner.dispatcher.lock();
        let entry = core.sessions.get(uri);
        let chat = entry.and_then(|entry| entry.state.default_chat.clone());
        chat.unwrap_or_default()
    };
    let agent_session = record
        .provider_session_id
        .as_deref()
        .filter(|_| record.account.as_ref() != Some(&to));
    if let Some(id) = agent_session {
        // Whether it can move shows before its agent stops.
        inner.accounts.copy_session(&from, &to, id).await?;
    }
    // Its own chat can have a message that waits for this.
    let why = "the chat moved to another account";
    let stopped = let_go(inner, uri, &chat, PROVIDER_UNAVAILABLE, why).await;
    inner.dispatcher.lock().settle_archive(uri);
    stopped?;
    if let Some(id) = agent_session {
        inner.accounts.copy_session(&from, &to, id).await?;
    }
    let Some(mut moved) = inner.dispatcher.lock().refreshed_record(uri) else {
        return Ok(());
    };
    moved.account = Some(to);
    inner.store.put_session(&moved).await?;
    tracing::info!(
        surface = "agent_host",
        session = uri,
        from = record.account.as_ref().map(AccountId::as_str),
        to = moved.account.as_ref().map(AccountId::as_str),
        "moved a session to another account"
    );
    let mut core = inner.dispatcher.lock();
    let event = Event {
        to_account: moved.account.as_ref(),
        ..Event::new(EventKind::AccountMoved)
    };
    core.record_event(uri, record.account.as_ref(), event);
    if let Some(entry) = core.sessions.get_mut(uri) {
        entry.record = Some(moved);
    }
    core.show_account(uri);
    if record.provider == ProviderKind::Codex {
        // Codex keeps it apart from the session's file.
        core.title_again(uri);
    }
    Ok(())
}

/// Close the session of an agent that runs, but not the turn of `channel`,
/// which waits for the next start.
async fn let_go<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    channel: &str,
    kind: &str,
    reason: &str,
) -> crate::Result<()>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    if !inner.dispatcher.lock().let_go(uri) {
        return Ok(());
    }
    let session = SessionId::new(session_id_of(uri).unwrap_or(uri));
    let closed = close_agent(inner, &session).await;
    let mut core = inner.dispatcher.lock();
    // Such as a subagent still at work, which nothing reports on any more.
    core.end_work(uri, Some(channel), kind, reason);
    core.stopped();
    closed
}

/// Close the adapter of a session that was let go of. An error says why it may
/// still have the session open.
async fn close_agent<S, P, A, M>(
    inner: &Inner<S, P, A, M>,
    session: &SessionId,
) -> crate::Result<()>
where
    P: ProviderRuntime,
{
    let closed = inner.provider.close(session).await;
    let uri = dispatchable::session_uri(session.as_str());
    inner.moves.closed(&uri, &closed);
    let closed = match closed {
        // It exited first.
        Err(crate::AgentHostError::NotFound(_)) => Ok(()),
        closed => closed,
    };
    if let Err(error) = &closed {
        tracing::warn!(
            surface = "agent_host",
            session = %session,
            kind = error.kind(),
            %error,
            "could not close an agent's session"
        );
    }
    inner.revoke_mcp(session);
    closed
}

/// Have a running agent open its session again, with the folders and MCP
/// servers the session has now. One that does not run gets them at its next
/// start, which a client that starts an MCP server asks for.
async fn reopen_agent<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    session: &SessionId,
    mut reopen: Reopen,
) where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let (ran, record) = {
        let mut core = inner.dispatcher.lock();
        if core.cuts_off(uri, reopen.waited) {
            // The agent began something by itself since the client asked.
            reopen.waited = true;
            let (dispatcher, uri) = (inner.dispatcher.clone(), uri.to_owned());
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                dispatcher.lock().enqueue(&uri, Job::Reopen(reopen));
            });
            return;
        }
        let record = core.sessions.get(uri).and_then(|one| one.record.clone());
        (core.let_go(uri), record)
    };
    let Reopen { method, server, .. } = reopen;
    let mut failed = None;
    if ran {
        // An agent that still has the session open can go on as before.
        failed = close_agent(inner, session)
            .await
            .err()
            .map(|error| error.to_string());
        let mut core = inner.dispatcher.lock();
        // A message can have come in meanwhile, for the agent started next.
        let waiting = core.waiting_chat(uri);
        let reason = "the agent was restarted for a change of its folders or MCP servers";
        core.end_work(uri, waiting.as_deref(), "restarted", reason);
        // Its slot goes to the start below, not to another session's.
        core.stopped();
        inner.starting.fetch_add(1, Ordering::SeqCst);
    }
    // The start is for the session's own chat, if it still has that. Its other
    // chats get the server when they run.
    let starts = matches!(server, Some((_, true))) && {
        let core = inner.dispatcher.lock();
        let first = core.sessions.get(uri);
        first.is_some_and(|entry| entry.extras.parent.is_none() && !entry.extras.first_closed)
    };
    let mut down = false;
    if ran || starts {
        let account = record.as_ref().and_then(|record| record.account.clone());
        let resume = record.and_then(|record| record.provider_session_id);
        match attach(inner, uri, account, resume, None, false, ran).await {
            Ok((_, asked)) => restore_settings(inner, uri, asked).await,
            Err(NotStarted { message, .. }) => {
                // The start may have taken it out of the agent's archive.
                inner.dispatcher.lock().settle_archive(uri);
                failed = Some(message);
                down = true;
            }
        }
    }
    if let Some(error) = &failed {
        let acp = json!({"method": method, "error": error});
        crate::map::pass_through(&inner.dispatcher, session, acp);
    }
    if let Some((id, _)) = server {
        // An agent that opened the session again took the list it was given, and
        // with none left, a server that was to stop has.
        let failed = failed.filter(|_| starts && down);
        let mut core = inner.dispatcher.lock();
        if !ran && !starts {
            core.list_next_servers(uri);
        }
        core.show_server(uri, &id, failed.as_deref());
    }
    inner.dispatcher.lock().reopened(uri);
}

/// Go back with an agent that cannot cut its own session: go on in a copy of it
/// that ends at the cut, or in a new one when nothing stays, which starts with
/// the next message. The agent keeps the session as it was. The index names it
/// until the copy runs, so whatever stops this halfway leaves the whole history.
async fn go_on_before<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    rewind: &Rewind,
) -> Result<(), String>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let record = {
        let core = inner.dispatcher.lock();
        let entry = core.sessions.get(uri);
        entry.and_then(|entry| entry.record.clone())
    };
    let Some(mut record) = record else {
        return Err("the session has not started yet".to_owned());
    };
    let Some(provider_session_id) = record.provider_session_id.take() else {
        // Cut as a whole before, and nothing has started since.
        return Ok(());
    };
    let session = SessionId::new(session_id_of(uri).unwrap_or(uri));
    let reason = "the session went back to an earlier point";
    drop(let_go(inner, uri, &rewind.chat, "wentBack", reason).await);
    // What it said until then goes with it, and must not end up in the copy.
    inner.mapper.caught_up(&session).await;
    inner.mapper.session_detached(&inner.dispatcher, &session);
    // Kept before the index names another session, so that a Labby that stops
    // in between does not leave that one without its instructions.
    let removed = rewind.removed_ids();
    let instructed = inner.provider.instructed_in(&session);
    let stay =
        rewind.how == GoBack::Fork && instructed.is_some_and(|turn| !removed.contains(&turn));
    let due = {
        let mut core = inner.dispatcher.lock();
        core.end_own_work(uri);
        let entry = core.sessions.get_mut(uri).filter(|_| !stay);
        entry.and_then(|entry| {
            let told = std::mem::take(&mut entry.extras.instructions_delivered);
            told.then(|| entry.extras.clone())
        })
    };
    if let Some(extras) = &due {
        keep_extras(inner, &session, extras).await;
    }
    let started = if rewind.how == GoBack::New {
        let stored = inner.store.put_session(&record).await;
        stored.map_err(|error| error.with_advice())
    } else {
        let fork = ForkPoint {
            provider_session_id,
            cursor_id: Some(rewind.cursor_id.clone()),
        };
        match attach(inner, uri, record.account, None, Some(fork), false, false).await {
            Ok((_, asked)) => {
                restore_settings(inner, uri, asked).await;
                Ok(())
            }
            Err(NotStarted { message, .. }) => Err(message),
        }
    };
    if started.is_err() {
        // What a copy that did not last told goes before its cursors do.
        inner.mapper.caught_up(&session).await;
        if due.is_some() {
            instructions_delivered(inner, uri);
        }
        inner.dispatcher.lock().settle_archive(uri);
        return started;
    }
    let mut core = inner.dispatcher.lock();
    if rewind.how == GoBack::New {
        core.start_anew(uri);
    }
    // The agent session it was resumed from is free again.
    core.resumed.retain(|_, (held, _)| held != uri);
    Ok(())
}

/// A message ended before it got to its agent.
const TAKEN_BACK: &str = "the message was taken back";
/// The agent runs, but not with the settings the person chose.
pub(super) const SETTINGS_LOST: &str = "settingsLost";
/// The error type of a turn whose message names another model than the agent has.
const MODEL_CHANGED: &str = "modelChanged";
/// No agent could be started.
pub(super) const PROVIDER_UNAVAILABLE: &str = "providerUnavailable";

/// Say why a steering message did not go out. It stays pending, so a client can
/// send it again.
fn steer_failed<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    action: &StateAction,
    error: &str,
) {
    if let StateAction::ChatPendingMessageSet(pending) = action {
        crate::map::pass_through(
            &inner.dispatcher,
            &SessionId::new(session_id_of(uri).unwrap_or(uri)),
            json!({"method": "_session/steering", "error": error, "pendingId": pending.id}),
        );
    }
}

/// End a turn that never reached the agent, with an error it can be resumed
/// from.
fn fail_turn<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    channel: &str,
    turn_id: &str,
    kind: &str,
    message: &str,
) where
    P: ProviderRuntime,
    M: Mapper<P>,
{
    let session = SessionId::new(session_id_of(uri).unwrap_or(uri));
    let failed = serde_json::from_value(json!({
        "type": "chat/error",
        "turnId": turn_id,
        "duration": 0,
        "part": {"kind": "error", "error": {"errorType": kind, "message": message}, "resumable": true},
    }));
    if let Ok(failed) = failed {
        drop(inner.dispatcher.dispatch(channel, failed));
    }
    inner.mapper.turn_failed(&session, turn_id);
}

/// Set a restarted agent back to the settings it had confirmed before it
/// stopped, with the changes `asked` for since, and send clients the session's values. What could not be set back
/// is kept for [`ensure_attached`] to show the person.
async fn restore_settings<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    asked: serde_json::Map<String, Value>,
) where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let session = SessionId::new(session_id_of(uri).unwrap_or(uri));
    // All of them, also the ones the agent already has: setting another one can
    // reset those.
    let wanted = {
        let core = inner.dispatcher.lock();
        let Some(entry) = core.sessions.get(uri) else {
            return;
        };
        let mut wanted = entry.extras.settings.clone();
        wanted.extend(asked);
        wanted
    };
    let context = MapContext {
        provider: &inner.provider,
        dispatcher: &inner.dispatcher,
        session: &session,
    };
    let lost = if wanted.is_empty() {
        Vec::new()
    } else {
        inner.mapper.apply_config(context, &wanted).await
    };
    let mut core = inner.dispatcher.lock();
    // A value the agent no longer takes is not asked for on every start. One it
    // did not answer for is, and so is one that another setting reset.
    let given_up = core.settle_settings(uri, &wanted, &lost);
    let values = core
        .session_state(uri)
        .and_then(|state| state.config)
        .map(|config| config.values)
        .unwrap_or_default();
    publish_values(&mut core, uri, &values);
    core.hold_for_lost(uri, &wanted, &lost, given_up.as_deref());
    drop(core);
    for unset in &lost {
        crate::map::pass_through(
            &inner.dispatcher,
            &session,
            json!({"method": "session/configChanged", "configId": unset.key, "error": unset.why}),
        );
    }
}

/// Send clients every session config value, dropping any the agent no longer
/// has.
fn publish_values(core: &mut Core, uri: &str, values: &serde_json::Map<String, Value>) {
    let changed = serde_json::from_value(
        json!({"type": "session/configChanged", "config": values, "replace": true}),
    );
    if let Ok(changed) = changed {
        // Refused when the session has no config, which needs no word.
        drop(core.dispatch_server(uri, changed));
    }
}

/// Stop an adapter that started but does not run its session.
async fn drop_adapter<S, P, A, M>(inner: &Arc<Inner<S, P, A, M>>, id: &SessionId)
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    inner.revoke_mcp(id);
    let closed = inner.provider.close(id).await;
    let uri = dispatchable::session_uri(id.as_str());
    inner.moves.closed(&uri, &closed);
    if let Err(close) = closed
        && !matches!(close, crate::AgentHostError::NotFound(_))
    {
        tracing::warn!(
            surface = "agent_host",
            session = %id,
            kind = close.kind(),
            error = %close,
            "could not stop an unused adapter"
        );
    }
}

/// Start or resume the session's adapter under its account and record it in
/// the index. Returns also the settings changes no agent answered for.
async fn attach<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    account: Option<AccountId>,
    resume: Option<String>,
    fork: Option<ForkPoint>,
    reading: bool,
    has_slot: bool,
) -> Result<(SessionRecord, serde_json::Map<String, Value>), NotStarted>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let began = Instant::now();
    let session = session_id_of(uri).unwrap_or(uri).to_owned();
    let (resumed, forked) = (resume.is_some(), fork.is_some());
    let provider = {
        let mut core = inner.dispatcher.lock();
        let of = core.sessions.get(uri);
        let of = of.map(|entry| (entry.provider, entry.owner.clone()));
        if let Some((provider, owner)) = of.clone().filter(|_| !resumed) {
            core.unnamed.push(Unnamed {
                uri: uri.to_owned(),
                provider,
                owner,
                since: jiff::Timestamp::now(),
                until: None,
            });
        }
        of.map(|(provider, _)| provider.as_str())
    };
    let outcome = attach_quietly(inner, uri, account, resume, fork, reading, has_slot).await;
    // If it started, its row is there now.
    let lost = (forked && outcome.is_err()).then(jiff::Timestamp::now);
    inner.dispatcher.lock().unnamed.retain_mut(|one| {
        if one.uri == uri && one.until.is_none() {
            one.until = lost;
            return lost.is_some();
        }
        true
    });
    let elapsed_ms = began.elapsed().as_millis();
    // One that only reads the history is no start a person asked for.
    if !reading || outcome.is_err() {
        record_start(inner, uri, &outcome, resumed, began);
    }
    match &outcome {
        Ok((record, _)) => tracing::info!(
            surface = "agent_host",
            action = "agent_start",
            %session,
            provider,
            account = record.account.as_ref().map(tracing::field::display),
            resumed,
            forked,
            elapsed_ms,
            "agent started"
        ),
        Err(why) => tracing::warn!(
            surface = "agent_host",
            action = "agent_start",
            %session,
            provider,
            resumed,
            forked,
            elapsed_ms,
            reason = why.logged,
            "agent did not start"
        ),
    }
    outcome
}

/// Note how the start of a session's agent went in the record of activity.
fn record_start<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    outcome: &Result<(SessionRecord, serde_json::Map<String, Value>), NotStarted>,
    resumed: bool,
    began: Instant,
) {
    let ms = |time: std::time::Duration| i64::try_from(time.as_millis()).ok();
    let (account, event) = match outcome {
        Ok((record, _)) => {
            let kind = if resumed {
                EventKind::StartedAgain
            } else {
                EventKind::Started
            };
            let amount = ms(began.elapsed());
            let event = Event::new(kind);
            (record.account.as_ref(), Event { amount, ..event })
        }
        Err(why) => {
            let (kind, amount) = match why.set_aside {
                Some(left) => (EventKind::SetAside, ms(left)),
                None => (EventKind::StartFailed, ms(began.elapsed())),
            };
            let event = Event {
                reason: Some(why.reason),
                amount,
                ..Event::new(kind)
            };
            (why.account.as_ref(), event)
        }
    };
    inner.dispatcher.lock().record_event(uri, account, event);
}

/// [`attach`], without a word in the log.
async fn attach_quietly<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    account: Option<AccountId>,
    resume: Option<String>,
    fork: Option<ForkPoint>,
    reading: bool,
    has_slot: bool,
) -> Result<(SessionRecord, serde_json::Map<String, Value>), NotStarted>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let (
        id,
        owner,
        provider,
        (directories, agents),
        title,
        created_at,
        updated_at,
        exits,
        extras,
        here,
    ) = {
        let core = inner.dispatcher.lock();
        let Some(entry) = core.sessions.get(uri) else {
            if has_slot {
                inner.starting.fetch_sub(1, Ordering::SeqCst);
            }
            return Err("the session was removed".into());
        };
        let exits = entry.exits;
        // Reserve the slot before launching, so two starts cannot both pass.
        let reserved = usize::from(!has_slot);
        let running = core.attached_count() + inner.starting.fetch_add(reserved, Ordering::SeqCst);
        if !has_slot && running >= inner.limits.max_running_sessions {
            inner.starting.fetch_sub(1, Ordering::SeqCst);
            return Err(format!(
                "{running} agents are running, the limit; close a session before starting another"
            )
            .into());
        }
        let paths = |folders: &[String]| -> Option<Vec<PathBuf>> {
            let paths = folders.iter().map(|dir| dispatchable::uri_path(dir));
            paths.collect()
        };
        let all = entry.state.working_directories.as_deref();
        let directories = paths(all.unwrap_or_default()).zip(paths(&core.agent_folders(uri)));
        let Some(directories) = directories else {
            inner.starting.fetch_sub(1, Ordering::SeqCst);
            return Err("working directories must be local file: URIs".into());
        };
        let created_at = entry.record.as_ref().map(|r| r.created_at);
        let updated_at = entry.record.as_ref().map(|r| r.updated_at);
        (
            entry.id.clone(),
            entry.owner.clone(),
            entry.provider,
            directories,
            (!entry.state.title.is_empty()).then(|| entry.state.title.clone()),
            created_at,
            updated_at.filter(|_| reading),
            exits,
            entry.extras.clone(),
            entry.here.subscribe(),
        )
    };
    let mut extras = extras;
    let is_new = resume.is_none() && fork.is_none();
    extras.unprompted |= is_new;
    let was_archived = std::mem::take(&mut extras.agent_archived);
    if was_archived {
        // Starting a session takes it out of the agent's archive, and a copy is
        // not in it. Kept now, so a Labby that stops halfway archives it again.
        inner.dispatcher.lock().agent_archived(uri, false);
        keep_extras(inner, &id, &extras).await;
    }
    let read_only = extras.read_only;
    // Also none for a new session: an earlier one with its id may have left
    // some.
    let kept = (!extras.is_empty() || created_at.is_none()).then(|| extras.clone());
    // Nothing to do with its agent.
    extras.replies.clear();
    extras.waiting = WaitingInput::default();
    extras.chat = None;
    // The folder this start makes. Without an index row nothing else would
    // remove it after a restart, so a failed start does.
    let new_folder = (created_at.is_none() && directories.is_empty())
        .then(|| inner.workspaces.get())
        .flatten()
        .and_then(|root| workspace_of(root, &id));
    if created_at.is_some() && resume.is_none() {
        inner.dispatcher.lock().title_again(uri);
    }
    if resume.is_some() {
        read_past_use(&inner.dispatcher, uri, &owner, &id).await;
    }
    // What the last agent sent after it stopped says nothing of the new one.
    let asked = inner.mapper.session_detached(&inner.dispatcher, &id);
    let asked_for = resume.clone();
    let launching = launch(
        inner,
        &id,
        &owner,
        provider,
        &agents,
        account,
        resume,
        fork,
        extras,
        created_at.is_none(),
        reading,
    );
    let outcome = tokio::select! {
        biased;
        outcome = launching => outcome,
        () = removed_for(here, LATE_START) => {
            inner.revoke_mcp(&id);
            Err("the session was removed while its agent started".into())
        }
    };
    let (account_id, picked, started) = match outcome {
        Ok(started) => started,
        Err(why) => {
            if let Some(folder) = &new_folder {
                discard_workspace(folder).await;
            }
            inner.starting.fetch_sub(1, Ordering::SeqCst);
            if was_archived && why.unknown {
                // It is still in there, so it is not archived again.
                inner.dispatcher.lock().agent_archived(uri, true);
            }
            return Err(why);
        }
    };
    // The agent's session is new to the index, so an import can have found it.
    // Claimed until its row is there, as an import does.
    let key = (provider, started.provider_session_id.clone());
    let (mut claimed, mut taken) = (false, false);
    if asked_for.as_ref() != Some(&started.provider_session_id) {
        match inner.dispatcher.lock().resumed.entry(key.clone()) {
            Entry::Vacant(free) => {
                free.insert((uri.to_owned(), owner.clone()));
                claimed = true;
            }
            Entry::Occupied(held) => taken = held.get().0 != uri,
        }
    }
    if asked_for.is_some_and(|asked| asked != started.provider_session_id) {
        // It started over.
        inner.dispatcher.lock().title_again(uri);
    }
    let now = jiff::Timestamp::now();
    let record = SessionRecord {
        id: id.clone(),
        owner,
        provider,
        account: Some(account_id),
        provider_session_id: Some(started.provider_session_id.clone()),
        working_directories: directories,
        title,
        created_at: created_at.unwrap_or(now),
        updated_at: updated_at.unwrap_or(now),
        read_only,
    };
    let stored = if taken {
        Err(crate::AgentHostError::Conflict(
            "the agent's new session was just imported as a chat of its own; open that one, or try again".into(),
        ))
    } else {
        inner.store.put_session(&record).await
    };
    if claimed {
        inner.dispatcher.lock().resumed.remove(&key);
    }
    if stored.is_ok()
        && let Some(extras) = &kept
    {
        keep_extras(inner, &id, extras).await;
    }
    if let Err(error) = stored {
        // An adapter the host does not track would run until someone noticed.
        drop_adapter(inner, &id).await;
        if let Some(folder) = &new_folder {
            discard_workspace(folder).await;
        }
        inner.starting.fetch_sub(1, Ordering::SeqCst);
        return Err(error.into());
    }
    if !hand_over(inner, uri, &record, started, exits, picked, reading) {
        // The adapter exited before the handoff, or the one before it was only
        // reported gone now and this one still runs.
        drop_adapter(inner, &id).await;
        // A session that never started leaves no row, and so no folder.
        if created_at.is_none() {
            match inner.store.delete_session(&id).await {
                Ok(()) => {
                    if let Some(folder) = &new_folder {
                        discard_workspace(folder).await;
                    }
                }
                Err(error) => tracing::warn!(
                    surface = "agent_host",
                    session = %id,
                    kind = error.kind(),
                    %error,
                    "could not remove a session that did not start from the index"
                ),
            }
        } else {
            // The row can name a copy that the session did not go on in.
            inner.dispatcher.lock().enqueue(uri, Job::Persist);
        }
        inner.starting.fetch_sub(1, Ordering::SeqCst);
        return Err("the agent exited while starting".into());
    }
    if is_new && let Some(entry) = inner.dispatcher.lock().sessions.get_mut(uri) {
        entry.extras.unprompted = true;
    }
    Ok((record, asked))
}

/// Wait until a session has been gone for this long.
async fn removed_for(mut here: watch::Receiver<()>, long: std::time::Duration) {
    while here.changed().await.is_ok() {}
    tokio::time::sleep(long).await;
}

/// Most turns of a chat whose use is shown again.
const MAX_PAST_TURNS: usize = 2_000;
/// Longest that a chat waits for that.
const PAST_USE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// Look up what the session's turns used, for when the agent reads them out.
/// A chat opens without it when that fails.
async fn read_past_use(dispatcher: &Dispatcher, uri: &str, owner: &OwnerId, id: &SessionId) {
    let usage = {
        let core = dispatcher.lock();
        // One whose turns are on screen has no use for it.
        let unread = core.sessions.get(uri).is_some_and(|entry| entry.unread);
        core.usage.clone().filter(|_| unread)
    };
    let Some(usage) = usage else {
        return;
    };
    let read = usage.turns_of(owner, id, MAX_PAST_TURNS);
    let why = match tokio::time::timeout(PAST_USE_TIMEOUT, read).await {
        Ok(Ok(rows)) => return dispatcher.lock().set_past_use(uri, rows),
        Ok(Err(error)) => error.to_string(),
        Err(_) => "it took too long".to_owned(),
    };
    tracing::warn!(
        surface = "agent_host",
        session = id.as_str(),
        reason = %why,
        "what a chat's earlier turns used could not be read, so they show without it; the chat opens as always"
    );
}

/// Make the started adapter the session's, unless one exited since the start
/// began, which `exits` counts. Its login was picked at `picked`. Returns whether
/// it is, and then the slot reserved for it is handed over.
fn hand_over<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    uri: &str,
    record: &SessionRecord,
    started: crate::StartedSession,
    exits: u64,
    picked: Instant,
    reading: bool,
) -> bool
where
    M: Mapper<P>,
{
    let mut core = inner.dispatcher.lock();
    if core
        .sessions
        .get(uri)
        .is_some_and(|entry| entry.exits != exits)
    {
        return false;
    }
    // The attached count takes the reserved slot over under the same lock the
    // cap check takes, so no other start sees it free in between.
    core.set_attached(uri, Some(record.clone()), started.reopens, picked);
    core.show_account(uri);
    core.takes_directories(record.provider, started.takes_directories);
    core.takes_client_tools(record.provider, started.takes_client_tools);
    inner.starting.fetch_sub(1, Ordering::SeqCst);
    if reading {
        // It stops again before it does anything with its settings.
        return true;
    }
    if !started.takes_client_tools && core.has_client_tools(uri) {
        tracing::info!(surface = "agent_host", session = %record.id, "the session's agent cannot call the tools its clients lend");
        let error = dispatchable::NO_CLIENT_TOOLS;
        let acp = json!({"method": "session/activeClientSet", "error": error});
        drop(core.pass_through(uri, acp));
    }
    core.opened(uri);
    if record.provider == ProviderKind::Claude
        && let Some(usage) = &core.usage
    {
        usage.restarted(record.id.as_str());
    }
    let mut given = json!(started.mcp_servers);
    crate::mcp_token::show_plain(&mut given);
    let given: Vec<String> = serde_json::from_value(given).unwrap_or_default();
    core.list_servers(uri, &given);
    // Its modes and config options become the session config clients change,
    // and the values it reports are the ones a refused change goes back to.
    let result = inner.mapper.session_attached(&record.id, started.result);
    match crate::map::config::session_config(&result) {
        Some(config) => core.set_session_config(uri, config, &HashSet::new()),
        // An agent that offers no settings now leaves none from before.
        None if core
            .sessions
            .get(uri)
            .is_some_and(|entry| entry.state.config.is_some()) =>
        {
            core.set_session_config(uri, crate::map::config::empty(), &HashSet::new());
        }
        None => {}
    }
    // Nothing the adapter sends is dropped: its session/new or resume result
    // (modes, models, config options) reaches clients under `_meta`.
    if !result.is_null() {
        drop(core.update_meta(uri, |meta| {
            meta.insert("acpSession".to_owned(), result);
        }));
    }
    true
}

async fn launch<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    id: &SessionId,
    owner: &OwnerId,
    provider: ProviderKind,
    directories: &[PathBuf],
    account: Option<AccountId>,
    resume: Option<String>,
    fork: Option<ForkPoint>,
    mut extras: SessionExtras,
    fresh: bool,
    reading: bool,
) -> Result<(AccountId, Instant, crate::StartedSession), NotStarted>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    // A new run of the agent starts with no suggestions, and says anew what it
    // offers and who is signed in to it.
    crate::map::forget_run(&inner.dispatcher, id);
    let cwd = match directories.first() {
        Some(cwd) => cwd.clone(),
        None => {
            let root = inner
                .workspaces
                .get()
                .ok_or("a working directory is required")?;
            let cwd = session_workspace(root, id, fresh).await?;
            crate::map::pass_through(
                &inner.dispatcher,
                id,
                json!({"method": "createSession", "workingDirectory": cwd.to_string_lossy(), "note": "no working directory was sent, so the session runs in its own folder on the host"}),
            );
            cwd
        }
    };
    let uri = inner.dispatcher.session_uri(id);
    let signed_in = inner
        .dispatcher
        .lock()
        .give_sign_in(&uri, owner, provider)?;
    let mut launch = inner
        .accounts
        .resolve(owner, provider, account.as_ref())
        .await
        .inspect_err(|error| {
            tracing::warn!(
                surface = "agent_host",
                session = id.as_str(),
                provider = provider.as_str(),
                account = account.as_ref().map(AccountId::as_str),
                kind = error.kind(),
                "no account to start an agent under"
            );
        })?;
    // Not before: picking a borrowed account can tell that its login is new, and
    // this agent runs under that one.
    let picked = Instant::now();
    launch.env.extend(signed_in);
    let account_id = launch.account_id.clone();
    tracing::info!(
        surface = "agent_host",
        session = id.as_str(),
        provider = provider.as_str(),
        account = %account_id,
        why = match &account {
            None => "the default",
            Some(asked) if *asked != account_id => "active in its pool",
            Some(_) => "asked for",
        },
        "picked an account"
    );
    lend(inner, &uri, id).await;
    copy_plugins(inner, &uri).await;
    let mut plugins = inner.dispatcher.lock().give_plugins(&uri);
    let library = give_library(inner, &uri, provider, &launch, &cwd, directories).await;
    plugins.extend(library.folders);
    extras.agent_options.extend(library.options);
    if !plugins.is_empty() {
        let given = extras
            .agent_options
            .entry("plugins")
            .or_insert_with(|| json!([]));
        if let Some(given) = given.as_array_mut() {
            let folders = plugins.iter().map(|folder| folder.to_string_lossy());
            given.extend(folders.map(|path| json!({"type": "local", "path": path})));
        }
    }
    let stopped = std::mem::take(&mut extras.stopped_mcp_servers);
    let runs = |name: &str| !stopped.iter().any(|one| one == name);
    extras
        .mcp_servers
        .retain(|server| server["name"].as_str().is_none_or(runs));
    let tokens = inner.mcp_tokens.get();
    let tokens = tokens.filter(|_| runs(crate::mcp_token::LABBY_MCP_SERVER));
    let mut own = None;
    let mcp_servers = match tokens.map(|tokens| tokens.issue(owner, id, extras.read_only)) {
        Some(Ok(mut endpoint)) => {
            if provider == ProviderKind::Codex && approves_own(&extras) {
                endpoint.name = crate::mcp_token::unique_name();
                own = Some(endpoint.name.clone());
                // Instructions know its tools by the name clients see. They go
                // out once, so they can't hold a name that the next run changes.
                if let Some(prompt) = &mut extras.system_prompt
                    && let Ok(renamed) = serde_json::from_str(
                        &prompt.to_string().replace("mcp__labby__", "mcp__labby_*__"),
                    )
                {
                    *prompt = renamed;
                }
            }
            vec![endpoint]
        }
        Some(Err(reason)) => {
            crate::map::pass_through(
                &inner.dispatcher,
                id,
                json!({"method": "createSession", "mcpServer": crate::mcp_token::LABBY_MCP_SERVER, "error": reason}),
            );
            Vec::new()
        }
        None => Vec::new(),
    };
    if let Some(text) = library.instructions
        && !mcp_servers.is_empty()
        && !extras.read_only
    {
        library::tell(&mut extras.system_prompt, text);
    }
    inner.dispatcher.own_server_given(id, own);
    inner.dispatcher.agent_folder_given(id, &cwd);
    // The host's own note, not a thing to start an agent with.
    let unprompted = std::mem::take(&mut extras.unprompted);
    let mut additional_directories: Vec<_> = directories.iter().skip(1).cloned().collect();
    additional_directories.extend(library.directories);
    let mut request = StartSession {
        session_id: id.clone(),
        owner: owner.clone(),
        provider,
        account: launch,
        cwd,
        additional_directories,
        mcp_servers,
        resume,
        fork,
        extras,
    };
    let mut started = inner.provider.start(request.clone()).await;
    let is_unknown = |started: &crate::Result<_>| {
        let error = started.as_ref().err();
        error.is_some_and(crate::provider::says_unknown)
    };
    // Codex says the same of a session in its archive. Looking at the chat does
    // not take it out, but work that needs the agent does.
    if !reading
        && is_unknown(&started)
        && let Some(id) = &request.resume
    {
        let stored = StoredSession {
            provider,
            account: &request.account,
            options: &request.extras.agent_options,
            id,
        };
        match inner.provider.unarchive(stored).await {
            Ok(true) => started = inner.provider.start(request.clone()).await,
            Ok(false) => {}
            Err(error) => tracing::debug!(
                session = request.session_id.as_str(),
                kind = error.kind(),
                "a session the agent does not know is not in its archive either"
            ),
        }
    }
    if is_unknown(&started) && unprompted && request.resume.is_some() {
        // Claude Code and Codex keep a session from its first message on.
        request.resume = None;
        started = inner.provider.start(request).await;
    }
    let started = match started {
        Ok(started) => started,
        Err(error) => {
            inner.revoke_mcp(id);
            if let crate::AgentHostError::Provider(said) = &error
                && let Some(why) = crate::accounts::login_refused(said)
            {
                inner.dispatcher.lock().sign_in_refused(&uri);
                if let Some(told) = inner.accounts.login_refused(owner, &account_id, &why).await {
                    return Err(NotStarted {
                        reason: Reason::SignIn,
                        account: Some(account_id),
                        ..told.into()
                    });
                }
            }
            return Err(NotStarted {
                set_aside: inner.provider.left_alone(provider, &account_id),
                account: Some(account_id),
                ..error.into()
            });
        }
    };
    if let Some(agent) = inner.provider.agent_of(id) {
        let mut core = inner.dispatcher.lock();
        if core.agent_started(owner, provider, &account_id, &agent) {
            inner.look_soon.notify_one();
        }
    }
    Ok((account_id, picked, started))
}

/// The folder a session with no working directory runs in: `root/` and the
/// id's bytes in lowercase hex, so ids that differ only in case stay apart on
/// a case-insensitive filesystem and no id can reach outside `root`. `None`
/// for an id too long to name a folder.
pub(super) fn workspace_of(root: &Path, id: &SessionId) -> Option<PathBuf> {
    use std::fmt::Write as _;
    let bytes = id.as_str().as_bytes();
    if bytes.is_empty() || bytes.len() > 120 {
        return None;
    }
    let mut name = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(name, "{byte:02x}");
    }
    Some(root.join(name))
}

/// Move a session's folder aside, then delete it. The move is what keeps a
/// later session with the same id from inheriting its files; a deletion that
/// fails only leaves a hidden `.discarded-*` folder behind.
pub(super) async fn discard_workspace(folder: &Path) {
    let Some(root) = folder.parent() else {
        return;
    };
    let aside = root.join(format!(".discarded-{}", uuid::Uuid::new_v4()));
    match tokio::fs::rename(folder, &aside).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(surface = "agent_host", folder = %folder.display(), %error, "could not move a session's folder aside");
            return;
        }
    }
    if crate::remove_tree(&aside).await.is_ok() {
        return;
    }
    // A terminal of the session may still write in it, for as long as its
    // programs have to stop.
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        if let Err(error) = crate::remove_tree(&aside).await {
            tracing::warn!(surface = "agent_host", folder = %aside.display(), %error, "could not delete a discarded session folder");
        }
    });
}

/// The folder a session with no working directory runs in ([`workspace_of`]),
/// private and the same on every start. A `fresh` session, one with no index
/// row yet, first discards any folder an earlier session with its id left.
async fn session_workspace(root: &Path, id: &SessionId, fresh: bool) -> Result<PathBuf, String> {
    let folder = workspace_of(root, id)
        .ok_or("a working directory is required for a session id this long")?;
    if fresh {
        discard_workspace(&folder).await;
        if tokio::fs::symlink_metadata(&folder).await.is_ok() {
            return Err("could not clear an earlier session's folder for this id".to_owned());
        }
    }
    make_private(folder.clone())
        .await
        .map_err(|error| format!("could not make the session's folder: {}", error.kind()))?;
    Ok(folder)
}

/// Make a folder that only this user can read, if it is not there yet.
async fn make_private(folder: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || super::moving::private_folder(&folder))
        .await
        .map_err(|_| std::io::Error::other("the work broke off"))?
}

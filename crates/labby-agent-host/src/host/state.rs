//! Authoritative root, session and chat state, one serverSeq, subscriptions,
//! snapshots and the session and root projections.
//!
//! State changes go through the `ahp` crate's reducers, so the host holds
//! exactly the state every conforming client computes from the same action
//! stream. The structure is ported from go-ahp (MIT,
//! github.com/gosuda/go-ahp) `host/{host,commands,dispatch,effects,summary}.go`;
//! ownership is Labby's own: every session belongs to one owner and is
//! invisible to connections of any other owner.

mod chats;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use ahp::reducers::{
    ReduceOutcome, apply_action_to_automation_run, apply_action_to_canvas,
    apply_action_to_changeset, apply_action_to_chat, apply_action_to_root, apply_action_to_session,
    apply_action_to_terminal,
};
use ahp_types::actions::StateAction;
use ahp_types::commands::ChannelDeliveryResumeOptions;
use ahp_types::errors::{ahp_error_codes as ahp_codes, json_rpc_error_codes as rpc_codes};
use ahp_types::state::{
    AgentInfo, AutomationRunState, ChatInteractivity, ChatOrigin, ChatState, ChatSummary,
    MessageKind, ResponsePart, RootState, SessionChatSummary, SessionLifecycle, SessionState,
    SessionSummary, ToolCallState, Turn,
};
use labby_runtime::work::{self, Work};
use serde_json::{Map, Value, json};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinSet;

mod automations;
mod changesets;
#[cfg_attr(not(unix), allow(dead_code))] // no shell ever starts there
mod terminals;

pub(super) use automations::{Conversation, RunEnd, Signal};
use changesets::ChangesetEntry;
use terminals::TerminalEntry;

use super::backlog::Backlog;
use super::dispatchable::{
    self, Cuts, Env, Kind, client_owner, effective_kind, kind_of, session_id_of, tool_call_id_of,
    type_of,
};
use super::replay::{DedupeWindow, ReplayRing};
use super::terminal::Login;
use super::window::{Incoming, Out, Windows};
use super::{Chore, GoBack, Job, Limits, Reopen, Rewind, Unset};
use crate::summary::notices;
use crate::usage::{Ending, Event, EventKind, Place, Usage, UsageRow};
use crate::{AccountId, ForkPoint, OwnerId, ProviderKind, SessionExtras, SessionId, SessionRecord};

mod activity;
mod annotations;
mod attached;
pub(crate) mod canvases;
mod doing;
mod folders;
pub(super) mod library;
pub(super) mod looks;
mod models;
mod past_use;
pub(super) mod plugins;
mod replies;
mod sign_in;
mod summary;
mod tcp;
mod telemetry;
mod waiting;
mod windows;

pub use activity::{AloneAgent, Live, LiveSession, SessionPhase};
pub(super) use doing::PACE as ACTIVITY_PACE;
#[cfg(unix)]
pub(super) use folders::Changes;
#[cfg(test)]
pub(super) use tcp::MOST_OPEN as MOST_FORWARDS;
pub(super) use tcp::Waits;
pub(super) use telemetry::is_telemetry;
pub(super) use windows::LaterAction;
use windows::resume_offers;

mod watches;
#[cfg(unix)]
pub(super) use changesets::{REVERT, Source as ChangesetSource};
#[cfg(unix)]
pub(super) use watches::Grant;

/// Bits of `status` that carry activity rather than flags.
const ACTIVITY_MASK: u32 = (1 << 5) - 1;
const STATUS_ERROR: u32 = 2;
const STATUS_INPUT_NEEDED: u32 = 24;
const STATUS_IN_PROGRESS: u32 = 8;
const STATUS_IDLE: u32 = 1;

pub(super) type ConnId = u64;

/// A JSON-RPC error for a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RpcError {
    pub(super) code: i32,
    pub(super) message: String,
    /// The details AHP defines for this code, if any.
    pub(super) data: Option<Value>,
}

pub(super) fn rpc_error(code: i32, message: impl Into<String>) -> RpcError {
    RpcError {
        code,
        message: message.into(),
        data: None,
    }
}

/// Who produced an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    Client,
    Host,
    Mapper,
}

struct ConnEntry {
    owner: OwnerId,
    /// The person as the log names them: Labby's `actor_key`, never `owner`.
    actor: Option<Arc<str>>,
    /// It may allow a kind of call for good.
    keeps_rules: bool,
    client_id: Option<String>,
    subs: HashSet<String>,
    /// `None` once the host stopped sending to it; the connection's task
    /// then ends it with the usual cleanup.
    tx: Option<mpsc::Sender<Out>>,
    /// What came for it since it was subscribed, while the answer that says so
    /// is not queued yet.
    held: Option<Vec<Out>>,
    /// Why the host ended it, for its transport to say.
    dropped: Arc<OnceLock<String>>,
    /// What waits to go out on its windowed subscriptions.
    windows: Arc<Windows>,
    /// The size of what is in its queue.
    backlog: Backlog,
    /// What came in on each windowed subscription.
    incoming: HashMap<String, Incoming>,
    /// Its TCP channels, and the tasks that copy for them.
    tunnels: HashMap<String, tcp::Tunnel>,
    /// What the host asked its client and has no answer to, by request id.
    asked: HashMap<String, oneshot::Sender<Result<Value, String>>>,
    tcp_tasks: JoinSet<()>,
}

impl ConnEntry {
    /// A channel is gone, and with it the connection's subscription to it.
    fn forget(&mut self, uri: &str) {
        self.subs.remove(uri);
        self.windows.close(uri);
        self.incoming.remove(uri);
    }
}

pub(super) struct SessionEntry {
    pub(super) id: SessionId,
    pub(super) owner: OwnerId,
    pub(super) provider: ProviderKind,
    inc: u64,
    /// The session that lists this entry's chats, for a chat beside a session's
    /// first. Clients then never see the entry itself. See [`chats`].
    parent: Option<String>,
    pub(super) state: SessionState,
    created_at: String,
    subs: HashSet<ConnId>,
    annotation_subs: HashSet<ConnId>,
    /// Who asked to hear how the start goes, and their token for it.
    progress: Option<(ClientKey, String)>,
    published: Value,
    /// Whether an adapter currently runs this session.
    pub(super) attached: bool,
    /// Whether the agent can open this session again after it stops. One that
    /// cannot is not stopped for being idle: the conversation would be lost.
    pub(super) reopens: bool,
    /// How many times this session's adapter has exited, so a start that
    /// raced an exit can tell.
    pub(super) exits: u64,
    /// When the start of the agent that runs now began.
    began: Instant,
    /// The reaper queued a detach that has not run yet.
    detaching: bool,
    /// Restored from the index, with its history still only at the agent.
    pub(super) unread: bool,
    /// That history is being read, or about to be. Reading is no change to the
    /// session, so it keeps the time of its last one.
    pub(super) reading: bool,
    /// Set while an agent runs only to read it: the settings to go back to
    /// then, those from before with what clients changed since.
    pub(super) kept_settings: Option<Map<String, Value>>,
    pub(super) last_activity: Instant,
    /// The session's index row, once stored.
    pub(super) record: Option<SessionRecord>,
    /// What the client added at `createSession`, and the settings a restarted
    /// agent goes back to.
    pub(super) extras: SessionExtras,
    /// The stored extras could not be read back. `extras` is then only what
    /// this run added, so it is never written over the stored copy.
    pub(super) extras_unread: bool,
    /// The last write of the extras failed, and clients know.
    pub(super) extras_unsaved: bool,
    /// A [`Job::PersistExtras`] waits that will keep what they are by then.
    extras_queued: bool,
    /// What its agent was told that the person had Labby remember.
    pub(super) told: crate::remembered::Told,
    /// The draft changed, and is written soon.
    draft_unsaved: bool,
    /// The copies of clients' plugins, by customization id.
    plugins: HashMap<String, std::path::PathBuf>,
    /// The number of the last offer of each plugin that is a new version, or may
    /// be one.
    plugin_offers: HashMap<String, u64>,
    /// Held while they are copied.
    copying_plugins: Arc<tokio::sync::Mutex<()>>,
    /// Those that this run of the agent has.
    plugins_given: Vec<std::path::PathBuf>,
    /// The plugins of Labby's own library that were off when this run of the
    /// agent started, by customization id.
    library_off: BTreeSet<String>,
    /// The options that gave the others to it, for one that takes them so.
    pub(super) library_options: Map<String, Value>,
    /// The token a client handed over that this run of the agent has.
    signed_in: Option<u64>,
    /// What this run of the agent knows Labby's own MCP server as while the
    /// host approves its calls. Every run has another name: the agent sees it,
    /// and could give it to a server of its own that its next run would use.
    pub(super) own_server: Option<String>,
    /// The folder this run of the agent has as its working directory.
    pub(super) agent_folder: Option<std::path::PathBuf>,
    /// The title a client gave the session that its agent has yet to hear.
    renamed: Option<String>,
    /// The agent is being told one.
    renaming: bool,
    /// The last title that was not a client's.
    agent_title: Option<String>,
    /// Its agent is going back to where a client cut the history.
    pub(super) rewinding: bool,
    /// The agent's session has history from before that the chat does not show.
    partial: bool,
    /// What its turns used before this run of its agent.
    past_use: Vec<UsageRow>,
    /// Its agent is deleting it for a client, so no chat comes or goes.
    deleting: bool,
    /// It may be moving to another account, whose copy a delete would miss.
    moving: bool,
    /// How many times its agent is still to open it again, for a change of its
    /// folders or MCP servers.
    pub(super) reopening: usize,
    /// Where its agent can go back to.
    cuts: Cuts,
    /// Settings a restarted agent could not go back to. The next message is
    /// held back to show them.
    lost: BTreeMap<String, Lost>,
    /// Why a message was just held back, for the ones sent before it was.
    held: Option<String>,
    /// The setting the last start got no answer for, until the agent gives one.
    unanswered: Option<String>,
    pub(super) unsaved: Unsaved,
    jobs: mpsc::UnboundedSender<Box<Job>>,
    /// Closes when the session is removed.
    pub(super) here: watch::Sender<()>,
}

/// What the store did not take, to be tried again.
#[derive(Default)]
pub(super) struct Unsaved {
    record: bool,
    extras: bool,
    /// How many tries in a row left something out.
    failures: u32,
}

/// A setting a restarted agent could not go back to.
struct Lost {
    wanted: Value,
    why: String,
    /// It is not asked for again on the next start.
    given_up: bool,
    /// A client's own change of it is on its way to the agent.
    changing: bool,
}

/// What a fork takes over from the session it copies.
pub(super) struct ForkSource {
    pub(super) provider: ProviderKind,
    pub(super) account: Option<AccountId>,
    pub(super) directories: Vec<String>,
    pub(super) extras: SessionExtras,
    pub(super) point: ForkPoint,
}

impl SessionEntry {
    /// When the session last changed, by the host's clock: its newest chat
    /// change, else its creation.
    fn modified_at(&self) -> &str {
        self.state
            .chats
            .iter()
            .map(|chat| chat.modified_at.as_str())
            .fold(&self.created_at, |newest, at| newest.max(at))
    }
}

struct ChatEntry {
    inc: u64,
    session: String,
    state: ChatState,
    subs: HashSet<ConnId>,
    /// The subscribers that asked for only the newest turns.
    views: HashMap<ConnId, View>,
    /// For a subagent's chat, whether the agent lets a client stop its turn.
    cancellable: bool,
    /// A client stopped its last turn, or Labby stopped with messages queued in
    /// it. What waits then does so until a client goes on, whatever else starts
    /// or ends a turn here.
    held: bool,
    /// The steering messages that the agent took and the chat still shows.
    taken: Vec<String>,
    /// What telemetry needs of the turn in it.
    told: telemetry::Told,
    doing: doing::Told,
    /// The last turn a client started here and when that reached the host.
    /// Its `startedAt` is of the client's clock. `None` once it is resumed: it
    /// then lasts from its first start.
    arrived: Option<(String, jiff::Timestamp)>,
    /// When a turn last started or ended here by the host's clock, for the
    /// session's catalog and the list. The state keeps what AHP's reducer made
    /// of the turn's own time, as every client does.
    changed: Option<String>,
    /// Counts the open turn as work, for an update of Labby.
    turn: Option<Work>,
}

impl ChatEntry {
    /// Note when a turn that `action` starts or ends did so by the host's
    /// clock. AHP's reducer goes by `startedAt`, and a client's clock can be
    /// wrong, while the host puts sessions and chats of all clients in order.
    fn note_time(&mut self, action: &StateAction, source: Source) {
        match action {
            StateAction::ChatTurnStarted(start) if source == Source::Client => {
                self.arrived = Some((start.turn_id.clone(), jiff::Timestamp::now()));
            }
            StateAction::ChatTurnResume(_) => {
                self.arrived = None;
                return;
            }
            StateAction::ChatTurnStarted(_)
            | StateAction::ChatTurnComplete(_)
            | StateAction::ChatTurnCancelled(_)
            | StateAction::ChatError(_) => {}
            _ => return,
        }
        // A subagent's turns have the host's times, which can be of the past.
        if self.state.interactivity != Some(ChatInteractivity::ReadOnly) {
            self.changed = Some(now());
        }
    }

    /// The chat's catalog entry in its session.
    fn summary(&self) -> Value {
        let mut summary = chat_summary(&self.state);
        if let Some(changed) = &self.changed {
            summary["modifiedAt"] = json!(changed);
        }
        summary
    }

    /// When the open turn started, by the host's clock where it is known.
    fn turn_began(&self) -> Option<jiff::Timestamp> {
        let turn = self.state.active_turn.as_ref()?;
        let arrived = self.arrived.as_ref().filter(|(id, _)| *id == turn.id);
        arrived.map_or_else(|| turn.started_at.parse().ok(), |(_, at)| Some(*at))
    }

    /// How long the open turn has run, in milliseconds.
    fn elapsed_ms(&self) -> i64 {
        self.turn_began()
            .and_then(|start| {
                let ran = jiff::Timestamp::now().duration_since(start);
                i64::try_from(ran.as_millis()).ok()
            })
            .unwrap_or(0)
            .max(0)
    }
}

/// What a subscriber has of a chat's turns when it asked for the newest ones.
/// The chat's state always has them all.
struct View {
    /// How many turns to send at a time.
    page: usize,
    /// The newest turn it does not have, whose id is its `turnsNextCursor`.
    /// It has none of those above either. `None` when it has them all.
    hidden: Option<String>,
}

impl View {
    /// How many of `turns` the subscriber does not have.
    fn hides(&self, turns: &[Turn]) -> usize {
        let hidden = self.hidden.as_ref();
        hidden
            .and_then(|id| turns.iter().position(|turn| turn.id == *id))
            .map_or(0, |at| at + 1)
    }

    /// Hide the first `count` of `turns`.
    fn hide(&mut self, turns: &[Turn], count: usize) {
        let newest = count.checked_sub(1).and_then(|at| turns.get(at));
        self.hidden = newest.map(|turn| turn.id.clone());
    }
}

/// What a subagent's chat shows beside its turns.
#[derive(Debug)]
pub(crate) struct WorkerChat {
    pub(crate) title: String,
    /// The AHP origin naming the tool call that started it.
    pub(crate) origin: Option<Value>,
    /// Its own working directories as URIs, `None` for its session's.
    pub(crate) working_directories: Option<Vec<String>>,
    pub(crate) cancellable: bool,
}

#[derive(Clone, Copy)]
struct SubInfo {
    inc: u64,
    floor: u64,
    /// It has or had a window, so the last action the client saw on any
    /// channel does not tell what it saw on this one.
    windowed: bool,
    /// The number of turns it asked for, if not for all.
    turns: Option<usize>,
}

struct ClientRecord {
    conn: Option<ConnId>,
    subs: HashMap<String, SubInfo>,
    dedupe: DedupeWindow,
    /// Bumped on every connect, so a pending grace timer can tell it is stale.
    generation: u64,
    /// A grace timer is pending; the record is kept until it runs.
    grace_pending: bool,
    last_use: u64,
}

type ClientKey = (OwnerId, String);

/// How long after its start failed an agent can still write to a copy: Claude's
/// does as it stops, about two seconds later.
const STOPPING_SECONDS: i64 = 30;

/// A copy or a new session that an agent makes for the session `uri`. Its id,
/// and so whose it is, is not known until the start is over, and never if that
/// fails: a copy can be there all the same.
#[derive(Debug, Clone)]
pub(super) struct Unnamed {
    pub(super) uri: String,
    pub(super) provider: ProviderKind,
    pub(super) owner: OwnerId,
    pub(super) since: jiff::Timestamp,
    /// When the start failed.
    pub(super) until: Option<jiff::Timestamp>,
}

impl Unnamed {
    /// Whether a chat last used `at` can be this one. Agents can tell the time
    /// in seconds, or not at all.
    pub(super) fn can_be(&self, at: Option<jiff::Timestamp>) -> bool {
        at.is_none_or(|at| {
            let until = self
                .until
                .is_none_or(|until| at.as_second() <= until.as_second() + STOPPING_SECONDS);
            until && at.as_second() >= self.since.as_second()
        })
    }
}

/// The host's state. Guarded by one mutex in the server; nothing here waits.
pub(super) struct Core {
    pub(super) limits: Limits,
    seq: u64,
    inc: u64,
    touch: u64,
    root: RootState,
    root_subs: HashSet<ConnId>,
    telemetry_subs: HashMap<String, HashSet<ConnId>>,
    pub(super) sessions: HashMap<String, SessionEntry>,
    /// Whose stored sessions could not be read, so some may be missing here.
    pub(super) index_unread: HashSet<OwnerId>,
    chats: HashMap<String, ChatEntry>,
    automations: automations::Automations,
    watches: HashMap<String, watches::Watch>,
    changesets: HashMap<String, ChangesetEntry>,
    canvases: HashMap<String, canvases::CanvasEntry>,
    /// Where the artifacts that agents make are kept, if anywhere.
    pub(super) keeping: Option<super::keeping::Keeping>,
    /// Finds what people had Labby remember.
    pub(super) recaller: Option<Arc<dyn crate::Recaller>>,
    folders: folders::Folders,
    chores: mpsc::UnboundedSender<Chore>,
    /// What they are read from, until something does them.
    chores_waiting: Option<mpsc::UnboundedReceiver<Chore>>,
    terminals: HashMap<String, TerminalEntry>,
    pub(super) login: Login,
    /// The serverSeq of the last change to each owner's list of terminals.
    terminals_changed: HashMap<OwnerId, u64>,
    /// The serverSeq of the last change to each owner's number of sessions.
    sessions_changed: HashMap<OwnerId, u64>,
    /// The models each owner's root state lists.
    models_shown: HashMap<OwnerId, models::Models>,
    /// The serverSeq of the last change to the agents as each owner sees them,
    /// and of the last one for everybody.
    agents_changed: HashMap<OwnerId, u64>,
    agents_changed_for_all: u64,
    /// Every shell's follower holds a clone of the sender until its shell has
    /// stopped. `None` once the host opens no more terminals.
    shells: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    ring: ReplayRing,
    clients: HashMap<ClientKey, ClientRecord>,
    conns: HashMap<ConnId, ConnEntry>,
    next_conn: ConnId,
    /// Sessions disposed whose index row is not deleted yet; restore skips them.
    disposing: HashSet<String>,
    /// Where turns' token use is recorded, if it is.
    pub(super) usage: Option<Usage>,
    /// What each owner allowed agents for good, if that is kept.
    pub(super) approvals: Option<crate::approvals::Approvals>,
    /// Agent sessions resumed here, with the session and owner that resumed
    /// each. `resume_is_free` reads the index outside this lock, and a
    /// disposed session's adapter runs until its dispose job ends, so each
    /// stays until its start fails or its dispose finishes.
    pub(super) resumed: HashMap<(ProviderKind, String), (String, OwnerId)>,
    /// Where a client's change of the host's own settings goes.
    settings: Option<mpsc::UnboundedSender<(Source, Map<String, Value>)>>,
    /// What clients can sign in to for an agent, by its provider.
    sign_ins: BTreeMap<ProviderKind, crate::SignInSpec>,
    /// The tokens clients handed over, by whose they are and what for.
    tokens: HashMap<(OwnerId, String), sign_in::Token>,
    last_token: u64,
    /// What agents say a new session offers.
    looks: looks::Looks,
    /// The copies of plugins that are being made, for any session.
    copying: HashSet<std::path::PathBuf>,
    last_offer: u64,
    /// Agents that cannot call the tools of clients, as their last start showed.
    no_client_tools: HashSet<ProviderKind>,
    /// Agent sessions being made, and copies whose start failed.
    pub(super) unnamed: Vec<Unnamed>,
    /// Labby is stopping, which ends every agent.
    ending: bool,
    /// Adapters being stopped; they keep their running slot until stopped.
    stopping: usize,
    /// The name of the MCP server the host gives each agent, if it does.
    pub(super) own_server: Option<String>,
    /// Bumped on every disposal, so a restore can tell its listing is stale.
    pub(super) disposals: u64,
    pub(super) tcp_waits: Waits,
    /// What is left of each owner's share of forwarded connections.
    tcp_open: HashMap<OwnerId, Arc<Semaphore>>,
}

/// How many turns a client gets at a time that first asked for none.
const TURNS_PAGE: usize = 50;

/// How a reply ends that Labby stopped under.
const HOST_STOPPED: (&str, &str) = (
    "hostStopped",
    "Labby stopped before this reply was finished",
);

/// Most settings kept for a session's next start.
const MAX_KEPT_SETTINGS: usize = 256;

pub(super) fn now() -> String {
    jiff::Timestamp::now().to_string()
}

fn to_value<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Build an action from its JSON form. Only used with literals this file
/// writes, so a failure is a programming error that the reducer then rejects.
fn action(value: Value) -> StateAction {
    serde_json::from_value(value.clone()).unwrap_or(StateAction::Unknown(value))
}

impl Core {
    pub(super) fn new(limits: Limits, agents: Vec<AgentInfo>) -> Self {
        let ring = ReplayRing::new(limits.replay_actions, limits.replay_bytes);
        let (chores, waiting) = mpsc::unbounded_channel();
        Self {
            limits,
            seq: 0,
            inc: 1,
            touch: 0,
            root: RootState {
                agents,
                // Each owner gets a count of its own from `root_for`: one over
                // every owner's sessions would tell of sessions it cannot see.
                active_sessions: None,
                terminals: None,
                config: None,
                meta: None,
            },
            root_subs: HashSet::new(),
            telemetry_subs: HashMap::new(),
            sessions: HashMap::new(),
            index_unread: HashSet::new(),
            chats: HashMap::new(),
            automations: automations::Automations::default(),
            watches: HashMap::new(),
            changesets: HashMap::new(),
            canvases: HashMap::new(),
            keeping: None,
            recaller: None,
            folders: HashMap::new(),
            chores,
            chores_waiting: Some(waiting),
            terminals: HashMap::new(),
            login: Login::default(),
            terminals_changed: HashMap::new(),
            sessions_changed: HashMap::new(),
            models_shown: HashMap::new(),
            agents_changed: HashMap::new(),
            agents_changed_for_all: 0,
            shells: Some(mpsc::channel(1)),
            ring,
            clients: HashMap::new(),
            conns: HashMap::new(),
            next_conn: 1,
            disposing: HashSet::new(),
            usage: None,
            approvals: None,
            resumed: HashMap::new(),
            settings: None,
            sign_ins: BTreeMap::new(),
            tokens: HashMap::new(),
            last_token: 0,
            looks: looks::Looks::default(),
            copying: HashSet::new(),
            last_offer: 0,
            no_client_tools: HashSet::new(),
            unnamed: Vec::new(),
            ending: false,
            stopping: 0,
            own_server: None,
            disposals: 0,
            tcp_waits: Waits::default(),
            tcp_open: HashMap::new(),
        }
    }

    fn chore(&self, chore: Chore) {
        // Only fails when the host is going.
        drop(self.chores.send(chore));
    }

    /// The chores to do from now on, for the first that asks.
    pub(super) fn take_chores(&mut self) -> Option<mpsc::UnboundedReceiver<Chore>> {
        let chores = self.chores_waiting.take()?;
        self.show_activities();
        Some(chores)
    }

    // ── Connections ────────────────────────────────────────────────────

    pub(super) fn add_conn(
        &mut self,
        owner: OwnerId,
        tx: mpsc::Sender<Out>,
        windows: Arc<Windows>,
        dropped: Arc<OnceLock<String>>,
    ) -> ConnId {
        let id = self.next_conn;
        self.next_conn += 1;
        self.conns.insert(
            id,
            ConnEntry {
                owner,
                actor: None,
                keeps_rules: false,
                client_id: None,
                subs: HashSet::new(),
                tx: Some(tx),
                held: None,
                dropped,
                windows,
                backlog: Backlog::default(),
                incoming: HashMap::new(),
                tunnels: HashMap::new(),
                asked: HashMap::new(),
                tcp_tasks: JoinSet::new(),
            },
        );
        id
    }

    pub(super) fn name_actor(&mut self, conn: ConnId, actor: Option<Arc<str>>) {
        if let Some(entry) = self.conns.get_mut(&conn) {
            entry.actor = actor;
        }
    }

    pub(super) fn let_keep_rules(&mut self, conn: ConnId) {
        if let Some(entry) = self.conns.get_mut(&conn) {
            entry.keeps_rules = true;
        }
    }

    pub(super) fn is_open(&self, conn: ConnId) -> bool {
        self.conns.get(&conn).is_some_and(|c| c.tx.is_some())
    }

    /// Stop sending to a connection and drop its subscriptions. Its task
    /// removes it, so the active-client grace timer still runs.
    pub(super) fn close(&mut self, conn: ConnId) {
        let Some(entry) = self.conns.get_mut(&conn) else {
            return;
        };
        entry.tx = None;
        entry.windows.clear();
        entry.incoming.clear();
        entry.tunnels.clear();
        entry.tcp_tasks.abort_all();
        let subs = std::mem::take(&mut entry.subs);
        self.drop_subscriptions(conn, &subs);
    }

    pub(super) fn is_ready(&self, conn: ConnId) -> bool {
        self.conns.get(&conn).is_some_and(|c| c.client_id.is_some())
    }

    pub(super) fn client_id(&self, conn: ConnId) -> Option<String> {
        self.conns.get(&conn).and_then(|c| c.client_id.clone())
    }

    pub(super) fn agents(&self) -> Vec<AgentInfo> {
        self.root.agents.clone()
    }

    /// Whether the host holds this, if it is a session or a chat.
    pub(super) fn knows(&self, uri: &str) -> bool {
        match kind_of(uri) {
            Some(Kind::Session) => self.sessions.contains_key(uri),
            Some(Kind::Chat) => self.chats.contains_key(uri),
            _ => true,
        }
    }

    /// Whether a request's params name a session or chat that the host does not
    /// hold.
    pub(super) fn names_unknown(&self, params: &Value) -> bool {
        match params {
            Value::String(uri) => !self.knows(uri),
            Value::Array(items) => items.iter().any(|item| self.names_unknown(item)),
            Value::Object(fields) => fields.values().any(|field| self.names_unknown(field)),
            _ => false,
        }
    }

    pub(super) fn index_is_unread(&self, conn: ConnId) -> bool {
        self.conns
            .get(&conn)
            .is_some_and(|c| self.index_unread.contains(&c.owner))
    }

    pub(super) fn provider_of(&self, uri: &str) -> Option<ProviderKind> {
        self.sessions.get(uri).map(|entry| entry.provider)
    }

    pub(super) fn owner_of(&self, conn: ConnId) -> Option<OwnerId> {
        self.conns.get(&conn).map(|c| c.owner.clone())
    }

    /// End the connection of a client that breaks a limit, telling it why.
    pub(super) fn drop_client(&mut self, conn: ConnId, why: &str) {
        tracing::warn!(
            surface = "agent_host",
            action = "connection.overflow",
            client = self
                .conns
                .get(&conn)
                .and_then(|entry| entry.client_id.as_deref()),
            why,
            "dropping an AHP client; it can connect again"
        );
        if let Some(entry) = self.conns.get(&conn) {
            // The first reason stays.
            drop(
                entry
                    .dropped
                    .set(format!("this client {why}; connect again")),
            );
        }
        self.close(conn);
    }

    /// Send an answer to a connection. A connection whose queue is full has
    /// fallen too far behind and is dropped, as go-ahp's outbound byte bound
    /// does.
    pub(super) fn send(&mut self, conn: ConnId, message: impl Into<Arc<String>>) {
        if let Some(entry) = self.conns.get(&conn) {
            let answer = entry.backlog.answer(message.into());
            self.queue(conn, Out::Text(answer));
        }
    }

    /// Send a connection what it did not ask for just now. One with too many
    /// bytes in its queue has fallen too far behind as well.
    fn tell(&mut self, conn: ConnId, message: Arc<String>) {
        let Some(entry) = self.conns.get(&conn).filter(|entry| entry.tx.is_some()) else {
            return;
        };
        match entry.backlog.admit(message, self.limits.outbound_bytes) {
            Some(news) => self.queue(conn, Out::Text(news)),
            None => self.fell_behind(conn),
        }
    }

    /// Whether `conn` has taken enough of its answers to be given more; `None`
    /// once it is closed.
    pub(super) fn takes_answers(&self, conn: ConnId) -> Option<bool> {
        let entry = self.conns.get(&conn)?;
        let open = entry.tx.as_ref().is_some_and(|tx| !tx.is_closed());
        open.then(|| entry.backlog.answers() <= self.limits.outbound_bytes)
    }

    fn queue(&mut self, conn: ConnId, out: Out) {
        let Some(entry) = self.conns.get_mut(&conn) else {
            return;
        };
        let Some(tx) = &entry.tx else {
            return;
        };
        let sent = match &mut entry.held {
            Some(held) if held.len() < tx.max_capacity() => {
                held.push(out);
                true
            }
            Some(_) => false,
            None => tx.try_send(out).is_ok(),
        };
        if !sent {
            self.fell_behind(conn);
        }
    }

    /// Keep what comes for a connection until [`Self::answer`]. A snapshot is
    /// made under one lock and sent under the next, and a client has no use for
    /// an action it gets before the snapshot that the action goes on from.
    pub(super) fn hold_for_answer(&mut self, conn: ConnId) {
        if let Some(entry) = self.conns.get_mut(&conn) {
            entry.held.get_or_insert_default();
        }
    }

    /// Send the answer to a request, then what was held for it.
    pub(super) fn answer(&mut self, conn: ConnId, message: String) {
        let held = self
            .conns
            .get_mut(&conn)
            .and_then(|entry| entry.held.take());
        self.send(conn, message);
        for out in held.into_iter().flatten() {
            self.queue(conn, out);
        }
    }

    fn fell_behind(&mut self, conn: ConnId) {
        self.drop_client(conn, "fell too far behind");
    }

    /// Forget a connection. Returns the client record key and generation for
    /// the active-client grace timer.
    pub(super) fn remove_conn(&mut self, conn: ConnId) -> Option<(ClientKeyRef, u64)> {
        let entry = self.conns.remove(&conn)?;
        self.drop_subscriptions(conn, &entry.subs);
        let client_id = entry.client_id?;
        let key = (entry.owner, client_id);
        let record = self.clients.get_mut(&key)?;
        if record.conn != Some(conn) {
            return None;
        }
        record.conn = None;
        record.grace_pending = true;
        Some((ClientKeyRef(key), record.generation))
    }

    fn drop_subscriptions(&mut self, conn: ConnId, subs: &HashSet<String>) {
        for uri in subs {
            self.drop_subscriber(conn, uri);
        }
        self.release_watches(Some(conn));
    }

    fn drop_subscriber(&mut self, conn: ConnId, uri: &str) {
        if let Some(set) = self.subscribers_mut(uri) {
            set.remove(&conn);
        }
        if let Some(chat) = self.chats.get_mut(uri) {
            chat.views.remove(&conn);
        }
    }

    fn subscribers_mut(&mut self, uri: &str) -> Option<&mut HashSet<ConnId>> {
        match kind_of(uri)? {
            Kind::Root => Some(&mut self.root_subs),
            Kind::Session => self.sessions.get_mut(uri).map(|s| &mut s.subs),
            Kind::Chat => self.chats.get_mut(uri).map(|c| &mut c.subs),
            Kind::Automations => Some(self.catalogue_subs()),
            Kind::AutomationRun => self.run_subs(uri),
            Kind::Annotations => self.annotated_mut(uri).map(|s| &mut s.annotation_subs),
            Kind::Telemetry => Some(self.telemetry_subs_mut(uri)),
            Kind::Watch => self.watches.get_mut(uri).map(|w| &mut w.subs),
            Kind::Terminal => self.terminals.get_mut(uri).map(TerminalEntry::subs_mut),
            Kind::Changeset => self.changesets.get_mut(uri).map(|c| &mut c.subs),
            Kind::Canvas => self.canvases.get_mut(uri).map(|c| &mut c.subs),
        }
    }

    fn subscribers(&self, uri: &str) -> Vec<ConnId> {
        match kind_of(uri) {
            Some(Kind::Root) => self.root_subs.iter().copied().collect(),
            Some(Kind::Session) => self
                .sessions
                .get(uri)
                .map(|s| s.subs.iter().copied().collect())
                .unwrap_or_default(),
            Some(Kind::Chat) => self
                .chats
                .get(uri)
                .map(|c| c.subs.iter().copied().collect())
                .unwrap_or_default(),
            Some(Kind::AutomationRun) => self.run_subscribers(uri),
            Some(Kind::Annotations) => self
                .annotated(uri)
                .map(|s| s.annotation_subs.iter().copied().collect())
                .unwrap_or_default(),
            Some(Kind::Watch) => self
                .watches
                .get(uri)
                .map(|w| w.subs.iter().copied().collect())
                .unwrap_or_default(),
            Some(Kind::Terminal) => self
                .terminals
                .get(uri)
                .map(|t| t.subs.iter().copied().collect())
                .unwrap_or_default(),
            Some(Kind::Changeset) => self
                .changesets
                .get(uri)
                .map(|c| c.subs.iter().copied().collect())
                .unwrap_or_default(),
            Some(Kind::Canvas) => self
                .canvases
                .get(uri)
                .map(|c| c.subs.iter().copied().collect())
                .unwrap_or_default(),
            // `commit_catalogue` picks the owner's.
            Some(Kind::Automations | Kind::Telemetry) | None => Vec::new(),
        }
    }

    /// The owner of the session a channel belongs to; `None` for root.
    fn channel_owner(&self, uri: &str) -> Option<&OwnerId> {
        match kind_of(uri)? {
            Kind::Root | Kind::Automations | Kind::Telemetry => None,
            Kind::AutomationRun => self.run_entry(uri).map(|(owner, _, _)| owner),
            Kind::Session => self.sessions.get(uri).map(|s| &s.owner),
            Kind::Chat => {
                let chat = self.chats.get(uri)?;
                self.sessions.get(&chat.session).map(|s| &s.owner)
            }
            Kind::Annotations => self.annotated(uri).map(|s| &s.owner),
            Kind::Watch => self.watches.get(uri).map(|w| &w.owner),
            Kind::Terminal => self.terminals.get(uri).map(|t| &t.owner),
            Kind::Changeset => self.changesets.get(uri).map(|c| &c.owner),
            Kind::Canvas => self.canvases.get(uri).map(|c| &c.owner),
        }
    }

    /// The channel's incarnation, when it exists and `conn` may see it.
    /// Another owner's sessions do not exist for `conn`.
    fn visible_inc(&self, conn: ConnId, uri: &str) -> Option<u64> {
        let owner = &self.conns.get(&conn)?.owner;
        match kind_of(uri)? {
            Kind::Root | Kind::Telemetry => Some(1),
            Kind::Session => self
                .sessions
                .get(uri)
                .filter(|s| &s.owner == owner && s.parent.is_none())
                .map(|s| s.inc),
            Kind::Chat => {
                let chat = self.chats.get(uri)?;
                (self.channel_owner(uri) == Some(owner) && self.chat_is_open(uri))
                    .then_some(chat.inc)
            }
            Kind::Automations => self.runs_automations().then_some(1),
            Kind::AutomationRun => self
                .run_entry(uri)
                .filter(|(whose, _, _)| *whose == owner)
                .map(|(_, inc, _)| inc),
            Kind::Annotations => self
                .annotated(uri)
                .filter(|s| &s.owner == owner)
                .map(|s| s.inc),
            // Each watch has a URI of its own, so there is only one.
            Kind::Watch => (self.channel_owner(uri) == Some(owner)).then_some(1),
            Kind::Terminal => self
                .terminals
                .get(uri)
                .filter(|t| &t.owner == owner)
                .map(|t| t.inc),
            Kind::Changeset => self
                .changesets
                .get(uri)
                .filter(|c| &c.owner == owner)
                .map(|c| c.inc),
            Kind::Canvas => self
                .canvases
                .get(uri)
                .filter(|c| &c.owner == owner)
                .map(|c| c.inc),
        }
    }

    fn next_inc(&mut self) -> u64 {
        self.inc += 1;
        self.inc
    }

    // ── Lifecycle commands ─────────────────────────────────────────────

    fn bind_client(&mut self, conn: ConnId, client_id: &str) -> Option<ClientKey> {
        let owner = self.conns.get(&conn)?.owner.clone();
        let key = (owner, client_id.to_owned());
        self.touch += 1;
        let touch = self.touch;
        if !self.clients.contains_key(&key) && self.clients.len() >= self.limits.client_records {
            let victim = self
                .clients
                .iter()
                .filter(|(_, r)| r.conn.is_none() && !r.grace_pending)
                .min_by_key(|(_, r)| r.last_use)
                .map(|(k, _)| k.clone());
            if let Some(victim) = victim {
                self.clients.remove(&victim);
            }
        }
        let dedupe = self.limits.dedupe_window;
        let record = self
            .clients
            .entry(key.clone())
            .or_insert_with(|| ClientRecord {
                conn: None,
                subs: HashMap::new(),
                dedupe: DedupeWindow::new(dedupe),
                generation: 0,
                grace_pending: false,
                last_use: touch,
            });
        record.last_use = touch;
        record.generation += 1;
        let old = record.conn.replace(conn);
        if let Some(old) = old.filter(|old| *old != conn) {
            // The same client connected again; the older socket is superseded.
            if let Some(entry) = self.conns.remove(&old) {
                self.drop_subscriptions(old, &entry.subs);
            }
        }
        if let Some(entry) = self.conns.get_mut(&conn) {
            entry.client_id = Some(client_id.to_owned());
        }
        Some(key)
    }

    pub(super) fn initialize(
        &mut self,
        conn: ConnId,
        client_id: &str,
        version: &str,
        initial: &[String],
    ) -> Result<Value, RpcError> {
        if self.is_ready(conn) {
            return Err(rpc_error(
                rpc_codes::INVALID_REQUEST,
                "connection is already initialized",
            ));
        }
        if client_id.is_empty() {
            return Err(rpc_error(rpc_codes::INVALID_PARAMS, "clientId is required"));
        }
        telemetry::check(initial)?;
        let key = self
            .bind_client(conn, client_id)
            .ok_or_else(|| rpc_error(rpc_codes::INTERNAL_ERROR, "connection closed"))?;
        // A client that initializes holds nothing from earlier connections.
        if let Some(record) = self.clients.get_mut(&key) {
            record.subs.clear();
            record.dedupe = DedupeWindow::new(self.limits.dedupe_window);
        }
        let initial = unique(initial);
        // Starting over also ends the client's presence where it no longer
        // subscribes, as a reconnect that omits a session does.
        self.end_presence_except(&key.0, client_id, &initial);
        let snapshots: Vec<Value> = initial
            .into_iter()
            .filter_map(|uri| self.subscribe(conn, &uri, None))
            .collect();
        let mut result = json!({
            "protocolVersion": version,
            "serverSeq": self.seq,
            "serverInfo": {"name": "labby-agent-host", "version": env!("CARGO_PKG_VERSION")},
            "snapshots": snapshots,
            "completionTriggerCharacters": ["/", "@"],
            "tcpConnections": {},
            "telemetry": telemetry::capabilities(),
            "multipleChatProviders": {},
        });
        if self.runs_automations() {
            result["automations"] = json!({
                "create": {},
                "schedules": {},
                "runCancellation": {},
                "runHistoryLimit": super::automations::RUN_HISTORY_LIMIT,
            });
        }
        Ok(result)
    }

    pub(super) fn reconnect(
        &mut self,
        conn: ConnId,
        client_id: &str,
        last_seen: i64,
        subscriptions: &[String],
        windows: Option<&ChannelDeliveryResumeOptions>,
    ) -> Result<Value, RpcError> {
        if self.is_ready(conn) {
            return Err(rpc_error(
                rpc_codes::INVALID_REQUEST,
                "connection is already initialized",
            ));
        }
        if client_id.is_empty() {
            return Err(rpc_error(rpc_codes::INVALID_PARAMS, "clientId is required"));
        }
        telemetry::check(subscriptions)?;
        let subs = unique(subscriptions);
        let offers = windows
            .map(|windows| resume_offers(windows, &subs))
            .transpose()?;
        let owner = self.owner_of(conn).unwrap_or_else(|| OwnerId::new(""));
        self.refresh_models(&owner);
        let key = (owner, client_id.to_owned());
        let known = self.clients.contains_key(&key);
        self.bind_client(conn, client_id)
            .ok_or_else(|| rpc_error(rpc_codes::INTERNAL_ERROR, "connection closed"))?;
        let last = u64::try_from(last_seen).unwrap_or(0);
        // Replay is only safe when this process knows the client and its
        // subscriptions, issued the position, and still holds every action
        // after each channel's floor.
        let mut replay = known && last <= self.seq;
        let mut floors = HashMap::new();
        let mut replayed = Vec::new();
        let mut missing = Vec::new();
        let mut live = Vec::new();
        let old = self
            .clients
            .get(&key)
            .map(|r| r.subs.clone())
            .unwrap_or_default();
        for uri in &subs {
            let Some(inc) = self.visible_inc(conn, uri) else {
                missing.push(uri.clone());
                continue;
            };
            match offers.as_ref().and_then(|offers| offers.get(uri)) {
                // It recovers by itself, whatever the others do.
                Some(Some(_)) => continue,
                Some(None) => {
                    missing.push(uri.clone());
                    continue;
                }
                None => {}
            }
            // It has nothing to replay and no state.
            if kind_of(uri) == Some(Kind::Telemetry) {
                live.push(uri);
                continue;
            }
            match old.get(uri) {
                // Pages are not kept for replay.
                Some(info) if info.inc == inc && info.turns.is_none() => {
                    let floor = last.max(info.floor);
                    replay &= !info.windowed
                        && self.ring.covers(floor)
                        && !self.missed_terminals(&key.0, uri, floor)
                        && !self.missed_changeset(uri, floor);
                    floors.insert(automations::ring_key(&key.0, uri), floor);
                    replayed.push(uri.clone());
                }
                _ => replay = false,
            }
        }
        if let Some(record) = self.clients.get_mut(&key) {
            record.subs.clear();
        }
        let mut result = if replay {
            for uri in live {
                self.subscribe(conn, uri, None);
            }
            for uri in &replayed {
                self.add_subscriber(conn, uri);
                self.read_unread(uri);
                if let (Some(record), Some(info)) = (self.clients.get_mut(&key), old.get(uri)) {
                    record.subs.insert(uri.clone(), *info);
                }
            }
            let mut actions: Vec<Value> = self
                .ring
                .since(&floors)
                .iter()
                .filter_map(|text| serde_json::from_str(text).ok())
                .collect();
            let root = floors.get(ahp_types::common::ROOT_RESOURCE_URI);
            let own = root.map(|floor| self.missed_of_root(&key.0, *floor));
            for (seq, envelope) in own.into_iter().flatten() {
                // The ring is every owner's, so it does not hold this one's
                // count or models. The last one replaces those before it.
                let at = actions.partition_point(|a| a["serverSeq"].as_u64() < Some(seq));
                actions.insert(at, envelope);
            }
            json!({"type": "replay", "actions": actions, "missing": missing})
        } else {
            let ordinary = |uri: &&String| {
                offers
                    .as_ref()
                    .is_none_or(|offers| !offers.contains_key(*uri))
            };
            let snapshots: Vec<Value> = subs
                .iter()
                .filter(ordinary)
                .filter_map(|uri| {
                    let turns = old.get(uri).and_then(|info| info.turns);
                    self.subscribe(conn, uri, turns)
                })
                .collect();
            json!({"type": "snapshot", "snapshots": snapshots})
        };
        if let Some(offers) = offers {
            let old = if known { old } else { HashMap::new() };
            let kept: Vec<Value> = offers
                .into_iter()
                .filter_map(|(uri, offer)| self.resume_window(conn, &uri, offer?, old.get(&uri)))
                .collect();
            result["windows"] = json!({"items": kept});
        }
        // A reconnect that omits a session ends the client's presence there.
        self.end_presence_except(&key.0, client_id, &subs);
        Ok(result)
    }

    /// End a client's active-client presence in every session of `owner`
    /// that `listed` does not name.
    fn end_presence_except(&mut self, owner: &OwnerId, client_id: &str, listed: &[String]) {
        let stale: Vec<String> = self
            .sessions
            .iter()
            .filter(|(uri, s)| {
                &s.owner == owner && !listed.contains(uri) && is_active_client(&s.state, client_id)
            })
            .map(|(uri, _)| uri.clone())
            .collect();
        for uri in stale {
            self.remove_active_client(&uri, client_id);
        }
    }

    fn add_subscriber(&mut self, conn: ConnId, uri: &str) {
        if let Some(set) = self.subscribers_mut(uri) {
            set.insert(conn);
            if let Some(entry) = self.conns.get_mut(&conn) {
                entry.subs.insert(uri.to_owned());
            }
        }
    }

    /// Subscribe `conn` to `uri` and return the snapshot, or `None` when the
    /// channel does not exist for this connection. That of a chat has only the
    /// newest `turns`, if given.
    pub(super) fn subscribe(
        &mut self,
        conn: ConnId,
        uri: &str,
        turns: Option<usize>,
    ) -> Option<Value> {
        let inc = self.visible_inc(conn, uri)?;
        if kind_of(uri) == Some(Kind::Root)
            && let Some(owner) = self.owner_of(conn)
        {
            self.refresh_models(&owner);
        }
        self.add_subscriber(conn, uri);
        let state = match kind_of(uri)? {
            Kind::Root => to_value(&self.root_for(&self.owner_of(conn)?)),
            Kind::Telemetry => json!({}),
            Kind::Session => {
                let entry = self.sessions.get(uri)?;
                let mut state = to_value(&entry.state);
                // No action changes it, so it is not part of the kept state.
                state["annotations"] = annotations::summary(uri, entry);
                state
            }
            Kind::Chat => {
                let chat = self.chats.get_mut(uri)?;
                chat.views.remove(&conn);
                match turns {
                    None => to_value(&chat.state),
                    Some(page) => {
                        let hidden = chat.state.turns.len().saturating_sub(page);
                        let mut view = View { page, hidden: None };
                        view.hide(&chat.state.turns, hidden);
                        let mut shown = chat.state.clone();
                        shown.turns.drain(..hidden);
                        shown.turns_next_cursor.clone_from(&view.hidden);
                        chat.views.insert(conn, view);
                        to_value(&shown)
                    }
                }
            }
            Kind::Automations => {
                let owner = self.owner_of(conn)?;
                to_value(self.catalogue(&owner))
            }
            Kind::AutomationRun => to_value(self.run_entry(uri)?.2),
            Kind::Annotations => annotations::snapshot(self.annotated(uri)?),
            Kind::Watch => {
                // Its actions are not kept for replay, so the client's record
                // leaves it out and a reconnect takes a snapshot.
                let watch = self.watches.get_mut(uri)?;
                watch.subscribed = true;
                return Some(json!({
                    "resource": uri, "state": watch.state, "fromSeq": self.seq,
                }));
            }
            Kind::Terminal => to_value(&self.terminals.get(uri)?.state),
            Kind::Changeset => to_value(&self.changesets.get(uri)?.state),
            Kind::Canvas => to_value(&self.canvases.get(uri)?.state),
        };
        let floor = self.seq;
        if let Some(key) = self.client_key(conn)
            && let Some(record) = self.clients.get_mut(&key)
        {
            let windowed = record.subs.get(uri).is_some_and(|old| old.windowed);
            let info = SubInfo {
                inc,
                floor,
                windowed,
                // Another channel has no turns to ask for.
                turns: turns.filter(|_| kind_of(uri) == Some(Kind::Chat)),
            };
            record.subs.insert(uri.to_owned(), info);
        }
        self.read_unread(uri);
        Some(json!({"resource": uri, "state": state, "fromSeq": floor}))
    }

    /// Send `conn` the next older page of a chat it has the newest turns of.
    pub(super) fn fetch_turns(
        &mut self,
        conn: ConnId,
        uri: &str,
        cursor: Option<&str>,
    ) -> Result<(), RpcError> {
        self.visible_inc(conn, uri).ok_or_else(|| not_found(uri))?;
        let unknown = || rpc_error(rpc_codes::INVALID_PARAMS, "unknown cursor");
        let view = self.chats.get(uri).and_then(|chat| {
            let view = chat.views.get(&conn)?;
            Some((view, view.hides(&chat.state.turns)))
        });
        let Some((view, hidden)) = view else {
            // It has them all.
            return cursor.map_or(Ok(()), |_| Err(unknown()));
        };
        if cursor.is_some() && cursor != view.hidden.as_deref() {
            return Err(unknown());
        }
        let page = if view.page == 0 {
            TURNS_PAGE
        } else {
            view.page
        };
        if hidden > 0 {
            self.show_turns(conn, uri, hidden.saturating_sub(page));
        }
        Ok(())
    }

    /// Send `conn` the turns of a chat that it does not have, but for the first
    /// `hidden`.
    fn show_turns(&mut self, conn: ConnId, uri: &str, hidden: usize) {
        let Some(chat) = self.chats.get_mut(uri) else {
            return;
        };
        let turns = &chat.state.turns;
        let Some(view) = chat.views.get_mut(&conn) else {
            return;
        };
        let shown = turns.get(hidden..view.hides(turns)).unwrap_or_default();
        let shown = shown.to_vec();
        view.hide(turns, hidden);
        let loaded = json!({
            "type": "chat/turnsLoaded",
            "turns": shown,
            "turnsNextCursor": view.hidden,
        });
        // Only this subscriber misses them, so it is not kept for replay.
        self.seq += 1;
        let envelope =
            json!({"channel": uri, "action": to_value(&action(loaded)), "serverSeq": self.seq});
        self.send_on(conn, uri, notification("action", envelope), None);
    }

    /// Before an action that names a turn: send it to the subscribers that do
    /// not have it, with those below it. Their state could not follow.
    fn show_named(&mut self, uri: &str, action: &Value) {
        let Some(chat) = self.chats.get(uri).filter(|chat| !chat.views.is_empty()) else {
            return;
        };
        let turns = &chat.state.turns;
        let named = action["turnId"].as_str();
        let Some(at) = named.and_then(|id| turns.iter().position(|turn| turn.id == id)) else {
            return;
        };
        let views = chat.views.iter();
        let missing = views.filter(|(_, view)| at < view.hides(turns));
        let missing: Vec<ConnId> = missing.map(|(conn, _)| *conn).collect();
        for conn in missing {
            self.show_turns(conn, uri, at);
        }
    }

    /// A client opened `uri`. Have the history read if that is a chat whose
    /// history is still only at its agent. Listing or following sessions
    /// starts nothing, since only a chat's channel shows messages.
    fn read_unread(&mut self, uri: &str) {
        let Some(session) = self.chats.get(uri).map(|chat| chat.session.clone()) else {
            return;
        };
        if let Some(entry) = self.sessions.get_mut(&session)
            && entry.unread
            && !entry.reading
        {
            entry.reading = true;
            self.enqueue(&session, Job::ReadHistory(None));
        }
    }

    /// The earlier turns of `chat` came. Clients of its session need not say any
    /// more that it has some.
    fn history_shown(&mut self, chat: &str) {
        let Some(uri) = self.session_of(chat) else {
            return;
        };
        let state = &self.sessions[&uri].state;
        let marked =
            |meta: &Map<String, Value>| meta.contains_key(HISTORY_UNREAD) || notices::unread(meta);
        if state.default_chat.as_deref() == Some(chat) && state.meta.as_ref().is_some_and(marked) {
            let told = self.update_meta(&uri, |meta| {
                meta.remove(HISTORY_UNREAD);
                notices::reading(meta);
            });
            if let Err(error) = told {
                tracing::debug!(surface = "agent_host", error, "session metadata skipped");
            }
        }
    }

    fn client_key(&self, conn: ConnId) -> Option<ClientKey> {
        let entry = self.conns.get(&conn)?;
        Some((entry.owner.clone(), entry.client_id.clone()?))
    }

    pub(super) fn unsubscribe(&mut self, conn: ConnId, uri: &str) {
        if self.unsubscribe_tcp(conn, uri) {
            return;
        }
        let Some(entry) = self.conns.get_mut(&conn) else {
            return;
        };
        if !entry.subs.remove(uri) {
            entry.windows.cancel_finish(uri);
            return;
        }
        entry.windows.close(uri);
        entry.incoming.remove(uri);
        let client_id = entry.client_id.clone();
        self.drop_subscriber(conn, uri);
        if let Some(key) = self.client_key(conn)
            && let Some(record) = self.clients.get_mut(&key)
        {
            record.subs.remove(uri);
        }
        self.release_watches(None);
        if let Some(client_id) = client_id
            && self.sessions.contains_key(uri)
        {
            self.remove_active_client(uri, &client_id);
        }
    }

    /// The grace period after a disconnect ended without a reconnect.
    pub(super) fn grace_expired(&mut self, key: &ClientKeyRef, generation: u64) {
        let ClientKeyRef((owner, client_id)) = key;
        let Some(record) = self.clients.get_mut(&(owner.clone(), client_id.clone())) else {
            return;
        };
        let current = record.conn.is_none() && record.generation == generation;
        if record.generation == generation {
            record.grace_pending = false;
        }
        if !current {
            return;
        }
        let uris: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, s)| &s.owner == owner && is_active_client(&s.state, client_id))
            .map(|(uri, _)| uri.clone())
            .collect();
        for uri in uris {
            self.remove_active_client(&uri, client_id);
        }
    }

    // ── Sessions and chats ─────────────────────────────────────────────

    /// Add a session entry with one default chat. The caller runs the
    /// returned job queue. With a parent it is one of that session's chats.
    #[allow(clippy::too_many_arguments)]
    fn insert_session(
        &mut self,
        uri: &str,
        owner: OwnerId,
        provider: ProviderKind,
        state: SessionState,
        created_at: String,
        modified_at: String,
        record: Option<SessionRecord>,
        extras: SessionExtras,
    ) -> mpsc::UnboundedReceiver<Box<Job>> {
        let (jobs, receiver) = mpsc::unbounded_channel();
        let id = SessionId::new(session_id_of(uri).unwrap_or(uri));
        let chat = |chat_uri: String| ChatState {
            resource: chat_uri,
            title: String::new(),
            status: STATUS_IDLE,
            activity: None,
            modified_at,
            changes: None,
            origin: None,
            movable: None,
            interactivity: None,
            provider: None,
            // Those it chose, if it chose some of its session's.
            working_directories: Some(extras.chat_directories.clone())
                .filter(|own| !own.is_empty()),
            changesets: None,
            background_work: None,
            canvases: None,
            config: None,
            turns: Vec::new(),
            turns_next_cursor: None,
            active_turn: None,
            steering_message: None,
            queued_messages: None,
            draft: None,
            meta: None,
        };
        let inc = self.next_inc();
        // None once a client closed its first chat.
        if let Some(chat_uri) = state.default_chat.clone() {
            let chat_inc = self.next_inc();
            self.chats.insert(
                chat_uri.clone(),
                ChatEntry {
                    inc: chat_inc,
                    session: uri.to_owned(),
                    state: chat(chat_uri),
                    subs: HashSet::new(),
                    views: HashMap::new(),
                    cancellable: false,
                    held: false,
                    taken: Vec::new(),
                    told: telemetry::Told::default(),
                    doing: doing::Told::default(),
                    arrived: None,
                    changed: None,
                    turn: None,
                },
            );
        }
        self.sessions.insert(
            uri.to_owned(),
            SessionEntry {
                id,
                owner,
                provider,
                inc,
                parent: extras.parent.clone(),
                state,
                created_at,
                subs: HashSet::new(),
                annotation_subs: HashSet::new(),
                progress: None,
                published: Value::Null,
                attached: false,
                reopens: true,
                exits: 0,
                began: Instant::now(),
                detaching: false,
                unread: false,
                reading: false,
                kept_settings: None,
                last_activity: Instant::now(),
                record,
                extras,
                extras_queued: false,
                told: crate::remembered::Told::default(),
                draft_unsaved: false,
                extras_unread: false,
                extras_unsaved: false,
                plugins: HashMap::new(),
                plugin_offers: HashMap::new(),
                copying_plugins: Arc::default(),
                plugins_given: Vec::new(),
                library_off: BTreeSet::new(),
                library_options: Map::new(),
                signed_in: None,
                own_server: None,
                agent_folder: None,
                renamed: None,
                renaming: false,
                agent_title: None,
                rewinding: false,
                partial: false,
                past_use: Vec::new(),
                deleting: false,
                moving: false,
                reopening: 0,
                cuts: Cuts::default(),
                lost: BTreeMap::new(),
                held: None,
                unanswered: None,
                unsaved: Unsaved::default(),
                jobs,
                here: watch::Sender::new(()),
            },
        );
        self.announce(uri);
        receiver
    }

    /// Tell clients of a session that is new to them.
    fn announce(&mut self, uri: &str) {
        let summary = self.session_summary(uri);
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.published = summary.clone();
        }
        self.notify_root_owner(
            uri,
            "root/sessionAdded",
            json!({"channel": ahp_types::common::ROOT_RESOURCE_URI, "summary": summary}),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn create_session(
        &mut self,
        conn: ConnId,
        uri: &str,
        provider: ProviderKind,
        working_directories: Vec<String>,
        active_client: Option<Value>,
        extras: SessionExtras,
        runs_under: Option<&AccountId>,
        job: Job,
    ) -> Result<mpsc::UnboundedReceiver<Box<Job>>, RpcError> {
        if kind_of(uri) != Some(Kind::Session) {
            return Err(rpc_error(
                rpc_codes::INVALID_PARAMS,
                "channel must be an ahp-session URI",
            ));
        }
        if self.sessions.contains_key(uri) || self.disposing.contains(uri) {
            return Err(rpc_error(
                ahp_codes::SESSION_ALREADY_EXISTS,
                format!("session already exists: {uri}"),
            ));
        }
        let owner = self
            .owner_of(conn)
            .ok_or_else(|| rpc_error(rpc_codes::INTERNAL_ERROR, "connection closed"))?;
        self.need_sign_in(&owner, provider)?;
        // Checked under this lock, as `resume_is_free` checks the index.
        let resuming = match &job {
            Job::Create { resume, .. } => resume.clone(),
            _ => None,
        };
        let resuming = resuming.map(|id| (provider, id));
        if let Some(key) = &resuming
            && let Some((held, holder)) = self.resumed.get(key)
        {
            return Err(super::server::resume_refused(
                &key.1,
                held,
                *holder == owner,
            ));
        }
        if let Some(key) = resuming {
            self.resumed.insert(key, (uri.to_owned(), owner.clone()));
        }
        let jobs = self.open_session(
            owner,
            uri,
            provider,
            working_directories,
            active_client,
            extras,
            runs_under,
            job,
        );
        self.list_plugins(uri);
        Ok(jobs)
    }

    /// Add a new session and have its agent started, as it seems under the
    /// account `runs_under`. The caller runs the returned job queue.
    #[allow(clippy::too_many_arguments)]
    fn open_session(
        &mut self,
        owner: OwnerId,
        uri: &str,
        provider: ProviderKind,
        working_directories: Vec<String>,
        active_client: Option<Value>,
        extras: SessionExtras,
        runs_under: Option<&AccountId>,
        job: Job,
    ) -> mpsc::UnboundedReceiver<Box<Job>> {
        let created_at = now();
        let chat_uri = dispatchable::new_chat_uri();
        let mut state = session_state(
            provider,
            SessionLifecycle::Creating,
            working_directories,
            active_client.into_iter().collect(),
            chat_uri,
            &created_at,
        );
        // `session/configChanged` changes only a config that is there, and no
        // action brings a schema. So a client that follows the start has the one
        // `resolveSessionConfig` shows for the agent, and gets the values with it.
        let mut config = crate::map::config::empty();
        config.schema.properties = self.offered_settings(&owner, provider, runs_under);
        state.config = Some(config);
        state.origin = session_origin(&extras);
        let modified_at = created_at.clone();
        let receiver = self.insert_session(
            uri,
            owner.clone(),
            provider,
            state,
            created_at,
            modified_at,
            None,
            extras,
        );
        self.publish_session_count(&owner);
        self.sync_changesets(uri, false);
        self.enqueue(uri, job);
        receiver
    }

    /// Add sessions from the index that this process does not hold yet, ready
    /// and without an adapter; the first turn resumes them.
    pub(super) fn hydrate(
        &mut self,
        mut records: Vec<(SessionRecord, SessionExtras)>,
    ) -> Vec<(String, mpsc::UnboundedReceiver<Box<Job>>)> {
        let mut queues = Vec::new();
        let mut owners = HashSet::new();
        self.settle_parents(&mut records);
        // A session comes before its other chats.
        records.sort_by_key(|(_, extras)| extras.parent.is_some());
        for (record, mut extras) in records {
            extras.read_only = record.read_only;
            let uri = dispatchable::session_uri(record.id.as_str());
            if self.sessions.contains_key(&uri)
                || self.disposing.contains(&uri)
                || kind_of(&uri) != Some(Kind::Session)
            {
                continue;
            }
            let dirs = record
                .working_directories
                .iter()
                .map(|path| dispatchable::file_uri(path))
                .collect();
            let created_at = record.created_at.to_string();
            // Restored sessions sort by their last change, not their creation.
            let modified_at = record.updated_at.to_string();
            // One whose session is gone goes on as a session of its own.
            extras.parent.take_if(|parent| {
                self.sessions
                    .get(parent)
                    .is_none_or(|session| session.owner != record.owner)
            });
            let chat = extras.chat.clone();
            let chat = chat
                .filter(|chat| kind_of(chat) == Some(Kind::Chat) && !self.chats.contains_key(chat));
            let mut state = session_state(
                record.provider,
                SessionLifecycle::Ready,
                dirs,
                Vec::new(),
                chat.unwrap_or_else(dispatchable::new_chat_uri),
                &modified_at,
            );
            state.title = record.title.clone().unwrap_or_default();
            state.origin = session_origin(&extras);
            state.meta = shown_account(&record)
                .map(|account| Map::from_iter([(ACCOUNT_KEY.to_owned(), account)]));
            if extras.first_closed {
                state.chats.clear();
                state.default_chat = None;
            }
            if extras.archived {
                state.status |= ahp_types::state::SessionStatus::IsArchived.0;
            }
            let owner = record.owner.clone();
            let provider = record.provider;
            owners.insert(owner.clone());
            let jobs = self.insert_session(
                &uri,
                owner,
                provider,
                state,
                created_at,
                modified_at,
                Some(record),
                extras.clone(),
            );
            self.restore_waiting(&uri);
            if extras.origin.is_some() {
                self.dress_chat(&uri, &extras);
            }
            let servers = self.servers(&uri, &extras, &self.next_servers(&extras));
            if let Some(entry) = self.sessions.get_mut(&uri) {
                entry.state.customizations = serde_json::from_value(servers).ok();
                // One with no message yet has no history.
                entry.unread = !extras.unprompted
                    && entry
                        .record
                        .as_ref()
                        .is_some_and(|record| record.provider_session_id.is_some());
                entry.partial = entry.unread;
                if entry.unread {
                    let meta = entry.state.meta.get_or_insert_default();
                    meta.insert(HISTORY_UNREAD.to_owned(), json!(true));
                }
                // What the agent listed last time, with what it has confirmed
                // since; its next start says what it offers now.
                let extras = &entry.extras;
                entry.state.config = extras.config.clone().map(|mut config| {
                    for (key, value) in &extras.settings {
                        if config.schema.properties.contains_key(key) {
                            config.values.insert(key.clone(), value.clone());
                        }
                    }
                    config
                });
                // One a client gave replaced another.
                entry.agent_title = extras
                    .replaced_title
                    .is_none()
                    .then(|| entry.state.title.clone())
                    .filter(|title| !title.is_empty());
            }
            self.sync_changesets(&uri, false);
            // Its agent stopped with an earlier Labby, before it was told.
            self.settle_archive(&uri);
            queues.push((uri, jobs));
        }
        let restored: Vec<String> = queues.iter().map(|(uri, _)| uri.clone()).collect();
        self.list_restored(&restored);
        for owner in owners {
            self.publish_session_count(&owner);
        }
        queues
    }

    pub(super) fn finish_create(
        &mut self,
        uri: &str,
        outcome: Result<SessionRecord, super::NotStarted>,
    ) {
        if outcome.is_err() {
            // Nothing runs it, so it may be resumed again.
            self.resumed.retain(|_, (held, _)| held != uri);
        }
        let Some(entry) = self.sessions.get(uri) else {
            return;
        };
        if outcome.is_err() && entry.parent.is_some() {
            // Nobody has seen the chat, and `createChat` says why.
            drop(self.dispose(uri));
            return;
        }
        self.end_progress(uri);
        match outcome {
            Ok(record) => {
                if let Some(entry) = self.sessions.get_mut(uri) {
                    // `attached` is already right: the agent may have exited
                    // since it attached, and the next message then resumes it.
                    entry.record = Some(record);
                    entry.last_activity = Instant::now();
                }
                self.show_account(uri);
                // A client may have changed them meanwhile.
                self.sync_changesets(uri, true);
                self.commit_internal(uri, action(json!({"type": "session/ready"})));
            }
            Err(failed) => {
                self.commit_internal(
                    uri,
                    action(json!({
                        "type": "session/creationFailed",
                        "error": {
                            "errorType": if failed.held_elsewhere {
                                super::HELD_ELSEWHERE
                            } else {
                                "creationFailed"
                            },
                            "message": failed.message,
                        },
                    })),
                );
                if self.is_for_run(uri) {
                    // The run says why. Without a person to delete them, the
                    // sessions of one that keeps failing would pile up.
                    drop(self.dispose(uri));
                }
            }
        }
    }

    /// Tell the client that asked that its session's agent is starting. How
    /// long that takes, a download included, is not known.
    pub(super) fn start_progress(&mut self, conn: ConnId, uri: &str, token: String) {
        let params =
            json!({"progressToken": token, "progress": 0, "message": "Starting the agent"});
        let Some(asked) = self.client_key(conn).map(|key| (key, token)) else {
            return;
        };
        // A token stands for one start at a time, and ends once.
        let taken = |entry: &SessionEntry| entry.progress.as_ref() == Some(&asked);
        if self.sessions.values().any(taken) {
            return;
        }
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.progress = Some(asked);
            self.progress(conn, params);
        }
    }

    /// The start is over, whether or not it worked.
    fn end_progress(&mut self, uri: &str) {
        let entry = self.sessions.get_mut(uri);
        if let Some((client, token)) = entry.and_then(|entry| entry.progress.take())
            // The one it has now: it may have reconnected.
            && let Some(conn) = self.clients.get(&client).and_then(|client| client.conn)
        {
            let params = json!({"progressToken": token, "progress": 1, "total": 1});
            self.progress(conn, params);
        }
    }

    fn progress(&mut self, conn: ConnId, mut params: Value) {
        let root = ahp_types::common::ROOT_RESOURCE_URI;
        params["channel"] = json!(root);
        self.send_on(conn, root, notification("root/progress", params), None);
    }

    /// Where a new session of this client branches off its session `uri`: at
    /// the listed position `cursor`, or with all of it.
    pub(super) fn fork_source(
        &self,
        conn: ConnId,
        uri: &str,
        cursor: Option<String>,
        instructed: Option<&str>,
    ) -> Result<ForkSource, RpcError> {
        if kind_of(uri) != Some(Kind::Session) || self.visible_inc(conn, uri).is_none() {
            return Err(not_found(uri));
        }
        self.fork_point(uri, cursor, instructed)
    }

    /// Where a copy of the agent's session of entry `uri` branches off.
    fn fork_point(
        &self,
        uri: &str,
        cursor: Option<String>,
        instructed: Option<&str>,
    ) -> Result<ForkSource, RpcError> {
        let entry = &self.sessions[uri];
        if entry.rewinding {
            // The copy would have what the client has just cut.
            return Err(rpc_error(
                ahp_codes::CONFLICT,
                "the agent is still going back in the session to fork",
            ));
        }
        let record = entry.record.as_ref();
        let Some((record, provider_session_id)) =
            record.and_then(|record| Some((record, record.provider_session_id.clone()?)))
        else {
            return Err(rpc_error(
                rpc_codes::INVALID_REQUEST,
                "the session to fork has not started yet",
            ));
        };
        let mut extras = entry.extras.clone();
        if let Some(id) = &cursor {
            let listed = entry
                .state
                .meta
                .as_ref()
                .and_then(|meta| meta.get(crate::map::CURSORS_KEY))
                .and_then(Value::as_array);
            let point = listed.into_iter().flatten().find(|listed| {
                listed["cursorId"] == json!(id)
                    && listed["chat"] == json!(entry.state.default_chat)
                    && listed["capabilities"]["fork"].is_object()
            });
            let Some(point) = point else {
                return Err(rpc_error(
                    rpc_codes::INVALID_PARAMS,
                    "the agent does not offer a fork at this cursor",
                ));
            };
            let chat = entry.state.default_chat.as_deref();
            let chat = chat.and_then(|chat| self.chats.get(chat));
            extras.instructions_delivered &=
                chat.is_some_and(|chat| has_instructions(&chat.state, point, instructed));
        }
        Ok(ForkSource {
            provider: entry.provider,
            account: record.account.clone(),
            directories: entry.state.working_directories.clone().unwrap_or_default(),
            extras,
            point: ForkPoint {
                provider_session_id,
                cursor_id: cursor,
            },
        })
    }

    /// What a client deletes with a session: for the agent of each other chat
    /// and then its own, the entry and its index row, or `None` for one that
    /// never got as far as an agent.
    pub(super) fn deletable(
        &mut self,
        conn: ConnId,
        uri: &str,
    ) -> Result<Vec<(String, u64, Option<SessionRecord>)>, RpcError> {
        self.visible_inc(conn, uri)
            .filter(|_| kind_of(uri) == Some(Kind::Session))
            .ok_or_else(|| not_found(uri))?;
        if self.sessions[uri].state.lifecycle == SessionLifecycle::Creating {
            return Err(rpc_error(
                rpc_codes::INVALID_REQUEST,
                "session is not ready",
            ));
        }
        if self.sessions[uri].deleting {
            // One that fails must not say that the other has ended.
            return Err(chats::being_deleted());
        }
        let mut entries = self.children(uri);
        let starts = |uri: &String| self.sessions[uri].record.is_none();
        if entries.iter().any(starts) {
            return Err(rpc_error(
                rpc_codes::INVALID_REQUEST,
                "a chat of the session is still starting",
            ));
        }
        entries.push(uri.to_owned());
        if entries.iter().any(|uri| self.sessions[uri].rewinding) {
            // It may go on in another session of its agent.
            return Err(rpc_error(
                ahp_codes::CONFLICT,
                "the agent is still going back in the session to delete",
            ));
        }
        if entries.iter().any(|uri| self.sessions[uri].moving) {
            return Err(rpc_error(
                ahp_codes::CONFLICT,
                "the session to delete is moving to another account; try again in a moment",
            ));
        }
        if entries.iter().any(|uri| self.sessions[uri].reopening > 0) {
            return Err(rpc_error(
                ahp_codes::CONFLICT,
                "the agent still restarts for a change of the session to delete; try again once it runs",
            ));
        }
        self.set_deleting(uri, true);
        Ok(entries
            .into_iter()
            .map(|uri| {
                let entry = &self.sessions[&uri];
                let (inc, record) = (entry.inc, entry.record.clone());
                (uri, inc, record)
            })
            .collect())
    }

    /// Have no client delete the session at `uri` while it moves from `account`.
    /// `None` when it cannot move, or not from there.
    pub(super) fn begin_move(&mut self, uri: &str, account: &AccountId) -> Option<SessionRecord> {
        let entry = self.sessions.get_mut(uri)?;
        let record = entry.record.clone()?;
        let can = entry.reopens && !entry.rewinding && !entry.deleting;
        entry.moving = can && record.account.as_ref() == Some(account);
        entry.moving.then_some(record)
    }

    pub(super) fn end_move(&mut self, uri: &str) {
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.moving = false;
        }
    }

    /// A client's delete goes to the agents, or came back. A cut meanwhile would
    /// go on in a session that the delete does not reach.
    pub(super) fn set_deleting(&mut self, uri: &str, deleting: bool) {
        for (key, entry) in &mut self.sessions {
            if key == uri || entry.parent.as_deref() == Some(uri) {
                entry.deleting = deleting;
            }
        }
    }

    /// The session goes on in another one of its agent, which has to hear the
    /// title that shows, or its own takes that one's place.
    pub(super) fn title_again(&mut self, uri: &str) {
        if let Some(entry) = self.sessions.get_mut(uri)
            && !entry.state.title.is_empty()
        {
            entry.renamed = Some(entry.state.title.clone());
        }
    }

    /// Have the session start in a new one of its agent.
    pub(super) fn start_anew(&mut self, uri: &str) {
        if let Some(entry) = self.sessions.get_mut(uri)
            && let Some(record) = &mut entry.record
        {
            record.provider_session_id = None;
        }
    }

    /// Whether a stored session has no session of its agent, after a cut of all
    /// of it.
    pub(super) fn starts_anew(&self, uri: &str) -> bool {
        let entry = self.sessions.get(uri).filter(|entry| !entry.attached);
        let record = entry.and_then(|entry| entry.record.as_ref());
        record.is_some_and(|record| record.provider_session_id.is_none())
    }

    /// Whether the chat lacks history that the agent's session has.
    pub(super) fn set_partial(&mut self, uri: &str, partial: bool) {
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        if std::mem::replace(&mut entry.partial, partial) == partial {
            return;
        }
        // Fails only for a session that is gone.
        drop(self.update_meta(uri, |meta| {
            if partial {
                meta.insert(HISTORY_UNREAD.to_owned(), json!(true));
            } else {
                meta.remove(HISTORY_UNREAD);
            }
        }));
    }

    /// The agent deleted the session: remove it here too, also when the client
    /// that asked has gone since. `inc` says which session of that URI it was.
    pub(super) fn dispose_deleted(&mut self, uri: &str, inc: u64) {
        if self.sessions.get(uri).is_some_and(|entry| entry.inc == inc) {
            drop(self.dispose(uri));
        }
    }

    /// The title a client gave the session last and the agent has yet to hear,
    /// with the session's row and `inc`. The caller then tells the agent, and
    /// asks again for the same `inc` until there is none; `None` also when
    /// another caller does so already, or when no agent has the session.
    pub(super) fn take_rename(
        &mut self,
        uri: &str,
        inc: Option<u64>,
    ) -> Option<(u64, SessionRecord, String)> {
        let entry = self.sessions.get_mut(uri)?;
        if inc.map_or(entry.renaming, |inc| inc != entry.inc) {
            return None;
        }
        let record = entry.record.clone();
        let due = record.zip(entry.renamed.take());
        entry.renaming = due.is_some();
        due.map(|(record, title)| (entry.inc, record, title))
    }

    /// Whether the session of this URI is still the one `inc` says.
    pub(super) fn is_same(&self, uri: &str, inc: u64) -> bool {
        self.sessions.get(uri).is_some_and(|entry| entry.inc == inc)
    }

    /// The agent says the session's title. A client's own wins over one the
    /// agent gave before it, and over any while the agent is yet to be told. One
    /// from a replay can be from before it too.
    pub(super) fn agent_titled(&mut self, uri: &str, title: &str, replayed: bool) {
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        // How claude-agent-acp keeps in the chat's file that it is archived.
        let title = match entry.state.provider.as_str() {
            "claude" => title.strip_prefix("[archived] ").unwrap_or(title),
            _ => title,
        };
        if entry.state.title == title {
            self.agent_agrees(uri);
            return;
        }
        let replaced = &mut entry.extras.replaced_title;
        if replaced.as_deref() == Some(title) {
            return;
        }
        let unknown = replayed && replaced.as_deref() == Some("");
        let shown = !entry.renaming && entry.renamed.is_none() && !unknown;
        let kept = (!shown).then(|| title.to_owned());
        if *replaced != kept {
            *replaced = kept;
            self.enqueue(uri, Job::PersistExtras(None));
        }
        if shown {
            self.commit_internal(
                uri,
                action(json!({"type": "session/titleChanged", "title": title})),
            );
        }
    }

    /// The agent has the title that shows. What a client's title replaced stays
    /// replaced, but one the host has not heard of is a newer one from now on.
    fn agent_agrees(&mut self, uri: &str) {
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        entry.agent_title = Some(entry.state.title.clone());
        let replaced = &mut entry.extras.replaced_title;
        if replaced.as_deref() == Some("") {
            *replaced = None;
            self.enqueue(uri, Job::PersistExtras(None));
        }
    }

    pub(super) fn is_rewinding(&self, uri: &str) -> bool {
        self.sessions.get(uri).is_some_and(|entry| entry.rewinding)
    }

    /// Whether a client's title for the session is on its way to the agent, or
    /// waits for the agent to run.
    #[cfg(test)]
    pub(super) fn is_renaming(&self, uri: &str) -> bool {
        self.sessions
            .get(uri)
            .is_some_and(|entry| entry.renaming || entry.renamed.is_some())
    }

    /// The agent stored `title` as `stored`. Show that, unless the title has
    /// changed since.
    pub(super) fn show_stored_title(&mut self, uri: &str, inc: u64, title: &str, stored: &str) {
        let current = self.sessions.get(uri).is_some_and(|entry| {
            entry.inc == inc && entry.renamed.is_none() && entry.state.title == title
        });
        if !current {
            return;
        }
        if stored != title {
            self.commit_internal(
                uri,
                action(json!({"type": "session/titleChanged", "title": stored})),
            );
        }
        self.agent_agrees(uri);
    }

    /// Remove a session. The receivers hear whether its agents closed it, one
    /// for each chat's.
    pub(super) fn dispose_session(
        &mut self,
        conn: ConnId,
        uri: &str,
    ) -> Result<Vec<oneshot::Receiver<Result<(), String>>>, RpcError> {
        if kind_of(uri) != Some(Kind::Session) || self.visible_inc(conn, uri).is_none() {
            return Err(not_found(uri));
        }
        Ok(self.dispose(uri))
    }

    fn remove_session(&mut self, uri: &str) {
        let Some(entry) = self.sessions.get(uri) else {
            return;
        };
        let chats: Vec<String> = entry
            .state
            .chats
            .iter()
            .map(|c| c.resource.clone())
            .collect();
        for chat in chats {
            self.drop_chat(&chat);
        }
        self.end_progress(uri);
        self.close_changesets_of(uri);
        self.notify_root_owner(
            uri,
            "root/sessionRemoved",
            json!({"channel": ahp_types::common::ROOT_RESOURCE_URI, "session": uri}),
        );
        if let Some(entry) = self.sessions.remove(uri) {
            for conn in entry.subs {
                if let Some(c) = self.conns.get_mut(&conn) {
                    c.forget(uri);
                }
            }
            for conn in entry.annotation_subs {
                if let Some(c) = self.conns.get_mut(&conn) {
                    c.forget(&dispatchable::annotations_uri(uri));
                }
            }
            if entry.parent.is_none() {
                self.publish_session_count(&entry.owner);
                self.forget_folders(&entry.owner);
            }
        }
        self.release_watches(None);
    }

    fn drop_chat(&mut self, uri: &str) {
        self.observe_end(uri);
        self.close_terminals_of(uri);
        self.drop_canvases_of(uri);
        if let Some(chat) = self.chats.remove(uri) {
            for conn in chat.subs {
                if let Some(c) = self.conns.get_mut(&conn) {
                    c.forget(uri);
                }
            }
        }
    }

    pub(super) fn dispose_chat(&mut self, conn: ConnId, uri: &str) -> Result<(), RpcError> {
        if kind_of(uri) != Some(Kind::Chat) || self.visible_inc(conn, uri).is_none() {
            return Err(not_found(uri));
        }
        if self.chats[uri].state.interactivity == Some(ChatInteractivity::ReadOnly) {
            // Its questions would have nowhere to go.
            return Err(rpc_error(
                rpc_codes::INVALID_PARAMS,
                "the agent owns this subagent's chat",
            ));
        }
        let session = self.chats[uri].session.clone();
        if self.sessions[&session].parent.is_some() {
            // Its agent ran for this chat alone.
            drop(self.dispose(&session));
            return Ok(());
        }
        let chat = &self.chats[uri];
        if let Some(turn) = chat.state.active_turn.as_ref() {
            let cancel = action(json!({
                "type": "chat/turnCancelled",
                "turnId": turn.id,
                "duration": chat.elapsed_ms(),
            }));
            self.commit_internal(uri, cancel);
        }
        if self.default_chat(&session).as_deref() == Some(uri) {
            // The message of a run that was yet to start goes with it.
            self.run_ended(&session, RunEnd::Cancelled);
        }
        self.close_first(&session);
        Ok(())
    }

    /// An exact, single-workspace, owner-scoped snapshot of detached chats.
    pub(super) fn searchable_sessions(
        &self,
        conn: ConnId,
        workspace: &std::path::Path,
    ) -> Vec<(String, SessionRecord)> {
        let Some(owner) = self.owner_of(conn) else {
            return Vec::new();
        };
        let mut records: Vec<_> = self
            .sessions
            .iter()
            .filter_map(|(uri, session)| {
                let record = session.record.as_ref()?;
                (session.owner == owner
                    && record.owner == owner
                    && session.parent.is_none()
                    && !session.attached
                    && !session.reading
                    && !session.detaching
                    && record.working_directories.as_slice() == [workspace.to_path_buf()]
                    && record.account.is_some()
                    && record.provider_session_id.is_some())
                .then(|| (uri.clone(), record.clone()))
            })
            .collect();
        records.sort_unstable_by(|a, b| {
            b.1.updated_at
                .cmp(&a.1.updated_at)
                .then_with(|| a.0.cmp(&b.0))
        });
        records
    }

    pub(super) fn list_sessions(
        &self,
        conn: ConnId,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> Result<Value, RpcError> {
        let owner = self
            .owner_of(conn)
            .ok_or_else(|| rpc_error(rpc_codes::INTERNAL_ERROR, "connection closed"))?;
        let max = self.limits.list_sessions;
        let limit = match limit {
            Some(limit) if limit < 1 => {
                return Err(rpc_error(
                    rpc_codes::INVALID_PARAMS,
                    "limit must be at least 1",
                ));
            }
            Some(limit) => usize::try_from(limit).unwrap_or(max).min(max),
            None => max,
        };
        let mut items: Vec<(&str, &String)> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.owner == owner && s.parent.is_none())
            .map(|(uri, s)| (s.modified_at(), uri))
            .collect();
        // Newest first, then by URI.
        items.sort_unstable_by(|a, b| b.0.cmp(a.0).then_with(|| a.1.cmp(b.1)));
        let start = match cursor {
            None => 0,
            Some(cursor) => {
                let (modified, uri) = cursor
                    .split_once('|')
                    .ok_or_else(|| rpc_error(rpc_codes::INVALID_PARAMS, "invalid cursor"))?;
                items.partition_point(|(m, u)| {
                    *m > modified || (*m == modified && u.as_str() <= uri)
                })
            }
        };
        let end = (start + limit).min(items.len());
        let page: Vec<Value> = items[start..end]
            .iter()
            .map(|(_, uri)| self.session_summary(uri))
            .collect();
        let mut result = json!({"items": page});
        if end < items.len() {
            let (modified, uri) = items[end - 1];
            result["nextCursor"] = json!(format!("{modified}|{uri}"));
        }
        Ok(result)
    }

    // ── Actions ────────────────────────────────────────────────────────

    /// A client's `dispatchAction`. Rejections go to the dispatching client
    /// only; actions for unknown channels are ignored, as the channel
    /// specifications require.
    pub(super) fn dispatch_client(
        &mut self,
        conn: ConnId,
        channel: &str,
        client_seq: i64,
        raw: &Value,
    ) {
        let Some(client_id) = self.client_id(conn) else {
            return;
        };
        let Some(opened) = self.open_action(conn, channel, client_seq, raw) else {
            return;
        };
        let outcome = self.apply_client(conn, channel, &client_id, &opened);
        self.close_action(conn, channel, client_seq, opened, outcome);
    }

    /// Read a client's action. `None` when it goes nowhere, or was rejected
    /// for what it is or for being sent before.
    pub(super) fn open_action(
        &mut self,
        conn: ConnId,
        channel: &str,
        client_seq: i64,
        raw: &Value,
    ) -> Option<Opened> {
        let client_id = self.client_id(conn)?;
        self.visible_inc(conn, channel)?;
        let origin = json!({"clientId": client_id, "clientSeq": client_seq});
        let Ok(parsed) = serde_json::from_value::<StateAction>(raw.clone()) else {
            self.reject(conn, channel, raw.clone(), &origin, "malformed action");
            return None;
        };
        let canon = to_value(&parsed);
        let dedupe_key = format!("{channel}\u{0}{canon}");
        if let Some(key) = self.client_key(conn)
            && let Some(seq) = self
                .clients
                .get(&key)
                .and_then(|r| r.dedupe.lookup(client_seq, &dedupe_key))
        {
            let reason = format!("duplicate of the action accepted at serverSeq {seq}");
            self.reject(conn, channel, canon, &origin, &reason);
            return None;
        }
        Some(Opened {
            parsed,
            canon,
            origin,
            dedupe_key,
        })
    }

    /// Answer a client's action: `outcome` is the serverSeq it was accepted at,
    /// or why it is rejected.
    pub(super) fn close_action(
        &mut self,
        conn: ConnId,
        channel: &str,
        client_seq: i64,
        opened: Opened,
        outcome: Result<u64, String>,
    ) {
        match outcome {
            Ok(seq) => {
                if let Some(key) = self.client_key(conn)
                    && let Some(record) = self.clients.get_mut(&key)
                {
                    record.dedupe.add(client_seq, &opened.dedupe_key, seq);
                }
            }
            Err(reason) => self.reject(conn, channel, opened.canon, &opened.origin, &reason),
        }
    }

    /// Check a client's action against the state it is for, and apply it.
    fn apply_client(
        &mut self,
        conn: ConnId,
        channel: &str,
        client_id: &str,
        opened: &Opened,
    ) -> Result<u64, String> {
        let mut parsed = opened.parsed.clone();
        if let Some(message) = attached::message_in(&mut parsed) {
            crate::map::models::asked_for(message);
        }
        let parsed = &mut parsed;
        let kind = kind_of(channel).ok_or("unknown channel")?;
        let reason = {
            let agent = self.session_of(channel);
            let agent = agent.and_then(|uri| self.sessions.get(&uri));
            let (session, chat) = match kind {
                Kind::Root
                | Kind::Annotations
                | Kind::Telemetry
                | Kind::Watch
                | Kind::Terminal
                | Kind::Changeset
                | Kind::Canvas
                | Kind::Automations
                | Kind::AutomationRun => (None, None),
                Kind::Session => (agent.map(|s| &s.state), None),
                Kind::Chat => {
                    let chat = self.chats.get(channel);
                    let session = chat
                        .and_then(|c| self.sessions.get(&self.shown_in(&c.session)))
                        .map(|s| &s.state);
                    (session, chat.map(|c| &c.state))
                }
            };
            let env = Env {
                client_id,
                keeps_rules: self.conns.get(&conn).is_some_and(|c| c.keeps_rules),
                root: &self.root,
                session,
                agent: agent.map(|entry| &entry.state),
                chat,
                cancellable: self.chats.get(channel).is_some_and(|c| c.cancellable),
                rewinding: agent.is_some_and(|entry| entry.rewinding || entry.deleting),
                partial: agent.is_some_and(|entry| entry.partial),
                cuts: agent.map(|entry| &entry.cuts),
                reopen_refusal: self.reopen_refusal(channel, parsed),
                no_client_tools: agent.is_some_and(|entry| self.lacks_client_tools(entry.provider)),
                own_names: agent.map(|entry| &entry.extras.own_names),
            };
            dispatchable::validate(kind, &env, parsed)
                .or_else(|| {
                    let uri = self.session_of(channel)?;
                    let entry = self.sessions.get(&uri)?;
                    if let StateAction::SessionActiveClientSet(set) = parsed
                        && entry.extras.read_only
                        && let Some(why) = dispatchable::reader_refusal(&set.active_client)
                    {
                        return Some(why.to_owned());
                    }
                    (kind == Kind::Annotations)
                        .then(|| {
                            let chat_of =
                                |chat: &str| Some(self.shown_in(&self.chats.get(chat)?.session));
                            annotations::refusal(&uri, entry, parsed, chat_of)
                        })
                        .flatten()
                })
                .or_else(|| waiting::refusal(&self.chats.get(channel)?.state, parsed))
                .or_else(|| self.folder_refusal(channel, parsed))
                .or_else(|| self.terminal_refusal(client_id, channel, parsed))
        };
        if let Some(reason) = reason {
            return Err(reason);
        }
        if let Some(message) = attached::message_in(&mut *parsed) {
            let attached = self.attach_chats(conn, channel, message)?;
            self.keep_attached(channel, attached);
        }
        let parsed = &*parsed;
        let rewind = self.rewind_of(channel, parsed);
        let reopen = self.reopen_of(channel, parsed);
        // Folders reach the other chats with their own copy of the action.
        let others: Vec<_> = (reopen.iter())
            .filter(|reopen| reopen.server.is_some())
            .flat_map(|_| self.children(channel))
            .filter_map(|child| Some((self.reopen_of(&child, parsed)?, child)))
            .collect();
        let seq = self.commit(
            channel,
            parsed.clone(),
            Source::Client,
            Some(opened.origin.clone()),
            Some(conn),
        )?;
        // The agent may still have to act on it, so it is not idle.
        if let Some(uri) = self.session_of(channel)
            && let Some(entry) = self.sessions.get_mut(&uri)
        {
            entry.last_activity = Instant::now();
            if let Some(rewind) = rewind {
                entry.rewinding = true;
                self.enqueue(&uri, Job::Rewind(rewind));
            }
        }
        if let Some(reopen) = reopen {
            let entry = self.session_of(channel);
            self.reopen(&entry.unwrap_or_default(), reopen);
        }
        let shown = match parsed {
            StateAction::SessionMcpServerStartRequested(start) => Some(&start.id),
            StateAction::SessionMcpServerBackgroundRequested(ask) => Some(&ask.id),
            _ => None,
        };
        if let Some(id) = shown {
            // Says whether it still holds up messages.
            self.show_server(channel, id, None);
        }
        for (reopen, child) in others {
            self.reopen(&child, reopen);
        }
        Ok(seq)
    }

    /// Confirm that a client asked for a run to stop.
    pub(super) fn accept_cancel(
        &mut self,
        run: &str,
        action: StateAction,
        origin: Value,
        conn: ConnId,
    ) -> Result<u64, String> {
        self.commit(run, action, Source::Client, Some(origin), Some(conn))
    }

    /// Whether an entry's agent does nothing, not even in the background.
    fn is_quiet(&self, uri: &str) -> bool {
        self.own_chats(uri).iter().all(|chat| {
            self.chats.get(chat).is_none_or(|chat| {
                chat.state.active_turn.is_none()
                    && chat.state.background_work.iter().flatten().next().is_none()
            })
        })
    }

    /// Whether a steering message is on its way to an entry's agent.
    fn has_steering(&self, uri: &str) -> bool {
        self.own_chats(uri).iter().any(|chat| {
            let chat = self.chats.get(chat);
            chat.is_some_and(|chat| chat.state.steering_message.is_some())
        })
    }

    /// Whether a restart now would cut off the entry's agent. A client's
    /// message is not with the agent yet, unless the restart has `waited`.
    pub(super) fn cuts_off(&self, uri: &str, waited: bool) -> bool {
        if !self.sessions.get(uri).is_some_and(|entry| entry.attached) {
            return false;
        }
        if waited {
            return !self.is_quiet(uri) || self.has_steering(uri);
        }
        self.own_chats(uri).iter().any(|chat| {
            self.chats.get(chat).is_some_and(|chat| {
                let turn = chat.state.active_turn.as_ref();
                turn.is_some_and(|turn| turn.message.origin.kind == MessageKind::Agent)
                    || chat.state.background_work.iter().flatten().next().is_some()
            })
        })
    }

    /// Why an agent that the action has to reach cannot be stopped and started
    /// again now: the session's own, or one of its other chats.
    fn reopen_refusal(&self, uri: &str, action: &StateAction) -> Option<&'static str> {
        self.reopen_of(uri, action)?;
        let mut entries = vec![self.session_of(uri)?];
        let others = self.children(uri).into_iter();
        entries.extend(others.filter(|child| self.reopen_of(child, action).is_some()));
        entries.iter().find_map(|uri| self.busy(uri))
    }

    fn busy(&self, uri: &str) -> Option<&'static str> {
        let entry = self.sessions.get(uri)?;
        if entry.state.lifecycle != SessionLifecycle::Ready {
            Some("session is not ready")
        } else if entry.rewinding || entry.deleting {
            Some("the agent is still going back to an earlier point")
        } else if entry.attached && !entry.reopens {
            Some("this takes a restart of the agent, which cannot open a session again")
        } else if !self.is_quiet(uri) {
            Some("this takes a restart of the agent, which is working; stop it or wait first")
        } else if self.has_steering(uri) {
            // It starts a turn once it is its turn in the queue.
            Some(
                "this takes a restart of the agent, which a steering message still waits for; wait or remove that message first",
            )
        } else {
            None
        }
    }

    /// What a client's action asks of the agent that it takes only when it
    /// opens a session, read before the action applies.
    fn reopen_of(&self, channel: &str, action: &StateAction) -> Option<Reopen> {
        if kind_of(channel) == Some(Kind::Chat) {
            return self.changes_folders(channel, action).then(|| Reopen {
                method: type_of(action),
                server: None,
                waited: false,
            });
        }
        let entry = self.sessions.get(channel)?;
        let own_folders = entry.parent.is_some() && entry.extras.own_directories;
        let lists =
            |id: &str| entry.parent.is_none() || dispatchable::lists_server(&entry.state, id);
        // The folders the entry's agent has, if its chat chose some of them.
        let chosen = &entry.extras.chat_directories;
        let listed = |folder: &String| {
            let mut folders = entry.state.working_directories.iter().flatten();
            folders.any(|one| one == folder) && (chosen.is_empty() || chosen.contains(folder))
        };
        let server = match action {
            StateAction::SessionWorkingDirectorySet(_)
            | StateAction::SessionWorkingDirectoryRemoved(_)
            | StateAction::SessionWorkingDirectoryReplaced(_)
                if own_folders =>
            {
                return None;
            }
            StateAction::SessionWorkingDirectorySet(set)
                if chosen.is_empty() && !listed(&set.directory) =>
            {
                None
            }
            StateAction::SessionWorkingDirectoryRemoved(gone) if listed(&gone.directory) => None,
            StateAction::SessionWorkingDirectoryReplaced(replace)
                if replace.directory != replace.replacement
                    && (chosen.is_empty() || listed(&replace.directory)) =>
            {
                None
            }
            StateAction::SessionMcpServerStartRequested(start) if lists(&start.id) => {
                Some((start.id.clone(), true))
            }
            StateAction::SessionMcpServerStopRequested(stop) if lists(&stop.id) => {
                Some((stop.id.clone(), false))
            }
            _ => return None,
        };
        Some(Reopen {
            method: type_of(action),
            server,
            waited: false,
        })
    }

    fn reopen(&mut self, uri: &str, reopen: Reopen) {
        if let Some((id, start)) = &reopen.server
            && let Some(name) = dispatchable::server_name(id)
            && let Some(entry) = self.sessions.get_mut(uri)
        {
            let stopped = &mut entry.extras.stopped_mcp_servers;
            stopped.retain(|one| one != name);
            if !start {
                stopped.push(name.to_owned());
            }
            self.enqueue(uri, Job::PersistExtras(None));
        }
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.reopening += 1;
        }
        self.enqueue(uri, Job::Reopen(reopen));
    }

    /// Begin a restart for what clients lend the session, tools or plugins, that
    /// the agent would not hear of otherwise, if it can open its session again.
    pub(super) fn begin_lending(&mut self, uri: &str) -> bool {
        let entry = self.sessions.get_mut(uri);
        // One that waits brings what was lent meanwhile too.
        let can =
            |entry: &&mut SessionEntry| entry.attached && entry.reopens && entry.reopening == 0;
        let Some(entry) = entry.filter(can) else {
            return false;
        };
        entry.reopening += 1;
        true
    }

    /// One of the session's restarts is over.
    pub(super) fn reopened(&mut self, uri: &str) {
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.reopening = entry.reopening.saturating_sub(1);
        }
    }

    /// The session's MCP servers as a client sees them: those a client stopped,
    /// those `given` to its agent, and the host's own, which it can fail to
    /// give.
    fn servers(&self, uri: &str, extras: &SessionExtras, given: &[String]) -> Value {
        let not_given = json!({"kind": "error", "error": {"errorType": "notGiven",
            "message": "Labby could not give this server to the agent; _meta.acp says why"}});
        let stopped = extras.stopped_mcp_servers.iter();
        let servers: BTreeMap<&String, Value> = (self.own_server.iter())
            .map(|name| (name, not_given.clone()))
            .chain(given.iter().map(|name| (name, json!({"kind": "ready"}))))
            .chain(stopped.map(|name| (name, json!({"kind": "stopped"}))))
            .collect();
        let list = servers.into_iter().map(|(name, state)| {
            json!({
                "type": "mcpServer",
                "id": dispatchable::server_id(name),
                // The session itself names it, not a file.
                "uri": uri,
                "name": name,
                "state": state,
            })
        });
        list.collect()
    }

    /// What the agent's next start gives it, but for what a client stopped.
    fn next_servers(&self, extras: &SessionExtras) -> Vec<String> {
        let own = extras.mcp_servers.iter();
        let own = own.filter_map(|server| Some(server["name"].as_str()?.to_owned()));
        self.own_server.iter().cloned().chain(own).collect()
    }

    /// List the MCP servers of a session that runs no agent of its own now.
    pub(super) fn list_next_servers(&mut self, uri: &str) {
        if let Some(entry) = self.sessions.get(uri) {
            let given = self.next_servers(&entry.extras);
            self.list_servers(uri, &given);
        }
    }

    /// List the MCP servers the agent was started with, and those a client
    /// stopped.
    pub(super) fn list_servers(&mut self, uri: &str, given: &[String]) {
        let Some(entry) = self.sessions.get(uri) else {
            return;
        };
        let mut list = self.servers(uri, &entry.extras, given);
        let plugins = entry.state.customizations.iter().flatten().map(to_value);
        if let Some(list) = list.as_array_mut() {
            list.extend(plugins.filter(|one| one["type"] == "plugin"));
        }
        let listed = entry.state.customizations.as_deref().unwrap_or_default();
        if to_value(&listed) != list {
            self.commit_internal(
                uri,
                action(json!({"type": "session/customizationsChanged", "customizations": list})),
            );
        }
    }

    /// Say what became of an MCP server a client started or stopped.
    pub(super) fn show_server(&mut self, uri: &str, id: &str, failed: Option<&str>) {
        let Some(entry) = self.sessions.get(uri) else {
            return;
        };
        let mut stopped = entry.extras.stopped_mcp_servers.iter();
        let mut listed = entry.state.customizations.iter().flatten().map(to_value);
        let mut state = if let Some(why) = failed {
            json!({"kind": "error", "error": {"errorType": "restartFailed", "message": why}})
        } else if stopped.any(|name| dispatchable::server_name(id) == Some(name)) {
            json!({"kind": "stopped"})
        } else if let Some(server) = listed.find(|one| one["id"] == id) {
            server["state"].clone()
        } else {
            return;
        };
        if state["kind"] == "starting" {
            // An agent opens its servers before it takes a message, and cannot
            // be asked to do so in the background.
            state["blocking"] = json!(true);
        }
        self.commit_internal(
            uri,
            action(json!({"type": "session/mcpServerStateChanged", "id": id, "state": state})),
        );
    }

    /// The agent said whether it takes more than one folder.
    pub(super) fn takes_directories(&mut self, provider: ProviderKind, takes: bool) {
        let mut agents = self.root.agents.clone();
        let Some(agent) = agents
            .iter_mut()
            .find(|agent| agent.provider == provider.as_str())
        else {
            return;
        };
        let can = agent.capabilities.get_or_insert_default();
        if can.multiple_working_directories.is_some() == takes {
            return;
        }
        can.multiple_working_directories = takes.then(super::server::fixed_first_folder);
        self.set_agents(agents);
    }

    /// Show clients the host's own settings, and send on what they change.
    pub(super) fn set_settings(
        &mut self,
        settings: ahp_types::state::RootConfigState,
    ) -> mpsc::UnboundedReceiver<(Source, Map<String, Value>)> {
        let (changes, changed) = mpsc::unbounded_channel();
        self.root.config = Some(settings);
        self.settings = Some(changes);
        changed
    }

    /// The product changed the host's own settings itself.
    pub(super) fn settings_changed(&self, change: Map<String, Value>) {
        if let Some(settings) = &self.settings {
            drop(settings.send((Source::Host, change)));
        }
    }

    /// Show clients that the host's own settings are these after all, if they
    /// were shown others.
    pub(super) fn show_settings(&mut self, values: &Map<String, Value>) {
        let shown = self.root.config.as_ref();
        if shown.is_none_or(|config| config.values == *values) {
            return;
        }
        let news = json!({"type": "root/configChanged", "config": values, "replace": true});
        self.commit_internal(ahp_types::common::ROOT_RESOURCE_URI, action(news));
    }

    /// Note whether an agent can call the tools of clients, as its start showed.
    pub(super) fn takes_client_tools(&mut self, provider: ProviderKind, takes: bool) {
        if takes {
            self.no_client_tools.remove(&provider);
        } else {
            self.no_client_tools.insert(provider);
        }
    }

    /// What `look` finds in a chat's state.
    pub(super) fn look_at<T>(
        &self,
        uri: &str,
        look: impl FnOnce(&ChatState) -> Option<T>,
    ) -> Option<T> {
        look(&self.chats.get(uri)?.state)
    }

    /// Whether a client lends tools to the session that lists this entry's chat.
    pub(super) fn has_client_tools(&self, uri: &str) -> bool {
        let shown = self.sessions.get(&self.shown_in(uri));
        shown.is_some_and(|entry| {
            let mut clients = entry.state.active_clients.iter();
            clients.any(|client| !client.tools.is_empty())
        })
    }

    pub(super) fn lacks_client_tools(&self, provider: ProviderKind) -> bool {
        self.no_client_tools.contains(&provider)
    }

    /// The chat with a turn the agent did not begin itself, which waits for its
    /// start.
    pub(super) fn waiting_chat(&self, uri: &str) -> Option<String> {
        let chat = self.sessions.get(uri)?.state.default_chat.clone()?;
        let turn = self.chats.get(&chat)?.state.active_turn.as_ref()?;
        (turn.message.origin.kind != MessageKind::Agent).then_some(chat)
    }

    /// What a client's `chat/truncated` asks of the agent, read before it cuts
    /// the chat.
    fn rewind_of(&self, channel: &str, action: &StateAction) -> Option<Rewind> {
        let StateAction::ChatTruncated(cut) = action else {
            return None;
        };
        let chat = self.chats.get(channel)?;
        let kept = cut.turn_id.clone();
        let cursor = self.sessions.get(&chat.session)?.cuts.get(&kept);
        let how = match cursor {
            Some(cursor) if dispatchable::takes(cursor, "rewind") => GoBack::Rewind,
            Some(_) => GoBack::Fork,
            None => GoBack::New,
        };
        let turns = &chat.state.turns;
        let after = match &kept {
            None => 0,
            Some(kept) => turns.iter().position(|turn| turn.id == *kept)? + 1,
        };
        // A copy of all of it is no way back.
        if how != GoBack::Rewind && turns.len() == after {
            return None;
        }
        let cursor = cursor.unwrap_or(&Value::Null);
        Some(Rewind {
            chat: channel.to_owned(),
            how,
            cursor_id: cursor["cursorId"].as_str().unwrap_or_default().to_owned(),
            anchor: cursor["anchor"].clone(),
            kept,
            removed: turns[after..].to_vec(),
        })
    }

    /// The agent keeps the session from its first message on.
    pub(super) fn prompted(&mut self, uri: &str) {
        if let Some(entry) = self.sessions.get_mut(uri)
            && std::mem::take(&mut entry.extras.unprompted)
        {
            self.enqueue(uri, Job::PersistExtras(None));
        }
        if let Some(run) = self.run_asked(uri) {
            self.enqueue(uri, Job::Asked(run));
        }
    }

    /// What to keep of a session's extras now. `None` for one that never
    /// started: without it in the index, they would wait for the next session
    /// with its id.
    pub(super) fn extras_to_keep(&mut self, uri: &str) -> Option<SessionExtras> {
        let entry = self.sessions.get_mut(uri)?;
        entry.extras_queued = false;
        entry.draft_unsaved = false;
        entry.record.is_some().then(|| entry.extras.clone())
    }

    /// The session's instructions go out again with its next prompt, also after
    /// a restart of this host.
    pub(super) fn instructions_due(&mut self, uri: &str) {
        if let Some(entry) = self.sessions.get_mut(uri)
            && std::mem::take(&mut entry.extras.instructions_delivered)
        {
            self.enqueue(uri, Job::PersistExtras(None));
        }
    }

    pub(super) fn set_cuts(&mut self, uri: &str, cuts: Cuts) {
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.cuts = cuts;
        }
    }

    /// The agent went back to where a client cut the history, or did not.
    pub(super) fn rewind_over(&mut self, uri: &str) {
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.rewinding = false;
        }
        self.forget_replies(uri);
    }

    fn reject(&mut self, conn: ConnId, channel: &str, action: Value, origin: &Value, reason: &str) {
        self.seq += 1;
        let envelope = json!({
            "channel": channel,
            "action": action,
            "serverSeq": self.seq,
            "origin": origin,
            "rejectionReason": reason,
        });
        let message = notification("action", envelope);
        self.send_on(conn, channel, message, None);
    }

    /// Apply a server action from the mapper and broadcast it.
    pub(super) fn dispatch_server(
        &mut self,
        channel: &str,
        action: StateAction,
    ) -> Result<u64, String> {
        if let Some(uri) = self.session_of(channel)
            && let Some(entry) = self.sessions.get_mut(&uri)
        {
            entry.last_activity = Instant::now();
        }
        // The reducer would replace the open turn. A client may have started
        // it while the agent was opening one of its own, and it must not vanish.
        if let StateAction::ChatTurnStarted(start) = &action
            && let Some(open) = self
                .chats
                .get(channel)
                .and_then(|chat| chat.state.active_turn.as_ref())
            && open.id != start.turn_id
        {
            return Err(format!("turn {} is still open", open.id));
        }
        self.commit(channel, action, Source::Mapper, None, None)
    }

    fn commit_internal(&mut self, channel: &str, action: StateAction) {
        if let Err(error) = self.commit(channel, action, Source::Host, None, None)
            && error != NO_EFFECT
        {
            tracing::error!(
                surface = "agent_host",
                channel,
                error,
                "internal action failed"
            );
        }
    }

    /// Apply an action, assign it a serverSeq, keep it for replay and send it
    /// to subscribers, then run the host's reactions to it.
    fn commit(
        &mut self,
        channel: &str,
        mut action: StateAction,
        source: Source,
        origin: Option<Value>,
        from: Option<ConnId>,
    ) -> Result<u64, String> {
        self.record_model(channel, &mut action);
        let action_type = type_of(&action);
        let kind = kind_of(channel).ok_or_else(|| "unknown channel".to_owned())?;
        if dispatchable::scope_of(&action_type) != Some(kind) {
            return Err(format!("{action_type} does not apply to this channel"));
        }
        let raw = to_value(&action);
        self.show_named(channel, &raw);
        let outcome = match kind {
            Kind::Root => apply_action_to_root(&mut self.root, &action),
            Kind::Session => apply_action_to_session(
                &mut self
                    .sessions
                    .get_mut(channel)
                    .ok_or("unknown channel")?
                    .state,
                &action,
            ),
            Kind::Chat => {
                let chat = self.chats.get_mut(channel).ok_or("unknown channel")?;
                let outcome = apply_action_to_chat(&mut chat.state, &action);
                if matches!(outcome, ReduceOutcome::Applied) {
                    chat.note_time(&action, source);
                }
                if chat.state.active_turn.is_none() {
                    chat.turn = None;
                } else if chat.turn.is_none() {
                    chat.turn = Some(work::begin(work::Kind::Agent));
                }
                outcome
            }
            Kind::AutomationRun => apply_action_to_automation_run(
                self.run_state_mut(channel).ok_or("unknown channel")?,
                &action,
            ),
            Kind::Automations => return Err("a catalogue belongs to an owner".to_owned()),
            Kind::Telemetry => ReduceOutcome::OutOfScope,
            Kind::Annotations => annotations::apply(
                self.annotated_mut(channel).ok_or("unknown channel")?,
                &action,
            ),
            // `watch_changed` sends these.
            Kind::Watch => ReduceOutcome::OutOfScope,
            Kind::Terminal => apply_action_to_terminal(
                &mut self
                    .terminals
                    .get_mut(channel)
                    .ok_or("unknown channel")?
                    .state,
                &action,
            ),
            Kind::Canvas => apply_action_to_canvas(
                &mut self
                    .canvases
                    .get_mut(channel)
                    .ok_or("unknown channel")?
                    .state,
                &action,
            ),
            Kind::Changeset => apply_action_to_changeset(
                &mut self
                    .changesets
                    .get_mut(channel)
                    .ok_or("unknown channel")?
                    .state,
                &action,
            ),
        };
        match outcome {
            ReduceOutcome::Applied => {}
            ReduceOutcome::NoOp if source == Source::Client => {}
            ReduceOutcome::NoOp => return Err(NO_EFFECT.to_owned()),
            ReduceOutcome::OutOfScope => return Err(format!("{action_type} is out of scope")),
            ReduceOutcome::Invalid(error) => return Err(error.to_string()),
        }
        self.record_resumed(channel, &action);
        if action_type == "chat/error" {
            let error = &raw["part"]["error"];
            tracing::warn!(
                surface = "agent_host",
                action = "turn",
                session = self.chats.get(channel).map(|chat| chat.session.as_str()),
                turn = raw["turnId"].as_str(),
                kind = error["errorType"].as_str(),
                "a turn failed"
            );
        }
        let envelope = self.stamp(channel, channel, raw, origin);
        let seq = self.seq;
        let message = Arc::new(notification("action", envelope.clone()));
        // What is typed can be a password, so only its sender hears of it.
        let subscribers = match &action {
            StateAction::TerminalInput(_) => Vec::new(),
            _ => self.subscribers(channel),
        };
        let mut views = HashMap::new();
        let shown = self.chats.get_mut(channel).map(|chat| &mut chat.views);
        if let (StateAction::ChatTruncated(cut), Some(shown)) = (&action, shown)
            && cut.turn_id.is_none()
        {
            for view in shown.values_mut() {
                view.hidden = None;
            }
        }
        if let (StateAction::ChatTurnsLoaded(loaded), Some(chat)) =
            (&action, self.chats.get_mut(channel))
        {
            for (conn, view) in &mut chat.views {
                // Only the end of a history that is read, unless turns of it
                // are waiting already.
                let hidden = loaded.turns.len().saturating_sub(view.page);
                let mut newest = loaded.clone();
                if view.hidden.is_some() {
                    newest.turns.clear();
                } else {
                    view.hide(&loaded.turns, hidden);
                    newest.turns.drain(..hidden);
                }
                newest.turns_next_cursor.clone_from(&view.hidden);
                let mut envelope = envelope.clone();
                envelope["action"] = to_value(&StateAction::ChatTurnsLoaded(newest));
                views.insert(*conn, notification("action", envelope));
            }
        }
        for conn in &subscribers {
            match views.remove(conn) {
                Some(message) => self.send_on(*conn, channel, message, None),
                None => self.send_on(*conn, channel, Arc::clone(&message), Some(&envelope)),
            }
        }
        if let Some(from) = from.filter(|from| !subscribers.contains(from)) {
            self.send(from, message);
        }
        if kind == Kind::Terminal {
            self.terminal_committed(channel, seq, &action);
        } else if let Some(changeset) = self.changesets.get_mut(channel) {
            changeset.changed = seq;
        } else {
            self.after_commit(channel, kind, &action, source);
        }
        Ok(seq)
    }

    /// Give an applied action its serverSeq, and keep it for replay under `key`.
    fn stamp(&mut self, key: &str, channel: &str, action: Value, origin: Option<Value>) -> Value {
        self.seq += 1;
        let seq = self.seq;
        let slot = replaced_by_next(channel, &action);
        let mut envelope = json!({"channel": channel, "action": action, "serverSeq": seq});
        if let Some(origin) = origin {
            envelope["origin"] = origin;
        }
        if !matches!(kind_of(channel), Some(Kind::Terminal | Kind::Changeset)) {
            let encoded = envelope.to_string();
            match slot {
                Some(slot) => self.ring.push_latest(seq, key, encoded, slot),
                None => self.ring.push(seq, key, encoded),
            }
        }
        envelope
    }

    fn after_commit(&mut self, channel: &str, kind: Kind, action: &StateAction, source: Source) {
        if kind == Kind::Chat {
            // Written down before the agent gets it, so that no restart has a
            // message wait that the agent already has.
            self.keep_waiting(channel, action, source);
            self.record_turn(channel, action);
            self.record_step(channel, action);
            self.count_usage(channel, action);
        }
        let notify_mapper = source == Source::Client
            || (source == Source::Host
                && matches!(
                    action,
                    StateAction::ChatTurnStarted(_)
                        | StateAction::ChatTurnCancelled(_)
                        | StateAction::ChatToolCallComplete(_)
                        | StateAction::SessionActiveClientSet(_)
                        | StateAction::SessionActiveClientRemoved(_)
                ));
        if let StateAction::ChatConfigChanged(change) = action {
            if source == Source::Client {
                self.chat_config_changed(channel, &change.config);
            }
        } else if notify_mapper
            && kind != Kind::Annotations
            && let Some(session) = self.session_of(channel)
        {
            let mut agents = vec![session];
            if matches!(
                action,
                StateAction::SessionActiveClientSet(_) | StateAction::SessionActiveClientRemoved(_)
            ) {
                // The agents of its other chats have a client's tools too.
                agents.extend(self.children(channel));
            }
            for session in agents {
                self.enqueue(
                    &session,
                    Job::Action {
                        channel: channel.to_owned(),
                        action: Box::new(action.clone()),
                    },
                );
            }
        }
        self.notice_run_end(channel, action, source);
        self.observe(channel, kind, action);
        match kind {
            Kind::Root if source == Source::Client => {
                if let StateAction::RootConfigChanged(change) = action
                    && let Some(settings) = &self.settings
                {
                    let change = change.config.clone().into_iter().collect();
                    drop(settings.send((Source::Client, change)));
                }
            }
            Kind::Root
            | Kind::Watch
            | Kind::Terminal
            | Kind::Changeset
            | Kind::Canvas
            | Kind::Automations
            | Kind::AutomationRun
            | Kind::Telemetry => {}
            Kind::Annotations => {
                if let Some(session) = self.session_of(channel) {
                    self.enqueue(&session, Job::PersistExtras(None));
                    self.publish_summary(&session);
                }
            }
            Kind::Session => {
                if matches!(
                    action,
                    StateAction::SessionActiveClientSet(_)
                        | StateAction::SessionActiveClientRemoved(_)
                ) {
                    self.list_plugins(channel);
                }
                if let StateAction::SessionActiveClientRemoved(gone) = action {
                    self.end_calls_of(channel, &gone.client_id);
                }
                if matches!(action, StateAction::SessionReady(_)) {
                    let chats: Vec<String> = self.sessions[channel]
                        .state
                        .chats
                        .iter()
                        .map(|c| c.resource.clone())
                        .collect();
                    for chat in chats {
                        self.consume_queued(&chat);
                    }
                    // It counts as one whose agent said what it offers only now.
                    if let Some(entry) = self.sessions.get(channel) {
                        self.refresh_models(&entry.owner.clone());
                    }
                }
                let indexed = matches!(
                    action,
                    StateAction::SessionTitleChanged(_)
                        | StateAction::SessionWorkingDirectorySet(_)
                        | StateAction::SessionWorkingDirectoryRemoved(_)
                        | StateAction::SessionWorkingDirectoryReplaced(_)
                );
                if source == Source::Client
                    && let StateAction::SessionConfigChanged(change) = action
                    && let Some(entry) = self.sessions.get_mut(channel)
                    && let Some(kept) = &mut entry.kept_settings
                {
                    kept.extend(change.config.clone());
                }
                if let StateAction::SessionTitleChanged(change) = action
                    && let Some(entry) = self.sessions.get_mut(channel)
                {
                    if source == Source::Client {
                        entry.renamed = Some(change.title.clone());
                        let replaced = &mut entry.extras.replaced_title;
                        let kept = entry.agent_title.is_some() || replaced.is_none();
                        if kept {
                            *replaced = Some(entry.agent_title.take().unwrap_or_default());
                        }
                        self.enqueue(channel, Job::Rename);
                        if kept {
                            self.enqueue(channel, Job::PersistExtras(None));
                        }
                    } else {
                        entry.agent_title = Some(change.title.clone());
                    }
                }
                if indexed && self.sessions[channel].record.is_some() {
                    if let Some(entry) = self.sessions.get_mut(channel)
                        && (!entry.reading || source == Source::Client)
                        && let Some(record) = entry.record.as_mut()
                    {
                        record.updated_at = jiff::Timestamp::now();
                    }
                    self.enqueue(channel, Job::Persist);
                    self.sync_changesets(channel, true);
                }
                if let StateAction::SessionIsArchivedChanged(change) = action
                    && let Some(entry) = self.sessions.get_mut(channel)
                {
                    if entry.extras.archived != change.is_archived {
                        entry.extras.archived = change.is_archived;
                        self.enqueue(channel, Job::PersistExtras(None));
                    }
                    // Also for the same value again, which retries.
                    self.settle_archive(channel);
                    for child in self.children(channel) {
                        self.commit_internal(&child, action.clone());
                    }
                }
                if source == Source::Client {
                    self.folders_changed(channel, action);
                }
                if matches!(action, StateAction::SessionConfigChanged(_)) {
                    self.sync_config(channel);
                }
                match self.sessions[channel].parent.clone() {
                    Some(parent) => self.mirror(channel, &parent, action),
                    None => self.publish_summary(channel),
                }
            }
            Kind::Chat => {
                if source == Source::Client
                    && matches!(
                        action,
                        StateAction::ChatTurnStarted(_)
                            | StateAction::ChatTurnResume(_)
                            | StateAction::ChatPendingMessageSet(_)
                    )
                {
                    self.leave_archive(channel);
                }
                let held = match (action, source) {
                    (StateAction::ChatTurnCancelled(_), Source::Client) => Some(true),
                    // Not the turn of a run, which the host starts.
                    (
                        StateAction::ChatTurnStarted(_)
                        | StateAction::ChatTurnResume(_)
                        | StateAction::ChatPendingMessageSet(_),
                        Source::Client,
                    ) => Some(false),
                    _ => None,
                };
                if let Some(held) = held
                    && let Some(chat) = self.chats.get_mut(channel)
                {
                    chat.held = held;
                }
                // A mapper ends a turn early when steering splits it while the
                // agent's prompt still runs; that completion marks itself.
                let consume = matches!(action, StateAction::ChatTurnComplete(done) if !is_steered(done.meta.as_ref()))
                    // A steering message starts its own turn when idle.
                    || (source == Source::Client
                        && matches!(action, StateAction::ChatPendingMessageSet(set)
                            if set.kind != ahp_types::state::PendingMessageKind::Steering));
                // A person who stopped a turn of theirs did not stop the run
                // whose message waits behind it.
                let run_waits = !self.ending
                    && matches!(
                        action,
                        StateAction::ChatTurnCancelled(_) | StateAction::ChatError(_)
                    )
                    && self.session_of(channel).is_some_and(|session| {
                        self.default_chat(&session).as_deref() == Some(channel)
                            && self.is_queued(&session)
                    });
                if consume || run_waits {
                    self.consume_queued(channel);
                }
                // AHP: archiving the default chat archives the session.
                if let StateAction::ChatIsArchivedChanged(change) = action
                    && source == Source::Client
                    && let Some(uri) = self.session_of(channel)
                    && self.sessions[&uri].state.default_chat.as_deref() == Some(channel)
                {
                    let archived = change.is_archived;
                    self.commit_internal(
                        &uri,
                        self::action(
                            json!({"type": "session/isArchivedChanged", "isArchived": archived}),
                        ),
                    );
                }
                if source == Source::Client
                    && matches!(
                        action,
                        StateAction::ChatWorkingDirectorySet(_)
                            | StateAction::ChatWorkingDirectoryRemoved(_)
                    )
                {
                    self.keep_chosen_folders(channel);
                }
                if matches!(action, StateAction::ChatTurnsLoaded(_)) {
                    self.history_shown(channel);
                }
                self.keep_reply(channel, action);
                self.sync_chat(channel);
                if matches!(
                    action,
                    StateAction::ChatTurnComplete(_)
                        | StateAction::ChatTurnCancelled(_)
                        | StateAction::ChatError(_)
                ) {
                    self.count_changes(channel);
                }
            }
        }
    }

    /// Tell the usage record that a turn of `chat` started or ended.
    fn record_turn(&self, chat: &str, action: &StateAction) {
        let (turn, ending) = match action {
            StateAction::ChatTurnStarted(start) => (&start.turn_id, None),
            StateAction::ChatTurnResume(resume) => (&resume.turn_id, None),
            StateAction::ChatTurnComplete(done) => {
                let how = if is_steered(done.meta.as_ref()) {
                    Ending::Steered
                } else {
                    Ending::Complete
                };
                (&done.turn_id, Some(how))
            }
            StateAction::ChatTurnCancelled(stop) => (&stop.turn_id, Some(Ending::Cancelled)),
            StateAction::ChatError(failed) => {
                let turns = self.chats.get(chat).map(|chat| &chat.state.turns);
                let ran = turns.into_iter().flatten().rev().find_map(|turn| {
                    let shown = |part: &ResponsePart| !matches!(part, ResponsePart::Error(_));
                    (turn.id == failed.turn_id).then(|| turn.response_parts.iter().any(shown))
                });
                let how = if ran == Some(false) {
                    Ending::NeverRan
                } else {
                    Ending::Failed
                };
                (&failed.turn_id, Some(how))
            }
            _ => return,
        };
        if turn.starts_with(crate::map::NOTICE_TURN) {
            // It only shows a message.
            return;
        }
        self.record_usage(chat, Some(turn), |usage, place| match ending {
            None => usage.started(place),
            Some(how) => usage.ended(place, how),
        });
    }

    /// Let `record` note use in the chat `chat`, if use is recorded.
    pub(super) fn record_usage(
        &self,
        chat: &str,
        turn: Option<&str>,
        record: impl FnOnce(&Usage, &Place<'_>),
    ) {
        let Some(usage) = &self.usage else {
            return;
        };
        let Some(uri) = self.session_of(chat) else {
            return;
        };
        let Some(entry) = self.sessions.get(&uri) else {
            return;
        };
        let config = entry.state.config.as_ref();
        let place = Place {
            owner: &entry.owner,
            provider: entry.provider,
            account: entry
                .record
                .as_ref()
                .and_then(|record| record.account.as_ref()),
            session: entry.id.as_str(),
            chat,
            subagent: entry.state.default_chat.as_deref() != Some(chat),
            turn,
            model: config
                .and_then(|config| config.values.get("model"))
                .and_then(Value::as_str),
        };
        record(usage, &place);
    }

    pub(super) fn session_of(&self, channel: &str) -> Option<String> {
        match kind_of(channel)? {
            Kind::Root
            | Kind::Watch
            | Kind::Terminal
            | Kind::Changeset
            | Kind::Canvas
            | Kind::Automations
            | Kind::AutomationRun
            | Kind::Telemetry => None,
            Kind::Session => self
                .sessions
                .contains_key(channel)
                .then(|| channel.to_owned()),
            Kind::Chat => self.chats.get(channel).map(|c| c.session.clone()),
            Kind::Annotations => dispatchable::session_of_annotations(channel)
                .filter(|uri| self.sessions.contains_key(uri)),
        }
    }

    /// The session `channel` is, or is a chat of, when `conn` may see it.
    pub(super) fn visible_session(&self, conn: ConnId, channel: &str) -> Option<SessionId> {
        self.visible_inc(conn, channel)?;
        let uri = self.session_of(channel)?;
        session_id_of(&uri).map(SessionId::new)
    }

    /// Note whether the store took a session's record, or its extras. Returns
    /// how long to wait until [`Self::save_again`], for the first of a try's
    /// failures.
    pub(super) fn saved(&mut self, uri: &str, extras: bool, taken: bool) -> Option<Duration> {
        let unsaved = &mut self.sessions.get_mut(uri)?.unsaved;
        let waiting = unsaved.record || unsaved.extras;
        if taken {
            if !waiting {
                unsaved.failures = 0;
            }
            return None;
        }
        if extras {
            unsaved.extras = true;
        } else {
            unsaved.record = true;
        }
        if waiting {
            return None;
        }
        unsaved.failures += 1;
        Some(crate::retry_delay(unsaved.failures))
    }

    /// Save what [`Self::saved`] noted as refused, as it is now.
    pub(super) fn save_again(&mut self, uri: &str) {
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        let record = std::mem::take(&mut entry.unsaved.record);
        let extras = std::mem::take(&mut entry.unsaved.extras);
        if record {
            self.enqueue(uri, Job::Persist);
        }
        if extras {
            self.enqueue(uri, Job::PersistExtras(None));
        }
    }

    pub(super) fn enqueue(&mut self, session: &str, job: Job) {
        if let Some(entry) = self.sessions.get_mut(session) {
            if matches!(job, Job::PersistExtras(None))
                && std::mem::replace(&mut entry.extras_queued, true)
            {
                return;
            }
            drop(entry.jobs.send(Box::new(job)));
        }
    }

    /// Start a turn for the first queued message when the chat is idle. While
    /// what a person queued is held, only the message of a run goes out.
    pub(super) fn consume_queued(&mut self, chat_uri: &str) {
        let Some(chat) = self.chats.get(chat_uri) else {
            return;
        };
        let ready = self
            .sessions
            .get(&chat.session)
            .is_some_and(|s| s.state.lifecycle == SessionLifecycle::Ready);
        if chat.state.active_turn.is_some() || !ready {
            return;
        }
        let run = self.queued_for_run(&chat.session);
        let Some(message) = chat
            .state
            .queued_messages
            .iter()
            .flatten()
            .filter(|m| effective_kind(m) == ahp_types::state::PendingMessageKind::Queued)
            .find(|m| !chat.held || run == Some(m.id.as_str()))
            .cloned()
        else {
            return;
        };
        self.commit_internal(
            chat_uri,
            action(json!({
                "type": "chat/turnStarted",
                "turnId": uuid::Uuid::new_v4().to_string(),
                "startedAt": now(),
                "message": to_value(&message.message),
                "queuedMessageId": message.id,
            })),
        );
    }

    // ── Projections ────────────────────────────────────────────────────

    /// Publish chat changes to the owning session: its catalog entry and its
    /// outstanding input requests.
    fn sync_chat(&mut self, chat_uri: &str) {
        self.show_activity(chat_uri);
        let Some(chat) = self.chats.get(chat_uri) else {
            return;
        };
        let session = chat.session.clone();
        let want = chat.summary();
        let requests = input_requests(chat_uri, &chat.state);
        let have = self
            .sessions
            .get(&session)
            .and_then(|s| s.state.chats.iter().find(|c| c.resource == chat_uri))
            .map(to_value);
        if let Some(have) = have
            && have != want
        {
            let (changes, cleared) = diff(&have, &want);
            let next = if cleared {
                json!({"type": "session/chatAdded", "summary": want})
            } else {
                json!({"type": "session/chatUpdated", "chat": chat_uri, "changes": changes})
            };
            self.commit_internal(&session, action(next));
        }
        self.sync_input_needed(&session, chat_uri, requests);
    }

    fn sync_input_needed(&mut self, session: &str, chat_uri: &str, want: Vec<Value>) {
        let Some(entry) = self.sessions.get(session) else {
            return;
        };
        let have: Vec<Value> = entry
            .state
            .input_needed
            .iter()
            .flatten()
            .map(to_value)
            .filter(|r| r["chat"] == chat_uri)
            .collect();
        let wanted: HashSet<&str> = want.iter().filter_map(|r| r["id"].as_str()).collect();
        let removed: Vec<String> = have
            .iter()
            .filter_map(|r| r["id"].as_str())
            .filter(|id| !wanted.contains(id))
            .map(str::to_owned)
            .collect();
        for request in &want {
            if !have.contains(request) {
                self.commit_internal(
                    session,
                    action(json!({"type": "session/inputNeededSet", "request": request})),
                );
            }
        }
        for id in removed {
            self.commit_internal(
                session,
                action(json!({"type": "session/inputNeededRemoved", "id": id})),
            );
        }
    }

    /// The root catalog entry of a session, aggregated over its chats: of the
    /// one that [drives it](driver) the status, and the first line on what goes
    /// on from there. The session channel specification has a chat that waits or
    /// failed go before the default chat. Here one that runs does too.
    fn session_summary(&self, uri: &str) -> Value {
        let Some(entry) = self.sessions.get(uri) else {
            return Value::Null;
        };
        let state = &entry.state;
        let modified = entry.modified_at().to_owned();
        let chats: Vec<Value> = state.chats.iter().map(listed_chat).collect();
        let driver = driver(state);
        let mut activity = driver.map_or(state.status, |chat| chat.status) & ACTIVITY_MASK;
        // A chat that waits or failed can do nothing itself while others go on.
        let mut lines = driver.into_iter().chain(&state.chats);
        let activity_text = lines.find_map(|chat| chat.activity.as_ref());
        if state.lifecycle == SessionLifecycle::Failed {
            activity = STATUS_ERROR;
        }
        let mut summary = json!({
            "provider": state.provider,
            "title": state.title,
            "status": (state.status & !ACTIVITY_MASK) | activity,
            "resource": uri,
            "createdAt": entry.created_at,
            "modifiedAt": modified,
            "chats": chats,
            "annotations": annotations::summary(uri, entry),
        });
        if let Some(text) = activity_text {
            summary["activity"] = json!(text);
        }
        if let Some(dirs) = &state.working_directories {
            summary["workingDirectories"] = json!(dirs);
        }
        if let Some(chat) = &state.default_chat {
            summary["defaultChat"] = json!(chat);
        }
        if let Some(origin) = &state.origin {
            summary["origin"] = to_value(origin);
        }
        if let Some(project) = self.project_in(entry) {
            summary["project"] = to_value(project);
        }
        if let Some(changes) = self.changes_in(entry) {
            summary["changes"] = changes;
        }
        // Validate the shape against the protocol type.
        serde_json::from_value::<SessionSummary>(summary.clone()).map_or(summary, |s| to_value(&s))
    }

    /// Bring a session's own activity in line with that of its chats, and tell
    /// the list of what changed.
    fn publish_summary(&mut self, uri: &str) {
        let now = self.session_summary(uri);
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        let line = now.get("activity").and_then(Value::as_str);
        // As for a chat's, not before somebody has connected.
        if line != entry.state.activity.as_deref()
            && entry.parent.is_none()
            && self.chores_waiting.is_none()
        {
            let mut news = json!({"type": "session/activityChanged"});
            if let Some(line) = line {
                news["activity"] = json!(line);
            }
            // Which comes back here for the rest.
            self.commit_internal(uri, action(news));
            return;
        }
        if entry.published == now {
            return;
        }
        let (mut changes, _) = diff(&entry.published, &now);
        // An update can say that something is empty, but not that it is gone.
        for (gone, empty) in [("activity", json!("")), ("changes", json!({}))] {
            if entry.published.get(gone).is_some() && now.get(gone).is_none() {
                changes.insert(gone.to_owned(), empty);
            }
        }
        entry.published = now;
        if changes.is_empty() {
            return;
        }
        self.notify_root_owner(
            uri,
            "root/sessionSummaryChanged",
            json!({"channel": ahp_types::common::ROOT_RESOURCE_URI, "session": uri, "changes": changes}),
        );
    }

    /// Send a root notification about a session to the root subscribers that
    /// may see it.
    fn notify_root_owner(&mut self, session: &str, method: &str, params: Value) {
        let entry = self.sessions.get(session);
        let Some(owner) = entry
            .filter(|s| s.parent.is_none())
            .map(|s| s.owner.clone())
        else {
            return;
        };
        self.send_root(&owner, notification(method, params));
    }

    /// Send a message to an owner's clients that follow the root channel.
    fn send_root(&mut self, owner: &OwnerId, message: String) {
        let message = Arc::new(message);
        let watching: Vec<ConnId> = self
            .root_subs
            .iter()
            .copied()
            .filter(|conn| self.conns.get(conn).is_some_and(|c| &c.owner == owner))
            .collect();
        for conn in watching {
            let root = ahp_types::common::ROOT_RESOURCE_URI;
            self.send_on(conn, root, Arc::clone(&message), None);
        }
    }

    /// How many sessions `owner` has here, as `listSessions` lists them.
    fn session_count(&self, owner: &OwnerId) -> i64 {
        let sessions = self.sessions.values();
        let count = sessions
            .filter(|s| &s.owner == owner && s.parent.is_none())
            .count();
        i64::try_from(count).unwrap_or(i64::MAX)
    }

    fn session_count_envelope(&self, owner: &OwnerId, seq: u64) -> Value {
        json!({
            "channel": ahp_types::common::ROOT_RESOURCE_URI,
            "action": {
                "type": "root/activeSessionsChanged",
                "activeSessions": self.session_count(owner),
            },
            "serverSeq": seq,
        })
    }

    /// Send an owner's clients their number of sessions.
    fn publish_session_count(&mut self, owner: &OwnerId) {
        self.seq += 1;
        self.sessions_changed.insert(owner.clone(), self.seq);
        let envelope = self.session_count_envelope(owner, self.seq);
        self.send_root(owner, notification("action", envelope));
    }

    /// Remove a client from a session's active clients, failing the tool
    /// calls it was running first, since nobody is left to finish them.
    fn remove_active_client(&mut self, session: &str, client_id: &str) {
        let Some(entry) = self.sessions.get(session) else {
            return;
        };
        if !is_active_client(&entry.state, client_id) {
            return;
        }
        self.end_calls_of(session, client_id);
        self.commit_internal(
            session,
            action(json!({"type": "session/activeClientRemoved", "clientId": client_id})),
        );
    }

    /// End the calls that wait for a client which left.
    fn end_calls_of(&mut self, session: &str, client_id: &str) {
        let Some(entry) = self.sessions.get(session) else {
            return;
        };
        let chats = entry.state.chats.iter();
        let chats = chats.map(|chat| chat.resource.clone()).collect();
        self.end_client_calls(chats, |client| client == client_id);
    }

    /// End the calls in these chats of the clients that are `gone`.
    fn end_client_calls(&mut self, chats: Vec<String>, gone: impl Fn(&str) -> bool) {
        for chat_uri in chats {
            let Some(turn) = self
                .chats
                .get(&chat_uri)
                .and_then(|c| c.state.active_turn.clone())
            else {
                continue;
            };
            for part in &turn.response_parts {
                let ResponsePart::ToolCall(part) = part else {
                    continue;
                };
                let ToolCallState::Running(running) = &part.tool_call else {
                    continue;
                };
                if !client_owner(running.contributor.as_ref()).is_some_and(&gone) {
                    continue;
                }
                self.commit_internal(
                    &chat_uri,
                    action(json!({
                        "type": "chat/toolCallComplete",
                        "turnId": turn.id,
                        "toolCallId": running.tool_call_id,
                        "result": {
                            "success": false,
                            "pastTenseMessage": "The client that provided this tool disconnected.",
                        },
                    })),
                );
            }
        }
    }

    // ── Adapter lifecycle ──────────────────────────────────────────────

    pub(super) fn attached_count(&self) -> usize {
        self.sessions.values().filter(|s| s.attached).count() + self.stopping
    }

    /// Start a queued detach: the session stops counting as attached and its
    /// slot is held until the adapter has stopped. Runs on the session queue,
    /// so the jobs before it still saw the adapter running. Returns whether
    /// there was an adapter to stop.
    pub(super) fn begin_detach(&mut self, uri: &str) -> bool {
        // The decision was made earlier; abandon it if the session is in use now.
        let idle = self.is_idle(uri, self.idle_timeout_of(uri));
        let Some(entry) = self.sessions.get_mut(uri) else {
            return false;
        };
        entry.detaching = false;
        // Nobody can write to it again.
        let idle = idle || (entry.extras.first_closed && entry.attached);
        if !idle || entry.rewinding {
            return false;
        }
        entry.attached = false;
        self.stopping += 1;
        true
    }

    /// Whether a running agent has yet to say how full its context is, in a chat
    /// that has messages. A turn that waits to start will say so itself.
    pub(super) fn lacks_context(&self, uri: &str) -> bool {
        let Some(entry) = self.sessions.get(uri).filter(|entry| entry.attached) else {
            return false;
        };
        let state = &entry.state;
        let chat = state.default_chat.as_ref();
        let chat = chat.and_then(|chat| self.chats.get(chat));
        let meta = state.meta.as_ref();
        chat.is_some_and(|chat| !chat.state.turns.is_empty() && chat.state.active_turn.is_none())
            && !meta.is_some_and(|meta| meta.contains_key(crate::map::CONTEXT_KEY))
    }

    /// Another process went on with the session: the adapter lets go of it, and
    /// its slot is held until it has. Returns whether there was one.
    pub(super) fn let_go(&mut self, uri: &str) -> bool {
        let Some(entry) = self.sessions.get_mut(uri).filter(|entry| entry.attached) else {
            return false;
        };
        entry.attached = false;
        self.stopping += 1;
        true
    }

    /// Take a chat's session out of the archive, since a client goes on with it.
    pub(super) fn leave_archive(&mut self, chat: &str) {
        let Some(session) = self.session_of(chat).map(|own| self.shown_in(&own)) else {
            return;
        };
        if self
            .sessions
            .get(&session)
            .is_some_and(|entry| entry.extras.archived)
        {
            self.commit_internal(
                &session,
                action(json!({"type": "session/isArchivedChanged", "isArchived": false})),
            );
        }
    }

    /// Tell a stopped session's agent that its clients archived or unarchived
    /// it, if it does not know yet. ACP's archive ends a session's work, so
    /// one that still runs is archived once it has stopped.
    pub(super) fn settle_archive(&mut self, uri: &str) {
        let due = self.sessions.get(uri).is_some_and(|entry| {
            !entry.attached && entry.extras.archived != entry.extras.agent_archived
        });
        if due {
            self.enqueue(uri, Job::Archive);
        }
    }

    /// The agent has the session in its archive now, or no longer.
    pub(super) fn agent_archived(&mut self, uri: &str, archived: bool) {
        if let Some(entry) = self.sessions.get_mut(uri)
            && entry.extras.agent_archived != archived
        {
            entry.extras.agent_archived = archived;
            self.enqueue(uri, Job::PersistExtras(None));
        }
    }

    /// The sessions without a known id that an agent makes, or made in vain,
    /// for anyone but `owner`.
    pub(super) fn unnamed_of_others(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
    ) -> Vec<Unnamed> {
        let all = self.unnamed.iter();
        all.filter(|one| one.provider == provider && one.owner != *owner)
            .cloned()
            .collect()
    }

    /// The agent has opened the session, so looking at it may as well.
    pub(super) fn opened(&mut self, uri: &str) {
        if let Some(entry) = self.sessions.get_mut(uri)
            && std::mem::take(&mut entry.extras.unopened)
        {
            self.enqueue(uri, Job::PersistExtras(None));
        }
    }

    /// An adapter that was being stopped has stopped.
    pub(super) fn stopped(&mut self) {
        self.stopping = self.stopping.saturating_sub(1);
    }

    /// The disposed session's index row is gone; restore may see the id again.
    pub(super) fn finish_dispose(&mut self, uri: &str) {
        self.disposing.remove(uri);
        // Who read the index before this can still have its row.
        self.disposals += 1;
        self.resumed.retain(|_, (held, _)| held != uri);
    }

    /// Whether a disposed session still waits for its index row to go.
    pub(super) fn is_disposing(&self, uri: &str) -> bool {
        self.disposing.contains(uri)
    }

    /// The account the session at `uri` runs under, once it is stored, and when
    /// the start of its agent began. `None` while none runs: what one that was
    /// stopped said last must not count for the next account.
    pub(super) fn account_of(&self, uri: &str) -> Option<(AccountId, Instant)> {
        let entry = self.sessions.get(uri).filter(|entry| entry.attached)?;
        Some((entry.record.as_ref()?.account.clone()?, entry.began))
    }

    /// Whether an update with these `params` is of a subagent's session.
    pub(super) fn of_subagent(&self, uri: &str, params: &Value) -> bool {
        let own = self
            .sessions
            .get(uri)
            .and_then(|entry| entry.record.as_ref()?.provider_session_id.as_deref());
        let of = params["sessionId"].as_str();
        own.is_some() && of.is_some() && own != of
    }

    /// The session's index row with its title and working directories as the
    /// session state has them now, or `None` when it has no row yet.
    pub(super) fn refreshed_record(&mut self, uri: &str) -> Option<SessionRecord> {
        let entry = self.sessions.get_mut(uri)?;
        let record = entry.record.as_mut()?;
        record.title = (!entry.state.title.is_empty()).then(|| entry.state.title.clone());
        record.working_directories = entry
            .state
            .working_directories
            .iter()
            .flatten()
            .filter_map(|dir| dispatchable::uri_path(dir))
            .collect();
        Some(record.clone())
    }

    /// Note the `facts` that go to the agent of `uri` with the message that
    /// starts `turn` of `chat`, or with the message `steer` into it, without
    /// those it has read. Returns the ones that go.
    pub(super) fn told(
        &mut self,
        uri: &str,
        chat: &str,
        turn: &str,
        steer: Option<&str>,
        facts: Vec<String>,
    ) -> Vec<String> {
        let state = self.chats.get(chat).map(|chat| &chat.state);
        let is_there = |id: &str| {
            state.is_some_and(|it| {
                let open = it.active_turn.as_ref().is_some_and(|turn| turn.id == id);
                open || it.turns.iter().any(|turn| turn.id == id)
            })
        };
        self.sessions
            .get_mut(uri)
            .map(|entry| entry.told.add(turn, steer, facts, is_there))
            .unwrap_or_default()
    }

    pub(super) fn set_attached(
        &mut self,
        uri: &str,
        record: Option<SessionRecord>,
        reopens: bool,
        began: Instant,
    ) {
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.attached = true;
            entry.unread = false;
            entry.reopens = reopens;
            entry.began = began;
            entry.last_activity = Instant::now();
            if let Some(mut record) = record {
                // It can have changed while the agent started.
                if let Some(now) = &entry.record {
                    record.updated_at = record.updated_at.max(now.updated_at);
                }
                entry.record = Some(record);
            }
            if entry.renamed.is_some() {
                // It waited for an agent to run.
                self.enqueue(uri, Job::Rename);
            }
        }
        self.show_account(uri);
    }

    /// Tell clients which account the session at `uri` is under now.
    pub(super) fn show_account(&mut self, uri: &str) {
        let Some(entry) = self.sessions.get(uri) else {
            return;
        };
        let account = entry.record.as_ref().and_then(shown_account);
        let meta = entry.state.meta.as_ref();
        if account.as_ref() == meta.and_then(|meta| meta.get(ACCOUNT_KEY)) {
            return;
        }
        drop(self.update_meta(uri, |meta| {
            match account {
                Some(account) => meta.insert(ACCOUNT_KEY.to_owned(), account),
                None => meta.remove(ACCOUNT_KEY),
            };
        }));
    }

    /// Change a session's `_meta` and send it, with no other change between
    /// the read and the write.
    pub(super) fn update_meta(
        &mut self,
        uri: &str,
        change: impl FnOnce(&mut Map<String, Value>),
    ) -> Result<u64, String> {
        let before = &self.sessions.get(uri).ok_or("unknown channel")?.state.meta;
        let mut meta = before.clone().unwrap_or_default();
        change(&mut meta);
        self.summarize(uri, before.as_ref(), &mut meta);
        self.dispatch_server(
            uri,
            StateAction::SessionMetaChanged(ahp_types::actions::SessionMetaChangedAction {
                meta: Some(meta),
            }),
        )
    }

    /// Bring a subagent's chat up to date, adding it to the session first when
    /// `add` is set. One a client disposed since stays gone.
    pub(super) fn set_worker_chat(
        &mut self,
        session: &str,
        uri: &str,
        worker: WorkerChat,
        add: bool,
    ) {
        let Some(owner) = self.sessions.get(session) else {
            return;
        };
        let since = if owner.reading {
            owner.modified_at().to_owned()
        } else {
            now()
        };
        let added = add && !self.chats.contains_key(uri);
        if added {
            let mut state = empty_chat(uri, &since);
            state.provider = self.foreign_provider(session);
            let entry = ChatEntry {
                inc: self.next_inc(),
                session: session.to_owned(),
                state,
                subs: HashSet::new(),
                views: HashMap::new(),
                cancellable: false,
                held: false,
                taken: Vec::new(),
                told: telemetry::Told::default(),
                doing: doing::Told::default(),
                arrived: None,
                changed: None,
                turn: None,
            };
            self.chats.insert(uri.to_owned(), entry);
        }
        let Some(entry) = self.chats.get_mut(uri) else {
            return;
        };
        entry.cancellable = worker.cancellable;
        // AHP has no chat action for these: subscribers of the session see
        // them in its catalog, and the chat's own in their next snapshot.
        let chat = &mut entry.state;
        chat.title = worker.title;
        chat.interactivity = Some(ChatInteractivity::ReadOnly);
        chat.working_directories = worker.working_directories;
        chat.origin = worker
            .origin
            .and_then(|origin| serde_json::from_value(origin).ok());
        if added {
            let summary = chat_summary(chat);
            self.commit_internal(
                session,
                action(json!({"type": "session/chatAdded", "summary": summary})),
            );
            self.sync_config(session);
        } else {
            self.sync_chat(uri);
        }
    }

    /// Apply actions to a chat with no turn running, all or none. Not to one
    /// whose last turn can be resumed, since only the last turn can be.
    pub(super) fn dispatch_if_idle(&mut self, chat: &str, actions: Vec<StateAction>) -> bool {
        let idle = self.chats.get(chat).is_some_and(|entry| {
            entry.state.active_turn.is_none()
                && dispatchable::resumable_turn(&entry.state).is_none()
                && self
                    .sessions
                    .get(&entry.session)
                    .is_some_and(|s| s.state.lifecycle == SessionLifecycle::Ready)
        });
        if idle {
            for action in actions {
                if let Err(error) = self.dispatch_server(chat, action) {
                    tracing::debug!(surface = "agent_host", error, "idle action skipped");
                }
            }
        }
        idle
    }

    /// Apply the actions `edit` makes from a chat's state, with nothing in
    /// between.
    pub(super) fn edit_chat(
        &mut self,
        chat: &str,
        edit: impl FnOnce(&ChatState) -> Vec<StateAction>,
    ) {
        let Some(entry) = self.chats.get(chat) else {
            return;
        };
        for action in edit(&entry.state) {
            if let Err(error) = self.dispatch_server(chat, action) {
                tracing::warn!(surface = "agent_host", chat, error, "chat edit skipped");
            }
        }
    }

    /// After a restarted agent was asked to go back to `wanted`: keep those for
    /// its next start too, but not the ones in `lost` it will not take. Nor
    /// one it gave no answer for twice in a row, returned here: that one may be
    /// what stops the agent, and the session could never run again.
    pub(super) fn settle_settings(
        &mut self,
        uri: &str,
        wanted: &Map<String, Value>,
        lost: &[Unset],
    ) -> Option<String> {
        let silent = lost
            .iter()
            .find(|unset| !unset.refused)
            .map(|unset| unset.key.clone());
        let before = self.sessions.get_mut(uri)?.unanswered.take();
        let given_up = silent.clone().filter(|_| before == silent);
        if wanted.is_empty() {
            return None;
        }
        let gone = |key: &str| {
            given_up.as_deref() == Some(key)
                || lost.iter().any(|unset| unset.refused && unset.key == key)
        };
        let kept: Map<String, Value> = wanted
            .iter()
            .filter(|(key, _)| !gone(key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        self.forget_settings(uri, gone);
        self.keep_settings(uri, &kept);
        if given_up.is_none() {
            self.sessions.get_mut(uri)?.unanswered = silent;
        }
        given_up
    }

    /// Hold the next message back to show the person `lost`. `asked` is what
    /// the agent was just asked for, which replaces what an earlier start said.
    pub(super) fn hold_for_lost(
        &mut self,
        uri: &str,
        asked: &Map<String, Value>,
        lost: &[Unset],
        given_up: Option<&str>,
    ) {
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        entry.lost.retain(|key, _| !asked.contains_key(key));
        // A change on its way went with the agent that stopped.
        for lost in entry.lost.values_mut() {
            lost.changing = false;
        }
        entry.lost.extend(lost.iter().map(|unset| {
            let lost = Lost {
                wanted: asked.get(&unset.key).cloned().unwrap_or_default(),
                why: unset.why.clone(),
                given_up: given_up == Some(&unset.key),
                changing: false,
            };
            (unset.key.clone(), lost)
        }));
    }

    /// A client's change of these settings goes to the agent. Until it answers
    /// there is no loss to show: a message sent now waits for that answer.
    pub(super) fn change_sent(&mut self, uri: &str, change: &Map<String, Value>) {
        if let Some(entry) = self.sessions.get_mut(uri) {
            for (key, lost) in &mut entry.lost {
                lost.changing |= change.contains_key(key);
            }
        }
    }

    /// The agent answered a client's change of a setting. `settled` when it
    /// took it, or when the person is told otherwise that it did not.
    pub(super) fn change_answered(&mut self, uri: &str, key: &str, settled: bool) {
        if let Some(entry) = self.sessions.get_mut(uri) {
            if settled {
                entry.lost.remove(key);
            } else if let Some(lost) = entry.lost.get_mut(key) {
                lost.changing = false;
            }
        }
    }

    /// Why a message must not go out now, and whether it is the first held
    /// back for that: then a [`Job::EndHold`] must follow. `starts` says
    /// whether the message would start a turn, and `confirmed` is what the agent
    /// has: the session's own values can hold a change still on its way.
    pub(super) fn hold_back(
        &mut self,
        uri: &str,
        starts: bool,
        confirmed: &Map<String, Value>,
    ) -> Option<(String, bool)> {
        let entry = self.sessions.get_mut(uri)?;
        if let Some(why) = &entry.held {
            return Some((why.clone(), false));
        }
        if !starts {
            return None;
        }
        let mut words = Vec::new();
        entry.lost.retain(|key, lost| {
            if lost.changing {
                return true;
            }
            let now = confirmed.get(key);
            // A late answer can still have brought it back.
            if now != Some(&lost.wanted) {
                let now = now.map_or_else(
                    || "it is not offered now".to_owned(),
                    |value| format!("it is now {value}"),
                );
                let again = if lost.given_up {
                    " and will not be asked for again"
                } else {
                    ""
                };
                words.push(format!(
                    "{key} could not go back to {}: {}; {now}{again}.",
                    lost.wanted, lost.why
                ));
            }
            false
        });
        if words.is_empty() {
            return None;
        }
        let why = format!(
            "Your message was not sent. The agent restarted and {} Check the settings, then send it again.",
            words.join(" ")
        );
        entry.held = Some(why.clone());
        Some((why, true))
    }

    /// See [`Job::EndHold`].
    pub(super) fn end_hold(&mut self, uri: &str) {
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.held = None;
        }
    }

    /// Remember settings the agent confirmed, for its next start.
    pub(super) fn keep_settings(&mut self, uri: &str, settings: &Map<String, Value>) {
        if let Some(entry) = self.sessions.get_mut(uri) {
            // It answers for that one after all.
            entry.unanswered.take_if(|key| settings.contains_key(key));
            for (key, value) in settings {
                if entry.extras.settings.len() < MAX_KEPT_SETTINGS
                    || entry.extras.settings.contains_key(key)
                {
                    entry.extras.settings.insert(key.clone(), value.clone());
                }
            }
            self.enqueue(uri, Job::PersistExtras(None));
        }
    }

    pub(super) fn keep_own_names(&mut self, uri: &str, names: crate::OwnNames) {
        if let Some(entry) = self.sessions.get_mut(uri)
            && entry.extras.own_names != names
        {
            entry.extras.own_names = names;
            self.enqueue(uri, Job::PersistExtras(None));
        }
    }

    /// Stop keeping the settings `gone` picks for the agent's next start.
    pub(super) fn forget_settings(&mut self, uri: &str, gone: impl Fn(&str) -> bool) {
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        let before = entry.extras.settings.len();
        entry.extras.settings.retain(|key, _| !gone(key));
        if entry.extras.settings.len() != before {
            self.enqueue(uri, Job::PersistExtras(None));
        }
    }

    /// Set the session config the agent's session result describes. AHP has
    /// no action that sets a schema, so it lands in the state before the
    /// session is ready, and subscribers see it in their snapshot. It is kept
    /// for a restart too, where a key in `pending` (a client's change the agent
    /// has not answered) stays as it was: the agent may still refuse it.
    pub(super) fn set_session_config(
        &mut self,
        uri: &str,
        mut config: ahp_types::state::SessionConfigState,
        pending: &HashSet<String>,
    ) {
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.state.config = Some(config.clone());
            for key in pending {
                let kept = entry.extras.config.as_ref();
                match kept.and_then(|kept| kept.values.get(key)).cloned() {
                    Some(value) => config.values.insert(key.clone(), value),
                    None => config.values.remove(key),
                };
            }
            // An agent without settings leaves nothing to keep.
            let kept = entry.extras.config.as_ref();
            let same = kept.map_or(config.schema.properties.is_empty(), |kept| *kept == config);
            if !same {
                entry.extras.config = Some(config);
                self.enqueue(uri, Job::PersistExtras(None));
            }
        }
        self.sync_config(uri);
        if let Some(owner) = self.sessions.get(uri).map(|entry| entry.owner.clone()) {
            self.refresh_models(&owner);
        }
    }

    /// The owner's most recently used session of `provider`, under `account` if
    /// one is named, whose agent said what it offers.
    fn last_configured(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: Option<&AccountId>,
    ) -> Option<&SessionEntry> {
        self.sessions
            .values()
            .filter(|entry| entry.owner == *owner && entry.provider == provider)
            .filter(|entry| {
                let record = entry.record.as_ref();
                account.is_none_or(|account| {
                    record.is_some_and(|record| record.account.as_ref() == Some(account))
                })
            })
            // One whose agent has not started only shows another's.
            .filter(|entry| entry.state.lifecycle == SessionLifecycle::Ready)
            .filter(|entry| {
                let config = entry.state.config.as_ref();
                config.is_some_and(|config| !config.schema.properties.is_empty())
            })
            .max_by_key(|entry| entry.modified_at())
    }

    /// The session's adapter ended: end its active turns with an error, since
    /// no agent is left to finish them.
    pub(super) fn exited(&mut self, uri: &str, reason: &str) {
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        entry.attached = false;
        entry.exits += 1;
        if !self.ending {
            self.record_event(uri, None, Event::new(EventKind::Exited));
        }
        let Some(entry) = self.sessions.get(uri) else {
            return;
        };
        if self.ending {
            self.end_work(uri, None, HOST_STOPPED.0, HOST_STOPPED.1);
        } else if entry.kept_settings.is_some() {
            // It only read the history. What was sent meanwhile is for the next.
            self.end_own_work(uri);
        } else {
            self.end_work(uri, None, "providerExited", reason);
        }
        self.settle_archive(uri);
    }

    /// Labby is stopping: end what every session does, saying so. The receivers
    /// hear when the replies cut off with it are written down.
    pub(super) fn end_all(&mut self) -> Vec<oneshot::Receiver<bool>> {
        self.ending = true;
        let running = self.chats.values();
        let running = running.filter(|chat| chat.state.active_turn.is_some());
        let running: Vec<String> = running.map(|chat| self.shown_in(&chat.session)).collect();
        if !running.is_empty() {
            let sessions: BTreeSet<&String> = running.iter().collect();
            tracing::info!(
                surface = "agent_host",
                replies = running.len(),
                sessions = ?sessions,
                "ending running replies because Labby is stopping"
            );
        }
        let sessions: Vec<String> = self.sessions.keys().cloned().collect();
        for uri in &sessions {
            self.end_work(uri, None, HOST_STOPPED.0, HOST_STOPPED.1);
        }
        // Also the end of one that finished just before.
        let kept = |uri: &String| {
            let entry = &self.sessions[uri];
            entry.attached
                || entry.extras_unsaved
                || entry.extras_queued
                || entry.draft_unsaved
                || !entry.extras.replies.is_empty()
        };
        let sessions: Vec<String> = sessions.into_iter().filter(kept).collect();
        let write = |uri: &String| {
            let (written, heard) = oneshot::channel();
            self.enqueue(uri, Job::PersistExtras(Some(written)));
            heard
        };
        sessions.iter().map(write).collect()
    }

    /// The agent was stopped: end what it was doing by itself, which it can say
    /// no more of. A client's turn waits for the next start.
    pub(super) fn end_own_work(&mut self, uri: &str) {
        for chat_uri in self.own_chats(uri) {
            let Some(entry) = self.chats.get(&chat_uri) else {
                continue;
            };
            let chat = &entry.state;
            let worker = chat.interactivity == Some(ChatInteractivity::ReadOnly);
            let own = chat
                .active_turn
                .as_ref()
                .filter(|turn| worker || turn.message.origin.kind == MessageKind::Agent);
            let ended = own.map(|turn| {
                json!({
                    "type": "chat/turnComplete",
                    "turnId": turn.id,
                    "duration": entry.elapsed_ms(),
                })
            });
            let work = chat.background_work.iter().flatten();
            let removed = work.filter_map(|work| {
                let id = to_value(work)["id"].as_str()?.to_owned();
                Some(json!({"type": "chat/backgroundWorkRemoved", "id": id}))
            });
            let actions: Vec<Value> = removed.chain(ended).collect();
            for ending in actions {
                self.commit_internal(&chat_uri, action(ending));
            }
        }
    }

    /// The agent no longer runs for the session: end what its chats show it
    /// doing, but not the turn of the chat `except`, which waits for the next
    /// start.
    pub(super) fn end_work(&mut self, uri: &str, except: Option<&str>, kind: &str, reason: &str) {
        for chat_uri in self.own_chats(uri) {
            let Some(chat) = self.chats.get_mut(&chat_uri) else {
                continue;
            };
            chat.cancellable = false;
            // No agent is left to resume a subagent's turn with.
            let resumable = chat.state.interactivity != Some(ChatInteractivity::ReadOnly);
            let work: Vec<String> = chat
                .state
                .background_work
                .iter()
                .flatten()
                .filter_map(|work| Some(to_value(work)["id"].as_str()?.to_owned()))
                .collect();
            for id in work {
                self.commit_internal(
                    &chat_uri,
                    action(json!({"type": "chat/backgroundWorkRemoved", "id": id})),
                );
            }
            let Some((chat, turn)) = self
                .chats
                .get(&chat_uri)
                .filter(|_| except != Some(chat_uri.as_str()))
                .and_then(|c| Some((c, c.state.active_turn.as_ref()?)))
            else {
                continue;
            };
            let next = action(json!({
                "type": "chat/error",
                "turnId": turn.id,
                "duration": chat.elapsed_ms(),
                "part": {
                    "kind": "error",
                    "error": {"errorType": kind, "message": reason},
                    "resumable": resumable,
                },
            }));
            self.commit_internal(&chat_uri, next);
        }
    }

    /// Sessions whose adapter has been idle longer than the limit: attached,
    /// with no active turn and no subscribers. Marks them detached; the
    /// caller closes their adapters.
    /// Attached, unwatched, with no active turn, quiet past `timeout`, and
    /// run by an agent that can open the session again.
    fn is_idle(&self, uri: &str, timeout: Duration) -> bool {
        let Some(s) = self.sessions.get(uri) else {
            return false;
        };
        s.attached
            // A run's work is done, and nobody may ever come to close it.
            && (s.reopens || s.extras.automation.is_some())
            && s.subs.is_empty()
            && s.last_activity.elapsed() >= timeout
            && self.is_quiet(uri)
            && self.own_chats(uri).iter().all(|chat| {
                let chat = self.chats.get(chat);
                chat.is_none_or(|chat| chat.subs.is_empty())
            })
    }

    /// Refuse a session that `conn` cannot see, or that has not started yet.
    pub(super) fn has_started(&self, conn: ConnId, uri: &str) -> Result<(), RpcError> {
        self.visible_inc(conn, uri)
            .filter(|_| kind_of(uri) == Some(Kind::Session))
            .ok_or_else(|| not_found(uri))?;
        if self.sessions[uri].state.lifecycle == SessionLifecycle::Creating {
            return Err(rpc_error(
                rpc_codes::INVALID_REQUEST,
                "session is not ready",
            ));
        }
        Ok(())
    }

    /// The entries that run the chats of the session at `uri`, its own first,
    /// or why they cannot leave this host together now.
    pub(super) fn chats_to_move(&self, uri: &str) -> Result<Vec<String>, String> {
        let entry = self.sessions.get(uri).ok_or("the session is gone")?;
        if entry.parent.is_some() {
            return Err("it is a chat of another session, and moves with that".to_owned());
        }
        let mut chats = self.children(uri);
        chats.sort_unstable();
        chats.insert(0, uri.to_owned());
        for uri in &chats {
            if self.sessions[uri].state.lifecycle == SessionLifecycle::Creating {
                return Err("one of its chats is still starting".to_owned());
            }
            self.at_rest(uri)?;
        }
        Ok(chats)
    }

    /// Why an entry cannot leave this host now, if it cannot: its agent works
    /// on something, or is about to.
    pub(super) fn at_rest(&self, uri: &str) -> Result<(), String> {
        let entry = self.sessions.get(uri).ok_or("the session is gone")?;
        if entry.rewinding || entry.reading {
            return Err("its agent is still busy with its history".to_owned());
        }
        if entry.deleting || entry.moving || entry.reopening > 0 {
            return Err("it is being changed or deleted".to_owned());
        }
        for chat in &entry.state.chats {
            let Some(chat) = self.chats.get(&chat.resource) else {
                continue;
            };
            if chat.state.active_turn.is_some()
                || chat.state.background_work.iter().flatten().next().is_some()
            {
                return Err("its agent is still working".to_owned());
            }
            if chat.state.steering_message.is_some()
                || chat.state.queued_messages.iter().flatten().next().is_some()
            {
                return Err("a message is still waiting for its agent".to_owned());
            }
        }
        Ok(())
    }

    pub(super) fn take_idle(&mut self) {
        let idle: Vec<String> = self
            .sessions
            .iter()
            .filter(|(uri, s)| !s.detaching && self.is_idle(uri, self.idle_timeout_of(uri)))
            .map(|(uri, _)| uri.clone())
            .collect();
        for uri in &idle {
            tracing::info!(
                surface = "agent_host",
                action = "idle_reap",
                session = uri,
                "stopping idle agent"
            );
            if let Some(entry) = self.sessions.get_mut(uri) {
                entry.detaching = true;
            }
            self.enqueue(uri, Job::Detach);
        }
    }

    /// Copies of state, for the mapper.
    pub(super) fn session_state(&self, uri: &str) -> Option<SessionState> {
        self.sessions.get(uri).map(|s| s.state.clone())
    }

    /// Whether a chat shows a turn, running or ended.
    pub(super) fn has_turn(&self, chat: &str, turn_id: &str) -> bool {
        self.chats.get(chat).is_some_and(|chat| {
            let state = &chat.state;
            let active = state.active_turn.as_ref().map(|turn| &turn.id);
            active
                .into_iter()
                .chain(state.turns.iter().map(|turn| &turn.id))
                .any(|id| id == turn_id)
        })
    }

    /// The turn above `turn_id` in a chat: `None` when the chat does not show
    /// `turn_id`, and `Some(None)` when it is the first.
    pub(super) fn turn_before(&self, chat: &str, turn_id: &str) -> Option<Option<String>> {
        let state = &self.chats.get(chat)?.state;
        let at = match state.turns.iter().position(|turn| turn.id == turn_id) {
            Some(at) => at,
            None => {
                state
                    .active_turn
                    .as_ref()
                    .filter(|turn| turn.id == turn_id)?;
                state.turns.len()
            }
        };
        let above = at.checked_sub(1).and_then(|above| state.turns.get(above));
        Some(above.map(|turn| turn.id.clone()))
    }

    pub(super) fn chat_state(&self, uri: &str) -> Option<ChatState> {
        self.chats.get(uri).map(|c| c.state.clone())
    }
}

/// Whether the history up to a listed cursor has the prompt that carried the
/// session's instructions: that of the turn `instructed`. Counts as without when
/// either is not known, since hearing them twice does less harm than never.
fn has_instructions(chat: &ChatState, cursor: &Value, instructed: Option<&str>) -> bool {
    let active = chat.active_turn.iter().map(|turn| turn.id.as_str());
    let turns = chat.turns.iter().map(|turn| turn.id.as_str());
    let turns: Vec<&str> = turns.chain(active).collect();
    let at = |id: &str| turns.iter().position(|turn| *turn == id);
    let turn = cursor.get("turnId").and_then(Value::as_str).and_then(at);
    let (Some(turn), Some(carrier)) = (turn, instructed.and_then(at)) else {
        return false;
    };
    let anchor = &cursor["anchor"];
    let cut = &cursor["truncate"];
    // A cut there does not keep the turn.
    let before = (anchor["type"] == "user_message" && anchor["position"] == "before")
        || (cut.is_object() && cut["turnId"] != cursor["turnId"]);
    turn > carrier || (turn == carrier && !before)
}

/// Hooks for the shared AHP reducer fixtures (`ahp_fixtures.rs`).
#[cfg(test)]
impl Core {
    /// Put a fixture's state on CHANNEL as the host's own: the root, a
    /// session, or the default chat of a ready session.
    pub(super) fn seed_for_test(&mut self, channel: &str, state: Value) -> Result<(), String> {
        let owner = OwnerId::new("fixture");
        let at = now();
        match kind_of(channel).ok_or("unknown channel")? {
            Kind::Root => self.root = from_fixture(state)?,
            Kind::Automations => *self.catalogue(&owner) = from_fixture(state)?,
            Kind::AutomationRun => self.seed_run_for_test(channel, owner, from_fixture(state)?),
            Kind::Telemetry => return Err("it has no state".to_owned()),
            Kind::Session => drop(self.insert_session(
                channel,
                owner,
                ProviderKind::Claude,
                from_fixture(state)?,
                at.clone(),
                at,
                None,
                SessionExtras::default(),
            )),
            Kind::Chat => {
                let parent = session_state(
                    ProviderKind::Claude,
                    SessionLifecycle::Ready,
                    Vec::new(),
                    Vec::new(),
                    channel.to_owned(),
                    &at,
                );
                drop(self.insert_session(
                    "ahp-session:/fixture",
                    owner,
                    ProviderKind::Claude,
                    parent,
                    at.clone(),
                    at,
                    None,
                    SessionExtras::default(),
                ));
                self.chats.get_mut(channel).ok_or("no default chat")?.state = from_fixture(state)?;
            }
            Kind::Annotations => {
                self.seed_for_test(
                    "ahp-chat:/fixture",
                    to_value(&empty_chat("ahp-chat:/fixture", &at)),
                )?;
                let entry = self.annotated_mut(channel).ok_or("no session")?;
                entry.extras.annotations = from_fixture(state["annotations"].clone())?;
            }
            Kind::Watch => return Err("seed watches with add_watch".to_owned()),
            Kind::Terminal => self.seed_terminal_for_test(channel, from_fixture(state)?),
            Kind::Changeset => self.seed_changeset_for_test(channel, from_fixture(state)?),
            Kind::Canvas => self.seed_canvas_for_test(channel, owner, from_fixture(state)?),
        }
        Ok(())
    }

    pub(super) fn root_state(&self) -> RootState {
        self.root.clone()
    }

    /// The serverSeq of the last accepted action.
    pub(super) const fn seq_for_test(&self) -> u64 {
        self.seq
    }

    /// The envelopes accepted on CHANNEL after serverSeq SEQ, in order.
    pub(super) fn committed_since(&self, channel: &str, seq: u64) -> Vec<Value> {
        let floors = HashMap::from([(channel.to_owned(), seq)]);
        self.ring
            .since(&floors)
            .iter()
            .filter_map(|text| serde_json::from_str(text).ok())
            .collect()
    }
}

#[cfg(test)]
fn from_fixture<T: serde::de::DeserializeOwned>(state: Value) -> Result<T, String> {
    serde_json::from_value(state).map_err(|error| error.to_string())
}

/// A client's action that was read and is yet to be answered.
pub(super) struct Opened {
    pub(super) parsed: StateAction,
    /// As the host's types write it.
    canon: Value,
    pub(super) origin: Value,
    dedupe_key: String,
}

/// The session's `origin`, for one started for an automation's run.
fn session_origin(extras: &SessionExtras) -> Option<ahp_types::state::SessionOrigin> {
    let origin = extras.automation.clone()?;
    Some(ahp_types::state::SessionOrigin::Automation(origin))
}

/// A mapper ends a turn early when steering splits it while the agent's prompt
/// still runs; that completion marks itself.
fn is_steered(meta: Option<&Map<String, Value>>) -> bool {
    meta.and_then(|meta| meta.get("labby"))
        .and_then(|labby| labby.get("steered"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// The record key of a client, opaque outside this module.
#[derive(Debug, Clone)]
pub(super) struct ClientKeyRef(ClientKey);

/// The key in a session's `_meta` that says its chat has earlier messages which
/// it does not show, since only the agent has them.
const HISTORY_UNREAD: &str = "historyUnread";

pub(super) const NO_EFFECT: &str = "action has no effect on the current state";

fn not_found(uri: &str) -> RpcError {
    match kind_of(uri) {
        Some(Kind::Session) => rpc_error(
            ahp_codes::SESSION_NOT_FOUND,
            format!("session not found: {uri}"),
        ),
        Some(Kind::Chat) => rpc_error(ahp_codes::NOT_FOUND, format!("chat not found: {uri}")),
        Some(Kind::Terminal) => {
            rpc_error(ahp_codes::NOT_FOUND, format!("terminal not found: {uri}"))
        }
        _ => rpc_error(ahp_codes::NOT_FOUND, format!("channel not found: {uri}")),
    }
}

pub(super) fn notification(method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string()
}

fn unique(items: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    items
        .iter()
        .filter(|item| seen.insert(item.as_str()))
        .cloned()
        .collect()
}

fn is_active_client(state: &SessionState, client_id: &str) -> bool {
    state
        .active_clients
        .iter()
        .any(|c| c.client_id == client_id)
}

/// The session `_meta` key for the id of the account it is under.
const ACCOUNT_KEY: &str = "account";

/// The account clients are shown of a session: none for an agent that brings
/// its own login.
fn shown_account(record: &SessionRecord) -> Option<Value> {
    let account = record.account.as_ref();
    let account = account.filter(|_| record.provider.has_accounts())?;
    Some(account.as_str().into())
}

fn session_state(
    provider: ProviderKind,
    lifecycle: SessionLifecycle,
    working_directories: Vec<String>,
    active_clients: Vec<Value>,
    default_chat: String,
    created_at: &str,
) -> SessionState {
    let chat = empty_chat(&default_chat, created_at);
    let summary: Value = chat_summary(&chat);
    serde_json::from_value(json!({
        "provider": provider.as_str(),
        "title": "",
        "status": STATUS_IDLE,
        "lifecycle": lifecycle,
        "workingDirectories": working_directories,
        "activeClients": active_clients,
        "chats": [summary],
        "defaultChat": default_chat,
    }))
    .expect("session state literal")
}

fn empty_chat(uri: &str, at: &str) -> ChatState {
    serde_json::from_value(json!({
        "resource": uri,
        "title": "",
        "status": STATUS_IDLE,
        "modifiedAt": at,
        "turns": [],
    }))
    .expect("chat state literal")
}

/// Why the replay ring can drop an earlier action once it has this one: the slot
/// that both fill. For what changes often and leaves nothing behind.
fn replaced_by_next(channel: &str, action: &Value) -> Option<String> {
    let kind = action["type"].as_str()?;
    match kind {
        "chat/activityChanged" | "session/activityChanged" => Some(format!("{kind} {channel}")),
        "session/chatUpdated" => {
            let changes = action["changes"].as_object()?;
            let only = changes.len() == 1 && changes.contains_key("activity");
            only.then(|| format!("{kind} {channel} {}", action["chat"]))
        }
        _ => None,
    }
}

/// The chat whose status a session has in the list: one that waits for a
/// person, else one that failed, else one that runs, else the default chat, or
/// without one the chat that changed last. Of several in one state the default
/// chat counts, or else the first, so that chats that run side by side do not
/// take turns.
fn driver(state: &SessionState) -> Option<&ChatSummary> {
    let default = state.default_chat.as_deref();
    let default = state
        .chats
        .iter()
        .find(|chat| default == Some(&chat.resource));
    [STATUS_INPUT_NEEDED, STATUS_ERROR, STATUS_IN_PROGRESS]
        .into_iter()
        .find_map(|wanted| {
            let mut chats = default.into_iter().chain(&state.chats);
            chats.find(|chat| chat.status & ACTIVITY_MASK == wanted)
        })
        .or(default)
        .or_else(|| state.chats.iter().max_by_key(|chat| &chat.modified_at))
}

/// A chat's entry in the list of sessions.
fn listed_chat(chat: &ChatSummary) -> Value {
    let mut origin = chat.origin.clone();
    if let Some(ChatOrigin::SideChat { selection, .. }) = &mut origin {
        // It can be long, and every change of the session sends this again.
        *selection = None;
    }
    to_value(&SessionChatSummary {
        resource: chat.resource.clone(),
        title: chat.title.clone(),
        origin,
        interactivity: chat.interactivity,
        // Only one that is not the session's, as in the chat itself.
        provider: chat.provider.clone(),
        status: Some(chat.status),
        changes: None,
    })
}

/// A chat's catalog entry in its session. It is made after every action on the
/// chat, so it reads none of the messages.
fn chat_summary(chat: &ChatState) -> Value {
    to_value(&ChatSummary {
        resource: chat.resource.clone(),
        title: chat.title.clone(),
        status: chat.status,
        activity: chat.activity.clone(),
        modified_at: chat.modified_at.clone(),
        changes: chat.changes.clone(),
        origin: chat.origin.clone(),
        movable: chat.movable,
        interactivity: chat.interactivity,
        provider: chat.provider.clone(),
        working_directories: chat.working_directories.clone(),
    })
}

/// What the chat's active turn waits on, as session `inputNeeded` entries.
fn input_requests(chat_uri: &str, chat: &ChatState) -> Vec<Value> {
    let Some(turn) = &chat.active_turn else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for part in &turn.response_parts {
        match part {
            ResponsePart::InputRequest(input) if input.response.is_none() => out.push(json!({
                "kind": "chatInput",
                "id": format!("{chat_uri}#input:{}", input.request.id),
                "chat": chat_uri,
                "request": to_value(&input.request),
            })),
            ResponsePart::ToolCall(call) => {
                let Some(id) = tool_call_id_of(&call.tool_call) else {
                    continue;
                };
                // Nothing waits on most calls, and a turn can hold thousands.
                if !matches!(
                    &call.tool_call,
                    ToolCallState::PendingConfirmation(_)
                        | ToolCallState::PendingResultConfirmation(_)
                        | ToolCallState::Running(_)
                        | ToolCallState::AuthRequired(_)
                ) {
                    continue;
                }
                let id = format!("{chat_uri}#tool:{id}");
                // Only for a call that waits: this runs after every action, and
                // the calls that are over can hold a lot of text.
                let tool_call = || to_value(&call.tool_call);
                let request = match &call.tool_call {
                    ToolCallState::PendingConfirmation(_)
                    | ToolCallState::PendingResultConfirmation(_) => json!({
                        "kind": "toolConfirmation", "id": id, "chat": chat_uri,
                        "turnId": turn.id, "toolCall": tool_call(),
                    }),
                    ToolCallState::Running(running) => {
                        let Some(client) = client_owner(running.contributor.as_ref()) else {
                            continue;
                        };
                        json!({
                            "kind": "toolClientExecution", "id": id, "chat": chat_uri,
                            "turnId": turn.id, "clientId": client, "toolCall": tool_call(),
                        })
                    }
                    ToolCallState::AuthRequired(_) => json!({
                        "kind": "toolAuthentication", "id": id, "chat": chat_uri,
                        "turnId": turn.id, "toolCall": tool_call(),
                    }),
                    _ => continue,
                };
                out.push(request);
            }
            _ => {}
        }
    }
    out
}

/// The fields of `want` that differ from `have`, and whether `want` drops a
/// field `have` had (which a partial update cannot express).
fn diff(have: &Value, want: &Value) -> (Map<String, Value>, bool) {
    let empty = Map::new();
    let have = have.as_object().unwrap_or(&empty);
    let want = want.as_object().unwrap_or(&empty);
    let changes = want
        .iter()
        .filter(|(key, value)| have.get(*key) != Some(value))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let cleared = have.keys().any(|key| !want.contains_key(key));
    (changes, cleared)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_reports_changes_and_clears() {
        let (changes, cleared) = diff(&json!({"a": 1, "b": 2}), &json!({"a": 1, "b": 3}));
        assert_eq!(Value::Object(changes), json!({"b": 3}));
        assert!(!cleared);
        let (_, cleared) = diff(&json!({"a": 1, "b": 2}), &json!({"a": 1}));
        assert!(cleared);
    }

    #[test]
    fn a_cursor_above_the_first_prompt_has_no_instructions() {
        let turn = |id: &str| {
            json!({"id": id, "responseParts": [], "state": "complete",
                "message": {"text": id, "origin": {"kind": "user"}}})
        };
        let mut chat = empty_chat("ahp-chat:/c", "2026-12-25T00:00:00Z");
        chat.turns = serde_json::from_value(json!([turn("t1"), turn("t2")])).unwrap();
        // Behind the last thing said before `t2`, and so above it.
        let above = json!({"turnId": "t2", "truncate": {"turnId": "t1"},
            "anchor": {"type": "agent_message", "messageId": "m1", "position": "after"}});
        let below = json!({"turnId": "t2", "truncate": {"turnId": "t2"}});
        assert!(!has_instructions(&chat, &above, Some("t2")));
        assert!(has_instructions(&chat, &above, Some("t1")));
        assert!(has_instructions(&chat, &below, Some("t2")));
    }

    #[test]
    fn literals_build_protocol_types() {
        let state = session_state(
            ProviderKind::Claude,
            SessionLifecycle::Creating,
            vec!["file:///tmp".into()],
            Vec::new(),
            "ahp-chat:/c".into(),
            "2026-12-19T00:00:00Z",
        );
        assert_eq!(state.provider, "claude");
        assert_eq!(state.chats.len(), 1);
        assert!(matches!(
            action(json!({"type": "session/ready"})),
            StateAction::SessionReady(_)
        ));
    }
}

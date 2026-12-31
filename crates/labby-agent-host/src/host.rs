//! AHP host core: connections, channels, per-session sequence numbers,
//! subscriptions and replay after reconnect.
//!
//! The host serves AHP 1.1's root, session, chat, terminal and changeset channels to any
//! number of connections and keeps their state with the `ahp` crate's reducers. It
//! is generic over the crate's seams: it starts, resumes and stops adapters
//! through a [`ProviderRuntime`](crate::ProviderRuntime), picks their account
//! through an [`AccountResolver`](crate::AccountResolver), keeps the session
//! index in a [`SessionStore`](crate::SessionStore), and leaves translating
//! between AHP actions and ACP messages to a [`Mapper`].
//!
//! Every session belongs to one owner. A connection is opened for an owner,
//! and another owner's sessions do not exist for it: they are absent from
//! listings, snapshots, replay and root notifications, and commands on them
//! answer "not found".
//!
//! The structure is ported from go-ahp (MIT, <https://github.com/gosuda/go-ahp>);
//! ownership, caps, the idle reaper and restore follow Labby's ACP registry
//! retired in July 2026.

mod authenticate;
pub(crate) mod automations;
mod backlog;
mod dispatchable;
pub(crate) mod exit_evidence;
mod keeping;
mod mentions;
mod moving;
mod owners;
mod project;
mod replay;
#[cfg(unix)]
mod resources;
mod server;
mod settings_search;
mod state;
#[cfg_attr(not(unix), allow(dead_code))] // no shell ever starts there
mod terminal;
mod window;

use std::future::Future;

use ahp_types::actions::StateAction;
use ahp_types::commands::CompletionItem;
use ahp_types::state::Turn;

pub use automations::webhook::Signed as SignedWebhook;
pub use automations::{Admission, OwnerGate};
pub use keeping::{Keeper, MadeArtifact};
pub use moving::PART_BYTES as MOVE_PART_BYTES;
pub use owners::Limits;
pub use server::automations::webhooks::{OpenedWebhook, Receipt, Webhooks};
pub use server::{
    ChatPage, Connection, Connector, Dispatcher, Host, ImportedChat, ListedChat, MAX_CHATS,
    Skipped, agent_info, default_agents,
};
pub use state::{AloneAgent, Live, LiveSession, SessionPhase};

/// An installation-owned admission token. The host retains it while accepted
/// work is live; dropping the final clone releases the installation's lease.
#[derive(Clone)]
pub struct UpdateLease {
    _lease: std::sync::Arc<dyn Send + Sync>,
}

impl UpdateLease {
    pub fn new(lease: impl Send + Sync + 'static) -> Self {
        Self {
            _lease: std::sync::Arc::new(lease),
        }
    }
}

impl std::fmt::Debug for UpdateLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateLease").finish_non_exhaustive()
    }
}

/// Refuse a new start when the installation is holding update admission.
pub type UpdateAdmission = std::sync::Arc<dyn Fn() -> Option<UpdateLease> + Send + Sync>;

pub use window::Outbound;

pub(crate) use dispatchable::{Cuts, file_uri, new_chat_uri, takes, text_uri, tool_call_id_of};
pub(crate) use state::WorkerChat;
#[cfg(test)]
pub(crate) use state::canvases;

use crate::{AccountId, ForkPoint, ProviderEvent, SessionId};

/// Work for one session, run in order on that session's queue.
#[derive(Debug)]
enum Job {
    /// Start the adapter for a new session: resume `resume`, the agent's own
    /// session id, or copy `fork` when given, then apply the client's starting
    /// `config`.
    Create {
        account: Option<AccountId>,
        resume: Option<String>,
        fork: Option<ForkPoint>,
        config: serde_json::Map<String, serde_json::Value>,
        /// Set when it is for a `createChat`.
        chat: Option<OpenChat>,
    },
    /// Stop the adapter and forget the session. `attached` says whether it
    /// held a running slot, which stays taken until the adapter has stopped.
    /// `closed` hears how that went.
    Dispose {
        attached: bool,
        closed: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// An accepted action the mapper should see.
    Action {
        channel: String,
        action: Box<StateAction>,
    },
    /// A client cut the session's history: have the agent go back with it.
    Rewind(Rewind),
    /// The session is to move to another Labby: stop its agent, say in `held`
    /// how that went, and run nothing else until `released`.
    Hold {
        held: tokio::sync::oneshot::Sender<Result<(), String>>,
        released: tokio::sync::oneshot::Receiver<()>,
    },
    /// Stop the agent and start it again, for a change that ACP lets it take
    /// only when it opens a session.
    Reopen(Reopen),
    /// The session's chats moved to where clients lend other tools and plugins.
    Lend,
    /// Every message accepted before one was held back has had its turn in the
    /// queue, so the ones after it were sent knowing why.
    EndHold,
    /// The idle reaper stopped the adapter; the next turn resumes it.
    Detach,
    /// A turn was refused at a limit of this account, by an agent that began to
    /// start then: move the session to the next account of its pool.
    AtLimit(AccountId, std::time::Instant),
    /// The provider refused this account's login, to an agent that began to start
    /// then: stop it, so that the next message starts one with the login the
    /// account has by then.
    LoginRefused(AccountId, std::time::Instant),
    /// A client opened the chat of a session that has not run since the host
    /// started: read its history from the agent. Only a few sessions are read
    /// at a time, and this one may go ahead once it holds a permit.
    ReadHistory(Option<tokio::sync::OwnedSemaphorePermit>),
    /// Write the session's title and working directories to the index.
    Persist,
    /// Write the session's extras beside the index. Who waits hears whether
    /// that worked.
    PersistExtras(Option<tokio::sync::oneshot::Sender<bool>>),
    /// A client goes on with its draft: write the extras in a moment, not for
    /// each letter.
    PersistDraft,
    /// Note that the agent was sent the message of this run.
    Asked(String),
    /// Tell the agent whether the session is archived, if it is stopped.
    Archive,
    /// Tell the agent the title a client gave the session.
    Rename,
}

/// Work beside the sessions' queues, done by `server/upkeep.rs`.
#[derive(Debug)]
enum Chore {
    /// Show what a chat does now, a moment after its last such line.
    Activity(String),
    /// Look up which projects these folders of an owner belong to.
    Projects(crate::OwnerId, Vec<String>),
    /// Count what is changed in a folder of an owner.
    Count(crate::OwnerId, String),
}

/// A client's change of a session's folders or MCP servers.
#[derive(Debug)]
struct Reopen {
    /// The action's type, to name it when the agent does not start again.
    method: String,
    /// The id of the MCP server it starts, or stops when `false`.
    server: Option<(String, bool)>,
    /// It has waited for work that the agent began by itself.
    waited: bool,
}

/// What is left of a `createChat` once the chat's agent runs, or does not.
#[derive(Debug)]
struct OpenChat {
    opened: tokio::sync::oneshot::Sender<Result<(), String>>,
    message: Option<serde_json::Value>,
}

/// How a session's agent goes back to an earlier point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoBack {
    /// `session/rewind`: the agent cuts its own session.
    Rewind,
    /// `session/fork`: the session goes on in a copy that ends there.
    Fork,
    /// `session/new`: nothing is left, so the session goes on in an empty one.
    New,
}

/// A client's `chat/truncated`, already applied to the chat.
#[derive(Debug, Clone)]
pub struct Rewind {
    /// The chat's URI.
    pub chat: String,
    /// How the agent goes back.
    pub how: GoBack,
    /// The agent's cursor for the point it goes back to; empty for
    /// [`GoBack::New`], which needs none.
    pub cursor_id: String,
    /// Where the agent said that point is. A restarted agent can have another
    /// cursor there.
    pub anchor: serde_json::Value,
    /// The last turn that stayed, if any did.
    pub kept: Option<String>,
    /// The turns that went, to put back if the agent does not go back.
    pub removed: Vec<Turn>,
}

impl Rewind {
    pub(crate) fn removed_ids(&self) -> Vec<String> {
        self.removed.iter().map(|turn| turn.id.clone()).collect()
    }
}

/// The error type of a start or turn refused because another process has the
/// agent's session open.
const HELD_ELSEWHERE: &str = "heldElsewhere";

/// Why a session's agent did not start.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NotStarted {
    /// For clients.
    message: String,
    /// For the log, without the details that an agent's error can have.
    logged: String,
    /// Another process has the agent's session open.
    held_elsewhere: bool,
    /// For the record of activity.
    reason: crate::usage::Reason,
    /// The account it was to start under, once that was known.
    account: Option<AccountId>,
    /// It failed so often that it is left alone this long.
    set_aside: Option<std::time::Duration>,
    /// The agent does not know the session, as Codex says of an archived one.
    unknown: bool,
}

impl<T: Into<String>> From<T> for NotStarted {
    fn from(message: T) -> Self {
        let message = message.into();
        Self {
            reason: crate::usage::Reason::of("providerUnavailable", &message),
            logged: message.clone(),
            message,
            held_elsewhere: false,
            account: None,
            set_aside: None,
            unknown: false,
        }
    }
}

impl From<crate::AgentHostError> for NotStarted {
    fn from(error: crate::AgentHostError) -> Self {
        let held_elsewhere = matches!(error, crate::AgentHostError::HeldElsewhere);
        let message = error.with_advice();
        let kind = if held_elsewhere {
            HELD_ELSEWHERE
        } else {
            "providerUnavailable"
        };
        Self {
            reason: crate::usage::Reason::of(kind, &message),
            held_elsewhere,
            unknown: crate::provider::says_unknown(&error),
            message,
            logged: error.to_string(),
            account: None,
            set_aside: None,
        }
    }
}

/// What a [`Mapper`] works with: the provider runtime, a handle that
/// dispatches server actions, and the session the call is about.
pub struct MapContext<'a, P> {
    /// The adapters.
    pub provider: &'a P,
    /// Dispatches server actions and reads state.
    pub dispatcher: &'a Dispatcher,
    /// The host session.
    pub session: &'a SessionId,
}

/// A setting that a just-started agent does not have at the value asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unset {
    /// The session config property.
    pub key: String,
    /// Why, for the person.
    pub why: String,
    /// The agent will not take it. `false` when it stopped or was too slow to
    /// say, so its next start can ask again.
    pub refused: bool,
}

/// Translates between AHP actions and ACP messages. The host calls it on a
/// session's queue for each accepted client action and each host-started
/// turn, and on the provider event pump for each [`ProviderEvent`], in order.
pub trait Mapper<P>: Send + Sync + 'static {
    /// An accepted action on one of the session's channels.
    fn client_action(
        &self,
        context: MapContext<'_, P>,
        channel: &str,
        action: &StateAction,
    ) -> impl Future<Output = ()> + Send;

    /// Something the session's adapter sent.
    fn provider_event(
        &self,
        context: MapContext<'_, P>,
        event: ProviderEvent,
    ) -> impl Future<Output = ()> + Send;

    /// A client cut the session's history at a point its agent offered. The
    /// mapper has the agent go back there, and puts the turns back if it does
    /// not. `attached` says why no agent runs for it, if none does.
    fn rewind(
        &self,
        _context: MapContext<'_, P>,
        _rewind: Rewind,
        _attached: Result<(), String>,
    ) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }

    /// The session was disposed; forget anything kept for it.
    fn session_disposed(&self, _session: &SessionId) {}

    /// The session's adapter was closed for being idle, or a new one is about
    /// to start; anything kept for the last one's requests, and anything it
    /// still sent after it stopped, is gone with it. Returns the settings a
    /// client changed that the last one never answered for.
    fn session_detached(
        &self,
        _dispatcher: &Dispatcher,
        _session: &SessionId,
    ) -> serde_json::Map<String, serde_json::Value> {
        serde_json::Map::new()
    }

    /// The host keeps these settings for the agent's next start. They are newer
    /// than what [`Self::session_detached`] returned.
    fn settings_kept(
        &self,
        _session: &SessionId,
        _settings: &serde_json::Map<String, serde_json::Value>,
    ) {
    }

    /// The host ended a turn itself, before its prompt went out.
    fn turn_failed(&self, _session: &SessionId, _turn_id: &str) {}

    /// Wait until this mapper has handled all the agent has sent so far. An
    /// answer to a request can overtake what the agent sent before it. Returns
    /// `false` when that takes too long.
    fn caught_up(&self, _session: &SessionId) -> impl Future<Output = bool> + Send {
        std::future::ready(true)
    }

    /// The session's adapter (re)started with this session result, whose
    /// config values replace any kept from an earlier run. Returns the result
    /// with any setting the agent has changed since it answered.
    fn session_attached(
        &self,
        _session: &SessionId,
        result: serde_json::Value,
    ) -> serde_json::Value {
        result
    }

    /// Whether the session's agent is on a turn now.
    fn is_working(&self, _session: &SessionId) -> bool {
        false
    }

    /// Whether the agent's answer to the prompt of `turn` still ends a turn: not
    /// when that was cancelled, or is over.
    fn is_on_turn(&self, _session: &SessionId, _turn: &str) -> bool {
        true
    }

    /// The session config values the agent last confirmed, without a client's
    /// change that is still on its way.
    fn confirmed(&self, session: &SessionId) -> serde_json::Map<String, serde_json::Value>;

    /// What completes the message a client is typing on one of the session's
    /// channels, at `offset` in UTF-16 units.
    fn completions(
        &self,
        _session: &SessionId,
        _input: &str,
        _offset: usize,
    ) -> Vec<CompletionItem> {
        Vec::new()
    }

    /// Set session config values on a just-started agent, one after another,
    /// before anything else reaches it. Returns the ones that did not take.
    fn apply_config(
        &self,
        _context: MapContext<'_, P>,
        config: &serde_json::Map<String, serde_json::Value>,
    ) -> impl Future<Output = Vec<Unset>> + Send {
        let refused = config
            .keys()
            .map(|key| Unset {
                key: key.clone(),
                why: "the agent has no such setting".to_owned(),
                refused: true,
            })
            .collect();
        std::future::ready(refused)
    }
}

#[cfg(test)]
mod ahp_fixtures;
#[cfg(test)]
mod tests;

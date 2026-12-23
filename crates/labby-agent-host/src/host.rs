//! AHP host core: connections, channels, per-session sequence numbers,
//! subscriptions and replay after reconnect.
//!
//! The host serves AHP 1.1's root, session and chat channels to any number
//! of connections and keeps their state with the `ahp` crate's reducers. It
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

mod dispatchable;
mod owners;
mod replay;
mod server;
mod state;

use std::future::Future;

use ahp_types::actions::StateAction;

pub use owners::Limits;
pub use server::{Connection, Connector, Dispatcher, Host, agent_info, default_agents};

pub(crate) use dispatchable::file_uri;

use crate::{AccountId, ProviderEvent, SessionId};

/// Work for one session, run in order on that session's queue.
#[derive(Debug)]
enum Job {
    /// Start the adapter for a new session: resume `resume`, the agent's own
    /// session id, when given, then apply the client's starting `config`.
    Create {
        account: Option<AccountId>,
        resume: Option<String>,
        config: serde_json::Map<String, serde_json::Value>,
    },
    /// Stop the adapter and forget the session. `attached` says whether it
    /// held a running slot, which stays taken until the adapter has stopped.
    Dispose { attached: bool },
    /// An accepted action the mapper should see.
    Action {
        channel: String,
        action: Box<StateAction>,
    },
    /// Every message accepted before one was held back has had its turn in the
    /// queue, so the ones after it were sent knowing why.
    EndHold,
    /// The idle reaper stopped the adapter; the next turn resumes it.
    Detach,
    /// Write the session's title and working directories to the index.
    Persist,
    /// Write the session's extras beside the index.
    PersistExtras,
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

    /// The session config values the agent last confirmed, without a client's
    /// change that is still on its way.
    fn confirmed(&self, session: &SessionId) -> serde_json::Map<String, serde_json::Value>;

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

//! AHP host core: connections, channels, per-session sequence numbers,
//! subscriptions and replay after reconnect.
//!
//! The host serves AHP 1.1's root, session and chat channels to any number
//! of connections and keeps their state with the `ahp` crate's reducers. It
//! is generic over the crate's seams: it starts, resumes and stops adapters
//! through a [`ProviderRuntime`], picks their account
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
use serde_json::json;

pub use owners::Limits;
pub use server::{Connection, Connector, Dispatcher, Host, agent_info, default_agents};

pub(crate) use dispatchable::file_uri;

use crate::{AccountId, ProviderEvent, ProviderRuntime, SessionId};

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
    /// The idle reaper stopped the adapter; the next turn resumes it.
    Detach,
    /// Write the session's title and working directories to the index.
    Persist,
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

    /// The session's idle adapter was closed; anything kept for the agent's
    /// requests in flight is gone with it.
    fn session_detached(&self, _session: &SessionId) {}
}

/// A mapper that sends client actions nowhere and every adapter message to
/// clients verbatim under the session's `_meta.acp`, so nothing is dropped.
/// Useful where no agent should be driven; [`crate::map::AcpMapper`] is the
/// typed one.
#[derive(Debug, Clone, Copy, Default)]
pub struct Passthrough;

impl<P: ProviderRuntime> Mapper<P> for Passthrough {
    async fn client_action(
        &self,
        _context: MapContext<'_, P>,
        _channel: &str,
        _action: &StateAction,
    ) {
    }

    async fn provider_event(&self, context: MapContext<'_, P>, event: ProviderEvent) {
        let acp = match event {
            ProviderEvent::Notification { method, params, .. } => {
                json!({"method": method, "params": params})
            }
            ProviderEvent::Request {
                request_id,
                method,
                params,
                ..
            } => json!({"method": method, "params": params, "requestId": request_id}),
            ProviderEvent::Exited { reason, .. } => json!({"exited": reason}),
        };
        crate::map::pass_through(context.dispatcher, context.session, acp);
    }
}

#[cfg(test)]
mod ahp_fixtures;
#[cfg(test)]
mod tests;

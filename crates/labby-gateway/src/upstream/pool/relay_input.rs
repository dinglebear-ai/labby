//! Bridge a legacy upstream's server-to-client requests during a relayed call.
//!
//! An upstream that negotiated with `initialize` (2025-11-25 and earlier) asks
//! the client for input with `elicitation/create`, `sampling/createMessage` or
//! `roots/list` while its `tools/call`, `prompts/get` or `resources/read` is
//! still running. Labby's relay connection receives those requests in
//! [`super::relay::RelayClientHandler`] and answers them in one of two ways:
//!
//! - **Legacy downstream session with a live peer** (stdio, and the stdio
//!   bridge's own client): the request is forwarded to that session as the
//!   same legacy request, when the client declared the capability at
//!   `initialize`, and its answer goes back to the upstream.
//! - **2026-07-28 downstream** (MRTR): there is no server-to-client request
//!   channel. Labby parks the running upstream call and returns
//!   `input_required` for the downstream request. `inputRequests` hold the
//!   upstream's requests; `requestState` is an opaque Labby token
//!   ([`RELAY_INPUT_STATE_PREFIX`] plus 256 random bits) naming a pending
//!   in-memory entry. The client's retry with that `requestState` and
//!   `inputResponses` answers the upstream and waits for its next event: the
//!   final result, or another question (another round, at most
//!   [`rmcp::model::DEFAULT_MRTR_MAX_ROUNDS`]).
//!
//! The token is single use and bound to the request kind, upstream, OAuth
//! subject, caller subject, target (tool, prompt or resource) and, for tools,
//! the route's task authorization. It is not bound to the downstream session,
//! because stateless HTTP builds a new session for every request. A pending
//! entry lives for the pool's relay timeout and then cancels the upstream
//! call. Cancelling the client's retry cancels the upstream call and drops
//! the entry. The entry and its parked relay connection live in this
//! process's memory, so the retry must reach the same Labby instance; a
//! multi-instance deployment needs sticky routing for these retries.
//!
//! While parked, the relay connection moves to a private cache key (session
//! [`PARKED_RELAY_SESSION`]), so the end of the stateless request that parked
//! it does not close it, while upstream reconcile, OAuth invalidation and pool
//! drain still do.

// Sampling and roots are deprecated by SEP-2577, but legacy upstreams still
// send them and this module exists to answer them.
#![allow(deprecated)]

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use rmcp::model::{ErrorData as McpError, InputRequest, ServerResult};
use rmcp::service::ServiceError;
use serde_json::json;
use tokio::sync::{OwnedSemaphorePermit, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::relay::{RelayClientHandler, RelayRouteState};
use super::relay_cache::RelayCacheKey;
use super::{CapabilityCallError, TaskRouteAuthorization};

#[path = "relay_input_answer.rs"]
mod answer;
#[path = "relay_input_park.rs"]
mod park;

pub use answer::drop_approval_mark;
use answer::{BridgeRegistration, InputAnswer, UpstreamInputAsk};
pub(super) use answer::{
    InputBridges, bridge_to_mrtr, decode_answer, forward_to_legacy_session,
    legacy_session_capabilities, servable_input_capabilities, undeclared_input_error,
};

/// Prefix of every `requestState` Labby mints for a parked relay call.
pub(super) const RELAY_INPUT_STATE_PREFIX: &str = "labby.relay-input.v1.";
/// Session component of a parked relay connection's cache key. Real sessions
/// count up from 1, and 0 hosts task companions.
pub(super) const PARKED_RELAY_SESSION: u64 = u64::MAX;
const MAX_PARKED_RELAY_INPUTS: usize = 256;
const ASK_QUEUE_CAPACITY: usize = 8;
const ABANDON_GRACE: Duration = Duration::from_secs(2);

/// What a parked call's `requestState` is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RelayInputBinding {
    kind: &'static str,
    upstream: String,
    oauth_subject: Option<String>,
    caller_subject: Option<String>,
    target: String,
    route: Option<TaskRouteAuthorization>,
}

impl RelayInputBinding {
    pub(super) fn new(
        kind: &'static str,
        upstream: &str,
        oauth_subject: Option<&str>,
        caller_subject: Option<&str>,
        target: &str,
        route: Option<&TaskRouteAuthorization>,
    ) -> Self {
        Self {
            kind,
            upstream: upstream.to_string(),
            oauth_subject: oauth_subject.map(str::to_owned),
            caller_subject: caller_subject.map(str::to_owned),
            target: target.to_string(),
            route: route.cloned(),
        }
    }
}

/// Whether `request_state` is a token Labby minted for a parked relay call.
pub(super) fn is_relay_input_state(request_state: Option<&str>) -> bool {
    request_state.is_some_and(|state| state.starts_with(RELAY_INPUT_STATE_PREFIX))
}

/// The deadline a bridged request itself runs under. Each phase (waiting for
/// the upstream, waiting for the client's retry) has its own `timeout`, which
/// [`super::UpstreamPool::run_bridged_relay_call`] and the parked entry's expiry
/// enforce; the request's own deadline only bounds the whole exchange.
pub(super) fn bridged_request_deadline(timeout: Duration) -> tokio::time::Instant {
    let phases = u32::try_from(2 * rmcp::model::DEFAULT_MRTR_MAX_ROUNDS + 1).unwrap_or(u32::MAX);
    tokio::time::Instant::now() + timeout.saturating_mul(phases)
}

type RelayCallFuture = Pin<Box<dyn Future<Output = Result<ServerResult, ServiceError>> + Send>>;

enum CallState {
    Local(RelayCallFuture),
    Spawned(tokio::task::JoinHandle<Result<ServerResult, ServiceError>>),
    /// Transient while the local future moves into its own task.
    Moving,
    /// The request has produced its result.
    Done,
}

impl CallState {
    async fn result(&mut self) -> Result<ServerResult, ServiceError> {
        let result = match self {
            Self::Local(future) => future.await,
            Self::Spawned(handle) => handle.await.unwrap_or(Err(ServiceError::TransportClosed)),
            Self::Moving | Self::Done => return Err(ServiceError::TransportClosed),
        };
        *self = Self::Done;
        result
    }

    /// Keep the request running after the downstream request that started
    /// it returns.
    fn detach(&mut self) {
        if matches!(self, Self::Local(_))
            && let Self::Local(future) = std::mem::replace(self, Self::Moving)
        {
            *self = Self::Spawned(tokio::spawn(future));
        }
    }
}

/// One relayed upstream request that can be parked while a client answers.
pub(super) struct BridgedCall {
    state: CallState,
    asks: mpsc::Receiver<UpstreamInputAsk>,
    cancel: CancellationToken,
    _registration: BridgeRegistration,
}

impl BridgedCall {
    /// Register a bridge on `routes` and build the request future. `start`
    /// receives the cancellation token the request must use in place of the
    /// downstream request's own, because a parked call outlives the request
    /// that started it.
    pub(super) fn new<F, Fut>(routes: &Arc<RelayRouteState>, start: F) -> Self
    where
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = Result<ServerResult, ServiceError>> + Send + 'static,
    {
        let (sender, asks) = mpsc::channel(ASK_QUEUE_CAPACITY);
        let id = {
            let mut bridges = routes
                .input_bridges
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            bridges.next_id = bridges.next_id.wrapping_add(1);
            let id = bridges.next_id;
            bridges.open.insert(id, sender);
            id
        };
        let cancel = CancellationToken::new();
        Self {
            state: CallState::Local(Box::pin(start(cancel.clone()))),
            asks,
            cancel,
            _registration: BridgeRegistration {
                routes: Arc::clone(routes),
                id,
            },
        }
    }
}

/// Whoever owns the call (the request awaiting it, or the parked store) owns
/// its upstream request: dropping it cancels a spawned request instead of
/// leaving it detached until the inner deadline. Moving the call into the
/// parked store is not a drop.
impl Drop for BridgedCall {
    fn drop(&mut self) {
        if matches!(self.state, CallState::Local(_) | CallState::Spawned(_)) {
            self.cancel.cancel();
        }
    }
}

/// Everything a parked call keeps alive besides the request itself.
pub(super) struct RelayInputPark {
    pub(super) binding: RelayInputBinding,
    pub(super) relay_key: RelayCacheKey,
    pub(super) active_calls: Option<Arc<()>>,
    pub(super) permit: Option<OwnedSemaphorePermit>,
    pub(super) timeout: Duration,
    parked: bool,
    handler: Option<RelayClientHandler>,
    rounds: usize,
}

impl RelayInputPark {
    pub(super) fn new(
        binding: RelayInputBinding,
        relay_key: RelayCacheKey,
        active_calls: Arc<()>,
        permit: OwnedSemaphorePermit,
        timeout: Duration,
    ) -> Self {
        Self {
            binding,
            relay_key,
            active_calls: Some(active_calls),
            permit: Some(permit),
            timeout,
            parked: false,
            handler: None,
            rounds: 0,
        }
    }
}

struct OutstandingAsk {
    key: String,
    request: InputRequest,
    responder: oneshot::Sender<InputAnswer>,
}

struct ParkedRelayInput {
    park: RelayInputPark,
    call: BridgedCall,
    outstanding: Vec<OutstandingAsk>,
}

/// Parked relay calls waiting for a client's retry, by `requestState`.
#[derive(Default)]
pub(super) struct RelayInputStore {
    entries: StdMutex<HashMap<String, ParkedRelayInput>>,
}

impl RelayInputStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, ParkedRelayInput>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn take(&self, token: &str) -> Option<ParkedRelayInput> {
        self.lock().remove(token)
    }

    /// Take TOKEN's entry only if CHECK passes, under one lock: an entry a
    /// check refuses never leaves the store, so its expiry still finds it.
    fn take_if<E>(
        &self,
        token: &str,
        check: impl FnOnce(&ParkedRelayInput) -> Result<(), E>,
    ) -> Option<Result<ParkedRelayInput, E>> {
        let mut entries = self.lock();
        let checked = check(entries.get(token)?);
        Some(checked.map(|()| {
            entries
                .remove(token)
                .expect("entry checked under this lock")
        }))
    }

    fn put(&self, token: String, entry: ParkedRelayInput) {
        self.lock().insert(token, entry);
    }

    fn is_full(&self) -> bool {
        self.lock().len() >= MAX_PARKED_RELAY_INPUTS
    }

    /// Parked calls currently waiting for a client.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.lock().len()
    }
}

/// The final outcome of a bridged call: the upstream's response, or the
/// `input_required` Labby returns while the call is parked, plus the cache key
/// of the relay connection that carried it.
pub(super) struct BridgedOutcome {
    pub(super) response: Result<ServerResult, ServiceError>,
    pub(super) relay_key: RelayCacheKey,
}

// A transient `select!` outcome that is matched at once and never stored.
#[allow(clippy::large_enum_variant)]
enum NextEvent {
    Done(Result<ServerResult, ServiceError>),
    Ask(Option<UpstreamInputAsk>),
    Cancelled,
    TimedOut,
}

fn relay_input_error(message: String, reason: &str) -> CapabilityCallError {
    CapabilityCallError::Mcp {
        data: Box::new(McpError::invalid_params(
            message.clone(),
            Some(json!({ "reason": reason })),
        )),
        message,
    }
}

fn unknown_state_error() -> CapabilityCallError {
    relay_input_error(
        "requestState does not name a pending Labby request: it expired, was already used, or belongs to another caller. Send the original request again without requestState.".to_string(),
        "relay_input_state_unknown",
    )
}

fn mint_token() -> String {
    format!(
        "{RELAY_INPUT_STATE_PREFIX}{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

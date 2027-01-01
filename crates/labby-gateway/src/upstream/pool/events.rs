//! MCP Events (SEP-3415) proxied from upstream servers.
//!
//! The daemon names an upstream event `{upstream}/{name}` and strips that
//! prefix before calling here, so every function below speaks the upstream's
//! own names. Request/response methods (`events/list`, `events/poll`,
//! `events/subscribe`, `events/unsubscribe`) use the same identity-scoped peer
//! as Skills: the caller's OAuth subject for an OAuth upstream, the shared
//! pooled connection otherwise. Each call holds the per-upstream call permit
//! and the pool's request timeout.
//!
//! `events/stream` is long-lived, so it holds no call permit and runs on the
//! caller's dedicated relay connection, whose handler captures
//! `notifications/events/*` on [`EventBus`] instead of forwarding them raw.
//! The stream matches notifications to its own upstream request id; the daemon
//! re-tags them with the downstream request id. A process-wide cap bounds how
//! many proxied streams can be open at once.

use std::future::Future;
use std::time::Duration;

use futures::StreamExt;
use labby_runtime::gateway_config::UpstreamConfig;
use rmcp::model::{
    ClientCapabilities, ClientRequest, CustomNotification, CustomRequest, ErrorData, GetMeta as _,
    RequestMetaObject, ServerResult,
};
use rmcp::service::{Peer, PeerRequestOptions, ServiceError};
use rmcp::{RoleClient, RoleServer};
use serde_json::Value;
use tokio::sync::{Semaphore, broadcast};
use tokio_util::sync::CancellationToken;

use super::super::types::UpstreamCapability;
use super::UpstreamPool;
use super::tool_call_cancel::CancelUpstreamOnDrop;

/// The SEP-3415 extension key an upstream declares in `capabilities.extensions`.
pub const EVENTS_EXTENSION_KEY: &str = "io.modelcontextprotocol/events";
const NOTIFICATION_PREFIX: &str = "notifications/events/";
/// `events/list` pages read per upstream, and events kept per upstream.
const MAX_LIST_PAGES: usize = 4;
const MAX_LISTED_EVENTS: usize = 256;
/// Proxied streams open at once across every upstream and caller.
const MAX_PROXIED_STREAMS: usize = 128;
static PROXIED_STREAMS: Semaphore = Semaphore::const_new(MAX_PROXIED_STREAMS);
/// Notifications reach the relay handler on their own task, so the final
/// result can overtake the last few. Wait this long for stragglers.
const DRAIN_WINDOW: Duration = Duration::from_millis(50);

/// Why a proxied event call did not produce a result.
#[derive(Debug, thiserror::Error)]
pub enum UpstreamEventError {
    /// Disabled, unreachable, or the upstream does not declare the extension.
    #[error("upstream events are unavailable")]
    Unavailable,
    /// The upstream's call queue or the proxied-stream cap is full.
    #[error("upstream events are busy")]
    Busy,
    #[error("upstream event request timed out")]
    Timeout,
    /// The upstream answered with a JSON-RPC error; passed through as-is.
    #[error("upstream returned an error")]
    Upstream(ErrorData),
    /// The relay could not keep up with the stream; the client should resume
    /// from its last cursor.
    #[error("upstream event relay fell behind")]
    Lagged,
    /// The downstream client stopped accepting notifications.
    #[error("downstream client went away")]
    ClientGone,
    #[error("upstream transport failed")]
    Transport,
    /// The upstream's `events/list` exceeded Labby's page or event bounds, or
    /// repeated a cursor; a prefix would look complete, so none is returned.
    #[error("upstream events/list exceeded its bounds")]
    ListTooLarge,
    /// The downstream caller cancelled; the upstream was told to stop.
    #[error("downstream request cancelled")]
    Cancelled,
    /// The upstream's result exceeded Labby's response-size cap.
    #[error("upstream event result exceeded the response size limit")]
    ResponseTooLarge,
    /// Not sent: a 429 hold keeps the gateway from connecting to the
    /// upstream until the wait MESSAGE names (`retry after N s`).
    #[error("{message}")]
    RateLimited { message: String },
}

/// One upstream's advertised events, still under the upstream's own names.
#[derive(Debug)]
pub struct UpstreamEvents {
    pub upstream: String,
    pub events: Vec<Value>,
}

/// Captures `notifications/events/*` on a relay connection for whichever
/// proxied stream is waiting on that request id.
pub(super) struct EventBus(broadcast::Sender<CustomNotification>);

impl Default for EventBus {
    fn default() -> Self {
        Self(broadcast::Sender::new(256))
    }
}

impl EventBus {
    pub(super) fn subscribe(&self) -> broadcast::Receiver<CustomNotification> {
        self.0.subscribe()
    }

    pub(super) fn publish(&self, notification: CustomNotification) {
        drop(self.0.send(notification));
    }
}

pub(super) fn is_event_notification(notification: &CustomNotification) -> bool {
    notification.method.starts_with(NOTIFICATION_PREFIX)
}

/// The `subscriptions/listen` filter field for
/// `notifications/events/list_changed` (SEP-3415).
pub(super) const EVENTS_LIST_CHANGED_FILTER: &str = "eventsListChanged";

/// Whether an upstream's Events declaration says it sends
/// `notifications/events/list_changed`.
pub(super) fn server_announces_events_list_changed(
    capabilities: &rmcp::model::ServerCapabilities,
) -> bool {
    capabilities
        .extensions
        .as_ref()
        .and_then(|extensions| extensions.get(EVENTS_EXTENSION_KEY))
        .and_then(|settings| settings.get("listChanged"))
        == Some(&Value::Bool(true))
}

pub(super) fn peer_declares_events(peer: &Peer<RoleClient>) -> bool {
    peer.peer_info().is_some_and(|info| {
        info.capabilities
            .extensions
            .as_ref()
            .is_some_and(|extensions| extensions.contains_key(EVENTS_EXTENSION_KEY))
    })
}

/// The notification announcing that an upstream's event types changed.
pub(super) const EVENTS_LIST_CHANGED: &str = "notifications/events/list_changed";

impl UpstreamPool {
    /// Announce on the notification bus that `upstream`'s event types came or
    /// went, when `peer` (the connection installed or removed) declares the
    /// Events extension. The daemon turns this into
    /// `notifications/events/list_changed` for listeners that opted in.
    pub(super) fn announce_events_list_changed(&self, upstream: &str, peer: &Peer<RoleClient>) {
        if !peer_declares_events(peer) {
            return;
        }
        let mut notification = CustomNotification::new(EVENTS_LIST_CHANGED, None);
        super::extensions::attribute_notification(&mut notification, upstream);
        drop(
            self.notification_tx
                .send(super::UpstreamNotificationEvent::Extension {
                    upstream: upstream.to_owned(),
                    notification: notification.into(),
                }),
        );
    }

    /// List the events of every given upstream whose live connection declared
    /// the extension. Listing never connects an upstream: one that is not
    /// connected yet (or, for OAuth, has no connection for SUBJECT) is left
    /// out, like extension declarations. One request timeout and one
    /// `max_response_bytes` budget cover the whole fan-out; upstreams that
    /// fail, time out or overrun it are left out. The result is sorted by
    /// upstream name so it does not depend on which answered first.
    pub async fn list_upstream_events(
        &self,
        configs: Vec<UpstreamConfig>,
        subject: Option<&str>,
    ) -> Vec<UpstreamEvents> {
        let concurrency = super::helpers::upstream_discovery_concurrency(None);
        let deadline = tokio::time::Instant::now() + self.request_timeout;
        let budget = super::catalog_pagination::SharedCatalogBudget::new(
            usize::MAX,
            super::helpers::max_response_bytes(),
        );
        let budget = &budget;
        let mut listed: Vec<UpstreamEvents> = futures::stream::iter(configs)
            .map(|config| async move {
                let subject = config.oauth.as_ref().and(subject);
                if config.oauth.is_some() && subject.is_none() {
                    return None;
                }
                let listed = tokio::time::timeout_at(
                    deadline,
                    self.list_one_upstream(&config, subject, budget),
                )
                .await
                .unwrap_or(Err(UpstreamEventError::Timeout));
                match listed {
                    Ok(events) if !events.is_empty() => Some(UpstreamEvents {
                        upstream: config.name,
                        events,
                    }),
                    Ok(_) => None,
                    Err(UpstreamEventError::ListTooLarge) => {
                        tracing::warn!(
                            surface = "dispatch",
                            service = "upstream.pool",
                            action = "events.list",
                            upstream = %config.name,
                            max_pages = MAX_LIST_PAGES,
                            max_events = MAX_LISTED_EVENTS,
                            "upstream events/list exceeded its bounds or repeated a cursor; its events are left out"
                        );
                        None
                    }
                    // Not connected, or no Events: nothing to report.
                    Err(UpstreamEventError::Unavailable) => None,
                    Err(error) => {
                        tracing::warn!(
                            surface = "dispatch",
                            service = "upstream.pool",
                            action = "events.list",
                            upstream = %config.name,
                            error = %error,
                            "upstream events/list failed; its events are left out"
                        );
                        None
                    }
                }
            })
            .buffer_unordered(concurrency)
            .filter_map(std::future::ready)
            .collect()
            .await;
        listed.sort_by(|a, b| a.upstream.cmp(&b.upstream));
        listed
    }

    /// List the events of the one upstream CONFIG, within one request timeout.
    /// It must be connected already, as for [`Self::list_upstream_events`],
    /// but a failure is reported instead of left out.
    pub async fn named_upstream_events(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
    ) -> Result<Vec<Value>, UpstreamEventError> {
        let subject = config.oauth.as_ref().and(subject);
        let budget = super::catalog_pagination::SharedCatalogBudget::new(
            usize::MAX,
            super::helpers::max_response_bytes(),
        );
        tokio::time::timeout(
            self.request_timeout,
            self.list_one_upstream(config, subject, &budget),
        )
        .await
        .unwrap_or(Err(UpstreamEventError::Timeout))
    }

    async fn list_one_upstream(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
        budget: &super::catalog_pagination::SharedCatalogBudget,
    ) -> Result<Vec<Value>, UpstreamEventError> {
        // One request timeout covers every page.
        let start = std::time::Instant::now();
        let peer = self.connected_event_peer(config, subject).await?;
        let mut events = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors = std::collections::HashSet::new();
        for _ in 0..MAX_LIST_PAGES {
            let params = cursor.take().map_or_else(
                || serde_json::json!({}),
                |c| serde_json::json!({"cursor": c}),
            );
            let page = self
                .permitted_call(
                    &config.name,
                    &peer,
                    "events/list",
                    params,
                    None,
                    None,
                    start,
                    subject,
                )
                .await?;
            if let Some(items) = page.get("events").and_then(Value::as_array) {
                for event in items
                    .iter()
                    .filter(|event| event.get("name").and_then(Value::as_str).is_some())
                {
                    budget
                        .reserve(super::catalog_pagination::serialized_len(event))
                        .map_err(|_| UpstreamEventError::ListTooLarge)?;
                    events.push(event.clone());
                }
            }
            if events.len() > MAX_LISTED_EVENTS {
                return Err(UpstreamEventError::ListTooLarge);
            }
            cursor = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_owned);
            match &cursor {
                None => return Ok(events),
                Some(next) if !seen_cursors.insert(next.clone()) => {
                    return Err(UpstreamEventError::ListTooLarge);
                }
                Some(_) => {}
            }
        }
        // Pages remain after the page budget.
        Err(UpstreamEventError::ListTooLarge)
    }

    /// Forward one request/response event method (`events/poll`,
    /// `events/subscribe`, `events/unsubscribe`) to an upstream. Cancelling
    /// `cancel` (or dropping the future) tells the upstream to stop.
    pub async fn upstream_event_call(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
        method: &'static str,
        params: Value,
        meta: Option<RequestMetaObject>,
        cancel: Option<&CancellationToken>,
    ) -> Result<Value, UpstreamEventError> {
        let start = std::time::Instant::now();
        let peer = self.event_peer(config, subject).await?;
        let subject = config.oauth.as_ref().and(subject);
        self.permitted_call(
            &config.name,
            &peer,
            method,
            params,
            meta,
            cancel,
            start,
            subject,
        )
        .await
    }

    /// Relay one upstream `events/stream` until it ends, the caller cancels, or
    /// `forward` reports the downstream client gone. Returns the upstream's
    /// final result.
    #[allow(clippy::too_many_arguments)]
    pub async fn stream_upstream_events<F, Fut>(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
        downstream: Peer<RoleServer>,
        session_id: u64,
        capabilities: ClientCapabilities,
        params: Value,
        mut meta: RequestMetaObject,
        mut forward: F,
        cancel: CancellationToken,
    ) -> Result<Option<Value>, UpstreamEventError>
    where
        F: FnMut(CustomNotification) -> Fut,
        Fut: Future<Output = bool>,
    {
        if !config.enabled {
            return Err(UpstreamEventError::Unavailable);
        }
        let _slot = PROXIED_STREAMS
            .try_acquire()
            .map_err(|_| UpstreamEventError::Busy)?;
        // An abandoned request must not connect or start a remote stream.
        let connected = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok(None),
            connected = self.acquire_or_connect_relay(
                config,
                subject,
                downstream,
                session_id,
                capabilities.clone(),
            ) => connected,
        };
        let (peer, routes, _, _, active_calls) = connected.map_err(|rate_limited| {
            rate_limited.map_or(UpstreamEventError::Unavailable, capability_error)
        })?;
        if !peer_declares_events(&peer) {
            return Err(UpstreamEventError::Unavailable);
        }
        meta.set_client_capabilities(capabilities);
        // Subscribe before sending so the first notification cannot arrive
        // ahead of the receiver.
        let mut events = routes.events.subscribe();
        let request = CustomRequest::new("events/stream", Some(params));
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let mut handle = peer
            .send_cancellable_request(
                ClientRequest::CustomRequest(request),
                PeerRequestOptions::no_options().with_meta(meta),
            )
            .await
            .map_err(|_| UpstreamEventError::Transport)?;
        let upstream_id = handle.id.clone();
        // If this future is dropped mid-stream, tell the upstream to stop;
        // every branch below cancels or completes explicitly, then disarms.
        let mut abandon_guard =
            CancelUpstreamOnDrop::armed(handle.peer.clone(), &config.name, upstream_id.clone());
        let ours = |notification: &CustomNotification| {
            notification.get_meta().subscription_id().as_ref() == Some(&upstream_id)
        };
        let outcome = loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    cancel_upstream(handle, "downstream stream cancelled").await;
                    break Ok(None);
                }
                event = events.recv() => match event {
                    Ok(notification) if ours(&notification) => {
                        // Delivery can block on a backpressured client;
                        // cancellation must still end the stream.
                        let forwarded = tokio::select! {
                            biased;
                            () = cancel.cancelled() => None,
                            forwarded = forward(notification) => Some(forwarded),
                        };
                        match forwarded {
                            None => {
                                cancel_upstream(handle, "downstream stream cancelled").await;
                                break Ok(None);
                            }
                            Some(false) => {
                                cancel_upstream(handle, "downstream client went away").await;
                                break Err(UpstreamEventError::ClientGone);
                            }
                            Some(true) => {}
                        }
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        cancel_upstream(handle, "event relay fell behind").await;
                        break Err(UpstreamEventError::Lagged);
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        cancel_upstream(handle, "event relay closed").await;
                        break Err(UpstreamEventError::Transport);
                    }
                },
                response = &mut handle.rx => {
                    // One absolute window: notifications for other streams on
                    // this connection must not keep a finished one open.
                    let drain_until = tokio::time::Instant::now() + DRAIN_WINDOW;
                    loop {
                        let notification = tokio::select! {
                            biased;
                            () = cancel.cancelled() => break,
                            next = tokio::time::timeout_at(drain_until, events.recv()) => match next {
                                Ok(Ok(notification)) => notification,
                                _ => break,
                            },
                        };
                        if !ours(&notification) {
                            continue;
                        }
                        let forwarded = tokio::select! {
                            biased;
                            () = cancel.cancelled() => false,
                            forwarded = forward(notification) => forwarded,
                        };
                        if !forwarded {
                            break;
                        }
                    }
                    break match response {
                        Ok(Ok(result)) => decode(result).map(Some),
                        Ok(Err(error)) => Err(service_error(error)),
                        Err(_) => Err(UpstreamEventError::Transport),
                    };
                }
            }
        };
        abandon_guard.disarm();
        drop(active_calls);
        outcome
    }

    /// The live identity-scoped peer `event_peer` would use, without
    /// connecting: the caller's own subject connection for an OAuth upstream,
    /// the shared pooled connection otherwise.
    async fn connected_event_peer(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
    ) -> Result<Peer<RoleClient>, UpstreamEventError> {
        if !config.enabled {
            return Err(UpstreamEventError::Unavailable);
        }
        let peer = if config.oauth.is_some()
            && let Some(subject) = subject
        {
            // Listing uses the connection, so it keeps it alive like any other
            // subject call: otherwise a client that only lists events would
            // lose this upstream once the idle TTL passed.
            self.subject_connections
                .write()
                .await
                .get_mut(&(config.name.clone(), subject.to_owned()))
                .filter(|entry| {
                    entry.last_used.elapsed() < super::helpers::SUBJECT_CONN_IDLE_TTL
                        && !entry.peer.is_transport_closed()
                })
                .map(|entry| {
                    entry.last_used = std::time::Instant::now();
                    entry.peer.clone()
                })
        } else {
            self.connections
                .read()
                .await
                .get(&config.name)
                .map(|connection| connection.peer.clone())
        };
        peer.filter(peer_declares_events)
            .ok_or(UpstreamEventError::Unavailable)
    }

    /// ERROR, a failed connect for an event call: rate limited when it is a
    /// 429 or a hold, else unavailable.
    fn event_connect_error(
        &self,
        config: &UpstreamConfig,
        subject: &str,
        error: &anyhow::Error,
    ) -> UpstreamEventError {
        self.rate_limited_connect_error(config, subject, &error.to_string())
            .map_or(UpstreamEventError::Unavailable, capability_error)
    }

    /// The identity-scoped peer for an event call, mirroring Skills.
    async fn event_peer(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
    ) -> Result<Peer<RoleClient>, UpstreamEventError> {
        if !config.enabled {
            return Err(UpstreamEventError::Unavailable);
        }
        let peer = if config.oauth.is_some()
            && let Some(subject) = subject
        {
            self.ensure_lazy_upstream_entry(config).await;
            self.acquire_subject_peer(config, subject)
                .await
                .map_err(|error| self.event_connect_error(config, subject, &error))?
        } else {
            self.ensure_connection_for_upstream(config, subject, None)
                .await
                .map_err(|error| self.event_connect_error(config, "", &error))?;
            self.acquire_peer(&config.name, UpstreamCapability::Tools, "events")
                .await
                .ok_or(UpstreamEventError::Unavailable)?
        };
        if peer_declares_events(&peer) {
            Ok(peer)
        } else {
            Err(UpstreamEventError::Unavailable)
        }
    }

    /// One request/response event call through the shared capability-call
    /// skeleton: the upstream's bulkhead, one request timeout from START,
    /// the response-size cap, 429 holds, breaker health and usage records.
    /// Dropping the RPC (caller cancelled, deadline) tells the upstream to
    /// stop, with the same bounded delivery as pooled tool calls.
    #[allow(clippy::too_many_arguments)]
    async fn permitted_call(
        &self,
        upstream: &str,
        peer: &Peer<RoleClient>,
        method: &'static str,
        params: Value,
        meta: Option<RequestMetaObject>,
        cancel: Option<&CancellationToken>,
        start: std::time::Instant,
        subject: Option<&str>,
    ) -> Result<Value, UpstreamEventError> {
        let event =
            super::logging::UpstreamRequestLog::extension(upstream, method, subject.is_some());
        super::logging::log_upstream_request_start(event);
        let request = ClientRequest::CustomRequest(CustomRequest::new(method, Some(params)));
        let options = match meta {
            Some(meta) => PeerRequestOptions::no_options().with_meta(meta),
            None => PeerRequestOptions::no_options(),
        };
        let rpc = async {
            let handle = peer.send_cancellable_request(request, options).await?;
            let mut guard =
                CancelUpstreamOnDrop::armed(handle.peer.clone(), upstream, handle.id.clone());
            let response = handle.await_response().await;
            guard.disarm();
            response
        };
        super::capability_call::timed_capability_call_with_timeout(
            self,
            self.request_timeout,
            upstream,
            UpstreamCapability::Tools,
            event,
            start,
            rpc,
            super::catalog_pagination::serialized_len,
            subject,
            |error| format!("upstream `{method}` failed: {error}"),
            format!(
                "upstream `{method}` timed out after {}ms",
                self.request_timeout.as_millis()
            ),
            cancel,
        )
        .await
        .map_err(capability_error)
        .and_then(decode)
    }
}

/// The event-call reading of a capability-call failure.
fn capability_error(error: super::CapabilityCallError) -> UpstreamEventError {
    use super::CapabilityCallError as E;
    match error {
        E::Mcp { data, .. } => UpstreamEventError::Upstream(*data),
        E::Timeout { .. } => UpstreamEventError::Timeout,
        E::QueueSaturated { .. } => UpstreamEventError::Busy,
        E::RateLimited { message } => UpstreamEventError::RateLimited { message },
        E::ResponseTooLarge { .. } => UpstreamEventError::ResponseTooLarge,
        E::Cancelled { .. } => UpstreamEventError::Cancelled,
        _ => UpstreamEventError::Transport,
    }
}

/// Tell the upstream to stop HANDLE's request. Delivery waits for a transport
/// flush, so it is bounded like every other cancellation.
async fn cancel_upstream(handle: rmcp::service::RequestHandle<RoleClient>, reason: &str) {
    drop(
        tokio::time::timeout(
            super::relay_cancellation::CANCELLATION_DELIVERY_TIMEOUT,
            handle.cancel(Some(reason.to_owned())),
        )
        .await,
    );
}

fn decode(result: ServerResult) -> Result<Value, UpstreamEventError> {
    match result {
        ServerResult::CustomResult(result) => Ok(result.0),
        other => serde_json::to_value(other).map_err(|_| UpstreamEventError::Transport),
    }
}

fn service_error(error: ServiceError) -> UpstreamEventError {
    match error {
        ServiceError::McpError(error) => UpstreamEventError::Upstream(error),
        ServiceError::Timeout { .. } => UpstreamEventError::Timeout,
        _ => UpstreamEventError::Transport,
    }
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;

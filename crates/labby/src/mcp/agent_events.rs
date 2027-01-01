//! MCP Events over the authenticated root Streamable HTTP route.
use std::sync::Arc;

use rmcp::{
    Peer, RoleServer,
    model::{
        CustomNotification, CustomRequest, CustomResult, ErrorCode, ErrorData, GetMeta as _,
        RequestId, ServerNotification,
    },
    service::RequestContext,
};
use serde::de::DeserializeOwned;

use crate::dispatch::{
    agent_events::{
        AlertReader, DELIVERY_MODES, EventAuthority, EventError, EventKind, EventSink,
        EventsListParams, EventsPollParams, EventsStreamParams, EventsSubscribeParams,
        EventsUnsubscribeParams,
    },
    agent_messages::MessageEnrollment,
    codemode_notices::{NoticeError, NoticeRecipient},
};

use super::{context, notice_identity::notice_recipient, server::LabMcpServer};

mod alert_reader;
mod proxy;
mod script;

/// The SEP-3415 extension identifier.
pub(super) const EVENTS_EXTENSION: &str = "io.modelcontextprotocol/events";

/// The `subscriptions/listen` filter field SEP-3415 adds for
/// `notifications/events/list_changed`.
pub(crate) const EVENTS_LIST_CHANGED_FILTER: &str = "eventsListChanged";

/// The notification announcing that `events/list` changed.
pub(crate) const EVENTS_LIST_CHANGED: &str = "notifications/events/list_changed";

pub(super) fn is_method(method: &str) -> bool {
    matches!(
        method,
        "events/list" | "events/poll" | "events/stream" | "events/subscribe" | "events/unsubscribe"
    )
}

/// Tell every `subscriptions/listen` stream that opted in to
/// `eventsListChanged`, and whose route exposes `upstream`, that `events/list`
/// changed: the upstream connected, went away, or announced a change itself.
/// `None` reaches every opted-in stream, for a gateway reload that replaced
/// the whole upstream pool.
///
/// The notice carries no list, so a stream that cannot see the upstream (its
/// OAuth subject or scope hides it) learns only that it may re-list. A stream
/// that fails or times out is unregistered, as list-change delivery does.
pub(crate) async fn notify_events_list_changed_peers(
    peers: &super::peers::PeerRegistry,
    upstream: Option<&str>,
) {
    // Journal first, so a listener acknowledged but not yet registered
    // catches up when it registers.
    peers.record_events_list_change(upstream);
    let deliveries = super::peers::current_peers(peers)
        .await
        .iter()
        .filter(|registered| {
            upstream
                .is_none_or(|upstream| registered.contract.route_scope.allows_upstream(upstream))
                && registered.target.wants_events_list_changed()
        })
        .map(|registered| (registered.registration_id, registered.target.clone()))
        .collect::<Vec<_>>();
    if deliveries.is_empty() {
        return;
    }
    let timeout = crate::config::resolved_catalog_notification_timeout();
    let outcomes = futures::future::join_all(deliveries.into_iter().map(
        |(registration_id, target)| async move {
            let delivered = tokio::time::timeout(timeout, target.notify_events_list_changed())
                .await
                .is_ok_and(|result| result.is_ok());
            if !delivered {
                target.cancel_subscription();
            }
            (registration_id, delivered)
        },
    ))
    .await;
    let failed = outcomes
        .into_iter()
        .filter_map(|(registration_id, delivered)| (!delivered).then_some(registration_id))
        .collect::<std::collections::HashSet<_>>();
    if failed.is_empty() {
        return;
    }
    tracing::debug!(
        surface = "mcp",
        service = "upstream",
        action = "events.list_changed",
        upstream = upstream.unwrap_or("*"),
        failed = failed.len(),
        "events list change was not delivered to some subscriptions; dropping them"
    );
    peers
        .write()
        .await
        .retain(|registered| !failed.contains(&registered.registration_id));
}

/// Send a newly registered listener the Events list change it may have missed
/// between rmcp's acknowledgement and its registration.
pub(crate) async fn catch_up_events_list_change(
    peers: &super::peers::PeerRegistry,
    registered: &super::peers::RegisteredPeer,
) {
    if !registered.target.wants_events_list_changed()
        || !peers.recent_events_list_change_for(registered)
    {
        return;
    }
    let timeout = crate::config::resolved_catalog_notification_timeout();
    let delivered = tokio::time::timeout(timeout, registered.target.notify_events_list_changed())
        .await
        .is_ok_and(|result| result.is_ok());
    if !delivered {
        registered.target.cancel_subscription();
        peers
            .write()
            .await
            .retain(|peer| peer.registration_id != registered.registration_id);
    }
}

/// Pushes `notifications/events/*` on the `events/stream` request's own
/// response, tagged with the request id as the subscription id.
struct PeerSink {
    peer: Peer<RoleServer>,
    subscription: RequestId,
}

impl EventSink for PeerSink {
    async fn send(&self, method: &'static str, params: serde_json::Value) -> bool {
        let mut notification = CustomNotification::new(method, Some(params));
        notification
            .get_meta_mut()
            .set_subscription_id(self.subscription.clone());
        self.peer
            .send_notification(ServerNotification::CustomNotification(notification))
            .await
            .is_ok()
    }
}

impl LabMcpServer {
    pub(super) fn events_visible(&self) -> bool {
        self.transport_label == "http"
            && self.route_scope.is_root()
            && self.gateway_manager.is_some()
            && self.route_runtime.agent_events.is_some()
    }

    /// Whether this daemon enrolls webhooks (`labby serve --mcp-events`).
    pub(super) fn event_webhooks_enabled(&self) -> bool {
        self.route_runtime
            .agent_events
            .as_ref()
            .is_some_and(|events| events.webhooks_enabled())
    }

    /// Whether this route has events and CONTEXT's caller may read any.
    fn admit_event_request(&self, context: &RequestContext<RoleServer>) -> Result<(), ErrorData> {
        if !self.events_visible() {
            return Err(ErrorData::new(
                ErrorCode::METHOD_NOT_FOUND,
                "Events are not enabled on this route",
                None,
            ));
        }
        let auth = context::auth_context_from_extensions(&context.extensions);
        let identity = context::verified_identity_from_extensions(&context.extensions);
        if auth.is_none_or(|auth| auth.via_session) || identity.is_none() {
            return Err(event_error(NoticeError::Identity.into()));
        }
        if !context::code_mode_read_scope_allowed(auth) {
            return Err(event_error(NoticeError::Identity.into()));
        }
        Ok(())
    }

    pub(super) async fn handle_event_request(
        &self,
        request: CustomRequest,
        context: &RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        self.admit_event_request(context)?;
        if request.method == "events/list" {
            let mut value = parse_params::<EventsListParams>(request.params)?
                .list(
                    self.route_runtime.http_messages.is_some(),
                    self.route_runtime
                        .agent_events
                        .as_ref()
                        .map_or(&DELIVERY_MODES[..2], |events| events.delivery_modes()),
                )
                .map_err(event_error)?;
            let proxied = self.list_proxied_events(context).await;
            if let Some(events) = value
                .get_mut("events")
                .and_then(serde_json::Value::as_array_mut)
            {
                events.extend(proxied);
            }
            return Ok(CustomResult::new(value));
        }
        if let Some(name) = proxy::proxied_name(request.params.as_ref()) {
            return self.proxied_event_request(request, &name, context).await;
        }
        let events = self
            .route_runtime
            .agent_events
            .as_ref()
            .ok_or_else(|| event_error(NoticeError::Unavailable.into()))?;
        match request.method.as_str() {
            "events/poll" => {
                let params = parse_params::<EventsPollParams>(request.params)?;
                check_name_header(context, &params.name)?;
                let session_messages = params.session_messages();
                let replay = params.validate().map_err(event_error)?;
                let (recipient, _, enrollment) =
                    self.event_recipient(context, session_messages).await?;
                let inbox = events
                    .inbox_for(&recipient, enrollment.as_ref(), session_messages)
                    .await
                    .map_err(event_error)?;
                if let (EventKind::Alert(kind), resumed) = replay.wants() {
                    let reader = self.alert_reader(context);
                    events.follow_alerts(&inbox, kind, reader, resumed).await;
                }
                let value = events.poll(inbox, replay).await.map_err(event_error)?;
                return Ok(CustomResult::new(value));
            }
            "events/stream" => {
                let params = parse_params::<EventsStreamParams>(request.params)?;
                check_name_header(context, &params.name)?;
                let session_messages = params.session_messages();
                let (replay, heartbeat) = params.validate().map_err(event_error)?;
                let (recipient, authority, enrollment) =
                    self.event_recipient(context, session_messages).await?;
                let inbox = events
                    .inbox_for(&recipient, enrollment.as_ref(), session_messages)
                    .await
                    .map_err(event_error)?;
                let owner = recipient.key().map_err(|error| event_error(error.into()))?;
                if let (EventKind::Alert(kind), resumed) = replay.wants() {
                    let reader = self.alert_reader(context);
                    events.follow_alerts(&inbox, kind, reader, resumed).await;
                }
                let sink = PeerSink {
                    peer: context.peer.clone(),
                    subscription: context.id.clone(),
                };
                // Errors before `active` are JSON-RPC errors; once the stream
                // is open it ends with `terminated` or by cancellation.
                events
                    .stream(
                        &owner,
                        inbox,
                        Arc::new(authority),
                        replay,
                        heartbeat,
                        &sink,
                        context.ct.clone(),
                    )
                    .await
                    .map_err(event_error)?;
                return Ok(CustomResult::new(serde_json::json!({
                    "resultType": "complete",
                    "_meta": {"io.modelcontextprotocol/subscriptionId": context.id},
                })));
            }
            _ => {}
        }
        if !context::tool_execute_scope_allowed(context::auth_context_from_extensions(
            &context.extensions,
        )) {
            return Err(event_error(NoticeError::Identity.into()));
        }
        if !events.webhooks_enabled() && is_method(&request.method) {
            return Err(event_error(EventError::Unsupported("webhook")));
        }
        let value = match request.method.as_str() {
            "events/subscribe" => {
                let params = parse_params::<EventsSubscribeParams>(request.params)?;
                check_name_header(context, params.name())?;
                let (recipient, authority, enrollment) = self
                    .event_recipient(context, params.session_messages())
                    .await?;
                let reader = self.alert_reader(context);
                events
                    .subscribe(
                        recipient,
                        Arc::new(authority),
                        params,
                        enrollment,
                        Some(reader),
                    )
                    .await
            }
            "events/unsubscribe" => {
                let params = parse_params::<EventsUnsubscribeParams>(request.params)?;
                check_name_header(context, params.name())?;
                let recipient = if params.session_messages() {
                    let (enrollment, _) = self.event_message_enrollment(context).await?;
                    enrollment.binding.recipient
                } else {
                    notice_recipient(self, context)
                        .ok_or_else(|| event_error(NoticeError::Identity.into()))?
                };
                events.unsubscribe(recipient, params).await
            }
            _ => {
                return Err(ErrorData::new(
                    ErrorCode::METHOD_NOT_FOUND,
                    "Unknown event method",
                    None,
                ));
            }
        }
        .map_err(event_error)?;
        Ok(CustomResult::new(value))
    }

    /// The inbox owner, the authority that keeps a delivery alive, and the
    /// message-session enrollment when the caller asked for session messages.
    async fn event_recipient(
        &self,
        context: &RequestContext<RoleServer>,
        session_messages: bool,
    ) -> Result<(NoticeRecipient, EventAuthority, Option<MessageEnrollment>), ErrorData> {
        if session_messages {
            let (enrollment, authority) = self.event_message_enrollment(context).await?;
            return Ok((
                enrollment.binding.recipient.clone(),
                authority,
                Some(enrollment),
            ));
        }
        let identity = context::verified_identity_from_extensions(&context.extensions)
            .ok_or_else(|| event_error(NoticeError::Identity.into()))?;
        let recipient = notice_recipient(self, context)
            .ok_or_else(|| event_error(NoticeError::Identity.into()))?;
        let authority = self
            .event_authority(identity, context)
            .ok_or_else(|| event_error(NoticeError::Identity.into()))?;
        Ok((recipient, authority, None))
    }

    async fn event_message_enrollment(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<(MessageEnrollment, EventAuthority), ErrorData> {
        let (binding, authority) = self
            .http_message_binding(context)
            .await
            .map_err(|error| event_error(error.into()))?;
        let enrollment = self
            .route_runtime
            .code_mode_notifications
            .registered_message_recipient(binding)
            .await
            .map_err(|error| match error {
                NoticeError::NotFound => event_error(EventError::UnknownSession),
                other => event_error(other.into()),
            })?;
        Ok((enrollment, authority))
    }

    /// What the caller may be told about Labby itself.
    pub(in crate::mcp) fn alert_reader(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Arc<dyn AlertReader> {
        Arc::new(alert_reader::McpAlertReader::new(self, context))
    }

    /// What tells whether the caller's sign-in still holds. `None` for a kind of
    /// sign-in that cannot be asked again.
    pub(crate) fn event_authority(
        &self,
        identity: &labby_auth::VerifiedIdentity,
        context: &RequestContext<RoleServer>,
    ) -> Option<EventAuthority> {
        match identity.authenticator() {
            labby_auth::Authenticator::StaticBearer => Some(EventAuthority::StaticBearer),
            labby_auth::Authenticator::OauthBearer => context
                .extensions
                .get::<axum::http::request::Parts>()
                .and_then(|parts| {
                    parts
                        .extensions
                        .get::<labby_auth::auth_context::VerifiedOAuthGrant>()
                })
                .cloned()
                .map(EventAuthority::OAuth),
            labby_auth::Authenticator::ProductCredential => {
                let adapter = self.route_runtime.event_credential_adapter.clone()?;
                let grant = context::bound_access_grant_from_extensions(&context.extensions)?;
                Some(EventAuthority::Product(
                    adapter,
                    Box::new(labby_auth::types::ProjectSessionBinding::from(grant)),
                ))
            }
            _ => None,
        }
    }
}

fn parse_params<T: DeserializeOwned>(params: Option<serde_json::Value>) -> Result<T, ErrorData> {
    serde_json::from_value(params.unwrap_or_else(|| serde_json::json!({})))
        .map_err(|_| event_error(EventError::Invalid))
}

/// SEP-3415 asks HTTP clients to mirror `params.name` in `Mcp-Name`. Current
/// rmcp clients (including Labby's own bridge and gateway relay) send
/// `Mcp-Method` without it for `events/*`, so an absent header is tolerated and
/// only a present, mismatched one is rejected. Inside a Code Mode run the header
/// names the `codemode` call that started it, so it says nothing about NAME.
fn check_name_header(context: &RequestContext<RoleServer>, name: &str) -> Result<(), ErrorData> {
    if super::codemode_native::is_native_code_mode_dispatch(context) {
        return Ok(());
    }
    let Some(parts) = context.extensions.get::<axum::http::request::Parts>() else {
        return Ok(());
    };
    let Some(value) = parts.headers.get("mcp-name") else {
        return Ok(());
    };
    match value.to_str().ok().and_then(decode_header_value) {
        Some(value) if value == name => Ok(()),
        _ => Err(event_error(EventError::HeaderMismatch)),
    }
}

fn decode_header_value(value: &str) -> Option<String> {
    use base64::Engine as _;
    match value
        .strip_prefix("=?base64?")
        .and_then(|inner| inner.strip_suffix("?="))
    {
        Some(inner) => base64::engine::general_purpose::STANDARD
            .decode(inner)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok()),
        None => Some(value.to_owned()),
    }
}

fn event_error(error: EventError) -> ErrorData {
    let wire = error.wire();
    ErrorData::new(ErrorCode(wire.code), wire.message, wire.data)
}

#[cfg(test)]
mod tests {
    /// SEP-3415's `eventsListChanged` listen filter: a modern listener on the
    /// root route that opts in is acknowledged for it and hears
    /// `notifications/events/list_changed` on its stream when an upstream's event
    /// types change; a route without Events acknowledges nothing for it.
    #[tokio::test]
    async fn events_list_changed_reaches_modern_listeners_that_opt_in() {
        use axum::{
            body::Body,
            http::{Request, StatusCode},
        };
        use futures::StreamExt as _;
        use serde_json::json;
        use tower::ServiceExt as _;

        let directory = crate::dispatch::codemode_notices::test_root();
        let store =
            crate::dispatch::codemode_notices::NoticeStore::open_at(directory.path()).unwrap();
        let manager = std::sync::Arc::new(
            crate::dispatch::gateway::config_store::test_gateway_manager(
                directory.path().join("gateway.toml"),
                Default::default(),
            ),
        );
        let mut state = crate::api::AppState::new().with_gateway_manager(manager);
        state.agent_notifications = store.clone();
        let token = ulid::Ulid::new().to_string();
        let make_app = |state, notifier| {
            crate::cli::serve::build_http_router(
                state,
                Some(token.clone()),
                None,
                &crate::config::McpPreferences::default(),
                &[],
                notifier,
                true,
                false,
            )
            .unwrap()
        };
        let without_events = make_app(state.clone(), crate::mcp::peers::PeerNotifier::default());
        state.agent_events = Some(std::sync::Arc::new(
            crate::dispatch::agent_events::AgentEvents::without_webhooks_for_tests(store),
        ));
        let notifier = crate::mcp::peers::PeerNotifier::default();
        let peers = std::sync::Arc::clone(&notifier.peers);
        let with_events = make_app(state, notifier);

        let listen = |app: axum::Router| {
            let token = token.clone();
            async move {
                let response = app
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri("/mcp")
                            .header("host", "localhost")
                            .header("authorization", format!("Bearer {token}"))
                            .header("content-type", "application/json")
                            .header("accept", "application/json, text/event-stream")
                            .header("mcp-protocol-version", "2026-07-28")
                            .header("mcp-method", "subscriptions/listen")
                            .body(Body::from(
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": 7,
                                    "method": "subscriptions/listen",
                                    "params": {
                                        "_meta": {
                                            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                                            "io.modelcontextprotocol/clientInfo": {"name": "fixture", "version": "1"},
                                            "io.modelcontextprotocol/clientCapabilities": {},
                                        },
                                        "notifications": {"toolsListChanged": true, "eventsListChanged": true}
                                    }
                                })
                                .to_string(),
                            ))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                response.into_body().into_data_stream()
            }
        };
        async fn read_until<S>(stream: &mut S, needle: &str) -> String
        where
            S: futures::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin,
        {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut observed = Vec::new();
            while !String::from_utf8_lossy(&observed).contains(needle) {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                match tokio::time::timeout(remaining, stream.next()).await {
                    Ok(Some(chunk)) => observed.extend_from_slice(&chunk.expect("SSE chunk")),
                    Ok(None) | Err(_) => break,
                }
            }
            String::from_utf8_lossy(&observed).into_owned()
        }

        let mut plain = listen(without_events).await;
        let acknowledged = read_until(&mut plain, "notifications/subscriptions/acknowledged").await;
        assert!(
            acknowledged.contains("notifications/subscriptions/acknowledged")
                && !acknowledged.contains("eventsListChanged"),
            "a route without Events must not accept eventsListChanged: {acknowledged}"
        );

        let mut stream = listen(with_events.clone()).await;
        let acknowledged =
            read_until(&mut stream, "notifications/subscriptions/acknowledged").await;
        assert!(
            acknowledged.contains("\"eventsListChanged\":true"),
            "the root route with Events accepts eventsListChanged: {acknowledged}"
        );
        // The subscription registers just after its acknowledgement.
        let registered = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while peers.read().await.is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(registered.is_ok(), "the listener registers");

        super::notify_events_list_changed_peers(&peers, Some("ci")).await;
        let delivered = read_until(&mut stream, "notifications/events/list_changed").await;
        assert!(
            delivered.contains("notifications/events/list_changed")
                && delivered.contains("io.modelcontextprotocol/subscriptionId"),
            "the change reaches the opted-in stream, tagged with its subscription: {delivered}"
        );
        assert_eq!(
            peers.read().await.len(),
            1,
            "a delivered stream stays registered"
        );

        // A gateway reload that swapped the whole pool reaches every
        // opted-in stream, whatever upstreams its route exposes.
        super::notify_events_list_changed_peers(&peers, None).await;
        let reloaded = read_until(&mut stream, "notifications/events/list_changed").await;
        assert!(
            reloaded.contains("notifications/events/list_changed"),
            "a pool swap reaches the opted-in stream: {reloaded}"
        );

        // A listener that registers just after a change, in the gap between
        // its acknowledgement and its registration, still hears about it.
        let mut late = listen(with_events).await;
        let caught_up = read_until(&mut late, "notifications/events/list_changed").await;
        assert!(
            caught_up.contains("notifications/subscriptions/acknowledged")
                && caught_up.contains("notifications/events/list_changed"),
            "a just-registered listener catches up on a recent change: {caught_up}"
        );
    }
}

//! A pooled legacy (`initialize`) upstream connection: its notifications reach
//! the pool's event bus, and its server-to-client requests are refused.

// Roots, sampling and resources/subscribe are legacy-only by design.
#![allow(deprecated)]

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, CustomNotification,
    ErrorCode, ErrorData, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
    ServerCapabilities, ServerConfig, ServerNotification, SubscribeRequestParams,
    UnsubscribeRequestParams,
};
use rmcp::service::{RequestContext, ServiceError};
use rmcp::{ClientLifecycleMode, ClientServiceExt, RoleServer, ServerHandler, ServiceExt};
use serde_json::json;
use tokio::sync::{Mutex, broadcast};

use super::super::types::UpstreamRuntimeMetadata;
use super::entries::healthy_in_process_entry;
use super::helpers::IN_PROCESS_PEER_BUFFER_BYTES;
use super::legacy_client::VersionedClientHandler;
use super::lifecycle_compat::legacy_protocol_version;
use super::list_changed_refresh::{ListChangedKinds, ListChangedRefresher};
use super::{UpstreamClientService, UpstreamConnection, UpstreamNotificationEvent, UpstreamPool};

const UPSTREAM: &str = "legacy-pooled";
const NATIVE_URI: &str = "file:///tmp/legacy-pooled-resource";
const WAIT: Duration = Duration::from_secs(5);

fn text(text: impl Into<String>) -> CallToolResponse {
    CallToolResult::success(vec![ContentBlock::text(text)]).into()
}

#[derive(Clone, Default)]
struct LegacyNotifyingUpstream {
    tool_list_calls: Arc<AtomicUsize>,
    subscribed: Arc<Mutex<Vec<String>>>,
    unsubscribed: Arc<Mutex<Vec<String>>>,
}

impl ServerHandler for LegacyNotifyingUpstream {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .enable_resources()
                .enable_resources_subscribe()
                .build(),
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.tool_list_calls.fetch_add(1, Ordering::SeqCst);
        Ok(ListToolsResult::with_all_items(vec![
            super::testsupport::test_tool("changed"),
        ]))
    }

    async fn subscribe(
        &self,
        request: SubscribeRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.subscribed.lock().await.push(request.uri);
        Ok(())
    }

    async fn unsubscribe(
        &self,
        request: UnsubscribeRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.unsubscribed.lock().await.push(request.uri);
        Ok(())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let failed = |error: ServiceError| ErrorData::internal_error(error.to_string(), None);
        match request.name.as_ref() {
            "change_tools" => {
                context
                    .peer
                    .notify_tool_list_changed()
                    .await
                    .map_err(failed)?;
                Ok(text("notified"))
            }
            "touch_resource" => {
                context
                    .peer
                    .notify_resource_updated(rmcp::model::ResourceUpdatedNotificationParam::new(
                        NATIVE_URI,
                    ))
                    .await
                    .map_err(failed)?;
                Ok(text("touched"))
            }
            "extension" | "correlated_extension" => {
                if request.name == "correlated_extension" {
                    // Request-scoped: names the caller's request.
                    context
                        .peer
                        .send_notification(ServerNotification::CustomNotification(
                            CustomNotification::new(
                                "notifications/x.example/progress",
                                Some(json!({ "progressToken": "caller-a", "n": 0 })),
                            ),
                        ))
                        .await
                        .map_err(failed)?;
                }
                context
                    .peer
                    .send_notification(ServerNotification::CustomNotification(
                        CustomNotification::new(
                            "notifications/x.example/ping",
                            Some(json!({ "n": 1 })),
                        ),
                    ))
                    .await
                    .map_err(failed)?;
                Ok(text("pinged"))
            }
            "ask_client" => {
                let roots = match context.peer.list_roots().await {
                    Err(ServiceError::McpError(error)) => error.code.0,
                    _ => 0,
                };
                let capabilities = context
                    .peer
                    .peer_info()
                    .map(|info| info.capabilities.clone())
                    .unwrap_or_default();
                Ok(text(format!(
                    "roots:{roots};advertised:{}",
                    capabilities.roots.is_some()
                        || capabilities.sampling.is_some()
                        || capabilities.elicitation.is_some()
                )))
            }
            other => Err(ErrorData::invalid_params(format!("unknown {other}"), None)),
        }
    }
}

/// Install a pooled legacy connection to `server` as `UPSTREAM`.
async fn install_legacy_pooled(pool: &UpstreamPool, server: LegacyNotifyingUpstream) {
    let (server_transport, client_transport) = tokio::io::duplex(IN_PROCESS_PEER_BUFFER_BYTES);
    let server_task = tokio::spawn(async move {
        let running = server
            .serve(server_transport)
            .await
            .expect("legacy server starts");
        drop(running.waiting().await);
    });
    let service = VersionedClientHandler::new((), legacy_protocol_version())
        .serve_with_lifecycle(client_transport, ClientLifecycleMode::Initialize)
        .await
        .expect("legacy pooled client initializes");
    let peer = service.peer().clone();
    assert!(
        peer.peer_info()
            .is_some_and(|info| info.protocol_version < ProtocolVersion::V_2026_07_28)
    );
    let connection = UpstreamConnection::new_with_client_service(
        UpstreamClientService::Versioned(service),
        Some(server_task),
        peer,
        UpstreamRuntimeMetadata::default(),
    );
    assert!(!connection.pooled_events_attached());
    let mut entry = healthy_in_process_entry(Arc::from(UPSTREAM), HashMap::new());
    entry.resource_uris = vec![NATIVE_URI.to_string()];
    assert!(
        pool.install_connection_catalog_entry(UPSTREAM.to_string(), connection, entry)
            .await
            .expect("install pooled connection")
            .is_none()
    );
    assert!(
        pool.connections
            .read()
            .await
            .get(UPSTREAM)
            .is_some_and(UpstreamConnection::pooled_events_attached)
    );
}

async fn call(pool: &UpstreamPool, tool: &'static str) -> String {
    let peer = pool
        .connections
        .read()
        .await
        .get(UPSTREAM)
        .map(|connection| connection.peer.clone())
        .expect("pooled connection");
    let result = tokio::time::timeout(WAIT, peer.call_tool(CallToolRequestParams::new(tool)))
        .await
        .expect("tool call within deadline")
        .expect("tool call succeeds");
    result
        .content
        .first()
        .and_then(ContentBlock::as_text)
        .map(|text| text.text.clone())
        .expect("text")
}

async fn next_event(
    events: &mut broadcast::Receiver<UpstreamNotificationEvent>,
) -> UpstreamNotificationEvent {
    tokio::time::timeout(WAIT, events.recv())
        .await
        .expect("an event within the deadline")
        .expect("bus open")
}

#[tokio::test]
async fn pooled_legacy_tool_list_changed_refreshes_the_catalog_and_notifies() {
    let pool = Arc::new(UpstreamPool::new());
    let server = LegacyNotifyingUpstream::default();
    install_legacy_pooled(&pool, server.clone()).await;
    let mut events = pool.subscribe_notifications();

    assert_eq!(call(&pool, "change_tools").await, "notified");
    let event = next_event(&mut events).await;
    assert_eq!(
        event,
        UpstreamNotificationEvent::ToolListChanged {
            upstream: UPSTREAM.to_string()
        }
    );

    // The labby consumer hands this event to the refresher, which re-lists
    // the upstream and then forwards list_changed to downstream sessions.
    let (forwarded_tx, mut forwarded) = tokio::sync::mpsc::unbounded_channel();
    let refresher = ListChangedRefresher::with_coalesce_window(
        Arc::clone(&pool),
        Duration::from_millis(10),
        move |upstream: &str, kinds| drop(forwarded_tx.send((upstream.to_string(), kinds))),
    );
    let lists_before = server.tool_list_calls.load(Ordering::SeqCst);
    refresher.schedule(UPSTREAM, ListChangedKinds::TOOLS);
    let (upstream, kinds) = tokio::time::timeout(WAIT, forwarded.recv())
        .await
        .expect("forwarded within deadline")
        .expect("forwarder open");
    assert_eq!(upstream, UPSTREAM);
    assert_eq!(kinds, ListChangedKinds::TOOLS);
    assert!(server.tool_list_calls.load(Ordering::SeqCst) > lists_before);
}

#[tokio::test]
async fn pooled_legacy_extension_notifications_reach_the_bus_attributed() {
    let pool = UpstreamPool::new();
    install_legacy_pooled(&pool, LegacyNotifyingUpstream::default()).await;
    let mut events = pool.subscribe_notifications();
    assert_eq!(call(&pool, "extension").await, "pinged");
    match next_event(&mut events).await {
        UpstreamNotificationEvent::Extension { upstream, .. } => assert_eq!(upstream, UPSTREAM),
        other => panic!("expected an extension event, got {other:?}"),
    }
}

/// A notification naming another caller's request is never broadcast from a
/// shared connection; an uncorrelated one still is.
#[tokio::test]
async fn pooled_legacy_request_scoped_extension_notifications_are_not_broadcast() {
    let pool = UpstreamPool::new();
    install_legacy_pooled(&pool, LegacyNotifyingUpstream::default()).await;
    let mut events = pool.subscribe_notifications();
    assert_eq!(call(&pool, "correlated_extension").await, "pinged");
    match next_event(&mut events).await {
        UpstreamNotificationEvent::Extension { notification, .. } => {
            assert_eq!(notification.method, "notifications/x.example/ping");
        }
        other => panic!("expected an extension event, got {other:?}"),
    }
}

#[tokio::test]
async fn pooled_legacy_connection_refuses_client_requests_and_advertises_none() {
    let pool = UpstreamPool::new();
    install_legacy_pooled(&pool, LegacyNotifyingUpstream::default()).await;
    assert_eq!(
        call(&pool, "ask_client").await,
        format!("roots:{};advertised:false", ErrorCode::METHOD_NOT_FOUND.0)
    );
}

#[tokio::test]
async fn pooled_legacy_resources_are_subscribed_and_updates_reach_the_bus() {
    let pool = UpstreamPool::new();
    let server = LegacyNotifyingUpstream::default();
    install_legacy_pooled(&pool, server.clone()).await;
    let mut events = pool.subscribe_notifications();

    pool.refresh_upstream_subscription(UPSTREAM).await;
    assert_eq!(
        *server.subscribed.lock().await,
        vec![NATIVE_URI.to_string()]
    );
    assert!(
        pool.subscribable_resource_uris_snapshot()
            .get(&UpstreamPool::gateway_resource_uri(UPSTREAM, NATIVE_URI))
            .is_some_and(|upstreams| upstreams.contains(UPSTREAM)),
        "accepted URIs are published like an acknowledged listen filter"
    );

    assert_eq!(call(&pool, "touch_resource").await, "touched");
    assert_eq!(
        next_event(&mut events).await,
        UpstreamNotificationEvent::ResourceUpdated {
            upstream: UPSTREAM.to_string(),
            uri: UpstreamPool::gateway_resource_uri(UPSTREAM, NATIVE_URI),
        }
    );

    // A new generation that keeps the URI keeps its subscription without
    // sending it again, and the old generation's teardown must not
    // unsubscribe what the replacement holds.
    pool.refresh_upstream_subscription(UPSTREAM).await;
    let incarnation = pool
        .connections
        .read()
        .await
        .get(UPSTREAM)
        .and_then(|connection| connection.incarnation);
    let held = pool
        .legacy_subscriptions
        .connection(&(UPSTREAM.to_owned(), incarnation));
    tokio::time::timeout(WAIT, async {
        // The old generation's teardown has run once only the new one holds it.
        while held.lock().await.get(NATIVE_URI) != Some(&1) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the old generation tears down");
    assert_eq!(
        *server.subscribed.lock().await,
        vec![NATIVE_URI.to_string()],
        "a retained URI is not subscribed again"
    );
    assert!(
        server.unsubscribed.lock().await.is_empty(),
        "a retained URI stays subscribed across generations"
    );
    assert_eq!(call(&pool, "touch_resource").await, "touched");
    assert_eq!(
        next_event(&mut events).await,
        UpstreamNotificationEvent::ResourceUpdated {
            upstream: UPSTREAM.to_string(),
            uri: UpstreamPool::gateway_resource_uri(UPSTREAM, NATIVE_URI),
        }
    );
}

#[tokio::test]
async fn retired_pool_joins_locally_owned_legacy_subscription_teardown() {
    let pool = UpstreamPool::new();
    let server = LegacyNotifyingUpstream::default();
    install_legacy_pooled(&pool, server.clone()).await;
    pool.refresh_upstream_subscription(UPSTREAM).await;
    assert_eq!(*server.subscribed.lock().await, [NATIVE_URI.to_string()]);

    tokio::time::timeout(WAIT, pool.cancel_all_upstream_subscriptions())
        .await
        .expect("local legacy teardown finishes");
    assert_eq!(*server.unsubscribed.lock().await, [NATIVE_URI.to_string()]);
    assert_eq!(pool.subscribable_resource_uris_snapshot().len(), 0);
    pool.refresh_upstream_subscription(UPSTREAM).await;
    assert_eq!(*server.subscribed.lock().await, [NATIVE_URI.to_string()]);
}

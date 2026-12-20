//! Regressions for proxied upstream MCP Events (SEP-3415).
//!
//! What these pin down: only upstreams that declare the extension are asked;
//! `events/list` pages are followed and bounded; malformed entries are dropped
//! rather than sinking the upstream; and request/response calls pass the
//! upstream's JSON-RPC error through unchanged so the daemon can relay it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rmcp::model::{
    CustomRequest, CustomResult, ErrorCode, ErrorData, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler};
use serde_json::{Value, json};

use super::super::testsupport::{
    catalog_pool_with_server, catalog_pool_with_server_and_timeout, named_test_upstream_config,
    test_upstream_config,
};
use super::{EVENTS_EXTENSION_KEY, UpstreamEventError};

#[derive(Clone)]
struct EventsServer {
    declares_extension: bool,
    pages: Arc<Vec<Value>>,
    list_calls: Arc<AtomicUsize>,
    polls: Arc<std::sync::Mutex<Vec<Value>>>,
}

impl EventsServer {
    fn new(pages: Vec<Value>) -> Self {
        Self {
            declares_extension: true,
            pages: Arc::new(pages),
            list_calls: Arc::new(AtomicUsize::new(0)),
            polls: Arc::default(),
        }
    }

    fn without_extension(mut self) -> Self {
        self.declares_extension = false;
        self
    }
}

impl ServerHandler for EventsServer {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder().enable_tools().build();
        if self.declares_extension {
            let mut extensions = rmcp::model::ExtensionCapabilities::new();
            extensions.insert(EVENTS_EXTENSION_KEY.to_string(), serde_json::Map::new());
            capabilities.extensions = Some(extensions);
        }
        ServerConfig::new(capabilities)
    }

    async fn on_custom_request(
        &self,
        request: CustomRequest,
        _context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        match request.method.as_str() {
            "events/list" => {
                let index = self.list_calls.fetch_add(1, Ordering::SeqCst);
                let page = self
                    .pages
                    .get(index)
                    .or_else(|| self.pages.last())
                    .cloned()
                    .unwrap_or_else(|| json!({ "events": [] }));
                Ok(CustomResult(page))
            }
            "events/poll" => {
                let params = request.params.unwrap_or(Value::Null);
                if params.get("name").and_then(Value::as_str) == Some("hang") {
                    std::future::pending::<()>().await;
                }
                if params.get("name").and_then(Value::as_str) == Some("missing") {
                    return Err(ErrorData::new(
                        ErrorCode(-32023),
                        "event not found",
                        Some(json!({ "kind": "event" })),
                    ));
                }
                self.polls.lock().unwrap().push(params);
                Ok(CustomResult(json!({
                    "resultType": "complete",
                    "events": [{ "name": "build.finished", "data": { "ok": true } }],
                    "cursor": "up-cursor-2",
                })))
            }
            other => Err(ErrorData::new(
                ErrorCode::METHOD_NOT_FOUND,
                other.to_string(),
                None,
            )),
        }
    }
}

fn event(name: &str) -> Value {
    json!({ "name": name, "delivery": ["poll", "push"] })
}

#[tokio::test]
async fn list_follows_pages_and_drops_unnamed_entries() {
    let server = EventsServer::new(vec![
        json!({ "events": [event("build.started"), { "delivery": ["poll"] }], "nextCursor": "p2" }),
        json!({ "events": [event("build.finished")] }),
    ]);
    let calls = Arc::clone(&server.list_calls);
    let pool = catalog_pool_with_server("ci", server).await;

    let listed = pool
        .list_upstream_events(vec![named_test_upstream_config("ci")], None)
        .await;

    assert_eq!(calls.load(Ordering::SeqCst), 2, "second page is fetched");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].upstream, "ci");
    let names: Vec<_> = listed[0]
        .events
        .iter()
        .filter_map(|event| event.get("name").and_then(Value::as_str))
        .collect();
    assert_eq!(names, ["build.started", "build.finished"]);
}

#[tokio::test]
async fn list_refuses_a_repeated_cursor() {
    // Every page points at the same next page: a loop, not a catalog.
    let server = EventsServer::new(vec![
        json!({ "events": [event("tick")], "nextCursor": "again" }),
    ]);
    let calls = Arc::clone(&server.list_calls);
    let pool = catalog_pool_with_server("ci", server).await;

    let listed = pool
        .list_upstream_events(vec![named_test_upstream_config("ci")], None)
        .await;

    assert_eq!(calls.load(Ordering::SeqCst), 2, "stops at the repeat");
    assert!(listed.is_empty(), "a looping list publishes no prefix");
}

#[tokio::test]
async fn list_past_the_page_budget_publishes_no_prefix() {
    let pages = (0..=super::MAX_LIST_PAGES)
        .map(|page| json!({ "events": [event("tick")], "nextCursor": format!("c{page}") }))
        .collect();
    let server = EventsServer::new(pages);
    let calls = Arc::clone(&server.list_calls);
    let pool = catalog_pool_with_server("ci", server).await;

    let listed = pool
        .list_upstream_events(vec![named_test_upstream_config("ci")], None)
        .await;

    assert_eq!(calls.load(Ordering::SeqCst), super::MAX_LIST_PAGES);
    assert!(listed.is_empty(), "a truncated list publishes no prefix");
}

#[tokio::test]
async fn an_upstream_without_the_extension_is_never_asked() {
    let server = EventsServer::new(vec![json!({ "events": [event("tick")] })]).without_extension();
    let calls = Arc::clone(&server.list_calls);
    let pool = catalog_pool_with_server("ci", server).await;

    let listed = pool
        .list_upstream_events(vec![named_test_upstream_config("ci")], None)
        .await;
    assert!(listed.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 0, "must not touch the wire");

    let poll = pool
        .upstream_event_call(
            &named_test_upstream_config("ci"),
            None,
            "events/poll",
            json!({ "name": "tick" }),
            None,
            None,
        )
        .await;
    assert!(matches!(poll, Err(UpstreamEventError::Unavailable)));
}

#[tokio::test]
async fn an_oauth_upstream_is_skipped_without_a_subject() {
    let server = EventsServer::new(vec![json!({ "events": [event("tick")] })]);
    let calls = Arc::clone(&server.list_calls);
    let pool = catalog_pool_with_server("ci", server).await;
    let mut config = named_test_upstream_config("ci");
    config.oauth = Some(labby_runtime::gateway_config::UpstreamOauthConfig {
        mode: labby_runtime::gateway_config::UpstreamOauthMode::AuthorizationCodePkce,
        registration: labby_runtime::gateway_config::UpstreamOauthRegistration::Dynamic,
        scopes: None,
        credential: Default::default(),
        additional_endpoint_origins: vec![],
        prefer_client_metadata_document: None,
    });

    assert!(
        pool.list_upstream_events(vec![config], None)
            .await
            .is_empty()
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "a shared connection must never answer for a per-user upstream"
    );
}

#[tokio::test]
async fn poll_forwards_params_and_returns_the_upstream_result() {
    let server = EventsServer::new(Vec::new());
    let polls = Arc::clone(&server.polls);
    let pool = catalog_pool_with_server("ci", server).await;

    let result = pool
        .upstream_event_call(
            &named_test_upstream_config("ci"),
            None,
            "events/poll",
            json!({ "name": "build.finished", "cursor": "up-cursor-1" }),
            None,
            None,
        )
        .await
        .expect("poll succeeds");

    assert_eq!(result["cursor"], "up-cursor-2");
    assert_eq!(result["events"][0]["name"], "build.finished");
    assert_eq!(
        polls.lock().unwrap().as_slice(),
        [json!({ "name": "build.finished", "cursor": "up-cursor-1" })]
    );
}

#[tokio::test]
async fn an_upstream_error_passes_through_unchanged() {
    let pool = catalog_pool_with_server("ci", EventsServer::new(Vec::new())).await;

    let error = pool
        .upstream_event_call(
            &named_test_upstream_config("ci"),
            None,
            "events/poll",
            json!({ "name": "missing" }),
            None,
            None,
        )
        .await
        .expect_err("upstream rejects the name");

    assert!(
        matches!(
            &error,
            UpstreamEventError::Upstream(error)
                if error.code == ErrorCode(-32023) && error.data == Some(json!({ "kind": "event" }))
        ),
        "expected the upstream's own error, got {error:?}"
    );
}

#[tokio::test]
async fn a_disabled_upstream_is_unavailable() {
    let pool = catalog_pool_with_server("ci", EventsServer::new(Vec::new())).await;
    let mut config = named_test_upstream_config("ci");
    config.enabled = false;

    let poll = pool
        .upstream_event_call(&config, None, "events/poll", json!({}), None, None)
        .await;
    assert!(matches!(poll, Err(UpstreamEventError::Unavailable)));
}

/// The next notification-bus event, if one arrives soon.
async fn next_bus_event(
    events: &mut tokio::sync::broadcast::Receiver<super::super::UpstreamNotificationEvent>,
) -> Option<super::super::UpstreamNotificationEvent> {
    tokio::time::timeout(std::time::Duration::from_millis(200), events.recv())
        .await
        .ok()
        .and_then(Result::ok)
}

#[tokio::test]
async fn removing_an_events_upstream_announces_an_events_list_change() {
    let pool = catalog_pool_with_server("ci", EventsServer::new(Vec::new())).await;
    let mut events = pool.subscribe_notifications();

    drop(pool.remove_connection_binding("ci").await);

    let (upstream, notification) = match next_bus_event(&mut events).await {
        Some(super::super::UpstreamNotificationEvent::Extension {
            upstream,
            notification,
        }) => (upstream, notification),
        other => unreachable!("removing the connection announces a change, got {other:?}"),
    };
    assert_eq!(upstream, "ci");
    assert_eq!(notification.method, super::EVENTS_LIST_CHANGED);
    assert_eq!(
        notification
            .meta
            .get(super::super::extensions::UPSTREAM_META_KEY),
        Some(&json!("ci")),
        "the change names the upstream it came from"
    );
}

#[tokio::test]
async fn an_upstream_without_events_announces_no_events_list_change() {
    let pool =
        catalog_pool_with_server("ci", EventsServer::new(Vec::new()).without_extension()).await;
    let mut events = pool.subscribe_notifications();

    drop(pool.remove_connection_binding("ci").await);

    assert!(next_bus_event(&mut events).await.is_none());
}

#[test]
fn only_a_list_changed_declaration_asks_for_upstream_list_changes() {
    let declared = |settings: Value| {
        let mut capabilities = ServerCapabilities::builder().build();
        let mut extensions = rmcp::model::ExtensionCapabilities::new();
        extensions.insert(
            EVENTS_EXTENSION_KEY.to_string(),
            settings.as_object().cloned().unwrap_or_default(),
        );
        capabilities.extensions = Some(extensions);
        super::server_announces_events_list_changed(&capabilities)
    };
    assert!(declared(json!({ "listChanged": true })));
    assert!(!declared(json!({ "listChanged": false })));
    assert!(!declared(json!({})));
    assert!(!super::server_announces_events_list_changed(
        &ServerCapabilities::builder().build()
    ));
}

/// Listing reads live connections only: an upstream that was never connected
/// is not connected (or spawned) just to ask for its events.
#[tokio::test]
async fn list_does_not_connect_an_unconnected_upstream() {
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let config = labby_runtime::gateway_config::UpstreamConfig {
        name: "lazy".into(),
        url: Some(format!("{}/mcp", server.uri())),
        command: None,
        ..test_upstream_config()
    };
    let pool = super::super::UpstreamPool::new();
    pool.seed_lazy_upstreams(std::slice::from_ref(&config))
        .await;

    assert!(
        pool.list_upstream_events(vec![config], None)
            .await
            .is_empty()
    );
    assert!(
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "events/list must not connect the upstream"
    );
}

/// A timed-out poll returns and gives its bulkhead permit back.
#[tokio::test]
async fn a_timed_out_event_poll_returns_and_releases_its_permit() {
    let pool = catalog_pool_with_server_and_timeout(
        "ci",
        EventsServer::new(Vec::new()),
        Some(std::time::Duration::from_millis(100)),
    )
    .await;
    let polled = pool
        .upstream_event_call(
            &named_test_upstream_config("ci"),
            None,
            "events/poll",
            json!({ "name": "hang" }),
            None,
            None,
        )
        .await;
    assert!(
        matches!(polled, Err(UpstreamEventError::Timeout)),
        "{polled:?}"
    );
    let mut permits = Vec::new();
    for _ in 0..pool.call_concurrency {
        permits.push(
            tokio::time::timeout(
                std::time::Duration::from_secs(1),
                pool.acquire_upstream_call_permit("ci"),
            )
            .await
            .expect("a free permit")
            .expect("the bulkhead is open"),
        );
    }
    assert_eq!(permits.len(), pool.call_concurrency);
}

/// Listing events uses an OAuth subject's connection, so it keeps that
/// connection alive: a client that only lists events must not lose the
/// upstream once the idle TTL passes.
#[tokio::test]
async fn listing_events_keeps_the_subject_connection_alive() {
    let pool = catalog_pool_with_server(
        "ci",
        EventsServer::new(vec![json!({ "events": [event("tick")] })]),
    )
    .await;
    super::super::testsupport::move_connection_to_subject_cache_with_tools(
        &pool,
        "ci",
        "alice",
        Vec::new(),
    )
    .await;
    let key = ("ci".to_owned(), "alice".to_owned());
    let nearly_idle = super::super::helpers::SUBJECT_CONN_IDLE_TTL
        .checked_sub(std::time::Duration::from_secs(1))
        .expect("the idle TTL is over a second");
    pool.subject_connections
        .write()
        .await
        .get_mut(&key)
        .expect("subject connection seeded")
        .last_used = std::time::Instant::now()
        .checked_sub(nearly_idle)
        .expect("the clock is past the idle TTL");
    let mut config = named_test_upstream_config("ci");
    config.oauth = Some(labby_runtime::gateway_config::UpstreamOauthConfig {
        mode: labby_runtime::gateway_config::UpstreamOauthMode::AuthorizationCodePkce,
        registration: labby_runtime::gateway_config::UpstreamOauthRegistration::Dynamic,
        scopes: None,
        credential: Default::default(),
        additional_endpoint_origins: vec![],
        prefer_client_metadata_document: None,
    });

    let listed = pool.list_upstream_events(vec![config], Some("alice")).await;

    assert_eq!(listed.len(), 1, "the subject's connection answers");
    let idle = pool.subject_connections.read().await[&key]
        .last_used
        .elapsed();
    assert!(
        idle < std::time::Duration::from_secs(5),
        "listing refreshed the idle clock: {idle:?}"
    );
}

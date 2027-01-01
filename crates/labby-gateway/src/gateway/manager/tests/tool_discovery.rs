//! Raw tools (Code Mode off): loading them, and calling them by their bare name.

use std::time::Duration;

use serde_json::json;

use super::*;

/// Answer every MCP request of `server` with one tool named `tool`, after
/// `delay` for the listing.
async fn serve_tool(server: &wiremock::MockServer, tool: &'static str, delay: Duration) {
    let tool = json!({"name": tool, "inputSchema": {"type": "object"}});
    serve_described_tool(server, tool, delay).await;
}

/// The same for the whole `tool` as the server lists it.
async fn serve_described_tool(
    server: &wiremock::MockServer,
    tool: serde_json::Value,
    delay: Duration,
) {
    server.reset().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let method = body["method"].as_str().unwrap();
            let (result, delay) = match method {
                "server/discover" => (
                    json!({
                        "resultType": "complete", "supportedVersions": ["2026-07-28"],
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "fixture", "version": "1"},
                        "ttlMs": 0, "cacheScope": "private"
                    }),
                    Duration::ZERO,
                ),
                "tools/list" => (json!({"tools": [&tool]}), delay),
                _ => return wiremock::ResponseTemplate::new(202),
            };
            wiremock::ResponseTemplate::new(200)
                .set_delay(delay)
                .set_body_json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result}))
        })
        .mount(server)
        .await;
}

async fn cold_server(
    name: &str,
    tool: &'static str,
    delay: Duration,
) -> (wiremock::MockServer, UpstreamConfig) {
    let server = wiremock::MockServer::start().await;
    serve_tool(&server, tool, delay).await;
    let mut upstream = fixture_http_upstream(name);
    upstream.url = Some(format!("{}/mcp", server.uri()));
    (server, upstream)
}

/// A manager with Code Mode off whose listings wait `budget_ms` for servers.
async fn raw_manager(
    upstream: Vec<UpstreamConfig>,
    budget_ms: u64,
) -> (GatewayManager, Arc<UpstreamPool>) {
    let (manager, pool) = code_mode_manager_with_upstreams(upstream.clone()).await;
    pool.seed_lazy_upstreams(&upstream).await;
    set_wait(&manager, budget_ms).await;
    (manager, pool)
}

async fn set_wait(manager: &GatewayManager, budget_ms: u64) {
    let mut config = manager.current_config().await;
    config.code_mode.enabled = false;
    config.gateway.mcp_list_warm_timeout_ms = Some(budget_ms);
    manager.seed_config_unchecked_for_tests(config).await;
}

async fn tool_names(pool: &UpstreamPool) -> Vec<String> {
    let tools = pool.healthy_tools().await;
    let names = tools.iter().map(|tool| tool.tool.name.to_string());
    names.collect()
}

/// After a restart nothing is loaded yet. A client still calls by the names it
/// was given, so while the servers load a call waits or may be repeated.
#[tokio::test]
async fn a_bare_call_while_servers_load_is_not_an_unknown_tool() {
    let (_alpha, alpha) = cold_server("alpha", "ping", Duration::from_secs(1)).await;
    let (_beta, beta) = cold_server("beta", "pong", Duration::ZERO).await;
    let (manager, pool) = raw_manager(vec![alpha, beta], 20).await;
    manager.ensure_tool_upstreams_ready(&pool).await;

    let error = manager
        .resolve_raw_upstream_tool("ping", None, None)
        .await
        .expect_err("alpha has not answered yet");
    assert_eq!(error.kind(), "upstream_connect_error", "{error}");

    set_wait(&manager, 30_000).await;
    let (owner, _) = manager
        .resolve_raw_upstream_tool("ping", None, None)
        .await
        .expect("the call waits for alpha");
    assert_eq!(owner, "alpha");
    let error = manager
        .resolve_raw_upstream_tool("nothing", None, None)
        .await
        .expect_err("everything is loaded");
    assert_eq!(error.kind(), "unknown_tool");
}

/// The server a name is listed for is the first one in alphabetical order,
/// also when a later one has loaded first.
#[tokio::test]
async fn a_shared_name_runs_on_the_server_it_is_listed_for() {
    let (_alpha, alpha) = cold_server("alpha", "ping", Duration::from_millis(500)).await;
    let (_beta, beta) = cold_server("beta", "ping", Duration::ZERO).await;
    let (manager, pool) = raw_manager(vec![beta, alpha], 100).await;
    manager.ensure_tool_upstreams_ready(&pool).await;
    set_wait(&manager, 30_000).await;

    for moment in ["while alpha loads", "with both loaded"] {
        let (owner, _) = manager
            .resolve_raw_upstream_tool("ping", None, None)
            .await
            .expect("a listed name can be called");
        assert_eq!(owner, "alpha", "{moment}");
    }
    let (owner, _) = manager
        .resolve_raw_upstream_tool("beta::ping", None, None)
        .await
        .expect("the full name still picks a server");
    assert_eq!(owner, "beta");
}

/// A server that is replaced by a newer version is asked again.
#[tokio::test]
async fn a_listing_shows_the_tools_a_server_has_now() {
    let (server, alpha) = cold_server("alpha", "old", Duration::ZERO).await;
    let (manager, pool) = raw_manager(vec![alpha], 30_000).await;
    manager.ensure_tool_upstreams_ready(&pool).await;
    assert_eq!(tool_names(&pool).await, ["old"]);

    serve_tool(&server, "new", Duration::ZERO).await;
    manager.ensure_tool_upstreams_ready(&pool).await;

    // On a busy machine the answer may miss the short wait of the listing.
    for _ in 0..200 {
        if tool_names(&pool).await == ["new"] {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(tool_names(&pool).await, ["new"]);
}

/// A server that is down while Labby starts is not in the first listing. Clients
/// hear of its tools once it is back, and a call waits for it.
#[tokio::test]
async fn a_server_that_was_down_at_the_start_is_announced_when_it_is_back() {
    let (server, alpha) = cold_server("alpha", "ping", Duration::ZERO).await;
    server.reset().await;
    let (mut manager, pool) = raw_manager(vec![alpha], 30_000).await;
    let (notify, mut changes) = tokio::sync::mpsc::unbounded_channel();
    manager.set_notifier(crate::gateway::types::CatalogChangeNotifier::new(notify));
    manager.ensure_tool_upstreams_ready(&pool).await;
    assert!(tool_names(&pool).await.is_empty(), "alpha is down");

    serve_tool(&server, "ping", Duration::from_millis(300)).await;
    manager.ensure_tool_upstreams_ready(&pool).await;
    let (owner, _) = manager
        .resolve_raw_upstream_tool("ping", None, None)
        .await
        .expect("the call waits for alpha");
    assert_eq!(owner, "alpha");

    let change = tokio::time::timeout(Duration::from_secs(10), changes.recv())
        .await
        .expect("the tools are announced")
        .expect("notifier");
    assert!(change.diff.tools_changed);
}

/// A slow answer does not hold up the listing; clients hear of the change.
#[tokio::test]
async fn a_slow_change_of_tools_is_announced() {
    let (server, alpha) = cold_server("alpha", "old", Duration::ZERO).await;
    let (mut manager, pool) = raw_manager(vec![alpha], 30_000).await;
    let (notify, mut changes) = tokio::sync::mpsc::unbounded_channel();
    manager.set_notifier(crate::gateway::types::CatalogChangeNotifier::new(notify));
    manager.ensure_tool_upstreams_ready(&pool).await;
    assert!(changes.try_recv().is_err(), "nothing changed yet");

    serve_tool(&server, "new", Duration::from_secs(1)).await;
    manager.ensure_tool_upstreams_ready(&pool).await;
    assert_eq!(tool_names(&pool).await, ["old"]);

    let change = tokio::time::timeout(Duration::from_secs(10), changes.recv())
        .await
        .expect("the change is announced")
        .expect("notifier");
    assert!(change.diff.tools_changed);
    assert_eq!(tool_names(&pool).await, ["new"]);
}

/// The same for servers a caller signs in to, whatever their order in the
/// configuration.
#[tokio::test]
async fn a_shared_name_of_signed_in_servers_runs_where_it_is_listed() {
    let upstreams =
        ["zeta", "alpha"].map(|name| fixture_oauth_upstream(name, "http://unused.invalid/mcp"));
    let (manager, pool) = raw_manager(upstreams.to_vec(), 100).await;
    for upstream in &upstreams {
        let tool = rmcp::model::Tool::new("ping", "ping", Arc::new(serde_json::Map::new()));
        pool.install_test_subject_tools_for_upstream(upstream, "alice", vec![tool])
            .await;
    }
    let listed = pool
        .cached_subject_scoped_tools_bounded(&upstreams, "alice", 10)
        .await;
    let (owner, _) = manager
        .resolve_raw_upstream_tool("ping", None, Some("alice"))
        .await
        .expect("a listed name can be called");
    assert_eq!(listed[0].0, "alpha");
    assert_eq!(owner, listed[0].0);
}

/// Who may see a tool depends on its annotations, so a change of those alone is
/// one that clients have to hear of.
#[tokio::test]
async fn a_slow_change_of_annotations_is_announced() {
    let (server, alpha) = cold_server("alpha", "ping", Duration::ZERO).await;
    let (mut manager, pool) = raw_manager(vec![alpha], 30_000).await;
    let (notify, mut changes) = tokio::sync::mpsc::unbounded_channel();
    manager.set_notifier(crate::gateway::types::CatalogChangeNotifier::new(notify));
    manager.ensure_tool_upstreams_ready(&pool).await;

    let tool = json!({
        "name": "ping", "inputSchema": {"type": "object"},
        "annotations": {"readOnlyHint": true}
    });
    serve_described_tool(&server, tool, Duration::from_secs(1)).await;
    manager.ensure_tool_upstreams_ready(&pool).await;

    let change = tokio::time::timeout(Duration::from_secs(10), changes.recv())
        .await
        .expect("the change is announced")
        .expect("notifier");
    assert!(change.diff.tools_changed);
}

/// Asking for changes may have to connect again, so it keeps to the limit too.
#[tokio::test]
async fn asking_servers_for_changes_keeps_to_the_connection_limit() {
    let (first, alpha) = cold_server("alpha", "ping", Duration::ZERO).await;
    let (second, beta) = cold_server("beta", "pong", Duration::ZERO).await;
    let (manager, pool) = raw_manager(vec![alpha, beta], 30_000).await;
    manager.ensure_tool_upstreams_ready(&pool).await;
    let mut config = manager.current_config().await;
    config.gateway.upstream_discovery_concurrency = Some(1);
    manager.seed_config_unchecked_for_tests(config).await;

    serve_tool(&first, "ping", Duration::from_secs(5)).await;
    serve_tool(&second, "pong", Duration::from_secs(5)).await;
    manager.ensure_tool_upstreams_ready(&pool).await;

    let mut asked = 0;
    for server in [&first, &second] {
        asked += usize::from(!server.received_requests().await.unwrap().is_empty());
    }
    assert_eq!(asked, 1);
}

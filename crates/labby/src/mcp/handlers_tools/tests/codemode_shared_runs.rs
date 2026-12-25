//! Which identical concurrent Code Mode runs share one execution, counted at
//! a real upstream behind the real runner.
use super::*;
use crate::mcp::route_scope::McpRouteScope;
use rmcp::model::{CallToolResponse, CallToolResult, ContentBlock, ListToolsResult};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use std::collections::BTreeSet;
use std::time::Duration;

const RUNS: usize = 5;
const CODE: &str = "async () => await callTool('counter::tick', {})";

/// Counts the calls that reach it and the most it ever served at once.
#[derive(Clone, Default)]
struct Counter {
    calls: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl ServerHandler for Counter {
    fn get_info(&self) -> rmcp::model::ServerConfig {
        rmcp::model::ServerConfig::new(
            rmcp::model::ServerCapabilities::builder()
                .enable_tools()
                .build(),
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        // Read-only, so that `codemode_read` may call it too.
        Ok(ListToolsResult::with_all_items(vec![
            Tool::new("tick", "Count one", Arc::new(serde_json::Map::new())).with_annotations(
                rmcp::model::ToolAnnotations::new()
                    .read_only(true)
                    .destructive(false),
            ),
        ]))
    }

    async fn call_tool(
        &self,
        _request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let count = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(active, Ordering::SeqCst);
        // Long enough that every run of one test overlaps.
        tokio::time::sleep(Duration::from_millis(1000)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(CallToolResult::success(vec![ContentBlock::text(count.to_string())]).into())
    }
}

/// A route onto `counter`, optionally bound to a team and showing Skills.
fn subset_route(loadout_name: &str, expose_skills: bool) -> McpRouteScope {
    let route = ProtectedMcpRouteConfig {
        name: "shared-runs".into(),
        enabled: true,
        public_host: "mcp.example.test".into(),
        public_path: "/shared-runs".into(),
        upstream: None,
        backend_url: String::new(),
        backend_mcp_path: "/mcp".into(),
        scopes: vec![],
        health_path: None,
        target: Some(ProtectedMcpRouteTarget::GatewaySubset(
            ProtectedGatewaySubsetTarget {
                loadout: Some(loadout_name.into()),
                ..Default::default()
            },
        )),
    };
    let loadout = GatewayLoadoutConfig {
        name: loadout_name.into(),
        upstreams: vec!["counter".into()],
        expose_code_mode: true,
        expose_skills,
        ..Default::default()
    };
    McpRouteScope::from_protected_route(&route, &[loadout])
        .unwrap()
        .unwrap()
}

struct Outcome {
    upstream_calls: usize,
    upstream_peak: usize,
    execution_ids: BTreeSet<String>,
}

/// Start `RUNS` identical runs together and wait for all of them.
///
/// `transport` "stdio" sends them on one local session without
/// authentication; "http" gives every request its own server, as the
/// stateless HTTP transport does. `scope` authenticates the caller.
async fn identical_runs(
    tool: &str,
    transport: &'static str,
    route: McpRouteScope,
    scope: Option<&str>,
    pool: UpstreamPool,
) -> Outcome {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let counter = Counter::default();
    let handler = counter.clone();
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_allowed_hosts(vec![address.to_string()])
            .with_json_response(true),
    );
    let upstream_task = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
            .await
            .unwrap();
    });
    let mut upstream = fixture_upstream_config("counter");
    upstream.url = Some(format!("http://{address}/mcp"));
    upstream.proxy_resources = false;
    // Connected up front, so that the runs overlap in the tool call itself.
    pool.discover_all(std::slice::from_ref(&upstream)).await;
    let manager =
        code_mode_manager_with_test_runner(true, vec![upstream], Some(Arc::new(pool))).await;

    let session = crate::mcp::server::next_relay_session_id();
    let mut servers = Vec::new();
    for _ in 0..RUNS {
        let mut server = test_server(
            completion_test_registry(),
            Some(Arc::clone(&manager)),
            route.clone(),
        );
        server.transport_label = transport;
        server.relay_session_id = if transport == "http" {
            crate::mcp::server::next_relay_session_id()
        } else {
            session
        };
        let (transport, client) = tokio::io::duplex(256 * 1024);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        servers.push((running, client));
    }
    let runs = servers.iter().map(|(running, _client)| {
        let peer = running.peer().clone();
        let context = match scope {
            Some(scope) => durable_scoped_context(peer, &[scope]),
            None => request_context_with_peer(peer),
        };
        Box::pin(
            running.service().call_tool_impl(
                CallToolRequestParams::new(tool.to_string()).with_arguments(
                    serde_json::json!({ "code": CODE })
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
                context,
            ),
        )
    });
    let results = futures::future::join_all(runs).await;
    upstream_task.abort();
    let execution_ids = results
        .into_iter()
        .map(|result| {
            let result = result.unwrap();
            assert_ne!(result.is_error, Some(true), "{result:?}");
            result.structured_content.unwrap()["execution_id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    Outcome {
        upstream_calls: counter.calls.load(Ordering::SeqCst),
        upstream_peak: counter.peak.load(Ordering::SeqCst),
        execution_ids,
    }
}

#[tokio::test]
async fn identical_write_capable_runs_each_execute() {
    for tool in [CODE_MODE_TOOL_NAME, CODE_MODE_UI_TOOL_NAME] {
        let outcome = identical_runs(
            tool,
            "stdio",
            McpRouteScope::Root,
            None,
            UpstreamPool::new(),
        )
        .await;
        assert_eq!(outcome.upstream_calls, RUNS, "{tool} upstream calls");
        assert_eq!(outcome.execution_ids.len(), RUNS, "{tool} execution ids");
    }
}

#[tokio::test]
async fn identical_read_only_runs_share_one_execution() {
    let outcome = identical_runs(
        CODE_MODE_READ_TOOL_NAME,
        "stdio",
        McpRouteScope::Root,
        None,
        UpstreamPool::new(),
    )
    .await;
    assert_eq!(outcome.upstream_calls, 1);
    assert_eq!(outcome.execution_ids.len(), 1);
}

#[tokio::test]
async fn http_runs_share_only_when_read_only_and_free_of_request_grants() {
    let team = "team:bootstrap-initial-team:shared-runs";
    let mut observed = Vec::new();
    for (case, tool, route, scope, expected) in [
        (
            "root, unauthenticated",
            CODE_MODE_READ_TOOL_NAME,
            McpRouteScope::Root,
            None,
            RUNS,
        ),
        (
            "root, authenticated",
            CODE_MODE_READ_TOOL_NAME,
            McpRouteScope::Root,
            Some("lab:read"),
            RUNS,
        ),
        (
            "route without Skills",
            CODE_MODE_READ_TOOL_NAME,
            subset_route("shared-runs", false),
            Some("lab:read"),
            1,
        ),
        (
            "root, authenticated",
            CODE_MODE_TOOL_NAME,
            McpRouteScope::Root,
            Some("lab"),
            RUNS,
        ),
        (
            "route without Skills",
            CODE_MODE_TOOL_NAME,
            subset_route("shared-runs", false),
            Some("lab"),
            RUNS,
        ),
        (
            "team route without Skills",
            CODE_MODE_TOOL_NAME,
            subset_route(team, false),
            Some("lab"),
            RUNS,
        ),
    ] {
        let outcome = identical_runs(tool, "http", route, scope, UpstreamPool::new()).await;
        observed.push((case, tool, expected, outcome.upstream_calls));
    }
    assert!(
        observed
            .iter()
            .all(|(_, _, expected, calls)| expected == calls),
        "(case, tool, expected, upstream calls): {observed:#?}"
    );
}

#[tokio::test]
async fn separate_write_capable_runs_stay_within_the_upstream_call_limit() {
    let outcome = identical_runs(
        CODE_MODE_TOOL_NAME,
        "stdio",
        McpRouteScope::Root,
        None,
        UpstreamPool::new().with_upstream_call_concurrency(2),
    )
    .await;
    assert_eq!(outcome.upstream_calls, RUNS);
    assert_eq!(outcome.upstream_peak, 2);
}

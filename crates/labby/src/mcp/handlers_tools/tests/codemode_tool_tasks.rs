//! Code Mode tool tasks through the real `codemode` entrypoint and runner.
use super::{
    UpstreamPool, code_mode_manager_with_test_runner, completion_test_registry,
    fixture_upstream_config, scoped_context, test_server,
};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientCapabilities, GetTaskParams, Implementation,
    ProtocolVersion, RequestMetaObject, TaskStatus,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

const SLOW: &str =
    "async () => { const t = Date.now(); while (Date.now() - t < 3500) {} return 42; }";

fn tasks_context(peer: rmcp::service::Peer<RoleServer>, tasks: bool) -> RequestContext<RoleServer> {
    let mut context = scoped_context(peer, &["lab"]);
    context.meta = RequestMetaObject::with_client_context(
        ProtocolVersion::V_2026_07_28,
        Implementation::new("tool-task-test", "1"),
        if tasks {
            ClientCapabilities::builder().enable_tasks().build()
        } else {
            ClientCapabilities::default()
        },
    );
    context
}

fn call(code: &str) -> CallToolRequestParams {
    CallToolRequestParams::new("codemode")
        .with_arguments(json!({ "code": code }).as_object().unwrap().clone())
}

async fn server() -> crate::mcp::server::LabMcpServer {
    test_server(
        completion_test_registry(),
        Some(code_mode_manager_with_test_runner(true, Vec::new(), None).await),
        crate::mcp::route_scope::McpRouteScope::Root,
    )
}

async fn settle<F, Fut>(mut get: F) -> rmcp::model::GetTaskResult
where
    F: FnMut() -> Fut,
    Fut: Future<Output = rmcp::model::GetTaskResult>,
{
    for _ in 0..300 {
        let polled = get().await;
        if polled.task.status().is_terminal() {
            return polled;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("tool task did not settle within 30 s")
}

#[tokio::test]
async fn tool_task_codemode_entrypoint_promotes_slow_run() {
    let (transport, _client) = tokio::io::duplex(256 * 1024);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server().await,
        transport,
        None,
    );
    let peer = running.peer().clone();
    let request = tasks_context(peer.clone(), true);
    let request_ct = request.ct.clone();
    let response = running
        .service()
        .call_tool(call(SLOW), request)
        .await
        .unwrap();
    let CallToolResponse::Task(created) = response else {
        panic!("slow opted-in run must become a task, got {response:?}")
    };
    let id = created.task.task_id;
    assert!(
        id.starts_with(crate::mcp::tool_tasks::TOOL_TASK_PREFIX),
        "{id}"
    );
    // The request is over; its token firing must not stop the task.
    request_ct.cancel();
    let polled = running
        .service()
        .get_task(GetTaskParams::new(&id), tasks_context(peer.clone(), true))
        .await
        .unwrap();
    assert_eq!(polled.task.status(), TaskStatus::Working);
    let done = settle(|| async {
        running
            .service()
            .get_task(GetTaskParams::new(&id), tasks_context(peer.clone(), true))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(done.task.status(), TaskStatus::Completed, "{done:?}");
    let text = serde_json::to_string(&done).unwrap();
    assert!(text.contains("42"), "{text}");

    let inline = running
        .service()
        .call_tool(call(SLOW), tasks_context(peer.clone(), false))
        .await
        .unwrap();
    assert!(
        matches!(inline, CallToolResponse::Complete(_)),
        "{inline:?}"
    );
    running.cancel().await.unwrap();
}

/// Injects the HTTP-middleware identity a real transport would supply.
struct Authenticated(crate::mcp::server::LabMcpServer);

impl Authenticated {
    fn authorize(&self, context: &mut RequestContext<RoleServer>) {
        context.extensions = scoped_context(context.peer.clone(), &["lab"]).extensions;
    }
}

impl ServerHandler for Authenticated {
    fn get_info(&self) -> rmcp::model::ServerConfig {
        self.0.get_info()
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, rmcp::ErrorData> {
        self.authorize(&mut context);
        self.0.call_tool(request, context).await
    }
    async fn get_task(
        &self,
        request: GetTaskParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::GetTaskResult, rmcp::ErrorData> {
        self.authorize(&mut context);
        self.0.get_task(request, context).await
    }
    async fn cancel_task(
        &self,
        request: rmcp::model::CancelTaskParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<(), rmcp::ErrorData> {
        self.authorize(&mut context);
        self.0.cancel_task(request, context).await
    }
}

#[tokio::test]
async fn tool_tasks_sdk_transport_roundtrip_promote_get_cancel() {
    use rmcp::ServiceExt as _;
    use rmcp::service::{ClientLifecycleMode, ClientServiceExt as _};
    let server = Authenticated(server().await);
    let (server_transport, client_transport) = tokio::io::duplex(256 * 1024);
    let serving = tokio::spawn(async move {
        server
            .serve(server_transport)
            .await
            .unwrap()
            .waiting()
            .await
            .unwrap();
    });
    let client = rmcp::model::ClientConfig::new(
        ClientCapabilities::builder().enable_tasks().build(),
        Implementation::new("tool-task-wire-test", "1"),
    )
    .serve_with_lifecycle(
        client_transport,
        ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        },
    )
    .await
    .unwrap();
    let long = "async () => { const t = Date.now(); while (Date.now() - t < 20000) {} return 1; }";
    let response = client.call_tool_once(call(long)).await.unwrap();
    let CallToolResponse::Task(created) = response else {
        panic!("wire response must be a standard MCP Task, got {response:?}")
    };
    let id = created.task.task_id;
    assert!(
        id.starts_with(crate::mcp::tool_tasks::TOOL_TASK_PREFIX),
        "{id}"
    );
    let polled = client
        .peer()
        .get_task(GetTaskParams::new(&id))
        .await
        .unwrap();
    assert_eq!(polled.task.task.task_id, id);
    client
        .peer()
        .cancel_task(rmcp::model::CancelTaskParams::new(&id))
        .await
        .unwrap();
    let terminal = settle(|| async {
        client
            .peer()
            .get_task(GetTaskParams::new(&id))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(
        terminal.task.status(),
        TaskStatus::Cancelled,
        "{terminal:?}"
    );
    client.cancel().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), serving)
        .await
        .expect("server shuts down")
        .unwrap();
}

#[tokio::test]
async fn tool_task_promotion_can_be_disabled_in_config() {
    let manager = code_mode_manager_with_test_runner(true, Vec::new(), None).await;
    let mut config = manager.current_config().await;
    config.code_mode.task_promotion = false;
    manager.seed_config_unchecked_for_tests(config).await;
    let server = test_server(
        completion_test_registry(),
        Some(manager),
        crate::mcp::route_scope::McpRouteScope::Root,
    );
    let (transport, _client) = tokio::io::duplex(256 * 1024);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let response = running
        .service()
        .call_tool(call(SLOW), tasks_context(running.peer().clone(), true))
        .await
        .unwrap();
    assert!(
        matches!(response, CallToolResponse::Complete(_)),
        "{response:?}"
    );
    running.cancel().await.unwrap();
}

/// Stateless HTTP tears down the request's relay session once the Task is
/// returned; the promoted run's later upstream call must still be served.
#[tokio::test]
async fn tool_task_upstream_call_after_stateless_relay_teardown() {
    let pool = Arc::new(UpstreamPool::new());
    pool.insert_live_tool_server_for_tests(
        "apps",
        Arc::new(tokio::sync::RwLock::new(vec!["probe".to_string()])),
    )
    .await;
    let manager = code_mode_manager_with_test_runner(
        true,
        vec![fixture_upstream_config("apps")],
        Some(Arc::clone(&pool)),
    )
    .await;
    let mut server = test_server(
        completion_test_registry(),
        Some(manager),
        crate::mcp::route_scope::McpRouteScope::Root,
    );
    server.transport_label = "http";
    server.relay_session_id = crate::mcp::server::next_relay_session_id();
    let (transport, _client) = tokio::io::duplex(256 * 1024);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let peer = running.peer().clone();
    let code = "async () => { const t = Date.now(); while (Date.now() - t < 3500) {} \
        try { return JSON.stringify(await callTool('apps::probe', {})); } \
        catch (error) { return String(error && error.message || error); } }";
    // ServerHandler::call_tool runs finish_stateless_relay_session after the
    // handler returns, exactly as for a real stateless HTTP POST.
    let response = running
        .service()
        .call_tool(call(code), tasks_context(peer.clone(), true))
        .await
        .unwrap();
    let CallToolResponse::Task(created) = response else {
        panic!("slow opted-in run must become a task, got {response:?}")
    };
    let id = created.task.task_id;
    let done = settle(|| async {
        running
            .service()
            .get_task(GetTaskParams::new(&id), tasks_context(peer.clone(), true))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(done.task.status(), TaskStatus::Completed, "{done:?}");
    let text = serde_json::to_string(&done).unwrap();
    // The fixture upstream answers tools/call with method-not-found, so that
    // error text proves the call reached it after the relay session ended.
    assert!(text.contains("tools/call"), "{text}");
    assert!(
        !text.contains("cancelled") && !text.contains("not_connected"),
        "{text}"
    );
    running.cancel().await.unwrap();
}

/// A server with its own process state over the run store at `path`.
async fn server_over(path: &std::path::Path) -> crate::mcp::server::LabMcpServer {
    let store = labby_gateway::codemode_runs::RunStore::open(path.to_owned())
        .await
        .unwrap();
    let manager = code_mode_manager_with_test_runner(true, Vec::new(), None).await;
    test_server(
        completion_test_registry(),
        Some(Arc::new(
            manager.as_ref().clone().with_code_mode_runs(store),
        )),
        crate::mcp::route_scope::McpRouteScope::Root,
    )
}

fn serve(
    server: crate::mcp::server::LabMcpServer,
) -> (
    rmcp::service::RunningService<RoleServer, crate::mcp::server::LabMcpServer>,
    tokio::io::DuplexStream,
) {
    let (transport, client) = tokio::io::duplex(256 * 1024);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    (running, client)
}

#[tokio::test]
async fn a_task_from_before_a_restart_shows_its_result_or_what_is_uncertain() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("runs.db");
    // A runtime of its own stands for the first process: shutting it down cuts
    // off the second run.
    let first_path = path.clone();
    let ids = tokio::task::spawn_blocking(move || {
        let process = tokio::runtime::Runtime::new().unwrap();
        let ids = process.block_on(Box::pin(async {
            let (first, _client) = serve(server_over(&first_path).await);
            let peer = first.peer().clone();
            let mut ids = Vec::new();
            for _ in 0..2 {
                let response = first
                    .service()
                    .call_tool(call(SLOW), tasks_context(peer.clone(), true))
                    .await
                    .unwrap();
                let CallToolResponse::Task(created) = response else {
                    panic!("slow run must become a task, got {response:?}")
                };
                if ids.is_empty() {
                    settle(|| async {
                        first
                            .service()
                            .get_task(
                                GetTaskParams::new(&created.task.task_id),
                                tasks_context(peer.clone(), true),
                            )
                            .await
                            .unwrap()
                    })
                    .await;
                }
                ids.push(created.task.task_id);
            }
            ids
        }));
        process.shutdown_timeout(Duration::from_secs(5));
        ids
    })
    .await
    .unwrap();

    let (second, _client) = serve(server_over(&path).await);
    let peer = second.peer().clone();
    let get = async |id: &str, context| {
        second
            .service()
            .get_task(GetTaskParams::new(id), context)
            .await
    };
    let done = settle(|| async {
        get(&ids[0], tasks_context(peer.clone(), true))
            .await
            .unwrap()
    })
    .await;
    let text = serde_json::to_string(&done).unwrap();
    assert!(
        text.contains("42") && !text.contains("run_interrupted"),
        "{text}"
    );

    let cut = settle(|| async {
        get(&ids[1], tasks_context(peer.clone(), true))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(cut.task.status(), TaskStatus::Completed);
    let text = serde_json::to_string(&cut).unwrap();
    assert!(
        text.contains("run_interrupted") && text.contains("\"isError\":true"),
        "{text}"
    );

    // Nobody else can read it.
    let mut stranger = tasks_context(peer.clone(), true);
    stranger.extensions = scoped_context(peer.clone(), &["lab:read"]).extensions;
    let stranger_auth = stranger
        .extensions
        .get_mut::<axum::http::request::Parts>()
        .unwrap()
        .extensions
        .get_mut::<labby_auth::auth_context::AuthContext>()
        .unwrap();
    stranger_auth.sub = "someone-else".to_owned();
    assert!(get(&ids[1], stranger).await.is_err());
    second.cancel().await.unwrap();
}

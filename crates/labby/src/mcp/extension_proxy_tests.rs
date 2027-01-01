//! Upstream MCP extensions pass through Labby generically (audit gap 5):
//! advertisement, client capabilities, method routing and notifications.

use std::sync::Arc;
use std::time::Duration;

use rmcp::model::{
    ClientCapabilities, ClientConfig, ClientRequest, CustomNotification, CustomRequest,
    CustomResult, ErrorCode, Implementation, JsonObject, ListResourcesResult, NumberOrString,
    PaginatedRequestParams, ProtocolVersion, RequestMetaObject, ServerCapabilities, ServerConfig,
    ServerNotification, ServerResult,
};
use rmcp::service::{
    ClientLifecycleMode, ClientServiceExt, NotificationContext, Peer, RequestContext,
    RunningService, ServiceError,
};
use rmcp::{ClientHandler, ErrorData, RoleClient, RoleServer, ServerHandler, ServiceExt};
use serde_json::{Value, json};

use crate::dispatch::gateway::manager::GatewayManager;
use crate::dispatch::upstream::pool::UpstreamPool;
use crate::dispatch::upstream::pool::extensions::UPSTREAM_META_KEY;
use crate::mcp::peers::PeerRegistry;
use crate::mcp::route_scope::McpRouteScope;
use crate::mcp::server::LabMcpServer;

const A: &str = "ext-a";
const B: &str = "ext-b";
const FOO: &str = "com.example/foo";
const BAR: &str = "com.example/bar";
const EXPERIMENT: &str = "com.example.trial";
const FILES: &str = crate::mcp::files_extension::FILES_EXTENSION_ID;

fn settings(value: Value) -> JsonObject {
    value.as_object().cloned().unwrap()
}

/// Upstream declaring vendor extensions. `*/echo` answers with what it saw;
/// `bar/echo` also emits one `notifications/bar/ping` first.
#[derive(Clone)]
struct ExtensionUpstream {
    name: &'static str,
}

impl ExtensionUpstream {
    fn extensions(&self) -> Vec<(&'static str, JsonObject)> {
        match self.name {
            A => vec![
                (FOO, settings(json!({"version": 1, "shared": true}))),
                // A files revision Labby does not know: not advertised.
                (
                    FILES,
                    settings(json!({"revision": "2099-01-01", "upload": {}})),
                ),
            ],
            _ => vec![
                (FOO, settings(json!({"version": 2, "shared": true}))),
                (BAR, settings(json!({"mode": "push"}))),
                (
                    FILES,
                    settings(json!({"upload": {}, "maxInlineBytes": 1_048_576, "future": 1})),
                ),
            ],
        }
    }
}

impl ServerHandler for ExtensionUpstream {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder().enable_resources().build();
        capabilities.extensions = Some(
            self.extensions()
                .into_iter()
                .map(|(key, settings)| (key.to_owned(), settings))
                .collect(),
        );
        if self.name == B {
            capabilities.experimental = Some(
                [(EXPERIMENT.to_owned(), settings(json!({"level": 3})))]
                    .into_iter()
                    .collect(),
            );
        }
        ServerConfig::new(capabilities)
    }

    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(Vec::new()))
    }

    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        if request.method == "bar/fail" {
            return Err(ErrorData::new(
                ErrorCode(-32_099),
                "vendor failure",
                Some(json!({"vendor": true})),
            ));
        }
        if request.method == "bar/echo" {
            let ping = CustomNotification::new("notifications/bar/ping", Some(json!({"n": 1})));
            drop(
                context
                    .peer
                    .send_notification(ServerNotification::CustomNotification(ping))
                    .await,
            );
        }
        Ok(CustomResult::new(json!({
            "upstream": self.name,
            "method": request.method,
            "params": request.params,
            "hintSeen": context.meta.0.contains_key(UPSTREAM_META_KEY),
            "clientCapabilities": context.client_capabilities(),
        })))
    }
}

struct Fixture {
    manager: Arc<GatewayManager>,
    peers: PeerRegistry,
    _tasks: Vec<tokio::task::JoinHandle<()>>,
}

async fn spawn_upstream(name: &'static str) -> (String, tokio::task::JoinHandle<()>) {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = StreamableHttpService::new(
        move || Ok(ExtensionUpstream { name }),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default().with_allowed_hosts(vec![address.to_string()]),
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
            .await
            .unwrap();
    });
    (format!("http://{address}/mcp"), task)
}

/// Two HTTP upstreams declaring overlapping extensions, on the relay or the
/// pooled path. Both are connected before the fixture returns.
async fn fixture(pooled: bool) -> Fixture {
    let mut tasks = Vec::new();
    let mut upstreams = Vec::new();
    for name in [A, B] {
        let (url, task) = spawn_upstream(name).await;
        tasks.push(task);
        let mut env = serde_json::Map::new();
        if pooled {
            env.insert("MCP_UPSTREAM_RELAY_MODE".into(), json!("pooled"));
        }
        upstreams.push(
            serde_json::from_value::<crate::config::UpstreamConfig>(json!({
                "name": name, "url": url, "proxy_resources": true, "env": env,
            }))
            .unwrap(),
        );
    }
    let pool = Arc::new(UpstreamPool::new());
    pool.seed_lazy_upstreams(&upstreams).await;
    let runtime = crate::dispatch::gateway::manager::GatewayRuntimeHandle::default();
    runtime.swap(Some(pool)).await;
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            std::path::PathBuf::from("config.toml"),
            runtime,
        ),
    );
    let mut config = crate::config::LabConfig::default();
    config.gateway.mcp_list_warm_timeout_ms = Some(5000);
    config.upstream = upstreams;
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    let fixture = Fixture {
        manager,
        peers: Default::default(),
        _tasks: tasks,
    };
    let root = fixture.server(McpRouteScope::Root, 0);
    let (transport, _client) = tokio::io::duplex(1024 * 1024);
    let running =
        rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(root, transport, None);
    running
        .service()
        .list_resources_impl(
            None,
            RequestContext::new(NumberOrString::Number(1), running.peer().clone()),
        )
        .await
        .expect("listing connects both upstreams");
    fixture
}

impl Fixture {
    fn server(&self, route_scope: McpRouteScope, relay_session_id: u64) -> LabMcpServer {
        LabMcpServer {
            installation_id: None,
            registry: Arc::new(crate::registry::build_default_registry()),
            access_runtime: Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
            file_stash_runtime: Arc::new(crate::file_stash::FileStashRuntime::blocked()),
            gateway_manager: Some(Arc::clone(&self.manager)),
            peers: Arc::clone(&self.peers),
            code_mode_app_state: Default::default(),
            last_listed_tool_contract: Default::default(),
            route_runtime: Default::default(),
            client_registry: Default::default(),
            transport_label: "test",
            route_scope,
            relay_session_id,
            noted_caller: Default::default(),
            code_mode_widget_callbacks_enabled_for_test: false,
        }
    }
}

fn only(upstream: &str) -> McpRouteScope {
    McpRouteScope::protected_subset("team", [upstream], Vec::<String>::new(), false)
}

/// The capabilities a client declares in these tests.
fn client_capabilities() -> ClientCapabilities {
    let mut capabilities = ClientCapabilities::default();
    capabilities.extensions = Some(
        [
            (BAR.to_owned(), settings(json!({"client": "bar"}))),
            (FOO.to_owned(), settings(json!({"client": "foo"}))),
        ]
        .into_iter()
        .collect(),
    );
    capabilities.experimental = Some(
        [(EXPERIMENT.to_owned(), settings(json!({"opt": true})))]
            .into_iter()
            .collect(),
    );
    capabilities
}

/// Drive a server's `on_custom_request` directly, as a modern request would
/// arrive (capabilities in `_meta`).
async fn call(
    server: LabMcpServer,
    method: &str,
    params: Value,
    hint: Option<&str>,
) -> Result<Value, ErrorData> {
    call_as(server, method, params, hint, None).await
}

async fn call_as(
    server: LabMcpServer,
    method: &str,
    params: Value,
    hint: Option<&str>,
    scopes: Option<&[&str]>,
) -> Result<Value, ErrorData> {
    let (transport, _client) = tokio::io::duplex(1024 * 1024);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let mut context = RequestContext::new(NumberOrString::Number(7), running.peer().clone());
    if let Some(scopes) = scopes {
        let (mut parts, ()) = axum::http::Request::new(()).into_parts();
        parts
            .extensions
            .insert(labby_auth::auth_context::AuthContext {
                sub: "reader".to_owned(),
                actor_key: None,
                scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
                issuer: "local".to_owned(),
                via_session: false,
                csrf_token: None,
                email: None,
            });
        context.extensions.insert(parts);
    }
    context.meta = RequestMetaObject::new();
    context.meta.set_client_capabilities(client_capabilities());
    if let Some(hint) = hint {
        context
            .meta
            .0
            .insert(UPSTREAM_META_KEY.to_owned(), json!(hint));
    }
    running
        .service()
        .on_custom_request(CustomRequest::new(method, Some(params)), context)
        .await
        .map(|result| result.0)
}

async fn discovered(server: LabMcpServer) -> ServerCapabilities {
    let (transport, _client) = tokio::io::duplex(1024 * 1024);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let context = RequestContext::new(NumberOrString::Number(2), running.peer().clone());
    let result = running.service().discover(context).await.unwrap();
    assert_eq!(
        result.ttl_ms, 0,
        "route-specific capabilities are not cacheable"
    );
    result.capabilities
}

/// Labby advertises the union of the visible upstreams' extensions, keeps
/// only the settings every declarer agrees on, never replaces its own keys,
/// and shows a Team route only its own upstreams' keys.
#[tokio::test]
async fn advertisement_is_a_route_scoped_union() {
    let fixture = fixture(false).await;
    let own = discovered(fixture.server(McpRouteScope::Root, 1)).await;
    let extensions = own.extensions.clone().unwrap();
    assert_eq!(extensions[FOO], settings(json!({"shared": true})));
    assert_eq!(extensions[BAR], settings(json!({"mode": "push"})));
    assert_eq!(
        own.experimental.unwrap()[EXPERIMENT],
        settings(json!({"level": 3}))
    );
    assert!(
        extensions.contains_key(rmcp::model::TASKS_EXTENSION_ID),
        "Labby's own Tasks extension stays advertised"
    );

    let team = discovered(fixture.server(only(A), 1)).await;
    let extensions = team.extensions.unwrap();
    assert_eq!(
        extensions[FOO],
        settings(json!({"version": 1, "shared": true})),
        "a single declarer's settings pass unchanged"
    );
    assert!(!extensions.contains_key(BAR), "ext-b is not on this route");
    assert!(
        team.experimental
            .is_none_or(|map| !map.contains_key(EXPERIMENT))
    );
}

/// Labby advertises files `upload` only on a route that can see an upstream
/// advertising it, never with an inline limit or unknown settings, and treats
/// an unknown `revision` as no advertisement.
#[tokio::test]
async fn files_upload_is_advertised_only_where_an_upstream_offers_it() {
    let fixture = fixture(false).await;
    let upload_only = settings(json!({"upload": {}}));

    let root = discovered(fixture.server(McpRouteScope::Root, 1)).await;
    assert_eq!(root.extensions.unwrap().get(FILES), Some(&upload_only));

    let with_b = discovered(fixture.server(only(B), 1)).await;
    assert_eq!(with_b.extensions.unwrap().get(FILES), Some(&upload_only));

    let with_a = discovered(fixture.server(only(A), 1)).await;
    assert!(
        !with_a.extensions.unwrap().contains_key(FILES),
        "ext-a's unknown revision must not make Labby advertise files"
    );
}

/// A method in exactly one visible upstream's namespace reaches it, with the
/// client's extension and experimental capabilities, on both call paths.
#[tokio::test]
async fn extension_requests_reach_the_declaring_upstream_with_client_capabilities() {
    for pooled in [false, true] {
        let fixture = fixture(pooled).await;
        let echoed = call(
            fixture.server(McpRouteScope::Root, 3),
            "bar/echo",
            json!({"x": 1}),
            None,
        )
        .await
        .unwrap_or_else(|error| panic!("pooled={pooled}: {error:?}"));
        assert_eq!(echoed["upstream"], B, "pooled={pooled}");
        assert_eq!(echoed["params"], json!({"x": 1}));
        let seen = &echoed["clientCapabilities"];
        assert_eq!(
            seen["extensions"][BAR],
            json!({"client": "bar"}),
            "pooled={pooled}: {seen}"
        );
        assert_eq!(seen["experimental"][EXPERIMENT], json!({"opt": true}));
    }
}

/// A failed restart leaves no connection, whose handshake would say which
/// upstream owns the method. The next request still finds it and reconnects,
/// for the same callers as before.
#[tokio::test]
async fn an_extension_request_after_a_failed_restart_reconnects() {
    for pooled in [false, true] {
        let fixture = fixture(pooled).await;
        let mut unreachable = fixture.manager.upstream_config(B).await.unwrap();
        unreachable.url = Some("http://127.0.0.1:1/mcp".into());
        fixture
            .manager
            .current_pool()
            .await
            .unwrap()
            .restart_upstream(&unreachable, None, None, || async {})
            .await
            .expect("runs")
            .reconnect
            .expect_err("the replacement cannot connect");

        let outside = call(fixture.server(only(A), 3), "bar/echo", json!({}), None).await;
        assert_eq!(outside.unwrap_err().code, ErrorCode::METHOD_NOT_FOUND);
        let root = || fixture.server(McpRouteScope::Root, 3);
        let reader = call_as(root(), "bar/echo", json!({}), None, Some(&["lab:read"])).await;
        assert_eq!(reader.unwrap_err().code, ErrorCode::INVALID_REQUEST);
        let echoed = call(root(), "bar/echo", json!({}), None)
            .await
            .unwrap_or_else(|error| panic!("pooled={pooled}: {error:?}"));
        assert_eq!(echoed["upstream"], B, "pooled={pooled}");
    }
}

/// A read-only caller cannot reach an upstream extension method: Labby has
/// no trustworthy read-only declaration for one, so it needs execute scope.
#[tokio::test]
async fn extension_requests_need_an_execute_scope() {
    for pooled in [false, true] {
        let fixture = fixture(pooled).await;
        let error = call_as(
            fixture.server(McpRouteScope::Root, 3),
            "bar/echo",
            json!({"x": 1}),
            None,
            Some(&["lab:read"]),
        )
        .await
        .expect_err("read-only caller is refused");
        assert_eq!(
            error.data.as_ref().unwrap()["kind"],
            "forbidden",
            "pooled={pooled}"
        );
        let echoed = call_as(
            fixture.server(McpRouteScope::Root, 3),
            "bar/echo",
            json!({"x": 1}),
            None,
            Some(&["lab"]),
        )
        .await
        .unwrap_or_else(|error| panic!("pooled={pooled}: {error:?}"));
        assert_eq!(echoed["upstream"], B, "pooled={pooled}");
    }
}

/// An extension method is a direct upstream operation, so a loadout with
/// Tools turned off, or a Team route whose credential binding for the
/// upstream is not current, neither advertises nor routes it.
#[tokio::test]
async fn extension_requests_follow_route_capabilities_and_team_credentials() {
    let mut tools_off = only(B);
    if let McpRouteScope::ProtectedSubset { expose_tools, .. } = &mut tools_off {
        *expose_tools = false;
    }
    let mut team_unbound = only(B);
    if let McpRouteScope::ProtectedSubset { team_id, .. } = &mut team_unbound {
        *team_id = Some("team-1".to_owned());
    }
    for pooled in [false, true] {
        let fixture = fixture(pooled).await;
        let echoed = call(fixture.server(only(B), 6), "bar/echo", json!({}), None)
            .await
            .unwrap_or_else(|error| panic!("pooled={pooled}: {error:?}"));
        assert_eq!(echoed["upstream"], B, "pooled={pooled}");
        for scope in [&tools_off, &team_unbound] {
            let error = call(
                fixture.server(scope.clone(), 6),
                "bar/echo",
                json!({}),
                None,
            )
            .await
            .expect_err("the route policy hides ext-b's extension methods");
            assert_eq!(error.code, ErrorCode::METHOD_NOT_FOUND, "pooled={pooled}");

            let (transport, _client) = tokio::io::duplex(1024 * 1024);
            let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
                fixture.server(scope.clone(), 6),
                transport,
                None,
            );
            let context = RequestContext::new(NumberOrString::Number(2), running.peer().clone());
            let capabilities = running
                .service()
                .discover(context)
                .await
                .unwrap()
                .capabilities;
            let extensions = capabilities.extensions.unwrap_or_default();
            assert!(
                !extensions.contains_key(BAR) && !extensions.contains_key(FILES),
                "pooled={pooled}: nothing of ext-b is advertised"
            );
            assert!(
                capabilities
                    .experimental
                    .is_none_or(|experimental| !experimental.contains_key(EXPERIMENT)),
                "pooled={pooled}"
            );
        }
    }
}

/// Several declarers need a hint; a hint picks one (and is not forwarded),
/// a `lab://upstream/` URI picks one and is rewritten to the native URI, and
/// a hint for an upstream that does not serve the method is refused.
#[tokio::test]
async fn ambiguous_extension_methods_need_a_routing_hint() {
    let fixture = fixture(false).await;
    let error = call(
        fixture.server(McpRouteScope::Root, 4),
        "foo/echo",
        json!({}),
        None,
    )
    .await
    .expect_err("two upstreams declare foo");
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(error.data.unwrap()["candidates"], json!([A, B]));

    let echoed = call(
        fixture.server(McpRouteScope::Root, 4),
        "foo/echo",
        json!({}),
        Some(A),
    )
    .await
    .unwrap();
    assert_eq!(echoed["upstream"], A);
    assert_eq!(echoed["hintSeen"], false, "the routing hint is Labby's own");

    let echoed = call(
        fixture.server(McpRouteScope::Root, 4),
        "foo/echo",
        json!({"uri": format!("lab://upstream/{B}/vendor://thing")}),
        None,
    )
    .await
    .unwrap();
    assert_eq!(echoed["upstream"], B);
    assert_eq!(echoed["params"]["uri"], "vendor://thing");

    let error = call(
        fixture.server(McpRouteScope::Root, 4),
        "bar/echo",
        json!({}),
        Some(A),
    )
    .await
    .expect_err("ext-a does not serve bar");
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(error.data.unwrap()["candidates"], json!([B]));

    // On a route that sees only ext-a, foo is not ambiguous and bar is unknown.
    let echoed = call(fixture.server(only(A), 4), "foo/echo", json!({}), None)
        .await
        .unwrap();
    assert_eq!(echoed["upstream"], A);
    let error = call(fixture.server(only(A), 4), "bar/echo", json!({}), None)
        .await
        .expect_err("ext-b is hidden on this route");
    assert_eq!(error.code, ErrorCode::METHOD_NOT_FOUND);
}

/// Methods no visible upstream declared, and core MCP namespaces, stay
/// `-32601`; an upstream's own JSON-RPC error comes back unchanged.
#[tokio::test]
async fn unknown_methods_stay_method_not_found_and_upstream_errors_pass_through() {
    let fixture = fixture(false).await;
    for method in ["nobody/echo", "tools/foo", "notifications/bar/ping"] {
        let error = call(
            fixture.server(McpRouteScope::Root, 5),
            method,
            json!({}),
            None,
        )
        .await
        .expect_err(method);
        assert_eq!(error.code, ErrorCode::METHOD_NOT_FOUND, "{method}");
    }
    let error = call(
        fixture.server(McpRouteScope::Root, 5),
        "bar/fail",
        json!({}),
        None,
    )
    .await
    .expect_err("upstream failure");
    assert_eq!(error.code, ErrorCode(-32_099));
    assert_eq!(error.message, "vendor failure");
    assert_eq!(error.data, Some(json!({"vendor": true})));
}

/// Client recording the extension notifications it receives.
#[derive(Clone)]
struct RecordingClient {
    capabilities: ClientCapabilities,
    seen: tokio::sync::mpsc::UnboundedSender<CustomNotification>,
}

impl ClientHandler for RecordingClient {
    async fn on_custom_notification(
        &self,
        mut notification: CustomNotification,
        context: NotificationContext<RoleClient>,
    ) {
        crate::dispatch::upstream::pool::extensions::restore_notification_meta(
            &mut notification,
            context.meta,
            &context.extensions,
        );
        drop(self.seen.send(notification));
    }

    fn get_info(&self) -> ClientConfig {
        let mut info = ClientConfig::default();
        info.client_info = Implementation::new("extension-client", "1.0.0");
        info.capabilities = self.capabilities.clone();
        info
    }
}

type Seen = tokio::sync::mpsc::UnboundedReceiver<CustomNotification>;

async fn legacy_client(
    server: LabMcpServer,
    capabilities: ClientCapabilities,
) -> (RunningService<RoleClient, RecordingClient>, Seen) {
    let (server_transport, client_transport) = tokio::io::duplex(1024 * 1024);
    tokio::spawn(async move {
        if let Ok(running) = server.serve(server_transport).await {
            running.waiting().await.ok();
        }
    });
    let (seen, received) = tokio::sync::mpsc::unbounded_channel();
    let client = RecordingClient { capabilities, seen }
        .serve_with_lifecycle(client_transport, ClientLifecycleMode::Initialize)
        .await
        .expect("legacy client connects");
    (client, received)
}

fn upstream_of(notification: &CustomNotification) -> Option<Value> {
    let value = serde_json::to_value(notification).ok()?;
    value
        .get("params")?
        .get("_meta")?
        .get(UPSTREAM_META_KEY)
        .cloned()
}

async fn expect_none(seen: &mut Seen) {
    assert!(
        tokio::time::timeout(Duration::from_millis(300), seen.recv())
            .await
            .is_err(),
        "no extension notification expected"
    );
}

async fn send_custom(peer: &Peer<RoleClient>, method: &str) -> Result<ServerResult, ServiceError> {
    peer.send_request(ClientRequest::CustomRequest(CustomRequest::new(
        method,
        Some(json!({})),
    )))
    .await
}

/// Over the relay, a notification the upstream sends while serving a request
/// reaches the client tagged with the upstream's name, and only when the
/// client declared the extension.
#[tokio::test]
async fn relayed_extension_notifications_are_attributed_and_filtered_by_client_capability() {
    let fixture = fixture(false).await;
    let (client, mut seen) = legacy_client(
        fixture.server(McpRouteScope::Root, 11),
        client_capabilities(),
    )
    .await;
    let result = send_custom(client.peer(), "bar/echo").await.unwrap();
    assert!(
        matches!(result, ServerResult::CustomResult(_)),
        "{result:?}"
    );
    let notification = tokio::time::timeout(Duration::from_secs(5), seen.recv())
        .await
        .expect("notification arrives")
        .unwrap();
    assert_eq!(notification.method, "notifications/bar/ping");
    assert_eq!(upstream_of(&notification), Some(json!(B)));

    let (client, mut seen) = legacy_client(
        fixture.server(McpRouteScope::Root, 12),
        ClientCapabilities::default(),
    )
    .await;
    send_custom(client.peer(), "bar/echo").await.unwrap();
    expect_none(&mut seen).await;
}

/// Shared-connection extension notifications fan out to legacy sessions only
/// when their route exposes the upstream and their client declared it.
#[tokio::test]
async fn pooled_extension_notifications_follow_route_and_client_capability() {
    let fixture = fixture(true).await;
    let (_root, mut root_seen) = legacy_client(
        fixture.server(McpRouteScope::Root, 21),
        client_capabilities(),
    )
    .await;
    let (_team, mut team_seen) =
        legacy_client(fixture.server(only(A), 22), client_capabilities()).await;
    let (_bare, mut bare_seen) = legacy_client(
        fixture.server(McpRouteScope::Root, 23),
        ClientCapabilities::default(),
    )
    .await;
    // Registration happens on `notifications/initialized`.
    tokio::time::timeout(Duration::from_secs(5), async {
        while fixture.peers.read().await.len() < 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("three legacy sessions register");

    let mut ping = CustomNotification::new("notifications/bar/ping", Some(json!({"n": 2})));
    crate::dispatch::upstream::pool::extensions::attribute_notification(&mut ping, B);
    crate::mcp::extension_proxy::notify_extension_peers(&fixture.peers, B, false, ping).await;

    let received = tokio::time::timeout(Duration::from_secs(5), root_seen.recv())
        .await
        .expect("root session hears ext-b")
        .unwrap();
    assert_eq!(upstream_of(&received), Some(json!(B)));
    // An ext-a notification the team session may see follows ext-b's, so it
    // is the first thing that session hears only if ext-b's was filtered.
    let mut foo = CustomNotification::new("notifications/foo/ping", Some(json!({"n": 3})));
    crate::dispatch::upstream::pool::extensions::attribute_notification(&mut foo, A);
    crate::mcp::extension_proxy::notify_extension_peers(&fixture.peers, A, false, foo).await;
    let first = tokio::time::timeout(Duration::from_secs(5), team_seen.recv())
        .await
        .expect("team session hears ext-a")
        .unwrap();
    assert_eq!(first.method, "notifications/foo/ping");
    assert_eq!(upstream_of(&first), Some(json!(A)));
    // The bare session declared no extension, so nothing can mark the end
    // of its delivery; wait instead.
    expect_none(&mut bare_seen).await;
}

/// The stdio bridge reaches the same upstream with the same result, and
/// relays the upstream's notification to its own client, as a direct
/// connection does.
#[tokio::test]
async fn bridge_matches_direct_extension_routing() {
    use crate::mcp::bridge::{BridgeClientHandler, BridgeServerHandler};

    let fixture = fixture(false).await;
    let daemon = fixture.server(McpRouteScope::Root, 31);
    let (daemon_transport, bridge_transport) = tokio::io::duplex(1024 * 1024);
    tokio::spawn(async move {
        if let Ok(running) = daemon.serve(daemon_transport).await {
            running.waiting().await.ok();
        }
    });
    let bridge_client = BridgeClientHandler::new()
        .serve_with_lifecycle(
            bridge_transport,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("bridge connects to the daemon");
    let bridge = BridgeServerHandler::new(bridge_client);
    let (bridge_server_transport, client_transport) = tokio::io::duplex(1024 * 1024);
    tokio::spawn(async move {
        if let Ok(running) = bridge.serve(bridge_server_transport).await {
            running.waiting().await.ok();
        }
    });
    let (seen_tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let client = RecordingClient {
        capabilities: client_capabilities(),
        seen: seen_tx,
    }
    .serve_with_lifecycle(client_transport, ClientLifecycleMode::Initialize)
    .await
    .expect("client connects to the bridge");

    let (direct, _direct_seen) = legacy_client(
        fixture.server(McpRouteScope::Root, 32),
        client_capabilities(),
    )
    .await;

    let bridged = send_custom(client.peer(), "bar/echo").await.unwrap();
    let direct_result = send_custom(direct.peer(), "bar/echo").await.unwrap();
    let (ServerResult::CustomResult(bridged), ServerResult::CustomResult(direct_result)) =
        (bridged, direct_result)
    else {
        panic!("custom results expected");
    };
    assert_eq!(bridged.0["upstream"], B);
    assert_eq!(bridged.0["upstream"], direct_result.0["upstream"]);
    assert_eq!(
        direct_result.0["clientCapabilities"]["extensions"][BAR],
        json!({"client": "bar"}),
        "a legacy client's declared extensions reach the upstream"
    );
    assert_eq!(
        bridged.0["clientCapabilities"]["extensions"][BAR],
        direct_result.0["clientCapabilities"]["extensions"][BAR]
    );

    let notification = tokio::time::timeout(Duration::from_secs(5), seen.recv())
        .await
        .expect("bridge relays the notification")
        .unwrap();
    assert_eq!(notification.method, "notifications/bar/ping");
    assert_eq!(upstream_of(&notification), Some(json!(B)));

    for (peer, label) in [(client.peer(), "bridge"), (direct.peer(), "direct")] {
        let Err(ServiceError::McpError(error)) = send_custom(peer, "nobody/echo").await else {
            panic!("{label}: unknown method must fail");
        };
        assert_eq!(error.code, ErrorCode::METHOD_NOT_FOUND, "{label}");
    }
}

#[test]
fn a_held_extension_request_reports_rate_limited_with_the_wait() {
    let error = super::extension_call_error(
        A,
        "foo/echo",
        &crate::dispatch::upstream::pool::CapabilityCallError::RateLimited {
            message:
                "ext-a is rate limiting this gateway (HTTP 429 Too Many Requests); retry after 40 s"
                    .to_owned(),
        },
    );
    assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
    assert_eq!(
        error.data,
        Some(json!({"upstream": A, "method": "foo/echo", "kind": "rate_limited"}))
    );
    assert!(error.message.contains("retry after 40 s"), "{error:?}");
}

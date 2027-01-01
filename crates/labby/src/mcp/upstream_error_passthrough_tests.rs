//! Upstream JSON-RPC errors on proxied `resources/read`, `prompts/get` and
//! `completion/complete` reach the client unchanged, and resource not-found
//! gets the code the client's own protocol version expects (audit gap 4).

use std::sync::Arc;

use rmcp::model::{
    ArgumentInfo, ClientConfig, CompleteRequestParams, CompleteResult, ErrorCode,
    GetPromptRequestParams, GetPromptResponse, ListPromptsResult, ListResourcesResult,
    NumberOrString, PaginatedRequestParams, Prompt, PromptArgument, ProtocolVersion,
    ReadResourceRequestParams, ReadResourceResponse, Reference, Resource, ServerCapabilities,
    ServerConfig,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RequestContext, ServiceError};
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::json;

use crate::dispatch::upstream::pool::UpstreamPool;
use crate::mcp::route_scope::McpRouteScope;
use crate::mcp::server::LabMcpServer;

const UPSTREAM: &str = "err-fixture";
const LEGACY_MISSING: &str = "fixture://legacy-missing";
const MODERN_MISSING: &str = "fixture://modern-missing";
const CONSENT: &str = "fixture://needs-consent";

fn consent_error() -> ErrorData {
    ErrorData::new(
        ErrorCode(-32_042),
        "This request requires more information.",
        Some(json!({
            "elicitations": [{
                "mode": "url",
                "elicitationId": "e-7",
                "url": "https://idp.example.com/consent?state=xyz&token=sk-live-abc",
                "message": "Authorize access"
            }]
        })),
    )
}

fn prompt_error() -> ErrorData {
    ErrorData::invalid_params(
        "missing required argument `name`",
        Some(json!({"argument": "name", "vendor": {"trace": "p-1"}})),
    )
}

fn completion_error() -> ErrorData {
    ErrorData::new(
        ErrorCode(-32_021),
        "Missing required client capability",
        Some(json!({"requiredCapabilities": {"sampling": {}}})),
    )
}

/// Upstream whose reads, prompt fetches and completions fail with fixed
/// JSON-RPC errors over a healthy connection.
#[derive(Clone)]
struct FailingUpstream;

impl ServerHandler for FailingUpstream {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_prompts()
                .enable_resources()
                .enable_completions()
                .build(),
        )
    }

    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(vec![
            Resource::new(LEGACY_MISSING, "legacy"),
            Resource::new(MODERN_MISSING, "modern"),
            Resource::new(CONSENT, "consent"),
        ]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        Err(match request.uri.as_str() {
            LEGACY_MISSING => ErrorData::resource_not_found(
                "Resource not found",
                Some(json!({"uri": request.uri})),
            ),
            MODERN_MISSING => {
                ErrorData::invalid_params("Resource not found", Some(json!({"uri": request.uri})))
            }
            _ => consent_error(),
        })
    }

    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        Ok(ListPromptsResult::with_all_items(vec![Prompt::new(
            "greet",
            None::<String>,
            Some(vec![PromptArgument::new("name")]),
        )]))
    }

    async fn get_prompt(
        &self,
        _: GetPromptRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        Err(prompt_error())
    }

    async fn complete(
        &self,
        _: CompleteRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CompleteResult, ErrorData> {
        Err(completion_error())
    }
}

/// A root-scoped Labby whose gateway holds one lazily seeded HTTP upstream,
/// on the default (relay) or the pooled call path.
async fn passthrough_fixture(pooled: bool) -> (LabMcpServer, tokio::task::JoinHandle<()>) {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = StreamableHttpService::new(
        || Ok(FailingUpstream),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_allowed_hosts(vec![address.to_string()])
            .with_json_response(true),
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
            .await
            .unwrap();
    });
    let mut env = serde_json::Map::new();
    if pooled {
        env.insert("MCP_UPSTREAM_RELAY_MODE".into(), json!("pooled"));
    }
    let upstream = serde_json::from_value::<crate::config::UpstreamConfig>(json!({
        "name": UPSTREAM, "url": format!("http://{address}/mcp"),
        "proxy_prompts": true, "proxy_resources": true, "env": env,
    }))
    .unwrap();
    let pool = Arc::new(UpstreamPool::new());
    pool.seed_lazy_upstreams(std::slice::from_ref(&upstream))
        .await;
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
    config.upstream = vec![upstream];
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    let server = LabMcpServer {
        installation_id: None,
        registry: Arc::new(crate::registry::build_default_registry()),
        access_runtime: Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
        file_stash_runtime: Arc::new(crate::file_stash::FileStashRuntime::blocked()),
        gateway_manager: Some(manager),
        peers: Default::default(),
        code_mode_app_state: Default::default(),
        last_listed_tool_contract: Default::default(),
        route_runtime: Default::default(),
        client_registry: Default::default(),
        transport_label: "test",
        route_scope: McpRouteScope::Root,
        relay_session_id: 0,
        noted_caller: Default::default(),
        code_mode_widget_callbacks_enabled_for_test: false,
    };
    (server, task)
}

fn request_context(peer: rmcp::service::Peer<RoleServer>) -> RequestContext<RoleServer> {
    RequestContext::new(NumberOrString::Number(1), peer)
}

fn upstream_uri(native: &str) -> String {
    format!("lab://upstream/{UPSTREAM}/{native}")
}

/// (c, e) On both call paths, an upstream not-found (legacy `-32002` or the
/// 2026-07-28 `-32602` shape) comes back as not-found with the upstream's
/// message and data, and any other upstream error keeps code, message and
/// data exactly.
#[tokio::test]
async fn proxied_resource_read_errors_pass_through() {
    for pooled in [false, true] {
        let (server, task) = passthrough_fixture(pooled).await;
        let (transport, _client) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let service = running.service();
        service
            .list_resources_impl(None, request_context(running.peer().clone()))
            .await
            .expect("resource listing connects the upstream");

        for native in [LEGACY_MISSING, MODERN_MISSING] {
            let error = service
                .read_resource_impl(
                    ReadResourceRequestParams::new(upstream_uri(native)),
                    request_context(running.peer().clone()),
                )
                .await
                .expect_err("missing upstream resource fails");
            assert_eq!(
                error.code,
                ErrorCode::RESOURCE_NOT_FOUND,
                "{native} pooled={pooled}: {error:?}"
            );
            assert_eq!(error.message, "Resource not found");
            let data = error.data.expect("upstream data kept");
            assert_eq!(data["uri"], native);
            assert_eq!(
                data[crate::mcp::resource_errors::RESOURCE_NOT_FOUND_DATA_KEY],
                true
            );
            assert_eq!(data.as_object().unwrap().len(), 2, "{data}");
        }

        let error = service
            .read_resource_impl(
                ReadResourceRequestParams::new(upstream_uri(CONSENT)),
                request_context(running.peer().clone()),
            )
            .await
            .expect_err("consent-gated read fails");
        assert_eq!(error, consent_error(), "pooled={pooled}");
        task.abort();
    }
}

/// (d, e) `prompts/get` and `completion/complete` return the upstream's own
/// JSON-RPC error unchanged.
#[tokio::test]
async fn proxied_prompt_and_completion_errors_pass_through() {
    for pooled in [false, true] {
        let (server, task) = passthrough_fixture(pooled).await;
        let (transport, _client) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let service = running.service();
        let error = service
            .get_prompt_impl(
                GetPromptRequestParams::new(format!("{UPSTREAM}/greet")),
                request_context(running.peer().clone()),
            )
            .await
            .expect_err("upstream prompt error surfaces");
        assert_eq!(error, prompt_error(), "pooled={pooled}");

        let error = service
            .complete_impl(
                CompleteRequestParams::new(
                    Reference::for_prompt(format!("{UPSTREAM}/greet")),
                    ArgumentInfo::new("name", "A"),
                ),
                request_context(running.peer().clone()),
            )
            .await
            .expect_err("upstream completion error surfaces");
        assert_eq!(error, completion_error(), "pooled={pooled}");
        task.abort();
    }
}

/// Restart UPSTREAM so that its replacement cannot connect, which leaves its
/// catalog and no connection.
async fn fail_restart(server: &LabMcpServer) {
    let manager = server.gateway_manager.as_ref().unwrap();
    let mut unreachable = manager.upstream_config(UPSTREAM).await.unwrap();
    unreachable.url = Some("http://127.0.0.1:1/mcp".into());
    manager
        .current_pool()
        .await
        .unwrap()
        .restart_upstream(&unreachable, None, None, || async {})
        .await
        .expect("runs")
        .reconnect
        .expect_err("the replacement cannot connect");
}

/// Every kind of request reaches the upstream again after a failed restart,
/// without a tool call or listing first. One that is still down is an error
/// that says so, also for a completion, which used to come back empty.
#[tokio::test]
async fn requests_after_a_failed_restart_reconnect() {
    for pooled in [false, true] {
        let (server, task) = passthrough_fixture(pooled).await;
        let (transport, _client) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let service = running.service();
        let context = || request_context(running.peer().clone());
        let read = || {
            service.read_resource_impl(
                ReadResourceRequestParams::new(upstream_uri(CONSENT)),
                context(),
            )
        };
        let prompt = || {
            service.get_prompt_impl(
                GetPromptRequestParams::new(format!("{UPSTREAM}/greet")),
                context(),
            )
        };
        let complete = || {
            service.complete_impl(
                CompleteRequestParams::new(
                    Reference::for_prompt(format!("{UPSTREAM}/greet")),
                    ArgumentInfo::new("name", "A"),
                ),
                context(),
            )
        };
        service.list_resources_impl(None, context()).await.unwrap();
        service.list_prompts_impl(None, context()).await.unwrap();

        fail_restart(service).await;
        assert_eq!(read().await.unwrap_err(), consent_error(), "{pooled}");
        fail_restart(service).await;
        assert_eq!(prompt().await.unwrap_err(), prompt_error(), "{pooled}");
        fail_restart(service).await;
        assert_eq!(
            complete().await.unwrap_err(),
            completion_error(),
            "{pooled}"
        );

        fail_restart(service).await;
        task.abort();
        drop(task.await);
        let down = complete().await.unwrap_err();
        assert!(down.message.contains(UPSTREAM), "{down:?}");
        assert!(!down.message.contains("127.0.0.1"), "{down:?}");
        let down = read().await.unwrap_err();
        assert_ne!(down.code, ErrorCode::RESOURCE_NOT_FOUND, "{down:?}");
    }
}

/// (c) Over the wire, the same upstream not-found reads as `-32002` for a
/// legacy session and `-32602` for a 2026-07-28 session, with the upstream
/// message and URI either way.
#[tokio::test]
async fn resource_not_found_code_follows_the_client_protocol_version() {
    for (lifecycle, expected) in [
        (
            ClientLifecycleMode::Initialize,
            ErrorCode::RESOURCE_NOT_FOUND,
        ),
        (
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
            ErrorCode::INVALID_PARAMS,
        ),
    ] {
        let (server, task) = passthrough_fixture(false).await;
        let (server_transport, client_transport) = tokio::io::duplex(1024 * 1024);
        let serving = tokio::spawn(async move {
            if let Ok(running) = server.serve(server_transport).await {
                running.waiting().await.ok();
            }
        });
        let client = ClientConfig::default()
            .serve_with_lifecycle(client_transport, lifecycle)
            .await
            .expect("client connects to Labby");
        client
            .peer()
            .list_resources(None)
            .await
            .expect("listing connects the upstream");
        let error = client
            .peer()
            .read_resource(ReadResourceRequestParams::new(upstream_uri(LEGACY_MISSING)))
            .await
            .expect_err("missing resource fails");
        let ServiceError::McpError(error) = error else {
            panic!("expected a JSON-RPC error, got {error:?}");
        };
        assert_eq!(error.code, expected);
        assert_eq!(error.message, "Resource not found");
        assert_eq!(error.data.as_ref().unwrap()["uri"], LEGACY_MISSING);
        client.cancel().await.ok();
        serving.abort();
        task.abort();
    }
}

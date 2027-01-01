//! A client can open every resource link Labby passes on from an upstream's
//! tool result or prompt, on the relay and the pooled call path.

#![allow(clippy::panic)]

use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ClientConfig, ContentBlock,
    GetPromptRequestParams, GetPromptResponse, GetPromptResult, ListPromptsResult, ListToolsResult,
    PaginatedRequestParams, Prompt, PromptMessage, ProtocolVersion, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, Role, ServerCapabilities,
    ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RequestContext};
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::json;

use crate::dispatch::upstream::pool::UpstreamPool;
use crate::mcp::route_scope::McpRouteScope;
use crate::mcp::server::LabMcpServer;

const UPSTREAM: &str = "link-fixture";
const NATIVE: &str = "demo://item/1";

#[derive(Clone)]
struct LinkingUpstream;

fn link() -> ContentBlock {
    ContentBlock::ResourceLink(Resource::new(NATIVE, "item"))
}

/// The upstream knows its item only by its own URI.
fn check_uri_argument(
    arguments: Option<serde_json::Map<String, serde_json::Value>>,
) -> Result<(), ErrorData> {
    match arguments
        .as_ref()
        .and_then(|arguments| arguments.get("uri"))
    {
        Some(uri) if uri != NATIVE => Err(ErrorData::invalid_params(
            format!("unknown item {uri}"),
            None,
        )),
        _ => Ok(()),
    }
}

impl ServerHandler for LinkingUpstream {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .enable_resources()
                .build(),
        )
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        #[allow(clippy::disallowed_methods)] // an upstream's tool, not Labby's
        let tool = Tool::new("look", "Find an item", serde_json::Map::new())
            .with_annotations(ToolAnnotations::new().read_only(true));
        Ok(ListToolsResult::with_all_items(vec![tool]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        check_uri_argument(request.arguments)?;
        Ok(CallToolResult::success(vec![link()]).into())
    }

    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        Ok(ListPromptsResult::with_all_items(vec![Prompt::new(
            "greet",
            None::<String>,
            None,
        )]))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        check_uri_argument(request.arguments)?;
        Ok(GetPromptResult::new(vec![PromptMessage::new(Role::User, link())]).into())
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        if request.uri != NATIVE {
            return Err(ErrorData::invalid_params("unknown resource", None));
        }
        Ok(ReadResourceResult::new(vec![ResourceContents::text("found", request.uri)]).into())
    }
}

/// A root-scoped Labby with the linking server as its one HTTP upstream.
async fn labby(pooled: bool) -> (LabMcpServer, tokio::task::JoinHandle<()>) {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = StreamableHttpService::new(
        || Ok(LinkingUpstream),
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
    let env = if pooled {
        json!({"MCP_UPSTREAM_RELAY_MODE": "pooled"})
    } else {
        json!({})
    };
    let upstream = serde_json::from_value::<crate::config::UpstreamConfig>(json!({
        "name": UPSTREAM, "url": format!("http://{address}/mcp"),
        "proxy_prompts": true, "proxy_resources": true, "env": env,
    }))
    .unwrap();
    let pool = Arc::new(UpstreamPool::new());
    pool.seed_lazy_upstreams(std::slice::from_ref(&upstream))
        .await;
    pool.ensure_tools_for_upstream(&upstream, None, None)
        .await
        .expect("the upstream connects");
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
    // With Code Mode on, clients do not see upstream tools.
    config.code_mode.enabled = false;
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

fn linked_uri(block: &ContentBlock) -> String {
    let ContentBlock::ResourceLink(link) = block else {
        panic!("expected a resource link, got {block:?}");
    };
    link.uri.clone()
}

#[tokio::test]
async fn a_client_can_open_the_links_it_receives() {
    for pooled in [false, true] {
        let (server, upstream) = labby(pooled).await;
        let (server_transport, client_transport) = tokio::io::duplex(1024 * 1024);
        let serving = tokio::spawn(async move {
            if let Ok(running) = server.serve(server_transport).await {
                running.waiting().await.ok();
            }
        });
        let client = ClientConfig::default()
            .serve_with_lifecycle(
                client_transport,
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            )
            .await
            .expect("client connects to Labby");
        let peer = client.peer();
        let tools = peer.list_tools(None).await.expect("tools list").tools;
        let look = tools
            .iter()
            .find(|tool| tool.name.contains("look"))
            .expect("the upstream's tool is listed");

        let called = peer
            .call_tool(CallToolRequestParams::new(look.name.clone()))
            .await
            .expect("the tool answers");
        let prompt = peer
            .get_prompt(GetPromptRequestParams::new(format!("{UPSTREAM}/greet")))
            .await
            .expect("the prompt answers");
        for uri in [
            linked_uri(&called.content[0]),
            linked_uri(&prompt.messages[0].content),
        ] {
            let read = peer
                .read_resource(ReadResourceRequestParams::new(uri.clone()))
                .await
                .unwrap_or_else(|error| panic!("{uri} opens, pooled={pooled}: {error:?}"));
            let ResourceContents::TextResourceContents {
                uri: named, text, ..
            } = &read.contents[0]
            else {
                panic!("expected text");
            };
            assert_eq!((named, text.as_str()), (&uri, "found"));

            // The same link is input for the upstream's own tools and prompts.
            let arguments = serde_json::Map::from_iter([("uri".to_owned(), json!(uri))]);
            peer.call_tool(
                CallToolRequestParams::new(look.name.clone()).with_arguments(arguments.clone()),
            )
            .await
            .unwrap_or_else(|error| panic!("tool takes {uri}, pooled={pooled}: {error:?}"));
            peer.get_prompt(
                GetPromptRequestParams::new(format!("{UPSTREAM}/greet")).with_arguments(arguments),
            )
            .await
            .unwrap_or_else(|error| panic!("prompt takes {uri}, pooled={pooled}: {error:?}"));
        }
        client.cancel().await.ok();
        serving.abort();
        upstream.abort();
    }
}

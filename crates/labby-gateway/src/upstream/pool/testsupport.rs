#![allow(clippy::disallowed_methods)] // test fixtures construct upstream Tool values directly
//! Shared `#[cfg(test)]` fixtures and mock servers for the upstream-pool tests.
//!
//! These helpers are consumed by the co-located test modules across `pool/`
//! (discovery, tools, resources, prompts, health, …) and by the pool.rs test
//! module. They are `pub(super)` so every descendant test module can pull them
//! in with `use super::super::testsupport::*;` (or `use super::testsupport::*;`
//! from the pool.rs test module).

#![cfg(any(test, feature = "testkit"))]

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, CustomRequest,
    CustomResult, ErrorCode, ErrorData, GetPromptRequestParams, GetPromptResponse, GetPromptResult,
    ListPromptsResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams, Prompt,
    PromptMessage, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    Role, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{RoleClient, RoleServer, ServerHandler, ServiceExt};

use labby_runtime::gateway_config::UpstreamConfig;

use super::super::types::{UpstreamRuntimeMetadata, UpstreamTool};
use super::entries::healthy_in_process_entry;
use super::helpers::IN_PROCESS_PEER_BUFFER_BYTES;
use super::{UpstreamConnection, UpstreamPool};

pub(in crate::upstream) fn test_upstream_config() -> UpstreamConfig {
    UpstreamConfig {
        secret_env: Default::default(),
        display_name: None,
        lifecycle: None,
        enabled: true,
        name: "test".into(),
        url: None,
        transport: None,
        socket_path: None,
        headers: Default::default(),
        headers_env: Default::default(),
        agent_host_url: None,
        bearer_token_env: None,
        command: None,
        args: vec![],
        env: std::collections::BTreeMap::new(),
        proxy_resources: false,
        proxy_prompts: false,
        expose_tools: None,
        expose_resources: None,
        expose_prompts: None,
        proxy_skills: false,
        proxy_apps: false,
        share_with_members: false,
        expose_skills: None,
        code_mode_hint: None,
        oauth: None,
        imported_from: None,
        priority: 1.0,
    }
}

/// [`test_upstream_config`] with `proxy_resources` on, for tests that read
/// `lab://upstream/` resources, which are refused for an upstream that opted
/// out.
pub(super) fn resource_proxying_test_upstream_config() -> UpstreamConfig {
    UpstreamConfig {
        proxy_resources: true,
        ..test_upstream_config()
    }
}

pub(crate) fn named_test_upstream_config(name: &str) -> UpstreamConfig {
    UpstreamConfig {
        display_name: None,
        lifecycle: None,
        name: name.to_string(),
        command: Some("true".to_string()),
        ..test_upstream_config()
    }
}

pub(super) fn named_disabled_test_upstream_config(name: &str) -> UpstreamConfig {
    UpstreamConfig {
        display_name: None,
        lifecycle: None,
        enabled: false,
        ..named_test_upstream_config(name)
    }
}

pub(crate) fn test_tool(name: &str) -> rmcp::model::Tool {
    rmcp::model::Tool::new(name.to_string(), "", Arc::new(serde_json::Map::new()))
}

pub(super) fn test_upstream_tool(upstream_name: &Arc<str>, name: &str) -> UpstreamTool {
    let schema = Arc::new(serde_json::Map::new());
    let tool = rmcp::model::Tool::new(name.to_string(), format!("{name} description"), schema);
    UpstreamTool {
        tool,
        input_schema: None,
        output_schema: None,
        upstream_name: Arc::clone(upstream_name),
        destructive: false,
    }
}

pub(super) fn test_upstream_tools(
    upstream_name: &Arc<str>,
    names: &[&str],
) -> HashMap<String, UpstreamTool> {
    names
        .iter()
        .map(|name| (name.to_string(), test_upstream_tool(upstream_name, name)))
        .collect()
}

#[derive(Clone, Default)]
pub(super) struct StaticCatalogServer {
    pub(super) list_resources_count: Arc<AtomicUsize>,
    pub(super) list_prompts_count: Arc<AtomicUsize>,
    pub(super) get_prompt_count: Arc<AtomicUsize>,
    pub(super) fail_list_prompts: Arc<AtomicBool>,
}

impl ServerHandler for StaticCatalogServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_resources()
                .enable_prompts()
                .build(),
        )
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        self.list_resources_count.fetch_add(1, Ordering::SeqCst);
        Ok(ListResourcesResult::with_all_items(vec![
            Resource::new("file:///tmp/upstream-one", "upstream-one"),
            Resource::new(
                "lab://upstream/old-name/file:///tmp/upstream-two",
                "upstream-two",
            ),
        ]))
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        self.list_prompts_count.fetch_add(1, Ordering::SeqCst);
        if self.fail_list_prompts.load(Ordering::SeqCst) {
            return Err(ErrorData::internal_error(
                "prompt listing failed for test",
                None,
            ));
        }

        Ok(ListPromptsResult::with_all_items(vec![
            Prompt::new("upstream.prompt.one", Some("first prompt"), None),
            Prompt::new("upstream.prompt.two", Some("second prompt"), None),
        ]))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        self.get_prompt_count.fetch_add(1, Ordering::SeqCst);
        Ok(GetPromptResult::new(vec![PromptMessage::new_text(
            Role::User,
            format!("proxied {}", request.name),
        )])
        .into())
    }
}

pub(crate) async fn close_global_transport_for_tests(pool: &UpstreamPool, name: &str) {
    let peer = {
        let connections = pool.connections.read().await;
        let entry = connections.get(name).expect("test connection exists");
        entry
            ._server_task
            .as_ref()
            .expect("test server task")
            .abort();
        entry.peer.clone()
    };
    tokio::time::timeout(Duration::from_secs(1), async {
        while !peer.is_transport_closed() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("test transport closes");
}

pub(crate) async fn static_catalog_pool(upstream_name: &str) -> Arc<UpstreamPool> {
    static_catalog_pool_with_server(upstream_name, StaticCatalogServer::default()).await
}

pub(super) async fn static_catalog_pool_with_server(
    upstream_name: &str,
    server: StaticCatalogServer,
) -> Arc<UpstreamPool> {
    catalog_pool_with_server(upstream_name, server).await
}

/// Lets adversarial Skills fixtures emit future hints and malformed entries
/// through the ordinary SDK result path. Production servers use native hooks;
/// a typed fixture result would prevent exercising Labby's validation policy.
struct CustomSkillsFixture<S>(S);

impl<S: ServerHandler> rmcp::Service<RoleServer> for CustomSkillsFixture<S> {
    async fn handle_request(
        &self,
        request: rmcp::model::ClientRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ServerResult, ErrorData> {
        use rmcp::model::{ClientRequest, ServerResult};
        let (method, params) = match request {
            ClientRequest::ListSkillsRequest(request) => (
                "skills/list",
                request.params.map(serde_json::to_value).transpose(),
            ),
            ClientRequest::GetSkillRequest(request) => {
                ("skills/get", serde_json::to_value(request.params).map(Some))
            }
            request => return rmcp::Service::handle_request(&self.0, request, context).await,
        };
        let params = params.map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
        self.0
            .on_custom_request(CustomRequest::new(method, params), context)
            .await
            .map(ServerResult::CustomResult)
    }

    async fn handle_notification(
        &self,
        notification: rmcp::model::ClientNotification,
        context: rmcp::service::NotificationContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        rmcp::Service::handle_notification(&self.0, notification, context).await
    }

    fn get_info(&self) -> ServerConfig {
        self.0.get_info()
    }

    fn supported_protocol_versions(
        &self,
    ) -> std::borrow::Cow<'static, [rmcp::model::ProtocolVersion]> {
        self.0.supported_protocol_versions()
    }
}

pub(super) async fn catalog_pool_with_server<S>(upstream_name: &str, server: S) -> Arc<UpstreamPool>
where
    S: ServerHandler,
{
    catalog_pool_with_server_and_timeout(upstream_name, server, None).await
}

/// [`catalog_pool_with_server`] with an explicit per-request timeout, for tests
/// that need the pool's own deadline to fire.
pub(super) async fn catalog_pool_with_server_and_timeout<S>(
    upstream_name: &str,
    server: S,
    request_timeout: Option<Duration>,
) -> Arc<UpstreamPool>
where
    S: ServerHandler,
{
    let (server_transport, client_transport) = tokio::io::duplex(IN_PROCESS_PEER_BUFFER_BYTES);
    let server_task = tokio::spawn(async move {
        let running = CustomSkillsFixture(server)
            .serve(server_transport)
            .await
            .expect("catalog server starts");
        running.waiting().await.expect("catalog server runs");
    });
    let client_service: rmcp::service::RunningService<RoleClient, ()> = ()
        .serve(client_transport)
        .await
        .expect("catalog client starts");
    let peer = client_service.peer().clone();

    let base = UpstreamPool::new();
    let pool = Arc::new(match request_timeout {
        Some(timeout) => base.with_request_timeout(timeout),
        None => base,
    });
    let upstream_name_arc: Arc<str> = Arc::from(upstream_name);
    let previous = pool
        .install_connection_catalog_entry(
            upstream_name.to_string(),
            UpstreamConnection {
                _client_service: client_service.into(),
                _server_task: Some(server_task),
                peer,
                runtime: UpstreamRuntimeMetadata::default(),
                header_refresh: Default::default(),
                incarnation: None,
                progress: Default::default(),
                tools_fresh_until: None,
            },
            healthy_in_process_entry(Arc::clone(&upstream_name_arc), HashMap::new()),
        )
        .await
        .expect("connection identity");
    assert!(previous.is_none());
    pool.resource_upstreams
        .write()
        .await
        .push(upstream_name.to_string());

    pool
}

pub(super) struct SlowResponseServer;

impl ServerHandler for SlowResponseServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .build(),
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(Vec::new()))
    }

    async fn call_tool(
        &self,
        _request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(CallToolResult::success(Vec::new()).into())
    }

    async fn read_resource(
        &self,
        _request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(ReadResourceResult::new(Vec::new()).into())
    }

    async fn get_prompt(
        &self,
        _request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(GetPromptResult::new(Vec::new()).into())
    }
}

pub(super) async fn slow_response_pool(upstream_name: &str) -> Arc<UpstreamPool> {
    let (server_transport, client_transport) = tokio::io::duplex(IN_PROCESS_PEER_BUFFER_BYTES);
    let server_task = tokio::spawn(async move {
        let running = SlowResponseServer
            .serve(server_transport)
            .await
            .expect("slow response server starts");
        running.waiting().await.expect("slow response server runs");
    });
    let client_service: rmcp::service::RunningService<RoleClient, ()> = ()
        .serve(client_transport)
        .await
        .expect("slow response client starts");
    let peer = client_service.peer().clone();

    let pool = Arc::new(UpstreamPool::new().with_request_timeout(Duration::from_millis(25)));
    let upstream_name_arc: Arc<str> = Arc::from(upstream_name);
    let mut entry = healthy_in_process_entry(Arc::clone(&upstream_name_arc), HashMap::new());
    entry.prompt_count = 1;
    entry.resource_count = 1;
    entry.prompt_names = vec!["slow.prompt".to_string()];
    entry.resource_uris = vec!["file:///tmp/slow".to_string()];
    pool.catalog
        .write()
        .await
        .insert(upstream_name.to_string(), entry);
    pool.connections.write().await.insert(
        upstream_name.to_string(),
        UpstreamConnection {
            _client_service: client_service.into(),
            _server_task: Some(server_task),
            peer,
            runtime: UpstreamRuntimeMetadata::default(),
            header_refresh: Default::default(),
            incarnation: None,
            progress: Default::default(),
            tools_fresh_until: None,
        },
    );
    pool.resource_upstreams
        .write()
        .await
        .push(upstream_name.to_string());

    pool
}

impl UpstreamPool {
    #[cfg(test)]
    pub(crate) async fn hold_catalog_writer_for_tests(&self) -> impl Drop + '_ {
        self.catalog.write().await
    }

    /// Register a hermetic skills-capable MCP peer for downstream facade tests.
    ///
    /// The peer returns `list_result` from `skills/list`, `get_entry` from
    /// `skills/get`, and serves the exact text values keyed by native resource
    /// URI. This deliberately exposes data rather than an arbitrary server
    /// implementation as part of the testkit API.
    pub async fn insert_scripted_skills_server_for_tests(
        &self,
        upstream_name: &str,
        list_result: serde_json::Value,
        get_entry: serde_json::Value,
        resources: HashMap<String, String>,
    ) {
        #[derive(Clone)]
        struct ScriptedSkillsServer {
            list_result: serde_json::Value,
            get_entry: serde_json::Value,
            resources: Arc<HashMap<String, String>>,
        }

        impl ServerHandler for ScriptedSkillsServer {
            fn get_info(&self) -> ServerConfig {
                let mut capabilities = ServerCapabilities::builder().enable_tools().build();
                let mut extensions = rmcp::model::ExtensionCapabilities::new();
                extensions.insert(
                    labby_runtime::skills::wire::SKILLS_EXTENSION_KEY.to_string(),
                    serde_json::Map::new(),
                );
                capabilities.extensions = Some(extensions);
                ServerConfig::new(capabilities)
            }

            async fn read_resource(
                &self,
                request: ReadResourceRequestParams,
                _context: RequestContext<RoleServer>,
            ) -> Result<ReadResourceResponse, ErrorData> {
                let text = self.resources.get(&request.uri).cloned().ok_or_else(|| {
                    ErrorData::new(ErrorCode::RESOURCE_NOT_FOUND, "resource not found", None)
                })?;
                Ok(
                    ReadResourceResult::new(vec![rmcp::model::ResourceContents::text(
                        text,
                        request.uri,
                    )])
                    .into(),
                )
            }

            async fn on_custom_request(
                &self,
                request: CustomRequest,
                _context: RequestContext<RoleServer>,
            ) -> Result<CustomResult, ErrorData> {
                match request.method.as_str() {
                    "skills/list" => Ok(CustomResult::new(self.list_result.clone())),
                    "skills/get" => Ok(CustomResult::new(serde_json::json!({
                        "resultType": "complete",
                        "skill": self.get_entry,
                    }))),
                    _ => Err(ErrorData::new(
                        ErrorCode::METHOD_NOT_FOUND,
                        "method not found",
                        None,
                    )),
                }
            }
        }

        let server = ScriptedSkillsServer {
            list_result,
            get_entry,
            resources: Arc::new(resources),
        };
        let fixture = catalog_pool_with_server(upstream_name, server).await;
        let connection = fixture
            .connections
            .write()
            .await
            .remove(upstream_name)
            .expect("scripted skills connection");
        let entry = fixture
            .catalog
            .write()
            .await
            .remove(upstream_name)
            .expect("scripted skills catalog entry");
        self.catalog
            .write()
            .await
            .insert(upstream_name.to_string(), entry);
        self.connections
            .write()
            .await
            .insert(upstream_name.to_string(), connection);
        self.resource_upstreams
            .write()
            .await
            .push(upstream_name.to_string());
    }
    /// Install an incarnation-bound in-process server for cross-crate Tool
    /// execution fixtures. Product code cannot call this outside `testkit`.
    pub async fn install_tool_server_for_tests<S>(&self, upstream_name: &str, server: S)
    where
        S: ServerHandler,
    {
        self.install_prompt_server_for_tests(upstream_name, server)
            .await;
    }
    /// Install an incarnation-bound in-process server for cross-crate Prompt
    /// execution fixtures. Product code cannot call this outside `testkit`.
    pub async fn install_prompt_server_for_tests<S>(&self, upstream_name: &str, server: S)
    where
        S: ServerHandler,
    {
        let (server_transport, client_transport) = tokio::io::duplex(IN_PROCESS_PEER_BUFFER_BYTES);
        let server_task = tokio::spawn(async move {
            let running = server
                .serve(server_transport)
                .await
                .expect("prompt fixture server starts");
            running.waiting().await.expect("prompt fixture server runs");
        });
        let client_service: rmcp::service::RunningService<RoleClient, ()> = ()
            .serve(client_transport)
            .await
            .expect("prompt fixture client starts");
        let peer = client_service.peer().clone();
        let previous = self
            .install_connection_catalog_entry(
                upstream_name.to_string(),
                UpstreamConnection {
                    _client_service: client_service.into(),
                    _server_task: Some(server_task),
                    peer,
                    runtime: UpstreamRuntimeMetadata::default(),
                    header_refresh: Default::default(),
                    incarnation: None,
                    progress: Default::default(),
                    tools_fresh_until: None,
                },
                healthy_in_process_entry(Arc::from(upstream_name), HashMap::new()),
            )
            .await
            .expect("prompt fixture identity");
        if let Some(previous) = previous {
            previous
                .shutdown(upstream_name, "test.prompt-server.replace")
                .await;
        }
    }
    /// Register an in-process upstream whose tool call returns a successful MCP
    /// response carrying `is_error=true`.
    pub async fn insert_tool_error_server_for_tests(
        &self,
        upstream_name: &str,
        message: &'static str,
    ) {
        struct ToolErrorServer {
            message: &'static str,
        }

        impl ServerHandler for ToolErrorServer {
            fn get_info(&self) -> ServerConfig {
                ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            }

            async fn call_tool(
                &self,
                _request: CallToolRequestParams,
                _context: RequestContext<RoleServer>,
            ) -> Result<CallToolResponse, ErrorData> {
                Ok(CallToolResult::error(vec![ContentBlock::text(self.message)]).into())
            }
        }

        let (server_transport, client_transport) = tokio::io::duplex(IN_PROCESS_PEER_BUFFER_BYTES);
        let server = ToolErrorServer { message };
        let server_task = tokio::spawn(async move {
            let running = server
                .serve(server_transport)
                .await
                .expect("tool error server starts");
            running.waiting().await.expect("tool error server runs");
        });
        let client_service: rmcp::service::RunningService<RoleClient, ()> = ()
            .serve(client_transport)
            .await
            .expect("tool error client starts");
        let peer = client_service.peer().clone();

        self.catalog
            .write()
            .await
            .entry(upstream_name.to_string())
            .or_insert_with(|| healthy_in_process_entry(Arc::from(upstream_name), HashMap::new()));
        self.install_connection_and_apply_entry(
            upstream_name.to_string(),
            UpstreamConnection {
                _client_service: client_service.into(),
                _server_task: Some(server_task),
                peer,
                runtime: UpstreamRuntimeMetadata::default(),
                header_refresh: Default::default(),
                incarnation: None,
                progress: Default::default(),
                tools_fresh_until: None,
            },
            |_| {},
        )
        .await
        .expect("test catalog binds atomically");
    }

    /// Register an in-process upstream whose tool call returns a JSON-RPC/MCP error.
    pub async fn insert_mcp_error_server_for_tests(&self, upstream_name: &str, error: ErrorData) {
        struct McpErrorServer {
            error: ErrorData,
        }

        impl ServerHandler for McpErrorServer {
            fn get_info(&self) -> ServerConfig {
                ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            }

            async fn call_tool(
                &self,
                _request: CallToolRequestParams,
                _context: RequestContext<RoleServer>,
            ) -> Result<CallToolResponse, ErrorData> {
                Err(self.error.clone())
            }
        }

        let (server_transport, client_transport) = tokio::io::duplex(IN_PROCESS_PEER_BUFFER_BYTES);
        let server = McpErrorServer { error };
        let server_task = tokio::spawn(async move {
            let running = server
                .serve(server_transport)
                .await
                .expect("MCP error server starts");
            running.waiting().await.expect("MCP error server runs");
        });
        let client_service: rmcp::service::RunningService<RoleClient, ()> = ()
            .serve(client_transport)
            .await
            .expect("MCP error client starts");
        let peer = client_service.peer().clone();

        self.catalog
            .write()
            .await
            .entry(upstream_name.to_string())
            .or_insert_with(|| healthy_in_process_entry(Arc::from(upstream_name), HashMap::new()));
        self.install_connection_and_apply_entry(
            upstream_name.to_string(),
            UpstreamConnection {
                _client_service: client_service.into(),
                _server_task: Some(server_task),
                peer,
                runtime: UpstreamRuntimeMetadata::default(),
                header_refresh: Default::default(),
                incarnation: None,
                progress: Default::default(),
                tools_fresh_until: None,
            },
            |_| {},
        )
        .await
        .expect("mutable test catalog binds atomically");
    }

    /// Register an in-process upstream whose advertised tool list is backed by a
    /// shared `Arc<RwLock<Vec<String>>>`, so a test can mutate the live tool set
    /// after connection and exercise live-catalog refresh.
    pub async fn insert_live_tool_server_for_tests(
        &self,
        upstream_name: &str,
        tools: Arc<tokio::sync::RwLock<Vec<String>>>,
    ) {
        struct MutableToolCatalogServer {
            tools: Arc<tokio::sync::RwLock<Vec<String>>>,
        }

        impl ServerHandler for MutableToolCatalogServer {
            fn get_info(&self) -> ServerConfig {
                ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            }

            async fn list_tools(
                &self,
                _request: Option<PaginatedRequestParams>,
                _context: RequestContext<RoleServer>,
            ) -> Result<ListToolsResult, ErrorData> {
                let tools = self
                    .tools
                    .read()
                    .await
                    .iter()
                    .map(|name| {
                        rmcp::model::Tool::new(
                            name.to_string(),
                            format!("{name} description"),
                            Arc::new(serde_json::Map::new()),
                        )
                    })
                    .collect::<Vec<_>>();
                Ok(ListToolsResult::with_all_items(tools))
            }
        }

        let (server_transport, client_transport) = tokio::io::duplex(IN_PROCESS_PEER_BUFFER_BYTES);
        let server = MutableToolCatalogServer { tools };
        let server_task = tokio::spawn(async move {
            let running = server
                .serve(server_transport)
                .await
                .expect("mutable tool catalog server starts");
            running
                .waiting()
                .await
                .expect("mutable tool catalog server runs");
        });
        let client_service: rmcp::service::RunningService<RoleClient, ()> = ()
            .serve(client_transport)
            .await
            .expect("mutable tool catalog client starts");
        let peer = client_service.peer().clone();

        self.catalog
            .write()
            .await
            .entry(upstream_name.to_string())
            .or_insert_with(|| healthy_in_process_entry(Arc::from(upstream_name), HashMap::new()));
        self.install_connection_and_apply_entry(
            upstream_name.to_string(),
            UpstreamConnection {
                _client_service: client_service.into(),
                _server_task: Some(server_task),
                peer,
                runtime: UpstreamRuntimeMetadata::default(),
                header_refresh: Default::default(),
                incarnation: None,
                progress: Default::default(),
                tools_fresh_until: None,
            },
            |_| {},
        )
        .await
        .expect("mutable test catalog binds atomically");
    }
}

/// Re-home a fixture's pooled connection into the `(upstream, subject)` cache
/// so the OAuth subject-scoped paths hit their fast path without any network.
///
/// Shared because two suites need it: `tools_exposure_tests` (does the
/// `expose_tools` filter apply on this path too?) and
/// `annotation_passthrough_tests` (do upstream annotations survive it?).
/// `tools` is stored exactly as given — seed it *unfiltered*, since the
/// behavior under test always runs after the cache read.
pub(super) async fn move_connection_to_subject_cache_with_tools(
    pool: &UpstreamPool,
    upstream: &str,
    subject: &str,
    tools: Vec<rmcp::model::Tool>,
) {
    // `UpstreamConnection` implements `Drop`, so the whole value has to be moved
    // out of the pool rather than having its fields taken individually.
    let peer = pool
        .connections
        .read()
        .await
        .get(upstream)
        .expect("fixture connection present")
        .peer
        .clone();
    let connection = pool
        .connections
        .write()
        .await
        .remove(upstream)
        .expect("fixture connection present");
    pool.subject_connections.write().await.insert(
        (upstream.to_string(), subject.to_string()),
        super::SubjectScopedConnection {
            optional_catalogs: Default::default(),
            _connection: connection,
            peer,
            tools: tools.into(),
            last_used: std::time::Instant::now(),
        },
    );
}

/// Live in-process generic and subject peers for gateway lifecycle regressions.
#[cfg(test)]
pub(crate) async fn retained_oauth_peers(
    upstream: &str,
    peer_upstream: &str,
    subject: &str,
    cache: labby_auth::upstream::cache::OauthClientCache,
) -> (Arc<UpstreamPool>, Vec<rmcp::service::Peer<RoleClient>>) {
    let pool = Arc::try_unwrap(static_catalog_pool(upstream).await)
        .ok()
        .expect("fixture has one owner")
        .with_oauth_client_cache(cache);
    let generic_peer = pool
        .connections
        .read()
        .await
        .get(upstream)
        .unwrap()
        .peer
        .clone();
    pool.generic_oauth_subjects
        .write()
        .await
        .insert(upstream.into(), subject.into());
    let subject_pool = static_catalog_pool(peer_upstream).await;
    let connection = subject_pool
        .connections
        .write()
        .await
        .remove(peer_upstream)
        .unwrap();
    let subject_peer = connection.peer.clone();
    pool.subject_connections.write().await.insert(
        (peer_upstream.into(), subject.into()),
        super::SubjectScopedConnection {
            optional_catalogs: Default::default(),
            _connection: connection,
            peer: subject_peer.clone(),
            tools: vec![].into(),
            last_used: std::time::Instant::now(),
        },
    );
    (Arc::new(pool), vec![generic_peer, subject_peer])
}

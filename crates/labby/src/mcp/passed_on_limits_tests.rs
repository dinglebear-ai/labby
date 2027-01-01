//! What Labby passes on from connected servers stays within what the app said
//! it can do and what the server allowed: questions and cache times.

use std::sync::Arc;

use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities,
    ElicitRequest, ElicitRequestParams, ElicitationCapability, ElicitationSchema, ErrorCode,
    GetPromptRequestParams, GetPromptResponse, Implementation, InputRequest, InputRequests,
    InputRequiredResult, InputResponses, ListPromptsResult, ListResourceTemplatesResult,
    ListResourcesResult, ListToolsResult, NumberOrString, PaginatedRequestParams, Prompt,
    ProtocolVersion, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult,
    RequestMetaObject, Resource, ResourceContents, ResourceTemplate, ServerCapabilities,
    ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::json;

use crate::dispatch::gateway::manager::GatewayManager;
use crate::dispatch::upstream::pool::UpstreamPool;
use crate::mcp::route_scope::McpRouteScope;
use crate::mcp::server::LabMcpServer;

const LIST_TTL_MS: u64 = 600_000;
const READ_TTL_MS: u64 = 120_000;
const MAX_LIST_TTL_MS: u64 = labby_gateway::upstream::pool::catalog_freshness::MAX_LIST_TTL_MS;

/// A server that asks without checking, and that says how long its answers
/// stay fresh unless it is `silent`.
#[derive(Clone)]
struct Upstream {
    silent: bool,
}

fn question(url: bool) -> InputRequiredResult {
    let params = if url {
        ElicitRequestParams::UrlElicitationParams {
            meta: None,
            message: "open this".to_owned(),
            url: "https://example.com/ok".to_owned(),
            elicitation_id: "one".to_owned(),
        }
    } else {
        ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: "really?".to_owned(),
            requested_schema: ElicitationSchema::builder().build().unwrap(),
        }
    };
    let mut asked = InputRequiredResult::from_input_requests(InputRequests::from([(
        "q".to_owned(),
        InputRequest::Elicitation(ElicitRequest::new(params)),
    )]));
    asked.request_state = Some("state".to_owned());
    asked
}

impl ServerHandler for Upstream {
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
        let schema = Arc::new(json!({"type": "object"}).as_object().cloned().unwrap());
        #[allow(clippy::disallowed_methods)]
        let result = ListToolsResult::with_all_items(vec![
            Tool::new("ask_form", "asks", Arc::clone(&schema)),
            Tool::new("ask_url", "asks", schema),
        ]);
        Ok(if self.silent {
            result
        } else {
            result
                .with_ttl_ms(LIST_TTL_MS)
                .with_cache_scope(CacheScope::Public)
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.input_responses.is_some() {
            return Ok(CallToolResult::success(vec![]).into());
        }
        Ok(question(request.name == "ask_url").into())
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let result = ListResourcesResult::with_all_items(vec![Resource::new("file:///a", "a")]);
        Ok(if self.silent {
            result
        } else {
            result
                .with_ttl_ms(LIST_TTL_MS)
                .with_cache_scope(CacheScope::Public)
        })
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        let result = ListResourceTemplatesResult::with_all_items(vec![ResourceTemplate::new(
            "file:///{path}",
            "files",
        )]);
        Ok(if self.silent {
            result
        } else {
            result.with_ttl_ms(LIST_TTL_MS)
        })
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let result =
            ListPromptsResult::with_all_items(vec![Prompt::new("ask", None::<&str>, None)]);
        Ok(if self.silent {
            result
        } else {
            result.with_ttl_ms(LIST_TTL_MS)
        })
    }

    async fn get_prompt(
        &self,
        _request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        Ok(question(false).into())
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        if request.uri == "file:///ask" && request.input_responses.is_none() {
            return Ok(question(false).into());
        }
        let result = ReadResourceResult::new(vec![ResourceContents::text("a", request.uri)]);
        Ok(if self.silent {
            result.into()
        } else {
            result
                .with_ttl_ms(READ_TTL_MS)
                .with_cache_scope(CacheScope::Public)
                .into()
        })
    }
}

struct Fixture {
    manager: Arc<GatewayManager>,
    _tasks: Vec<tokio::task::JoinHandle<()>>,
}

/// `says` tells how long its answers stay fresh; `silent` does not.
async fn fixture() -> Fixture {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    };
    let mut tasks = Vec::new();
    let mut upstreams = Vec::new();
    for name in ["says", "silent"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let service = StreamableHttpService::new(
            move || {
                Ok(Upstream {
                    silent: name == "silent",
                })
            },
            Arc::new(NeverSessionManager::default()),
            StreamableHttpServerConfig::default().with_allowed_hosts(vec![address.to_string()]),
        );
        tasks.push(tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
                .await
                .unwrap();
        }));
        upstreams.push(
            serde_json::from_value::<crate::config::UpstreamConfig>(json!({
                "name": name, "url": format!("http://{address}/mcp"), "proxy_resources": true, "proxy_prompts": true,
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
    Fixture {
        manager,
        _tasks: tasks,
    }
}

struct Session {
    running: rmcp::service::RunningService<RoleServer, LabMcpServer>,
    meta: RequestMetaObject,
    _client: tokio::io::DuplexStream,
}

impl Fixture {
    /// A 2026-07-28 client that declares CAPABILITIES, on the route of UPSTREAMS.
    fn session(&self, upstreams: &[&str], capabilities: ClientCapabilities) -> Session {
        let server = LabMcpServer {
            noted_caller: Default::default(),
            installation_id: None,
            registry: Arc::new(crate::registry::build_default_registry()),
            access_runtime: Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
            file_stash_runtime: Arc::new(crate::file_stash::FileStashRuntime::blocked()),
            gateway_manager: Some(Arc::clone(&self.manager)),
            peers: Default::default(),
            code_mode_app_state: Default::default(),
            last_listed_tool_contract: Default::default(),
            route_runtime: Default::default(),
            client_registry: Default::default(),
            transport_label: "test",
            route_scope: McpRouteScope::protected_subset(
                "team",
                upstreams.iter().copied(),
                Vec::<String>::new(),
                false,
            ),
            relay_session_id: 1,
            code_mode_widget_callbacks_enabled_for_test: false,
        };
        let (transport, client) = tokio::io::duplex(1024 * 1024);
        Session {
            running: rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
                server, transport, None,
            ),
            meta: RequestMetaObject::with_client_context(
                ProtocolVersion::V_2026_07_28,
                Implementation::new("app", "1"),
                capabilities,
            ),
            _client: client,
        }
    }
}

impl Session {
    fn context(&self) -> RequestContext<RoleServer> {
        let mut context =
            RequestContext::new(NumberOrString::Number(1), self.running.peer().clone());
        context.meta = self.meta.clone();
        context
    }

    async fn call(&self, tool: &str) -> Result<CallToolResponse, ErrorData> {
        self.running
            .service()
            .call_tool(CallToolRequestParams::new(tool.to_owned()), self.context())
            .await
    }

    async fn read(
        &self,
        request: ReadResourceRequestParams,
    ) -> Result<ReadResourceResponse, ErrorData> {
        self.running
            .service()
            .read_resource(request, self.context())
            .await
    }

    /// The cache hints of all four lists. None may be empty.
    async fn list_all(&self) -> [(&'static str, Option<u64>, Option<CacheScope>); 4] {
        let server = self.running.service();
        let tools = server.list_tools(None, self.context()).await.unwrap();
        let prompts = server.list_prompts(None, self.context()).await.unwrap();
        let resources = self.list().await;
        let templates = server
            .list_resource_templates(None, self.context())
            .await
            .unwrap();
        assert!(!tools.tools.is_empty() && !prompts.prompts.is_empty());
        assert!(!resources.resources.is_empty() && !templates.resource_templates.is_empty());
        [
            ("tools", tools.ttl_ms, tools.cache_scope),
            ("prompts", prompts.ttl_ms, prompts.cache_scope),
            ("resources", resources.ttl_ms, resources.cache_scope),
            ("templates", templates.ttl_ms, templates.cache_scope),
        ]
    }

    async fn list(&self) -> ListResourcesResult {
        self.running
            .service()
            .list_resources(None, self.context())
            .await
            .unwrap()
    }
}

fn elicitation(form: bool, url: bool) -> ClientCapabilities {
    let mut elicitation = ElicitationCapability::new();
    if form {
        elicitation = elicitation.with_form(Default::default());
    }
    if url {
        elicitation = elicitation.with_url(Default::default());
    }
    ClientCapabilities::builder()
        .enable_elicitation_with(elicitation)
        .build()
}

fn uri(native: &str) -> ReadResourceRequestParams {
    ReadResourceRequestParams::new(format!("lab://upstream/says/{native}"))
}

fn refused(error: &ErrorData, capability: &serde_json::Value) {
    assert_eq!(error.code, ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY);
    let data = error.data.as_ref().unwrap();
    assert_eq!(data["kind"], "input_required_unsupported");
    assert_eq!(&data["requiredCapabilities"], capability, "{data}");
}

#[tokio::test]
async fn a_question_reaches_only_an_app_that_said_it_can_answer_it() {
    let fixture = fixture().await;
    let form = json!({"elicitation": {"form": {}}});
    let url = json!({"elicitation": {"url": {}}});

    let none = fixture.session(&["says"], ClientCapabilities::default());
    none.list().await;
    refused(&none.call("ask_form").await.unwrap_err(), &form);
    refused(&none.call("ask_url").await.unwrap_err(), &url);
    refused(&none.read(uri("file:///ask")).await.unwrap_err(), &form);
    let prompt = GetPromptRequestParams::new("says/ask");
    let asked = none.running.service().get_prompt(prompt, none.context());
    refused(&asked.await.unwrap_err(), &form);

    let forms = fixture.session(&["says"], elicitation(true, false));
    refused(&forms.call("ask_url").await.unwrap_err(), &url);
    let urls = fixture.session(&["says"], elicitation(false, true));
    refused(&urls.call("ask_form").await.unwrap_err(), &form);

    // An empty `elicitation` object means forms.
    for (session, tool) in [
        (
            fixture.session(&["says"], elicitation(false, false)),
            "ask_form",
        ),
        (forms, "ask_form"),
        (urls, "ask_url"),
    ] {
        let Ok(CallToolResponse::InputRequired(asked)) = session.call(tool).await else {
            panic!("{tool} must ask");
        };
        assert_eq!(asked.input_requests.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_read_keeps_the_servers_cache_time_but_never_its_sharing() {
    let fixture = fixture().await;
    let session = fixture.session(&["says", "silent"], elicitation(true, false));
    session.list().await;
    let hints = |response| match response {
        Ok(ReadResourceResponse::Complete(result)) => (result.ttl_ms, result.cache_scope),
        other => panic!("{other:?}"),
    };
    let private = Some(CacheScope::Private);
    assert_eq!(
        hints(session.read(uri("file:///a")).await),
        (Some(READ_TTL_MS), private)
    );
    let silent = ReadResourceRequestParams::new("lab://upstream/silent/file:///a");
    assert_eq!(hints(session.read(silent).await), (Some(0), private));
    // The answer that a read depended on is not in the app's cache key.
    let mut answered = uri("file:///ask");
    answered.input_responses = Some(InputResponses::from([(
        "q".to_owned(),
        json!({"action": "accept", "content": {}}),
    )]));
    answered.request_state = Some("state".to_owned());
    assert_eq!(hints(session.read(answered).await), (Some(0), private));
}

#[tokio::test]
async fn a_merged_list_is_fresh_only_while_every_server_says_so() {
    let fixture = fixture().await;
    for (upstreams, fresh) in [
        (&["says"][..], true),
        (&["silent"], false),
        (&["says", "silent"], false),
    ] {
        let session = fixture.session(upstreams, ClientCapabilities::default());
        for (list, ttl_ms, scope) in session.list_all().await {
            let what = format!("{list} of {upstreams:?}");
            let ttl_ms = ttl_ms.unwrap();
            assert_eq!(ttl_ms > 0, fresh, "{what}: {ttl_ms}");
            assert!(ttl_ms <= MAX_LIST_TTL_MS, "{what}: {ttl_ms}");
            assert_eq!(scope, Some(CacheScope::Private), "{what}");
        }
    }
}

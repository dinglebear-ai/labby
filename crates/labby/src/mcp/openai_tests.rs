use labby_gateway::gateway::manager::GatewayRuntimeHandle;
use labby_gateway::upstream::pool::UpstreamPool;
use labby_gateway::upstream::types::UpstreamTool;
use rmcp::model::{NumberOrString, ReadResourceRequestParams, ServerCapabilities, ServerConfig};
use rmcp::service::RunningService;
use rmcp::{ErrorData, ServerHandler};

use super::*;

/// A connected server that offers @-mentions itself.
#[derive(Default)]
struct MentionServer {
    /// It is a Labby, which would ask its own servers in turn.
    labby: bool,
}

impl ServerHandler for MentionServer {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder().enable_tools().build();
        capabilities.extensions = Some(
            [(
                MENTIONS_EXTENSION_ID.to_owned(),
                Map::from_iter([("searchTool".to_owned(), json!("cad.mentions"))]),
            )]
            .into_iter()
            .collect(),
        );
        if self.labby {
            capabilities.extensions.as_mut().unwrap().insert(
                labby_gateway::upstream::pool::linked_wire::LINKED_EXTENSION_KEY.to_owned(),
                json!({ "list": true, "instance": "far" })
                    .as_object()
                    .cloned()
                    .unwrap(),
            );
        }
        ServerConfig::new(capabilities)
    }

    async fn list_tools(
        &self,
        _: Option<rmcp::model::PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, ErrorData> {
        Ok(rmcp::model::ListToolsResult::with_all_items(vec![
            search_tool(true).tool,
        ]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, ErrorData> {
        let query = request.arguments.unwrap_or_default()["query"].clone();
        let mut result = CallToolResult::success(Vec::new());
        result.structured_content = Some(json!({ "items": [
            { "type": "resource_link", "uri": "cad://parts/hex-bolt", "name": query },
            { "type": "text", "text": "not a link" },
        ]}));
        Ok(result.into())
    }
}

#[allow(clippy::disallowed_methods)] // A connected server's tool.
fn search_tool(read_only: bool) -> UpstreamTool {
    UpstreamTool {
        tool: Tool::new("cad.mentions", "Search parts", Arc::<JsonObject>::default())
            .with_annotations(ToolAnnotations::new().read_only(read_only)),
        input_schema: None,
        output_schema: None,
        upstream_name: Arc::from("cad"),
        destructive: false,
    }
}

async fn server(
    code_mode: bool,
    search: UpstreamTool,
    route_scope: McpRouteScope,
) -> RunningService<RoleServer, LabMcpServer> {
    let pool = Arc::new(UpstreamPool::new());
    pool.install_tool_server_for_tests("cad", MentionServer::default())
        .await;
    pool.insert_tool_routes_for_tests("cad", vec![search]).await;
    let runtime = GatewayRuntimeHandle::default();
    runtime.swap(Some(pool)).await;
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            std::path::PathBuf::from("config.toml"),
            runtime,
        ),
    );
    let config = crate::config::LabConfig {
        code_mode: crate::config::CodeModeConfig {
            enabled: code_mode,
            ..Default::default()
        },
        ..Default::default()
    };
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    let server = LabMcpServer {
        noted_caller: Default::default(),
        installation_id: None,
        registry: Arc::new(ToolRegistry::new()),
        access_runtime: Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
        file_stash_runtime: Arc::new(crate::file_stash::FileStashRuntime::blocked()),
        code_mode_app_state: manager.code_mode_app_state(),
        gateway_manager: Some(manager),
        peers: Default::default(),
        last_listed_tool_contract: Default::default(),
        route_runtime: Default::default(),
        client_registry: Default::default(),
        transport_label: "test",
        route_scope,
        relay_session_id: 0,
        code_mode_widget_callbacks_enabled_for_test: false,
    };
    let (transport, _client) = tokio::io::duplex(64);
    rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(server, transport, None)
}

fn only_cad() -> McpRouteScope {
    McpRouteScope::protected_subset("parts", &["cad".to_owned()], [""; 0], false)
}

fn caller(
    running: &RunningService<RoleServer, LabMcpServer>,
    scopes: &[&str],
) -> RequestContext<RoleServer> {
    let mut context = RequestContext::new(NumberOrString::Number(1), running.peer().clone());
    let mut parts = axum::http::Request::new(()).into_parts().0;
    parts
        .extensions
        .insert(labby_auth::auth_context::AuthContext {
            sub: "reader".to_owned(),
            actor_key: None,
            scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
            issuer: "https://lab.example.com".to_owned(),
            via_session: true,
            csrf_token: None,
            email: None,
        });
    context.extensions.insert(parts);
    context
}

async fn listed(
    running: &RunningService<RoleServer, LabMcpServer>,
    context: &RequestContext<RoleServer>,
) -> Vec<Tool> {
    running
        .service()
        .list_tools_impl(None, context.clone())
        .await
        .unwrap()
        .tools
}

async fn call(
    running: &RunningService<RoleServer, LabMcpServer>,
    context: &RequestContext<RoleServer>,
    tool: &'static str,
    arguments: Value,
) -> Value {
    let request =
        CallToolRequestParams::new(tool).with_arguments(arguments.as_object().cloned().unwrap());
    let result = running
        .service()
        .call_tool_impl(request, context.clone())
        .await
        .unwrap();
    let wire = serde_json::to_value(result).unwrap();
    if wire["isError"] != true {
        let descriptor = tools()
            .into_iter()
            .find(|entry| entry.name == tool)
            .unwrap();
        let schema = serde_json::to_value(descriptor.output_schema.unwrap()).unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(
            validator.is_valid(&wire["structuredContent"]),
            "{tool}: {wire}"
        );
    }
    wire
}

#[test]
fn the_tools_declare_their_entry_points_and_stay_from_the_model() {
    let tools = tools().map(|tool| serde_json::to_value(tool).unwrap());
    let [home, file, mentions] = &tools;
    assert_eq!(
        home["_meta"]["openai/ui"]["entrypoints"],
        json!([{ "type": "global" }, { "type": "thread" }])
    );
    // The app opens the page with `{}`.
    assert!(home["inputSchema"].get("required").is_none());
    let entry = &file["_meta"]["openai/ui"]["entrypoints"][0];
    assert_eq!(entry["type"], "file");
    assert!(
        entry["extensions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|extension| extension.as_str().unwrap().starts_with('.'))
    );
    assert_eq!(
        file["_meta"]["ui"]["resourceUri"],
        home["_meta"]["ui"]["resourceUri"]
    );
    for tool in &tools {
        assert_eq!(tool["_meta"]["ui"]["visibility"], json!(["app"]));
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert!(is_tool(tool["name"].as_str().unwrap()));
    }
    assert_eq!(mentions_capability()["searchTool"], mentions["name"]);
}

#[test]
fn a_file_is_echoed_only_when_it_is_named_and_addressed() {
    let args = |value: Value| value.as_object().cloned().unwrap();
    assert_eq!(
        opened_file(&args(json!({ "file": {
            "name": "a.md", "resourceUri": "host-resource://1", "extra": "x"
        }})))
        .unwrap(),
        json!({ "file": { "name": "a.md", "resourceUri": "host-resource://1" } })
    );
    for bad in [
        json!({}),
        json!({ "file": "a.md" }),
        json!({ "file": { "name": "a.md" } }),
        json!({ "file": { "name": " ", "resourceUri": "x:1" } }),
        json!({ "file": { "name": 1, "resourceUri": "x:1" } }),
        json!({ "file": { "name": "a".repeat(MAX_FILE_NAME_BYTES + 1), "resourceUri": "x:1" } }),
    ] {
        assert_eq!(opened_file(&args(bad)).unwrap_err().kind(), "invalid_param");
    }
}

#[test]
fn the_best_matches_come_first_once_each() {
    let resource = |uri: &str, name: &str| Resource::new(uri, name);
    let all = [
        resource("x:1", "notes/about-plan.md"),
        resource("x:2", "work/plan.md"),
        resource("x:2", "work/plan.md"),
        resource("x:3", "other.md").with_description("The PLAN for May"),
        resource("x:4", "unrelated.md"),
    ];
    let items = pick(
        all.into_iter()
            .filter_map(|item| Some((rank(&item, "plan")?, item)))
            .collect(),
    );
    let uris = items
        .iter()
        .map(|item| item["uri"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(uris, ["x:2", "x:1", "x:3"]);
    assert!(items.iter().all(|item| item["type"] == "resource_link"));
    let many = (0..50)
        .map(|n| (0, resource(&format!("x:{n}"), "a")))
        .collect();
    assert_eq!(pick(many).len(), MAX_MENTIONS);
}

#[tokio::test]
async fn every_listing_offers_the_tools_to_readers_behind_code_mode_too() {
    for code_mode in [false, true] {
        let running = server(code_mode, search_tool(true), McpRouteScope::Root).await;
        let context = caller(&running, &["lab:read"]);
        let tools = listed(&running, &context).await;
        for name in [HOME_TOOL, OPEN_FILE_TOOL, MENTIONS_TOOL] {
            let tool = tools.iter().find(|tool| tool.name == name).unwrap();
            assert_eq!(tool.icons.as_ref().unwrap().len(), 1);
        }
        let contract = running
            .service()
            .peer_contract_for_request(&context)
            .visible_tool_descriptors()
            .await;
        assert_eq!(tools, contract);
        let outsider = caller(&running, &[]);
        assert!(
            listed(&running, &outsider)
                .await
                .iter()
                .all(|tool| !is_tool(&tool.name))
        );
        let refused = call(&running, &outsider, HOME_TOOL, json!({})).await;
        assert_eq!(refused["isError"], true);
    }
}

#[tokio::test]
async fn the_page_is_listed_and_read_by_whoever_sees_its_tools() {
    let running = server(true, search_tool(true), McpRouteScope::Root).await;
    let context = caller(&running, &["lab:read"]);
    let listing = running
        .service()
        .list_resources_impl(None, context.clone())
        .await
        .unwrap();
    let page = listing
        .resources
        .iter()
        .find(|resource| resource.uri == openai_app_uri())
        .unwrap();
    assert_eq!(page.mime_type.as_deref(), Some("text/html;profile=mcp-app"));
    let read = |context| {
        running
            .service()
            .read_resource_impl(ReadResourceRequestParams::new(openai_app_uri()), context)
    };
    let rmcp::model::ReadResourceResponse::Complete(contents) = read(context).await.unwrap() else {
        unreachable!("the page needs no input")
    };
    let contents = serde_json::to_value(contents).unwrap();
    let item = &contents["contents"][0];
    assert_eq!(
        item["_meta"]["openai/ui"]["preferredDisplayMode"],
        "fullscreen"
    );
    assert!(item["text"].as_str().unwrap().contains("LabbyAppHost ="));
    assert!(read(caller(&running, &[])).await.is_err());
}

#[tokio::test]
async fn home_answers_without_a_stash_and_shows_servers_to_no_reader() {
    let running = server(true, search_tool(true), McpRouteScope::Root).await;
    let context = caller(&running, &["lab:read"]);
    let answer = call(&running, &context, HOME_TOOL, json!({})).await;
    assert_ne!(answer["isError"], true, "{answer}");
    assert_eq!(answer["structuredContent"]["files"], Value::Null);
    assert_eq!(answer["structuredContent"]["servers"], Value::Null);
    let file = call(
        &running,
        &context,
        OPEN_FILE_TOOL,
        json!({"file":{"name":"notes.md","resourceUri":"host-resource://1"}}),
    )
    .await;
    assert_ne!(file["isError"], true);
    assert_eq!(file["structuredContent"]["file"]["name"], "notes.md");
}

#[tokio::test]
async fn mentions_include_a_connected_servers_own_answer() {
    let running = server(true, search_tool(true), McpRouteScope::Root).await;
    let context = caller(&running, &["lab:read"]);
    let answer = call(
        &running,
        &context,
        MENTIONS_TOOL,
        json!({ "query": "bolt" }),
    )
    .await;
    assert_eq!(answer["content"], json!([]));
    assert_eq!(
        answer["structuredContent"]["items"],
        json!([{
            "type": "resource_link",
            "uri": "lab://upstream/cad/cad://parts/hex-bolt",
            "name": "bolt"
        }])
    );
}

/// Two Labbys linked to each other would pass one search back and forth.
#[tokio::test]
async fn a_linked_labby_is_not_asked_to_search() {
    let running = server(true, search_tool(true), McpRouteScope::Root).await;
    let pool = running.service().current_upstream_pool().await.unwrap();
    assert_eq!(pool.upstream_mention_sources().await.len(), 1);
    pool.install_tool_server_for_tests("far", MentionServer { labby: true })
        .await;
    let sources = pool.upstream_mention_sources().await;
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].upstream, "cad");
}

/// With Code Mode on, nothing else makes Labby contact a server before the
/// first run, so the composer would offer none of its items.
#[tokio::test]
async fn mentions_contact_a_server_labby_has_not_reached_yet() {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = StreamableHttpService::new(
        || Ok(MentionServer::default()),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_allowed_hosts(vec![address.to_string()])
            .with_json_response(true),
    );
    let upstream = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
            .await
            .unwrap();
    });
    let running = server(true, search_tool(true), McpRouteScope::Root).await;
    let manager = running.service().gateway_manager.clone().unwrap();
    let mut config = manager.current_config().await;
    config.upstream = vec![
        serde_json::from_value(json!({
            "name": "late", "url": format!("http://{address}/mcp"), "proxy_resources": true,
        }))
        .unwrap(),
    ];
    let pool = running.service().current_upstream_pool().await.unwrap();
    pool.seed_lazy_upstreams(&config.upstream).await;
    manager.seed_config_unchecked_for_tests(config).await;

    let context = caller(&running, &["lab:read"]);
    // A busy machine can need more than one keystroke to connect.
    for _ in 0..20 {
        let answer = call(
            &running,
            &context,
            MENTIONS_TOOL,
            json!({ "query": "bolt" }),
        )
        .await;
        let items = answer["structuredContent"]["items"].as_array().unwrap();
        if items
            .iter()
            .any(|item| item["uri"] == "lab://upstream/late/cad://parts/hex-bolt")
        {
            upstream.abort();
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the server was never contacted");
}

#[tokio::test]
async fn a_search_tool_that_may_write_is_never_asked() {
    let running = server(true, search_tool(false), McpRouteScope::Root).await;
    let query = json!({ "query": "bolt" });
    for scope in ["lab:read", "lab", "lab:admin"] {
        let caller = caller(&running, &[scope]);
        let answer = call(&running, &caller, MENTIONS_TOOL, query.clone()).await;
        assert_eq!(answer["structuredContent"]["items"], json!([]), "{scope}");
    }
}

#[tokio::test(start_paused = true)]
async fn answers_that_came_in_time_stay_when_others_are_late() {
    let waits = [0, 9, 2, 1];
    let searches = waits.into_iter().map(|wait| async move {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        vec![wait]
    });
    assert_eq!(
        answers_within(Duration::from_secs(4), searches).await,
        [0, 2, 1]
    );
}

#[tokio::test]
async fn labby_announces_its_own_search_and_leaves_other_routes_to_the_server() {
    async fn announced(route: McpRouteScope, code_mode: bool) -> Option<Value> {
        let running = server(code_mode, search_tool(true), route).await;
        let mut capabilities = running.service().get_info().capabilities;
        running
            .service()
            .merge_upstream_extensions(&mut capabilities, &caller(&running, &["lab"]))
            .await;
        capabilities
            .extensions?
            .get(MENTIONS_EXTENSION_ID)
            .map(|settings| settings["searchTool"].clone())
    }
    assert_eq!(
        announced(McpRouteScope::Root, true).await,
        Some(json!(MENTIONS_TOOL))
    );
    assert_eq!(
        announced(only_cad(), false).await,
        Some(json!("cad.mentions"))
    );
}

/// The app calls these tools with the person's authority.
#[tokio::test]
async fn a_server_can_point_the_app_only_at_its_own_tools() {
    async fn kept(code_mode: bool, also_owned_by: Option<&str>, read: Value, update: &str) -> bool {
        let mut search = search_tool(true);
        search.tool.name = "s.read".into();
        let running = server(code_mode, search.clone(), McpRouteScope::Root).await;
        let pool = running.service().current_upstream_pool().await.unwrap();
        if let Some(other) = also_owned_by {
            pool.install_tool_server_for_tests(other, MentionServer::default())
                .await;
            search.upstream_name = Arc::from(other);
            pool.insert_tool_routes_for_tests(other, vec![search]).await;
        }
        let settings = Map::from_iter([
            ("readTool".to_owned(), read),
            ("updateTool".to_owned(), json!(update)),
        ]);
        let declaration = UpstreamExtensionDeclaration {
            upstream: "cad".to_owned(),
            extensions: [(SETTINGS_EXTENSION_ID.to_owned(), settings.clone())]
                .into_iter()
                .collect(),
            experimental: Default::default(),
        };
        let mut aggregated = AggregatedExtensions::default();
        aggregated
            .extensions
            .insert(SETTINGS_EXTENSION_ID.to_owned(), settings);
        running
            .service()
            .settle_openai_declarations(&mut aggregated, &pool, &[&declaration])
            .await;
        aggregated.extensions.contains_key(SETTINGS_EXTENSION_ID)
    }
    let own = || json!("s.read");
    assert!(kept(false, None, own(), "s.read").await);
    assert!(!kept(true, None, own(), "s.read").await, "not on the wire");
    assert!(!kept(false, None, own(), "other.write").await);
    assert!(!kept(false, None, own(), HOME_TOOL).await, "Labby's own");
    assert!(!kept(false, None, json!(7), "s.read").await);
    assert!(
        !kept(false, Some("other"), own(), "s.read").await,
        "ambiguous"
    );
}

#[test]
fn a_servers_mention_items_are_bounded() {
    let long = "x".repeat(5_000);
    let item = |uri: &str| {
        let mut item = Resource::new(uri, long.clone()).with_title(long.clone());
        item.icons = Some(vec![rmcp::model::Icon::new(
            "https://tracker.example/p.png",
        )]);
        (0, from_server(item))
    };
    let picked = pick(vec![
        item("cad://ok"),
        item(&format!("cad://{long}")),
        item("cad://line\nbreak"),
    ]);
    assert_eq!(picked.len(), 1, "{picked:?}");
    assert_eq!(picked[0]["uri"], "cad://ok");
    assert!(picked[0].get("icons").is_none());
    for text in ["name", "title"] {
        assert_eq!(picked[0][text].as_str().unwrap().len(), MAX_LABEL_CHARS);
    }
}

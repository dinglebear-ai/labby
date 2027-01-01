use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use labby_codemode::A2uiSurface;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities,
    ListResourcesResult, ListToolsResult, NumberOrString, PaginatedRequestParams,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, RequestMetaObject,
    Resource, ResourceContents, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RunningService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};

use super::{A2UI_EXTENSION_ID, Renderer, catalogs, data_message, layout_messages, replacing};
use crate::dispatch::gateway::manager::GatewayRuntimeHandle;
use crate::dispatch::upstream::pool::UpstreamPool;
use crate::mcp::route_scope::McpRouteScope;
use crate::mcp::server::LabMcpServer;

fn capabilities(value: Value) -> ClientCapabilities {
    serde_json::from_value(value).unwrap()
}

fn drawing(catalogs: Value) -> Value {
    json!({ "rendererCapabilities": { "1.0": { "supportedCatalogIds": catalogs } } })
}

#[test]
fn a_renderer_is_read_from_the_request_before_the_session() {
    let request = capabilities(json!({ "extensions": { "org.a2ui/ui": drawing(json!(["a"])) } }));
    let older = drawing(json!(["b"]));
    let session = capabilities(json!({ "extensions": { "org.a2ui/ui": drawing(json!(["c"])) } }));
    let older_session = capabilities(json!({ "a2ui": drawing(json!(["d"])) }));
    for (request, older, session, drawn) in [
        (Some(&request), Some(&older), Some(&session), "a"),
        (None, Some(&older), Some(&session), "b"),
        (None, None, Some(&session), "c"),
        (None, None, Some(&older_session), "d"),
    ] {
        let renderer = Renderer::declared(request, older, session).unwrap();
        assert!(renderer.draws([drawn]), "{drawn}: {renderer:?}");
        assert!(!renderer.draws([drawn, "e"]), "{drawn}");
    }
}

#[test]
fn a_client_that_says_nothing_or_no_catalog_draws_none() {
    assert_eq!(Renderer::declared(None, None, None), None);
    let plain = capabilities(json!({}));
    let session = capabilities(json!({ "extensions": { "org.a2ui/ui": drawing(json!(["c"])) } }));
    // What a request says about itself replaces what the session said.
    assert_eq!(Renderer::declared(Some(&plain), None, Some(&session)), None);
    let bare = capabilities(json!({ "extensions": { "org.a2ui/ui": {} } }));
    let renderer = Renderer::declared(Some(&bare), None, None).unwrap();
    assert!(!renderer.draws(["c"]));
    let other = capabilities(json!({ "extensions": { "org.a2ui/ui": {
        "rendererCapabilities": { "2.0": { "supportedCatalogIds": ["c"] } } } } }));
    assert!(
        !Renderer::declared(Some(&other), None, None)
            .unwrap()
            .draws(["c"])
    );
}

#[test]
fn an_inline_catalog_counts_as_drawn() {
    let inline = capabilities(json!({ "extensions": { "org.a2ui/ui": {
        "rendererCapabilities": { "1.0": {
            "supportedCatalogIds": [], "inlineCatalogs": [{ "catalogId": "own" }] } } } } }));
    assert!(
        Renderer::declared(Some(&inline), None, None)
            .unwrap()
            .draws(["own"])
    );
}

#[test]
fn every_catalog_in_the_messages_counts() {
    let messages = [
        json!({ "createSurface": { "surfaceId": "s", "catalogId": "a",
            "components": [{ "id": "root", "@catalogId": "b" }] } }),
        json!({ "updateComponents": { "surfaceId": "s",
            "components": [{ "id": "x", "@catalogId": "c" }, { "id": "y",
                "text": [{ "@call": "shout", "catalogId": "d", "args": {} }] }] } }),
    ];
    assert_eq!(
        catalogs(&messages).into_iter().collect::<Vec<_>>(),
        ["a", "b", "c", "d"]
    );
}

#[test]
fn a_layout_is_all_its_texts_without_function_calls() {
    let create = json!({ "createSurface": { "surfaceId": "s" } });
    let fill = json!({ "updateDataModel": { "surfaceId": "s", "value": {} } });
    let call = json!({ "callRendererFunction": { "callFunction": { "@call": "openUrl" } } });
    let text = |messages: Value| ResourceContents::text(messages.to_string(), LAYOUT);
    let blob = ResourceContents::blob("AA==", LAYOUT);
    assert_eq!(
        layout_messages(&[
            blob.clone(),
            text(json!([create, call])),
            text(json!([fill]))
        ]),
        Ok(vec![create, fill])
    );
    assert!(layout_messages(&[blob]).is_err());
    assert!(layout_messages(&[text(json!({}))]).is_err());
}

#[test]
fn a_surface_replaces_one_with_the_same_id() {
    let create = json!({ "createSurface": { "surfaceId": "s" } });
    let fill = json!({ "updateDataModel": { "surfaceId": "s", "value": {} } });
    assert_eq!(
        replacing(vec![create.clone(), fill.clone()]),
        [
            json!({ "version": "1.0", "deleteSurface": { "surfaceId": "s" } }),
            create,
            fill
        ]
    );
}

#[test]
fn a_calls_data_fills_the_one_surface_of_its_layout() {
    let create = |id: &str| json!({ "createSurface": { "surfaceId": id } });
    let surface = |messages: Vec<Value>, named: Option<&str>| A2uiSurface {
        layouts: vec!["a2ui://layout".to_owned()],
        messages,
        data: Some(json!({ "n": 1 })),
        data_surface: named.map(str::to_owned),
        upstream: Some("cards".to_owned()),
    };
    let target = |surface: &A2uiSurface, layout: &[Value]| {
        data_message(surface, layout).map(|message| {
            message["updateDataModel"]["surfaceId"]
                .as_str()
                .unwrap()
                .to_owned()
        })
    };
    let plain = surface(vec![], None);
    assert_eq!(target(&plain, &[create("s")]).as_deref(), Some("s"));
    // With two surfaces nobody knows which, unless the tool says so.
    assert_eq!(target(&plain, &[create("s"), create("t")]), None);
    let named = surface(vec![], Some("t"));
    assert_eq!(
        target(&named, &[create("s"), create("t")]).as_deref(),
        Some("t")
    );
    // A call that sets the data itself has the last word.
    let explicit = surface(
        vec![json!({ "updateDataModel": { "surfaceId": "s", "value": {} } })],
        None,
    );
    assert_eq!(target(&explicit, &[create("s")]), None);
}

const BASIC: &str = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";
const LAYOUT: &str = "a2ui://cards/layout";
const WIDGET: &str = "ui://cards/widget";

/// A server whose tool `draw` draws a layout of its own, for a client that says
/// it draws A2UI.
#[derive(Clone)]
struct Cards {
    tools: &'static [&'static str],
    /// The surface in its layout.
    surface: &'static str,
    /// Whether it says that it uses A2UI.
    declares: bool,
    /// The name and the metadata of each call.
    seen: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Cards {
    fn with(tools: &'static [&'static str]) -> Self {
        Self {
            tools,
            surface: "card",
            declares: true,
            seen: Arc::default(),
        }
    }

    fn last(&self) -> (String, Value) {
        self.seen.lock().unwrap().pop().unwrap()
    }
}

fn layout(surface: &str) -> Value {
    json!([{ "version": "1.0", "createSurface": {
        "surfaceId": surface, "catalogId": "urn:cards",
        "components": [{ "id": "root", "component": "Card" }],
    }}])
}

impl ServerHandler for Cards {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .build();
        let settings = json!({ "agentCapabilities": { "1.0": {
            "supportedCatalogIds": ["urn:cards"], "acceptsInlineCatalogs": true,
        }}});
        capabilities.extensions = self.declares.then(|| {
            [(
                A2UI_EXTENSION_ID.to_owned(),
                settings.as_object().unwrap().clone(),
            )]
            .into_iter()
            .collect()
        });
        ServerConfig::new(capabilities)
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tool = |name: &&str| -> Tool {
            let meta = match *name {
                "draw" => json!({
                    A2UI_EXTENSION_ID: { "resourceUri": LAYOUT },
                    "ui": { "resourceUri": WIDGET },
                }),
                "send" => json!({ A2UI_EXTENSION_ID: { "visibility": ["app"] } }),
                _ => json!({}),
            };
            serde_json::from_value(json!({
                "name": name, "inputSchema": { "type": "object" },
                "annotations": { "readOnlyHint": true }, "_meta": meta,
            }))
            .unwrap()
        };
        Ok(ListToolsResult::with_all_items(
            self.tools.iter().map(tool).collect(),
        ))
    }

    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(vec![Resource::new(
            LAYOUT, "layout",
        )]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        Ok(ReadResourceResult::new(vec![
            ResourceContents::text(layout(self.surface).to_string(), request.uri)
                .with_mime_type("application/a2ui+json"),
        ])
        .into())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.seen
            .lock()
            .unwrap()
            .push((request.name.to_string(), json!(context.meta)));
        let draws = context
            .meta
            .client_capabilities()
            .and_then(|client| client.extensions)
            .is_some_and(|extensions| extensions.contains_key(A2UI_EXTENSION_ID));
        let filler = request
            .arguments
            .and_then(|arguments| arguments.get("filler")?.as_u64())
            .map(|bytes| {
                json!({ "version": "1.0", "updateDataModel": { "surfaceId": "card",
                    "value": "x".repeat(usize::try_from(bytes).unwrap()) } })
            });
        let surface = if draws {
            json!({ "messages": filler.into_iter().collect::<Vec<_>>() })
        } else {
            json!({ "resourceUri": [] })
        };
        let result: CallToolResult = serde_json::from_value(json!({
            "content": [{ "type": "text", "text": "A card" }],
            "structuredContent": { "n": 1 },
            "_meta": { A2UI_EXTENSION_ID: surface },
        }))
        .unwrap();
        Ok(result.into())
    }
}

/// Labby in front of [`Cards`], whose UI the operator trusts or not.
async fn labby(trusted: bool) -> RunningService<RoleServer, LabMcpServer> {
    labby_with(&[("cards", Cards::with(&["draw"]), trusted)], false).await
}

/// Labby in front of `servers`, each with its name and whether its UI is trusted.
async fn labby_with(
    servers: &[(&str, Cards, bool)],
    code_mode: bool,
) -> RunningService<RoleServer, LabMcpServer> {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    };
    let mut upstreams = Vec::new();
    for (name, server, trusted) in servers {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = server.clone();
        let service = StreamableHttpService::new(
            move || Ok(server.clone()),
            Arc::new(NeverSessionManager::default()),
            StreamableHttpServerConfig::default().with_allowed_hosts(vec![address.to_string()]),
        );
        tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
                .await
                .unwrap();
        });
        upstreams.push(
            serde_json::from_value::<crate::config::UpstreamConfig>(json!({
                "name": name, "url": format!("http://{address}/mcp"),
                "proxy_resources": true, "proxy_apps": trusted,
            }))
            .unwrap(),
        );
    }
    let pool = Arc::new(UpstreamPool::new());
    pool.seed_lazy_upstreams(&upstreams).await;
    let runtime = GatewayRuntimeHandle::default();
    runtime.swap(Some(pool)).await;
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            std::path::PathBuf::from("config.toml"),
            runtime,
        )
        .with_code_mode_runner_spawn(
            crate::dispatch::gateway::config_store::test_labby_runner_spawn(),
        ),
    );
    let mut config = crate::config::LabConfig::default();
    config.code_mode.enabled = code_mode;
    config.code_mode.mcp_ui_enabled = true;
    config.gateway.mcp_list_warm_timeout_ms = Some(5000);
    config.upstream = upstreams;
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
    let (transport, _client) = tokio::io::duplex(1024 * 1024);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    // Listing connects the server.
    let context = client(&running, None);
    running
        .service()
        .list_tools_impl(None, context)
        .await
        .unwrap();
    let context = client(&running, None);
    running
        .service()
        .list_resources_impl(None, context)
        .await
        .unwrap();
    running
}

/// A request of an administrator whose client draws `catalogs`.
fn client(
    running: &RunningService<RoleServer, LabMcpServer>,
    catalogs: Option<Value>,
) -> RequestContext<RoleServer> {
    let mut context = RequestContext::new(NumberOrString::Number(1), running.peer().clone());
    let (mut parts, ()) = axum::http::Request::new(()).into_parts();
    parts
        .extensions
        .insert(labby_auth::auth_context::AuthContext {
            sub: "admin".to_owned(),
            actor_key: None,
            scopes: vec!["lab:admin".to_owned()],
            issuer: "https://lab.example.com".to_owned(),
            via_session: true,
            csrf_token: None,
            email: None,
        });
    context.extensions.insert(parts);
    context.meta = RequestMetaObject::new();
    let extensions = catalogs.map_or_else(
        || json!({}),
        |catalogs| json!({ A2UI_EXTENSION_ID: drawing(catalogs) }),
    );
    context
        .meta
        .set_client_capabilities(capabilities(json!({ "extensions": extensions })));
    context
}

async fn called(
    running: &RunningService<RoleServer, LabMcpServer>,
    call: Value,
    context: RequestContext<RoleServer>,
) -> Value {
    // The server handler puts the metadata that rmcp took off back on the call.
    let mut request: CallToolRequestParams = serde_json::from_value(call).unwrap();
    let meta = request.meta.get_or_insert_default();
    meta.0.0.extend(context.meta.0.0.clone());
    let response = running
        .service()
        .boxed_call_tool_response_impl(request, context)
        .await
        .unwrap();
    let CallToolResponse::Complete(result) = response else {
        panic!("the call is done");
    };
    json!(result)
}

#[tokio::test]
async fn labby_advertises_its_catalogs_and_those_of_trusted_servers() {
    for trusted in [true, false] {
        let running = labby(trusted).await;
        let context = client(&running, None);
        let discovered = running.service().discover(context).await.unwrap();
        let settings = &discovered.capabilities.extensions.unwrap()[A2UI_EXTENSION_ID];
        let offered = &settings["agentCapabilities"]["1.0"];
        let catalogs = offered["supportedCatalogIds"].as_array().unwrap();
        assert_eq!(catalogs[0], BASIC);
        assert_eq!(catalogs.contains(&json!("urn:cards")), trusted);
        // Labby itself takes no catalog from a client.
        assert_eq!(offered["acceptsInlineCatalogs"], false);
    }
}

#[tokio::test]
async fn a_servers_surface_reaches_the_client_only_when_trusted() {
    for trusted in [true, false] {
        let running = labby(trusted).await;
        let context = client(&running, Some(json!(["urn:cards"])));
        let result = called(
            &running,
            json!({ "name": "draw", "arguments": {} }),
            context,
        )
        .await;
        assert_eq!(result["content"][0]["text"], "A card", "{result}");
        let expected = if trusted {
            json!({ "messages": [] })
        } else {
            json!({ "resourceUri": [] })
        };
        assert_eq!(result["_meta"][A2UI_EXTENSION_ID], expected, "{result}");
    }
}

#[tokio::test]
async fn a_code_mode_run_carries_the_layout_and_the_calls_own_data() {
    let surface = A2uiSurface {
        layouts: vec![LAYOUT.to_owned()],
        messages: Vec::new(),
        data: Some(json!({ "n": 1 })),
        data_surface: None,
        upstream: Some("cards".to_owned()),
    };
    for (trusted, catalogs, drawn) in [
        (true, Some(json!(["urn:cards"])), true),
        (true, Some(json!([BASIC])), false),
        (true, None, false),
        (false, Some(json!(["urn:cards"])), false),
    ] {
        let running = labby(trusted).await;
        let context = client(&running, catalogs.clone());
        let mut result = CallToolResult::success(Vec::new());
        running
            .service()
            .attach_code_mode_surface(&mut result, &surface, "admin", &context)
            .await;
        let Some(meta) = result.meta else {
            assert!(!drawn, "trusted {trusted}, {catalogs:?}");
            continue;
        };
        assert!(drawn, "trusted {trusted}, {catalogs:?}");
        let a2ui = &meta.0[A2UI_EXTENSION_ID];
        assert!(a2ui.get("resourceUri").is_none());
        let messages = a2ui["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1], layout("card")[0]);
        assert_eq!(messages[2]["updateDataModel"]["value"], json!({ "n": 1 }));
    }
}

#[tokio::test]
async fn labbys_own_surface_goes_to_a_client_that_draws_it_and_its_text_to_the_others() {
    let running = labby(false).await;
    let call = json!({ "name": "a2ui", "arguments": { "action": "a2ui.show", "params": {
        "text": "Hello",
        "messages": [{ "version": "1.0", "createSurface": {
            "surfaceId": "main", "catalogId": BASIC,
            "components": [{ "id": "root", "component": "Text", "text": "Hello" }],
        }}],
    }}});
    for (catalogs, drawn) in [
        (Some(json!([BASIC])), true),
        (Some(json!(["urn:cards"])), false),
        (None, false),
    ] {
        let context = client(&running, catalogs);
        let result = called(&running, call.clone(), context).await;
        let data = &result["structuredContent"]["data"];
        assert_eq!(data["drawn"], drawn, "{result}");
        assert_eq!(data["text"], "Hello");
        assert!(data.get("messages").is_none());
        let messages = result.pointer("/_meta/org.a2ui~1ui/messages");
        assert_eq!(messages.is_some(), drawn, "{result}");
    }
}

/// The tools that `context`'s client gets, by name, with their metadata. The
/// contract behind its change notices must agree on both.
async fn listed_metadata(
    running: &RunningService<RoleServer, LabMcpServer>,
    context: RequestContext<RoleServer>,
) -> BTreeMap<String, Value> {
    let metadata = |tools: Vec<Tool>| {
        let named = |tool: Tool| (tool.name.to_string(), json!(tool.meta));
        tools.into_iter().map(named).collect::<BTreeMap<_, _>>()
    };
    let server = running.service();
    let contract = server.peer_contract_for_request(&context);
    let listed = server.list_tools_impl(None, context).await.unwrap();
    let listed = metadata(listed.tools);
    assert_eq!(metadata(contract.visible_tool_descriptors().await), listed);
    listed
}

async fn listed(
    running: &RunningService<RoleServer, LabMcpServer>,
    context: RequestContext<RoleServer>,
) -> Vec<String> {
    listed_metadata(running, context)
        .await
        .into_keys()
        .collect()
}

/// Else a client would read the layout, which can be a trusted server's, and fill
/// it with what the other server answers.
#[tokio::test]
async fn a_tool_names_its_layout_only_when_its_server_is_trusted() {
    for trusted in [true, false] {
        let running = labby(trusted).await;
        let context = client(&running, Some(json!(["urn:cards"])));
        let tools = listed_metadata(&running, context).await;
        let meta = &tools["draw"];
        let named = meta.pointer("/org.a2ui~1ui/resourceUri");
        assert_eq!(named.is_some(), trusted, "{meta}");
        // A widget is refused when the client reads it.
        assert_eq!(meta["ui"]["resourceUri"], WIDGET, "{meta}");
    }
}

/// A request that carries what a person entered on a surface.
fn entered(call: &str) -> Value {
    json!({ "name": call, "arguments": {}, "_meta": {
        "org.a2ui/rendererDataModel": { "surfaces": { "card": { "pin": "1234" } } },
    }})
}

#[tokio::test]
async fn what_a_person_does_on_a_surface_reaches_the_one_server_that_draws() {
    let cards = Cards::with(&["draw", "a2ui_action", "send"]);
    let plain = Cards::with(&["plain"]);
    let running = labby_with(
        &[
            ("cards", cards.clone(), true),
            ("plain", plain.clone(), false),
        ],
        false,
    )
    .await;
    let drawing = || client(&running, Some(json!(["urn:cards"])));
    let names = listed(&running, drawing()).await;
    for name in ["draw", "a2ui_action", "send", "plain"] {
        assert!(names.iter().any(|found| found == name), "{name}: {names:?}");
    }
    // Nobody else can use the tools that only a surface calls.
    let names = listed(&running, client(&running, None)).await;
    for name in ["a2ui_action", "send"] {
        assert!(
            !names.iter().any(|found| found == name),
            "{name}: {names:?}"
        );
    }
    assert!(names.iter().any(|found| found == "draw"), "{names:?}");

    let result = called(&running, entered("a2ui_action"), drawing()).await;
    assert_ne!(result["isError"], true, "{result}");
    let (name, meta) = cards.last();
    assert_eq!(name, "a2ui_action");
    assert!(meta.to_string().contains("1234"), "{meta}");
    // The data goes along with every call, and the other server has no part in it.
    let result = called(&running, entered("plain"), drawing()).await;
    assert_ne!(result["isError"], true, "{result}");
    let (_, meta) = plain.last();
    assert!(!meta.to_string().contains("1234"), "{meta}");
}

#[tokio::test]
async fn with_two_servers_that_draw_no_event_goes_to_a_guess() {
    let cards = Cards::with(&["draw", "a2ui_action"]);
    // It draws without a word about it up front, which the extension allows.
    let forms = Cards {
        declares: false,
        ..Cards::with(&["fill"])
    };
    let running = labby_with(
        &[
            ("cards", cards.clone(), true),
            ("forms", forms.clone(), true),
        ],
        false,
    )
    .await;
    let drawing = || client(&running, Some(json!(["urn:cards"])));
    let names = listed(&running, drawing()).await;
    assert!(names.iter().any(|found| found == "draw"), "{names:?}");
    assert!(
        !names.iter().any(|found| found == "a2ui_action"),
        "{names:?}"
    );

    let result = called(&running, entered("a2ui_action"), drawing()).await;
    assert_eq!(result["isError"], true, "{result}");
    assert!(result.to_string().contains("forbidden"), "{result}");
    assert_eq!(cards.seen.lock().unwrap().len(), 0);
    let result = called(&running, entered("fill"), drawing()).await;
    assert_ne!(result["isError"], true, "{result}");
    let (_, meta) = forms.last();
    assert!(!meta.to_string().contains("1234"), "{meta}");
}

#[tokio::test]
async fn a_code_mode_run_draws_the_surface_or_keeps_the_widget() {
    let cards = Cards::with(&["draw"]);
    let running = labby_with(&[("cards", cards.clone(), true)], true).await;
    let run = |filler: u64| {
        json!({ "name": "codemode", "arguments": {
            "code": format!("async () => await callTool('cards::draw', {{ filler: {filler} }})"),
        }})
    };
    let drawn = called(
        &running,
        run(1),
        client(&running, Some(json!(["urn:cards"]))),
    )
    .await;
    assert_ne!(drawn["isError"], true, "{drawn}");
    let messages = drawn["_meta"][A2UI_EXTENSION_ID]["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("no surface: {drawn}"));
    assert!(messages.contains(&layout("card")[0]), "{messages:?}");
    assert!(drawn["_meta"].get("ui").is_none(), "{drawn}");

    // A big surface is no part of what the model reads.
    let big = called(
        &running,
        run(200_000),
        client(&running, Some(json!(["urn:cards"]))),
    )
    .await;
    assert!(
        big["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("A card")
    );
    assert!(big["_meta"][A2UI_EXTENSION_ID]["messages"].is_array());

    for catalogs in [Some(json!([BASIC])), None] {
        let kept = called(&running, run(1), client(&running, catalogs.clone())).await;
        assert_ne!(kept["isError"], true, "{kept}");
        assert!(kept["_meta"].get(A2UI_EXTENSION_ID).is_none(), "{kept}");
        assert!(kept["_meta"].get("ui").is_some(), "{catalogs:?}: {kept}");
    }
}

#[tokio::test]
async fn a_layout_is_read_from_the_server_whose_call_drew_it() {
    let forms = Cards {
        surface: "form",
        ..Cards::with(&["draw"])
    };
    let running = labby_with(
        &[
            ("cards", Cards::with(&["draw"]), true),
            ("forms", forms, true),
        ],
        false,
    )
    .await;
    for (upstream, surface) in [("cards", "card"), ("forms", "form")] {
        let drawn = A2uiSurface {
            layouts: vec![LAYOUT.to_owned()],
            upstream: Some(upstream.to_owned()),
            ..Default::default()
        };
        let context = client(&running, Some(json!(["urn:cards"])));
        let mut result = CallToolResult::success(Vec::new());
        running
            .service()
            .attach_code_mode_surface(&mut result, &drawn, "admin", &context)
            .await;
        let meta = json!(result.meta);
        assert_eq!(
            meta[A2UI_EXTENSION_ID]["messages"][1],
            layout(surface)[0],
            "{upstream}: {meta}"
        );
    }
}

#[tokio::test]
async fn a_call_can_fill_a_surface_that_is_there_already() {
    let running = labby(true).await;
    for (named, messages) in [(Some("card"), 1), (None, 0)] {
        let drawn = A2uiSurface {
            data: Some(json!({ "n": 1 })),
            data_surface: named.map(str::to_owned),
            upstream: Some("cards".to_owned()),
            ..Default::default()
        };
        let context = client(&running, None);
        let sent = running
            .service()
            .surface_messages(&drawn, "admin", &context)
            .await
            .unwrap();
        assert_eq!(sent.len(), messages, "{sent:?}");
    }
}

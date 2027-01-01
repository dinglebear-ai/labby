//! Which callers may use an upstream that runs with the installation's own
//! access, through each way into the root MCP route.
use super::{
    UpstreamPool, code_mode_manager_with_test_runner, completion_test_registry,
    fixture_upstream_config, scoped_context, test_server,
};
use crate::mcp::route_scope::McpRouteScope;
use crate::mcp::server::LabMcpServer;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, GetPromptRequestParams,
    GetPromptResult, ListPromptsResult, ListResourcesResult, ListToolsResult,
    PaginatedRequestParams, Prompt, PromptMessage, ReadResourceRequestParams, ReadResourceResult,
    Resource, ResourceContents, Role, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::{RequestContext, RunningService};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;

/// Reached with a header the installation supplies, not shared.
const KEPT: &str = "kept";
/// The same, but shared with everyone who may sign in.
const LENT: &str = "lent";
/// Reached without any credential.
const OPEN: &str = "open";

/// One tool, resource and prompt, each named after the upstream.
#[derive(Clone)]
struct Named(&'static str);

impl ServerHandler for Named {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .enable_completions()
                .build(),
        )
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let schema = json!({"type": "object"}).as_object().unwrap().clone();
        Ok(ListToolsResult::with_all_items(vec![
            Tool::new(
                format!("{}_tool", self.0),
                "Answers",
                Arc::new(schema.clone()),
            )
            .with_annotations(ToolAnnotations::new().read_only(true)),
            Tool::new(format!("{}_change", self.0), "Changes", Arc::new(schema)),
        ]))
    }

    async fn call_tool(
        &self,
        _: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        Ok(
            CallToolResult::success(vec![ContentBlock::text(format!("{}-answered", self.0))])
                .into(),
        )
    }

    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(vec![Resource::new(
            format!("note://{}/note", self.0),
            format!("{}-note", self.0),
        )]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, ErrorData> {
        Ok(ReadResourceResult::new(vec![ResourceContents::text(
            format!("{}-answered", self.0),
            request.uri,
        )])
        .into())
    }

    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        Ok(ListPromptsResult::with_all_items(vec![Prompt::new(
            format!("{}_prompt", self.0),
            Some("Asks"),
            None,
        )]))
    }

    async fn get_prompt(
        &self,
        _: GetPromptRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::GetPromptResponse, ErrorData> {
        Ok(GetPromptResult::new(vec![PromptMessage::new_text(
            Role::User,
            format!("{}-answered", self.0),
        )])
        .into())
    }

    async fn complete(
        &self,
        _: rmcp::model::CompleteRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CompleteResult, ErrorData> {
        Ok(completion(self.0))
    }
}

/// Answers a completion with the upstream's name.
fn completion(name: &str) -> rmcp::model::CompleteResult {
    rmcp::model::CompleteResult::new(
        rmcp::model::CompletionInfo::new(vec![format!("{name}-answered")]).unwrap(),
    )
}

async fn serve(name: &'static str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = StreamableHttpService::new(
        move || Ok(Named(name)),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default().with_allowed_hosts(vec![address.to_string()]),
    );
    tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
            .await
            .unwrap();
    });
    format!("http://{address}/mcp")
}

pub(super) struct Gateway {
    pub(super) running: RunningService<RoleServer, LabMcpServer>,
    manager: Arc<crate::dispatch::gateway::manager::GatewayManager>,
    _client: tokio::io::DuplexStream,
}

pub(super) async fn gateway(code_mode: bool, route: McpRouteScope) -> Gateway {
    gateway_with(completion_test_registry(), code_mode, route).await
}

async fn gateway_with(
    registry: crate::registry::ToolRegistry,
    code_mode: bool,
    route: McpRouteScope,
) -> Gateway {
    let gateway = cold_gateway(registry, code_mode, route).await;
    // Connect every upstream first, as a gateway in use would have, so that a
    // missing entry below is never an upstream that was not connected yet.
    let service = gateway.running.service();
    service
        .list_tools(None, gateway.context(None))
        .await
        .unwrap();
    service
        .list_resources(None, gateway.context(None))
        .await
        .unwrap();
    service
        .list_prompts(None, gateway.context(None))
        .await
        .unwrap();
    gateway
}

/// A gateway that has not contacted any upstream yet.
async fn cold_gateway(
    registry: crate::registry::ToolRegistry,
    code_mode: bool,
    route: McpRouteScope,
) -> Gateway {
    let mut upstreams = Vec::new();
    for name in [KEPT, LENT, OPEN] {
        let mut upstream = fixture_upstream_config(name);
        upstream.url = Some(serve(name).await);
        upstream.proxy_prompts = true;
        if name != OPEN {
            upstream.headers = [("X-Installation".to_owned(), "yes".to_owned())].into();
        }
        upstream.share_with_members = name == LENT;
        upstreams.push(upstream);
    }
    let pool = Arc::new(UpstreamPool::new());
    pool.seed_lazy_upstreams(&upstreams).await;
    let manager = code_mode_manager_with_test_runner(code_mode, upstreams, Some(pool)).await;
    let server = test_server(registry, Some(Arc::clone(&manager)), route);
    let (transport, client) = tokio::io::duplex(1024 * 1024);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    Gateway {
        running,
        manager,
        _client: client,
    }
}

impl Gateway {
    /// `None` is a caller without an `AuthContext`, as on local stdio.
    pub(super) fn context(&self, scopes: Option<&[&str]>) -> RequestContext<RoleServer> {
        let peer = self.running.peer().clone();
        match scopes {
            Some(scopes) => scoped_context(peer, scopes),
            None => super::request_context_with_peer(peer),
        }
    }

    async fn call(&self, scopes: Option<&[&str]>, tool: &str, arguments: Value) -> String {
        let request = CallToolRequestParams::new(tool.to_owned())
            .with_arguments(arguments.as_object().unwrap().clone());
        let answer = Box::pin(
            self.running
                .service()
                .call_tool(request, self.context(scopes)),
        )
        .await;
        format!("{answer:?}")
    }

    async fn code(&self, scopes: Option<&[&str]>, tool: &str, code: &str) -> String {
        let request = CallToolRequestParams::new(tool.to_owned())
            .with_arguments(json!({ "code": code }).as_object().unwrap().clone());
        let answer = Box::pin(
            self.running
                .service()
                .call_tool(request, self.context(scopes)),
        )
        .await;
        let CallToolResponse::Complete(answer) = answer.unwrap() else {
            panic!("a short run completes at once");
        };
        assert_ne!(answer.is_error, Some(true), "{answer:?}");
        answer.structured_content.unwrap()["result"].to_string()
    }

    /// The upstreams whose name appears in each listing and which answer a
    /// direct use, by way in.
    async fn reach(&self, scopes: Option<&[&str]>) -> Vec<(&'static str, BTreeSet<&'static str>)> {
        let service = self.running.service();
        let named = |text: &str, suffix: &str| {
            [KEPT, LENT, OPEN]
                .into_iter()
                .filter(|name| text.contains(&format!("{name}{suffix}")))
                .collect::<BTreeSet<_>>()
        };
        let tools = service.list_tools(None, self.context(scopes)).await;
        let resources = service
            .list_resources(None, self.context(scopes))
            .await
            .unwrap();
        let prompts = service
            .list_prompts(None, self.context(scopes))
            .await
            .unwrap();
        let mut called = String::new();
        for name in [KEPT, LENT, OPEN] {
            called += &self.call(scopes, &format!("{name}_tool"), json!({})).await;
        }
        // Resource addresses come from an administrator's listing: knowing one
        // must not be enough to read it.
        let addresses = service
            .list_resources(None, self.context(None))
            .await
            .unwrap()
            .resources;
        let mut read = String::new();
        for name in [KEPT, LENT, OPEN] {
            let uri = addresses
                .iter()
                .map(|resource| resource.uri.clone())
                .find(|uri| uri.contains(&format!("{name}/note")))
                .unwrap_or_else(|| panic!("no resource of {name} in {addresses:?}"));
            let answer = service
                .read_resource(ReadResourceRequestParams::new(uri), self.context(scopes))
                .await;
            read += &format!("{answer:?}");
        }
        let names = service
            .list_prompts(None, self.context(None))
            .await
            .unwrap()
            .prompts;
        let mut asked = String::new();
        let mut completed = String::new();
        for name in [KEPT, LENT, OPEN] {
            let prompt = names
                .iter()
                .map(|prompt| prompt.name.clone())
                .find(|prompt| prompt.contains(&format!("{name}_prompt")))
                .unwrap_or_else(|| panic!("no prompt of {name} in {names:?}"));
            let request = rmcp::model::CompleteRequestParams::new(
                rmcp::model::Reference::for_prompt(prompt.clone()),
                rmcp::model::ArgumentInfo::new("topic", "a"),
            );
            let answer = service.complete(request, self.context(scopes)).await;
            completed += &format!("{answer:?}");
            let answer = service
                .get_prompt(GetPromptRequestParams::new(prompt), self.context(scopes))
                .await;
            asked += &format!("{answer:?}");
        }
        vec![
            ("tools/list", named(&format!("{tools:?}"), "_tool")),
            ("tools/call", named(&called, "-answered")),
            ("resources/list", named(&format!("{resources:?}"), "/note")),
            ("resources/read", named(&read, "-answered")),
            ("prompts/list", named(&format!("{prompts:?}"), "_prompt")),
            ("prompts/get", named(&asked, "-answered")),
            ("completion/complete", named(&completed, "-answered")),
        ]
    }
}

fn everywhere(names: &[&'static str]) -> Vec<(&'static str, BTreeSet<&'static str>)> {
    [
        "tools/list",
        "tools/call",
        "resources/list",
        "resources/read",
        "prompts/list",
        "prompts/get",
        "completion/complete",
    ]
    .into_iter()
    .map(|way| (way, names.iter().copied().collect()))
    .collect()
}

#[tokio::test]
async fn a_member_uses_only_upstreams_that_are_shared_or_need_no_installation_access() {
    let gateway = gateway(false, McpRouteScope::Root).await;
    assert_eq!(
        gateway.reach(Some(&["lab"])).await,
        everywhere(&[LENT, OPEN])
    );
}

/// A single-user installation: the operator's token carries `lab:admin`, and
/// local stdio and an open loopback listener carry no `AuthContext`.
#[tokio::test]
async fn the_operator_keeps_every_upstream() {
    let gateway = gateway(false, McpRouteScope::Root).await;
    let all = everywhere(&[KEPT, LENT, OPEN]);
    assert_eq!(gateway.reach(None).await, all);
    assert_eq!(gateway.reach(Some(&["lab:admin"])).await, all);
}

/// Naming an upstream in a protected route is an administrator's explicit
/// choice, so it reaches everyone that route admits.
#[tokio::test]
async fn a_protected_route_lends_the_upstreams_it_names() {
    let route = McpRouteScope::protected_subset("team", [KEPT], Vec::<String>::new(), false);
    let gateway = gateway(false, route).await;
    let service = gateway.running.service();
    let member: Option<&[&str]> = Some(&["lab"]);
    let tools = service
        .list_tools(None, gateway.context(member))
        .await
        .unwrap();
    assert!(format!("{tools:?}").contains("kept_tool"), "{tools:?}");
    let answer = gateway.call(member, "kept_tool", json!({})).await;
    assert!(answer.contains("kept-answered"), "{answer}");
    let answer = gateway.call(member, "lent_tool", json!({})).await;
    assert!(!answer.contains("lent-answered"), "{answer}");
}

/// The upstreams stay connected here, so only who may use them changes.
#[tokio::test]
async fn sharing_and_ending_it_count_from_the_next_request() {
    let gateway = gateway(false, McpRouteScope::Root).await;
    let member: Option<&[&str]> = Some(&["lab"]);
    let listed = || async {
        let tools = gateway
            .running
            .service()
            .list_tools(None, gateway.context(member))
            .await
            .unwrap();
        ["kept_tool", "lent_tool"].map(|name| tools.tools.iter().any(|tool| tool.name == name))
    };
    assert_eq!(listed().await, [false, true]);
    let answer = gateway.call(member, "lent_tool", json!({})).await;
    assert!(answer.contains("lent-answered"), "{answer}");

    // A subscription that this member opened now outlives the change.
    let view = gateway
        .running
        .service()
        .for_caller(&gateway.context(member).extensions)
        .await
        .into_owned();
    let mut subscription = view.peer_contract();
    let reaches = |contract: &crate::mcp::peer_contract::PeerContract| {
        [KEPT, LENT].map(|name| contract.route_scope.allows_upstream(name))
    };
    assert_eq!(reaches(&subscription), [false, true]);

    let mut config = gateway.manager.current_config().await;
    for upstream in &mut config.upstream {
        upstream.share_with_members = upstream.name == KEPT;
    }
    gateway
        .manager
        .seed_config_unchecked_for_tests(config)
        .await;

    assert_eq!(listed().await, [true, false]);
    let answer = gateway.call(member, "lent_tool", json!({})).await;
    assert!(!answer.contains("lent-answered"), "{answer}");
    subscription.refresh_member_scope().await;
    assert_eq!(reaches(&subscription), [true, false]);
}

/// Everything a Code Mode run can do with an upstream, tried for each one.
const EVERY_WAY: &str = r#"async () => {
  const names = ["kept", "lent", "open"];
  const reached = {};
  const note = async (way, name, attempt) => {
    try {
      const text = JSON.stringify(await attempt()) || "";
      if (text.includes(name + "-answered") || text.includes(name + "_tool")
        || text.includes(name + "_prompt") || text.includes(name + "/note")) {
        (reached[way] = reached[way] || []).push(name);
      }
    } catch (error) {}
  };
  for (const name of names) {
    await note("search", name, () => codemode.search({ query: name, limit: 20 }));
    await note("describe", name, () => codemode.describe(name + "." + name + "_tool"));
    await note("call", name, () => callTool(name + "::" + name + "_tool", {}));
    await note("listResources", name, () => codemode.listResources(name));
    await note("readResource", name, () => codemode.readResource("note://" + name + "/note"));
    await note("readListed", name, () => codemode.readResource("lab://upstream/" + name + "/note://" + name + "/note"));
    await note("getPrompt", name, () => codemode.getPrompt("prompt::" + name + "::" + name + "_prompt", {}));
  }
  return reached;
}"#;

#[tokio::test]
async fn a_code_mode_run_reaches_what_its_caller_does() {
    let gateway = gateway(true, McpRouteScope::Root).await;
    let read = |text: &str| serde_json::from_str::<Value>(text).unwrap();
    let admin = read(
        &gateway
            .code(Some(&["lab:admin"]), "codemode", EVERY_WAY)
            .await,
    );
    let member = read(&gateway.code(Some(&["lab"]), "codemode", EVERY_WAY).await);
    assert_eq!(
        read(&gateway.code(None, "codemode", EVERY_WAY).await),
        admin
    );
    for way in ["search", "describe", "call", "listResources", "getPrompt"] {
        assert_eq!(admin[way], json!([KEPT, LENT, OPEN]), "{way}: {admin}");
        assert_eq!(member[way], json!([LENT, OPEN]), "{way}: {member}");
    }
    assert!(
        !member.to_string().contains(KEPT),
        "no way in reaches it: {member}"
    );
    let reading = read(
        &gateway
            .code(Some(&["lab:read"]), "codemode_read", EVERY_WAY)
            .await,
    );
    assert!(!reading.to_string().contains(KEPT), "{reading}");
    assert_eq!(reading["call"], json!([LENT, OPEN]), "{reading}");
}

#[tokio::test]
async fn the_code_mode_tool_names_only_the_upstreams_its_caller_reaches() {
    let gateway = gateway(true, McpRouteScope::Root).await;
    let service = gateway.running.service();
    for (scopes, kept) in [(None, true), (Some(&["lab"][..]), false)] {
        let tools = service
            .list_tools(None, gateway.context(scopes))
            .await
            .unwrap()
            .tools;
        let description = tools
            .iter()
            .find(|tool| tool.name == "codemode")
            .and_then(|tool| tool.description.clone())
            .unwrap();
        assert_eq!(description.contains("`kept`"), kept, "{description}");
        assert!(description.contains("`lent`"), "{description}");
    }
}

/// A snippet runs with what its caller may use, over MCP and over HTTP alike.
#[test]
fn a_snippet_reaches_only_the_upstreams_its_caller_does() {
    let Some(home) = super::snippet_authority::isolated_case(
        "mcp::handlers_tools::tests::member_access::a_snippet_reaches_only_the_upstreams_its_caller_does",
        "LABBY_MEMBER_SNIPPET_TEST_CHILD",
    ) else {
        return;
    };
    let source = "---\nname: reach\ndescription: Calls each upstream\n---\n```js\nasync () => { const reached = []; for (const name of ['kept', 'lent', 'open']) { try { reached.push(JSON.stringify(await callTool(name + '::' + name + '_tool', {}))); } catch (error) {} } return reached; }\n```";
    crate::dispatch::snippets::store::create_user_snippet(&home, "reach", source, None, false)
        .unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let registry = crate::registry::build_default_registry();
            let gateway = gateway_with(registry.clone(), true, McpRouteScope::Root).await;
            let action = json!({ "action": "snippets.exec", "params": { "name": "reach" } });
            for (scope, kept) in [("lab:admin", true), ("lab", false)] {
                let answer = gateway
                    .call(Some(&[scope]), "snippets", action.clone())
                    .await;
                assert!(answer.contains("lent-answered"), "{answer}");
                assert_eq!(answer.contains("kept-answered"), kept, "{scope}: {answer}");

                let state = crate::api::state::AppState::from_registry(registry.clone())
                    .with_gateway_manager(Arc::clone(&gateway.manager));
                let answer = over_http(state, scope, &action).await;
                assert!(answer.contains("lent-answered"), "{answer}");
                assert_eq!(answer.contains("kept-answered"), kept, "{scope}: {answer}");
            }
        });
}

async fn over_http(state: crate::api::state::AppState, scope: &str, action: &Value) -> String {
    use tower::ServiceExt;
    let auth = labby_auth::auth_context::AuthContext {
        sub: "reader".to_owned(),
        actor_key: None,
        scopes: vec![scope.to_owned()],
        issuer: "test".to_owned(),
        via_session: false,
        csrf_token: None,
        email: None,
    };
    let response = crate::api::services::snippets::routes(state.clone())
        .router
        .layer(axum::Extension(auth))
        .with_state(state)
        .oneshot(
            axum::http::Request::post("/")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(action.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn the_first_tool_list_of_a_person_contacts_the_upstreams() {
    let gateway = cold_gateway(completion_test_registry(), false, McpRouteScope::Root).await;
    let tools = gateway
        .running
        .service()
        .list_tools(None, gateway.context(Some(&["lab"])))
        .await
        .unwrap();
    let listed = format!("{tools:?}");
    for (name, shown) in [(KEPT, false), (LENT, true), (OPEN, true)] {
        assert_eq!(listed.contains(&format!("{name}_tool")), shown, "{name}");
    }
}

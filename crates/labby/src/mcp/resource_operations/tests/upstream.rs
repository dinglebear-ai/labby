//! Operations on a connected server's resources, and the same from Code Mode.

use rmcp::model::{ListResourcesResult, PaginatedRequestParams, ServerConfig};

use super::*;

const NAME: &str = "disk";
const PREFIX: &str = "lab://upstream/disk/";

/// A server of one file that serves the extension, or only says it has
/// resources.
#[derive(Clone)]
struct Disk {
    declares: bool,
}

impl ServerHandler for Disk {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder().enable_resources().build();
        if self.declares {
            capabilities.extensions = Some(
                [
                    (
                        EXTENSION_KEY.to_owned(),
                        JsonObject::from_iter([(DIRECTORY_READ.into(), true.into())]),
                    ),
                    (
                        SKILLS_KEY.to_owned(),
                        JsonObject::from_iter([(DIRECTORY_READ.into(), true.into())]),
                    ),
                ]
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

    async fn read_resource_directory(
        &self,
        request: rmcp::model::ReadResourceDirectoryRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ReadResourceDirectoryResult, ErrorData> {
        assert_eq!(request.uri, "mem://open");
        Ok(serde_json::from_value(json!({"resources": [
            {"uri": "mem://open/a", "name": "a"},
            {"uri": "mem://closed/b", "name": "b"},
        ]}))
        .unwrap())
    }

    async fn on_custom_request(
        &self,
        request: CustomRequest,
        _: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        let params = request.params.unwrap();
        let uri = params["uri"].clone();
        if params["ifMatch"] == "stale" {
            return Err(ErrorData::new(
                PRECONDITION_FAILED,
                "stale",
                Some(json!({"reason": "revisionMismatch", "uri": uri, "currentRevision": "7"})),
            ));
        }
        Ok(CustomResult::new(match request.method.as_str() {
            "resources/stat" => json!({
                "resource": {"uri": uri, "name": "a"}, "revision": "1", "cacheScope": "public",
            }),
            "resources/write" => json!({
                "resource": {"uri": uri, "name": "a"}, "revision": "2",
                "changes": [{"uri": uri, "effect": "updated", "revision": "2"}],
            }),
            "resources/delete" => json!({"changes": [{"uri": uri, "effect": "deleted"}]}),
            other => panic!("{other}"),
        }))
    }
}

struct Gateway {
    manager: Arc<crate::dispatch::gateway::manager::GatewayManager>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn gateway(declares: bool, extra: Value) -> Gateway {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = StreamableHttpService::new(
        move || Ok(Disk { declares }),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default().with_allowed_hosts(vec![address.to_string()]),
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
            .await
            .unwrap();
    });
    let mut upstream = json!({
        "name": NAME, "url": format!("http://{address}/mcp"),
        "proxy_resources": true, "expose_resources": ["mem://open*"],
    });
    upstream
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let upstream: crate::config::UpstreamConfig = serde_json::from_value(upstream).unwrap();
    let pool = Arc::new(crate::dispatch::upstream::pool::UpstreamPool::new());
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
    config.upstream = vec![upstream];
    config.code_mode.enabled = true;
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    Gateway { manager, task }
}

impl Gateway {
    fn server(&self, route_scope: McpRouteScope) -> LabMcpServer {
        LabMcpServer {
            gateway_manager: Some(Arc::clone(&self.manager)),
            route_scope,
            transport_label: "test",
            ..blocked()
        }
    }

    async fn ask(
        &self,
        route: McpRouteScope,
        scope: Option<&str>,
        method: Method,
        params: Value,
    ) -> Result<Value, ErrorData> {
        let running = run(self.server(route));
        let mut context = RequestContext::new(NumberOrString::Number(1), running.peer().clone());
        if let Some(scope) = scope {
            let (mut parts, ()) = axum::http::Request::new(()).into_parts();
            parts
                .extensions
                .insert(labby_auth::auth_context::AuthContext {
                    sub: "someone".into(),
                    issuer: "local".into(),
                    scopes: vec![scope.into()],
                    actor_key: None,
                    email: None,
                    via_session: false,
                    csrf_token: None,
                });
            context.extensions.insert(parts);
        }
        running
            .service()
            .resource_operation(method, params, &context)
            .await
    }

    async fn root(&self, method: Method, params: Value) -> Result<Value, ErrorData> {
        self.ask(McpRouteScope::Root, None, method, params).await
    }
}

fn uri(native: &str) -> String {
    format!("{PREFIX}{native}")
}

#[tokio::test]
async fn operations_reach_the_server_under_its_own_addresses() {
    switch(true);
    for mode in ["relay", "pooled"] {
        let gateway = gateway(true, json!({"env": {"MCP_UPSTREAM_RELAY_MODE": mode}})).await;
        let file = uri("mem://open/a");
        let stat = gateway
            .root(Method::Stat, json!({"uri": file}))
            .await
            .unwrap();
        assert_eq!(stat["resource"]["uri"], file, "{mode}");
        assert_eq!(stat["cacheScope"], "private");
        let write = json!({"uri": file, "contents": {"text": "x"}, "ifMatch": "1"});
        let written = gateway.root(Method::Write, write).await.unwrap();
        assert_eq!(written["resource"]["uri"], file);
        assert_eq!(written["changes"][0]["uri"], file);
        let delete = json!({"uri": file, "ifMatch": "2"});
        let deleted = gateway.root(Method::Delete, delete).await.unwrap();
        assert_eq!(deleted["changes"][0]["uri"], file);
        let stale = json!({"uri": file, "contents": {"text": "x"}, "ifMatch": "stale"});
        let error = gateway.root(Method::Write, stale).await.unwrap_err();
        assert_eq!(reason(&error), (-32010, "revisionMismatch"));
        assert_eq!(error.data.as_ref().unwrap()["uri"], file);
        assert_eq!(error.data.as_ref().unwrap()["currentRevision"], "7");
        let told = code_mode_error(&error);
        assert_eq!(told.kind(), "conflict");
        assert!(told.user_message().contains('7'));

        // A listing leaves out what the gateway does not expose.
        let listed = gateway
            .root(Method::List, json!({"uri": uri("mem://open")}))
            .await
            .unwrap();
        let children = listed["resources"].as_array().unwrap();
        assert_eq!(children.len(), 1, "{listed}");
        assert_eq!(children[0]["uri"], file);
    }
}

#[tokio::test]
async fn routes_exposure_and_scopes_hold_for_every_operation() {
    switch(true);
    let gateway = gateway(true, json!({})).await;
    let file = json!({"uri": uri("mem://open/a")});
    let write = json!({"uri": uri("mem://open/a"), "contents": {"text": "x"}, "ifMatch": "1"});
    let elsewhere = McpRouteScope::protected_subset("team", ["other"], Vec::<String>::new(), false);
    for (route, scope, params) in [
        (elsewhere, None, file.clone()),
        (
            McpRouteScope::Root,
            None,
            json!({"uri": uri("mem://closed/b")}),
        ),
        (
            McpRouteScope::Root,
            None,
            json!({"uri": uri("mem://open/../closed/b")}),
        ),
        (McpRouteScope::Root, None, json!({"uri": uri("ui://open")})),
        (
            McpRouteScope::Root,
            None,
            json!({"uri": "lab://upstream/none/mem://open"}),
        ),
        (McpRouteScope::Root, Some("other"), file.clone()),
    ] {
        let error = gateway
            .ask(route, scope, Method::Stat, params.clone())
            .await
            .unwrap_err();
        assert_eq!(reason(&error), (-32602, "notFound"), "{params}");
    }
    let ask = async |scope, method, params: &Value| {
        gateway
            .ask(McpRouteScope::Root, Some(scope), method, params.clone())
            .await
    };
    ask("lab:read", Method::Stat, &file).await.unwrap();
    ask("lab", Method::Write, &write).await.unwrap();
    let error = ask("lab:read", Method::Write, &write).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_REQUEST);
    let search = json!({"uri": uri("mem://open"), "glob": "**"});
    let error = gateway.root(Method::Search, search).await.unwrap_err();
    assert_eq!(reason(&error), (-32011, "notSupported"));
}

#[tokio::test]
async fn servers_that_cannot_serve_it_are_told_apart() {
    switch(true);
    let file = json!({"uri": uri("mem://open/a")});
    let plain = gateway(false, json!({})).await;
    let error = plain.root(Method::Stat, file.clone()).await.unwrap_err();
    assert_eq!(reason(&error), (-32011, "notSupported"));
    let hidden = gateway(true, json!({"proxy_resources": false})).await;
    let error = hidden.root(Method::Stat, file).await.unwrap_err();
    assert_eq!(reason(&error), (-32602, "notFound"));
}

/// Code Mode reaches the same operations, and a narrowed run does not.
#[tokio::test]
async fn code_mode_runs_keep_to_what_they_were_narrowed_to() {
    use labby_codemode::{CodeModeCaller, CodeModeHost as _, CodeModeSurface, ToolScope};
    switch(true);
    let gateway = gateway(true, json!({})).await;
    let manager = Arc::new(
        Arc::try_unwrap(gateway.manager.clone())
            .unwrap_or_else(|manager| (*manager).clone())
            .with_code_mode_native_provider(Arc::new(
                crate::mcp::codemode_native::CanonicalNativeProvider,
            )),
    );
    let mut server = gateway.server(McpRouteScope::Root);
    server.gateway_manager = Some(Arc::clone(&manager));
    let running = run(server);
    let context = RequestContext::new(NumberOrString::Number(1), running.peer().clone());
    let guard = crate::mcp::codemode_native::register_native_request(running.service(), &context);
    let open = || ToolScope::default().with_request_native_context(Some(guard.token()));
    let ask = async |operation: &str, scope: ToolScope| {
        let params = json!({
            "uri": uri("mem://open/a"), "contents": {"text": "x"}, "ifMatch": "1",
        });
        manager
            .resource_operation(
                operation,
                params,
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Mcp,
                &scope,
            )
            .await
    };
    for operation in ["stat_resource", "write_resource", "delete_resource"] {
        ask(operation, open()).await.unwrap();
    }
    ask("stat_resource", open().read_only()).await.unwrap();
    for scope in [
        open().read_only(),
        ToolScope::new(Vec::new(), vec!["disk::other".into()])
            .with_request_native_context(Some(guard.token())),
    ] {
        let error = ask("write_resource", scope).await.unwrap_err();
        assert_eq!(error.kind(), "forbidden");
    }
    let elsewhere = ToolScope::scoped_namespaces(vec!["other".into()], Vec::new())
        .with_request_native_context(Some(guard.token()));
    let error = ask("stat_resource", elsewhere).await.unwrap_err();
    assert_eq!(error.kind(), "forbidden");
    switch(false);
    let error = ask("stat_resource", open()).await.unwrap_err();
    assert_eq!(error.kind(), "not_found");
    assert!(error.user_message().contains("mcp.extensions.filesystems"));
}

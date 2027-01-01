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
    /// Whose sign-in each request carried, `nobody` without one.
    seen: Seen,
}

type Seen = Arc<std::sync::Mutex<Vec<String>>>;

impl Disk {
    fn see(&self, context: &RequestContext<RoleServer>) {
        let person = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.headers.get("authorization"))
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap_or("nobody");
        self.seen.lock().unwrap().push(person.to_owned());
    }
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
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ReadResourceDirectoryResult, ErrorData> {
        self.see(&context);
        let folder = |uri: &str| json!({"uri": uri, "name": "f", "mimeType": DIRECTORY_TYPE});
        let listed = match (request.uri.as_str(), request.cursor.as_deref()) {
            ("mem://open", _) => json!({"resources": [
                {"uri": "mem://open/a", "name": "a"},
                {"uri": "mem://closed/b", "name": "b"},
                {"uri": "UI://app", "name": "app"},
            ]}),
            ("mem://open/tree", None) => json!({"resources": [
                folder("mem://open/tree/docs"),
                {"uri": "mem://open/tree/b%20b.txt", "name": "b b.txt", "mimeType": "text/plain"},
            ], "nextCursor": "2"}),
            ("mem://open/tree", Some("2")) => json!({"resources": [
                {"uri": "mem://open/tree/walrus.png", "name": "walrus.png", "mimeType": "image/png"},
                folder("mem://open/tree"),
                folder("mem://open/tree/gone"),
            ], "nextCursor": "2"}),
            ("mem://open/tree/docs", None) => json!({"resources": [
                {"uri": "mem://open/tree/docs/plan.md", "name": "plan.md"},
                {"uri": "mem://closed/plan.md", "name": "plan.md"},
            ]}),
            ("mem://open/wide", None) => json!({"resources": (0..60)
                .map(|n| json!({"uri": format!("mem://open/wide/{n}"), "name": "n"}))
                .collect::<Vec<_>>()}),
            ("mem://", None) => json!({"resources": [{"uri": "mem://top.md", "name": "top"}]}),
            ("mem://open/slow", None) => json!({"resources": [
                {"uri": "mem://open/tree/docs/plan.md", "name": "plan.md"},
                {"uri": "mem://open/slow/hangs", "name": "hangs"},
                {"uri": "mem://open/tree/docs/plan.md", "name": "again.md"},
            ]}),
            ("mem://open/failing", None) => json!({"resources": [
                {"uri": "mem://open/tree/docs/plan.md", "name": "plan.md"},
                {"uri": "mem://open/failing/down", "name": "down"},
            ]}),
            _ => return Err(ErrorData::invalid_params("no such directory", None)),
        };
        Ok(serde_json::from_value(listed).unwrap())
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        self.see(&context);
        let text = match request.uri.as_str() {
            "mem://open/tree/docs/plan.md" => "A plan for\nthe  Walrus.",
            "mem://open/tree/b%20b.txt" => "No animals.",
            "mem://open/slow/hangs" => std::future::pending().await,
            "mem://open/failing/down" => return Err(ErrorData::internal_error("down", None)),
            other => panic!("{other} is not text"),
        };
        Ok(ReadResourceResult::new(vec![ResourceContents::text(text, request.uri)]).into())
    }

    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        self.see(&context);
        let params = request.params.unwrap();
        let uri = params["uri"].clone();
        if params["ifMatch"] == "stale" {
            return Err(ErrorData::new(
                PRECONDITION_FAILED,
                "stale",
                Some(json!({
                    "reason": "revisionMismatch", "uri": "stash://me/tree/other",
                    "currentRevision": "7",
                })),
            ));
        }
        if params["ifMatch"] == "broken" {
            return Err(ErrorData::internal_error(
                "broken",
                Some(json!({"at": "once"})),
            ));
        }
        Ok(CustomResult::new(match request.method.as_str() {
            "resources/stat" => json!({
                "resource": {"uri": uri, "name": "a", "_meta": {
                    "ai.dinglebear.labby/file": "stash://me/files/forged", "its/own": 1,
                }},
                "revision": "1", "cacheScope": "public",
            }),
            "resources/write" => json!({
                "resource": {"uri": uri, "name": "a"}, "revision": "2",
                "changes": [
                    {"uri": uri, "effect": "updated", "revision": "2"},
                    {"uri": "mem://closed/b", "effect": "updated", "revision": "2"},
                ],
            }),
            "resources/delete" => json!({"changes": [{"uri": uri, "effect": "deleted"}]}),
            // Labby no longer waits for a request.
            "ai.dinglebear.labby/relay-cancel" => json!({}),
            other => panic!("{other}"),
        }))
    }
}

struct Gateway {
    manager: Arc<crate::dispatch::gateway::manager::GatewayManager>,
    task: tokio::task::JoinHandle<()>,
    seen: Seen,
    _dir: tempfile::TempDir,
}

/// Alice and Bob, signed in to UPSTREAM with a token of their name.
async fn sign_ins(
    upstream: &crate::config::UpstreamConfig,
    dir: &std::path::Path,
) -> labby_auth::upstream::cache::OauthClientCache {
    drop(rustls::crypto::ring::default_provider().install_default());
    let store = labby_auth::sqlite::SqliteStore::open(dir.join("auth.db"))
        .await
        .unwrap();
    let key =
        labby_auth::upstream::encryption::load_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
            .unwrap();
    let oauth = labby_auth::upstream::manager::UpstreamOauthManager::new(
        store,
        key,
        upstream.clone(),
        "http://127.0.0.1/callback".to_owned(),
    );
    crate::mcp::extension_notices::tests::sign_in(&oauth, &["alice", "bob"]).await;
    let managers = dashmap::DashMap::new();
    managers.insert(NAME.to_owned(), oauth);
    labby_auth::upstream::cache::OauthClientCache::new(Arc::new(managers))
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
    let seen = Seen::default();
    let disk = Disk {
        declares,
        seen: Arc::clone(&seen),
    };
    let service = StreamableHttpService::new(
        move || Ok(disk.clone()),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default().with_allowed_hosts(vec![address.to_string()]),
    );
    let task = tokio::spawn(async move {
        let app = crate::mcp::extension_notices::tests::sign_in_pages(
            axum::Router::new().nest_service("/mcp", service),
            &format!("http://{address}"),
        );
        axum::serve(listener, app).await.unwrap();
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
    let dir = tempfile::tempdir().unwrap();
    let mut pool = crate::dispatch::upstream::pool::UpstreamPool::new();
    if upstream.oauth.is_some() {
        pool = pool.with_oauth_client_cache(sign_ins(&upstream, dir.path()).await);
    }
    let pool = Arc::new(pool);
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
    let mut config = crate::config::LabConfig {
        upstream: vec![upstream],
        ..Default::default()
    };
    config.code_mode.enabled = true;
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    Gateway {
        manager,
        task,
        seen,
        _dir: dir,
    }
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
        let person = scope.map(|scope| ("someone", scope));
        self.ask_as(route, person, method, params).await
    }

    /// The same for a PERSON and their scope.
    async fn ask_as(
        &self,
        route: McpRouteScope,
        person: Option<(&str, &str)>,
        method: Method,
        params: Value,
    ) -> Result<Value, ErrorData> {
        let running = run(self.server(route));
        let mut context = RequestContext::new(NumberOrString::Number(1), running.peer().clone());
        if let Some((person, scope)) = person {
            let (mut parts, ()) = axum::http::Request::new(()).into_parts();
            parts
                .extensions
                .insert(labby_auth::auth_context::AuthContext {
                    sub: person.into(),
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
        // Labby's own keys are not the server's to set.
        assert_eq!(stat["resource"]["_meta"], json!({"its/own": 1}));
        let write = json!({"uri": file, "contents": {"text": "x"}, "ifMatch": "1"});
        let written = gateway.root(Method::Write, write).await.unwrap();
        assert_eq!(written["resource"]["uri"], file);
        assert_eq!(written["changes"][0]["uri"], file);
        assert_eq!(written["changes"].as_array().unwrap().len(), 1);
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

        let broken = json!({"uri": file, "contents": {"text": "x"}, "ifMatch": "broken"});
        let error = gateway.root(Method::Write, broken).await.unwrap_err();
        assert_eq!(error.data.unwrap()["side_effects"], "unknown");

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
        (McpRouteScope::Root, None, json!({"uri": uri("UI://open")})),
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
}

/// The server has no search, so Labby walks what the caller could list and read.
#[tokio::test]
async fn a_server_is_searched_by_name_and_by_words() {
    switch(true);
    let gateway = gateway(true, json!({})).await;
    let found = |result: &Value| -> Vec<String> {
        result["resources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                let uri = entry["uri"].as_str().unwrap();
                uri.strip_prefix(PREFIX).unwrap().to_owned()
            })
            .collect()
    };
    let search = async |params: Value| gateway.root(Method::Search, params).await;
    let tree = uri("mem://open/tree");
    for (glob, expected) in [
        ("**/*.md", vec!["mem://open/tree/docs/plan.md"]),
        ("b b.*", vec!["mem://open/tree/b%20b.txt"]),
        ("*.md", vec![]),
    ] {
        let result = search(json!({"uri": tree, "glob": glob})).await.unwrap();
        assert_eq!(found(&result), expected, "{glob}");
        assert!(result.get("nextCursor").is_none());
        // The directory that is gone is not passed over in silence.
        assert_eq!(result["_meta"]["ai.dinglebear.labby/unreadable"], 1);
    }
    let result = search(json!({"uri": tree, "query": "walrus PLAN"}))
        .await
        .unwrap();
    assert_eq!(found(&result), ["mem://open/tree/docs/plan.md"]);
    assert_eq!(
        result["resources"][0]["_meta"][SNIPPET_META],
        "A plan for the Walrus."
    );

    let mut wide = json!({"uri": uri("mem://open/wide"), "glob": "**"});
    let first = search(wide.clone()).await.unwrap();
    assert_eq!(found(&first).len(), 50);
    wide["cursor"] = first["nextCursor"].clone();
    let rest = search(wide.clone()).await.unwrap();
    assert_eq!(found(&rest).len(), 10);
    assert_eq!(found(&rest)[0], "mem://open/wide/50");
    assert!(rest.get("nextCursor").is_none());
    wide["glob"] = "*".into();
    assert_eq!(
        search(wide).await.unwrap_err().code,
        ErrorCode::INVALID_PARAMS
    );

    // Files that a failing server did not give are not passed over.
    let mut failing = json!({"uri": uri("mem://open/failing"), "query": "walrus"});
    let first = search(failing.clone()).await.unwrap();
    assert_eq!(found(&first), ["mem://open/tree/docs/plan.md"]);
    failing["cursor"] = first["nextCursor"].clone();
    assert!(search(failing).await.unwrap_err().message.contains("down"));

    // A cursor that someone wrote leads to no other server.
    let of = crate::dispatch::file_stash::digest("labby-upstream-search-v1", [&*tree, "**", ""]);
    let place = json!([{"uri": "lab://upstream/other/mem://x", "cursor": null, "done": 0}]);
    let forged = crate::dispatch::file_stash::encode_cursor(&of, place).unwrap();
    let forged = json!({"uri": tree, "glob": "**", "cursor": forged});
    assert!(search(forged).await.unwrap_err().message.contains("cursor"));

    for wrong in [
        json!({"uri": tree}),
        json!({"uri": tree, "query": " "}),
        json!({"uri": tree, "glob": "["}),
    ] {
        assert_eq!(
            search(wrong).await.unwrap_err().code,
            ErrorCode::INVALID_PARAMS
        );
    }
    let missing = json!({"uri": uri("mem://open/none"), "glob": "**"});
    assert!(search(missing).await.is_err());

    let all = json!({"expose_resources": ["mem://*"]});
    let all = self::gateway(true, all).await;
    let top = json!({"uri": uri("mem://"), "glob": "*.md"});
    let top = all.root(Method::Search, top).await.unwrap();
    assert_eq!(found(&top), ["mem://top.md"]);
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

/// A server limited to some tools can be read here and not changed.
#[tokio::test]
async fn limited_tools_are_not_got_around() {
    switch(true);
    let write = json!({"uri": uri("mem://open/a"), "contents": {"text": "x"}, "ifMatch": "1"});
    let delete = json!({"uri": uri("mem://open/a"), "ifMatch": "1"});
    let limited = gateway(true, json!({"expose_tools": ["safe_read"]})).await;
    limited.root(Method::Stat, delete.clone()).await.unwrap();
    for (method, params) in [(Method::Write, write.clone()), (Method::Delete, delete)] {
        let error = limited.root(method, params).await.unwrap_err();
        assert_eq!(reason(&error), (-32011, "notSupported"));
    }
    let open = gateway(true, json!({"expose_tools": ["*"]})).await;
    open.root(Method::Write, write).await.unwrap();
}

/// A server that each person signs in to is asked, listed, searched and read
/// under the caller's own sign-in only.
#[tokio::test]
async fn a_server_with_sign_in_is_used_as_the_person_who_asks() {
    switch(true);
    for mode in ["relay", "pooled"] {
        let gateway = gateway(
            true,
            json!({
                "env": {"MCP_UPSTREAM_RELAY_MODE": mode},
                "oauth": {
                    "mode": "authorization_code_pkce",
                    "registration": {"strategy": "preregistered", "client_id": "fixture"},
                },
            }),
        )
        .await;
        let file = uri("mem://open/a");
        for person in ["alice", "bob"] {
            for (method, params) in [
                (Method::Stat, json!({"uri": file})),
                (Method::List, json!({"uri": uri("mem://open")})),
                (
                    Method::Write,
                    json!({"uri": file, "contents": {"text": "x"}, "ifMatch": "1"}),
                ),
                (Method::Delete, json!({"uri": file, "ifMatch": "2"})),
            ] {
                let caller = Some((person, "lab"));
                let answer = gateway
                    .ask_as(McpRouteScope::Root, caller, method, params)
                    .await;
                answer.unwrap_or_else(|error| panic!("{mode} {person} {method:?}: {error:?}"));
            }
            let found = gateway
                .ask_as(
                    McpRouteScope::Root,
                    Some((person, "lab")),
                    Method::Search,
                    json!({"uri": uri("mem://open/tree"), "query": "walrus"}),
                )
                .await
                .unwrap();
            // The second file has the word in its text, so the search read it.
            assert!(
                found.to_string().contains("docs/plan.md"),
                "{mode} {person}: {found}"
            );
            let seen = std::mem::take(&mut *gateway.seen.lock().unwrap());
            assert!(seen.len() > 5, "{mode}: {seen:?}");
            assert!(seen.iter().all(|who| who == person), "{mode}: {seen:?}");
        }
        // Someone who has not signed in gets nobody else's connection.
        let stranger = Some(("carol", "lab"));
        let write = json!({"uri": file, "contents": {"text": "x"}, "ifMatch": "1"});
        let error = gateway
            .ask_as(McpRouteScope::Root, stranger, Method::Write, write)
            .await
            .unwrap_err();
        let data = error.data.as_ref().unwrap();
        assert_eq!(data["kind"], "oauth_needs_reauth", "{mode}: {error:?}");
        assert!(data.get("side_effects").is_none(), "nothing was sent");
        assert!(gateway.seen.lock().unwrap().is_empty(), "{mode}");
    }
}

/// A connection bound to a project.
#[tokio::test]
async fn project_connections_are_refused() {
    use crate::mcp::bound_access::ProjectAccessObservation;
    switch(true);
    let file = json!({"uri": uri("mem://open/a")});
    let gateway = gateway(true, json!({})).await;
    let running = run(gateway.server(McpRouteScope::Root));
    let mut context = RequestContext::new(NumberOrString::Number(1), running.peer().clone());
    let (mut parts, ()) = axum::http::Request::new(()).into_parts();
    parts
        .extensions
        .insert(ProjectAccessObservation::Unavailable);
    context.extensions.insert(parts);
    for address in [file, json!({"uri": "stash://me"})] {
        let error = running
            .service()
            .resource_operation(Method::Stat, address, &context)
            .await
            .unwrap_err();
        assert_eq!(reason(&error), (-32602, "notFound"));
    }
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
                labby_codemode::ExecCtx::none(),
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

/// A missing interceptor stops what it covers, so what still passes here is not
/// covered.
#[tokio::test]
async fn interceptors_cover_changes_and_the_reads_of_a_search() {
    use labby_runtime::mcp_extensions::interceptors::InterceptorsConfig;
    switch(true);
    let gateway = gateway(true, json!({})).await;
    let search = || {
        gateway.root(
            Method::Search,
            json!({"uri": uri("mem://open/tree"), "query": "walrus"}),
        )
    };
    assert_eq!(
        search().await.unwrap()["resources"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let mut config = gateway.manager.current_config().await;
    config.interceptors = serde_json::from_value::<InterceptorsConfig>(json!({
        "enabled": true,
        "use": [{"server": "guard", "name": "gone", "only_servers": [NAME]}],
    }))
    .unwrap();
    gateway
        .manager
        .seed_config_unchecked_for_tests(config)
        .await;
    let found = search().await.unwrap();
    assert_eq!(found["resources"], json!([]));
    assert_eq!(found["_meta"]["ai.dinglebear.labby/unreadable"], 3);

    let change = json!({"uri": uri("mem://open/a"), "contents": {"text": "x"}, "ifMatch": "1"});
    let running = run(gateway.server(McpRouteScope::Root));
    let context = RequestContext::new(NumberOrString::Number(1), running.peer().clone());
    for method in [Method::Write, Method::Delete] {
        let error = running
            .service()
            .answer_resource_operation(method, change.clone(), &context)
            .await
            .unwrap_err();
        assert_eq!(error.data.unwrap()["kind"], "interceptor_failed");
    }
}

/// A rule for a server's tools also holds for what a script changes there
/// without one.
#[tokio::test]
async fn a_script_asks_before_a_change_that_cannot_be_undone() {
    use labby_codemode::{CodeModeCaller, CodeModeHost as _, CodeModeSurface, ToolScope};
    use labby_runtime::mcp_extensions::LabelsPreferences;
    let gateway = gateway(true, json!({})).await;
    let manager = Arc::new(
        (*gateway.manager)
            .clone()
            .with_code_mode_native_provider(Arc::new(
                crate::mcp::codemode_native::CanonicalNativeProvider,
            )),
    );
    let mut server = gateway.server(McpRouteScope::Root);
    server.gateway_manager = Some(Arc::clone(&manager));
    let running = run(server);
    let context = RequestContext::new(NumberOrString::Number(1), running.peer().clone());
    let guard = crate::mcp::codemode_native::register_native_request(running.service(), &context);
    let ask = async |operation: &str| {
        manager
            .resource_operation(
                operation,
                json!({"uri": uri("mem://open/a"), "contents": {"text": "x"}, "ifMatch": "1"}),
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Mcp,
                &ToolScope::default().with_request_native_context(Some(guard.token())),
                labby_codemode::ExecCtx::none(),
            )
            .await
            .map(drop)
            .map_err(|error| error.kind().to_owned())
    };
    for (rule, asks) in [
        ("disk::*", true),
        ("disk::resources/*", true),
        ("other::*", false),
    ] {
        drop(install(&McpExtensionsPreferences {
            filesystems: ExtensionSwitch {
                enabled: Some(true),
            },
            labels: LabelsPreferences {
                enabled: Some(true),
                irreversible: vec![rule.to_owned()],
                ..Default::default()
            },
            ..Default::default()
        }));
        for operation in ["write_resource", "delete_resource"] {
            let expected = if asks {
                // This caller is nobody whom Labby could ask.
                Err("input_required_unsupported".to_owned())
            } else {
                Ok(())
            };
            assert_eq!(ask(operation).await, expected, "{rule} {operation}");
        }
        ask("stat_resource").await.unwrap();
    }
    switch(false);
}

/// A file that never answers costs one call its time and is then passed over.
#[tokio::test]
async fn a_search_ends_in_time_and_gets_past_a_file_that_hangs() {
    switch(true);
    let gateway = gateway(true, json!({})).await;
    let mut params = json!({"uri": uri("mem://open/slow"), "query": "walrus"});
    let first = gateway.root(Method::Search, params.clone()).await.unwrap();
    assert_eq!(first["resources"][0]["name"], "plan.md", "{first}");
    assert_eq!(first["resources"].as_array().unwrap().len(), 1);
    params["cursor"] = first["nextCursor"].clone();
    let second = gateway.root(Method::Search, params.clone()).await.unwrap();
    assert_eq!(second["_meta"]["ai.dinglebear.labby/unreadable"], 1);
    params["cursor"] = second["nextCursor"].clone();
    let third = gateway.root(Method::Search, params).await.unwrap();
    assert_eq!(third["resources"][0]["name"], "again.md", "{third}");
    assert!(third["nextCursor"].is_null());
}

//! The filesystems extension on the wire: what is announced, what each method
//! answers, and who it refuses.

use std::sync::Arc;

use labby_runtime::mcp_extensions::{ExtensionSwitch, McpExtensionsPreferences, install};
use rmcp::ServerHandler;
use rmcp::model::{NumberOrString, ReadResourceRequestParams, ReadResourceResponse};
use rmcp::service::RunningService;

use super::*;
use crate::mcp::route_scope::{McpRouteCapabilityGates, McpRouteScope};

#[cfg(feature = "gateway")]
mod upstream;

/// Each test is a process of its own under nextest, so this stays in it.
fn switch(on: bool) {
    drop(install(&McpExtensionsPreferences {
        filesystems: ExtensionSwitch { enabled: Some(on) },
        ..Default::default()
    }));
}

fn server(
    access: crate::access::AccessRuntime,
    stash: crate::file_stash::FileStashRuntime,
) -> LabMcpServer {
    LabMcpServer {
        noted_caller: Default::default(),
        registry: Arc::new(crate::registry::build_default_registry()),
        access_runtime: Arc::new(access),
        installation_id: None,
        file_stash_runtime: Arc::new(stash),
        #[cfg(feature = "gateway")]
        gateway_manager: None,
        peers: Default::default(),
        code_mode_app_state: Default::default(),
        last_listed_tool_contract: Default::default(),
        route_runtime: Default::default(),
        #[cfg(feature = "gateway")]
        client_registry: Default::default(),
        transport_label: "http",
        route_scope: McpRouteScope::Root,
        relay_session_id: 0,
        code_mode_widget_callbacks_enabled_for_test: false,
    }
}

fn blocked() -> LabMcpServer {
    server(
        crate::access::AccessRuntime::blocked_unavailable(),
        crate::file_stash::FileStashRuntime::blocked(),
    )
}

fn run(server: LabMcpServer) -> RunningService<RoleServer, LabMcpServer> {
    let (transport, _client) = tokio::io::duplex(1024);
    rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(server, transport, None)
}

/// A route that offers these services, and neither tools nor skills.
fn reading_route<const N: usize>(services: [&str; N]) -> McpRouteScope {
    let loadout: crate::config::GatewayLoadoutConfig = serde_json::from_value(json!({
        "name": "reading",
        "expose_tools": false,
        "expose_resources": true,
        "expose_skills": false,
    }))
    .unwrap();
    McpRouteScope::protected_subset_with_capabilities(
        "reading",
        Vec::<String>::new(),
        services,
        McpRouteCapabilityGates::from_loadout(&loadout),
    )
}

struct Stash {
    running: RunningService<RoleServer, LabMcpServer>,
    identity: labby_auth::VerifiedIdentity,
    _directory: tempfile::TempDir,
}

async fn stash() -> Stash {
    stash_on(McpRouteScope::Root).await
}

async fn stash_on(route: McpRouteScope) -> Stash {
    stash_with(route, None).await
}

async fn stash_with(route: McpRouteScope, public_url: Option<&str>) -> Stash {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = tempfile::tempdir().unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let access = crate::access::AccessRuntime::initialize(directory.path().join("access.db")).await;
    let identity = labby_auth::VerifiedIdentity::external(
        labby_auth::Authenticator::BrowserSession,
        "https://accounts.google.com",
        "owner",
    )
    .unwrap();
    access
        .bootstrap_owner(
            crate::access::BootstrapOwnerInput::new(identity.clone(), "Local", "Default").unwrap(),
        )
        .await
        .unwrap();
    let files = crate::file_stash::FileStashRuntime::initialize(directory.path().join("stash"))
        .await
        .with_public_url(public_url);
    let mut server = server(access, files);
    server.route_scope = route;
    Stash {
        running: run(server),
        identity,
        _directory: directory,
    }
}

impl Stash {
    fn context(&self, scope: &str) -> RequestContext<RoleServer> {
        let mut context =
            RequestContext::new(NumberOrString::Number(1), self.running.peer().clone());
        let (mut parts, ()) = axum::http::Request::new(()).into_parts();
        parts.extensions.insert(self.identity.clone());
        parts
            .extensions
            .insert(labby_auth::auth_context::AuthContext {
                sub: "owner".into(),
                issuer: "https://accounts.google.com".into(),
                scopes: vec![scope.into()],
                actor_key: None,
                email: None,
                via_session: false,
                csrf_token: None,
            });
        context.extensions.insert(parts);
        context
    }

    async fn call_as(&self, scope: &str, method: &str, params: Value) -> Result<Value, ErrorData> {
        let request = CustomRequest::new(method, Some(params));
        self.running
            .service()
            .on_custom_request(request, self.context(scope))
            .await
            .map(|result| result.0)
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, ErrorData> {
        self.call_as("lab", method, params).await
    }

    async fn read(&self, uri: &str) -> Result<Value, ErrorData> {
        let read = self
            .running
            .service()
            .read_resource(ReadResourceRequestParams::new(uri), self.context("lab"))
            .await?;
        let ReadResourceResponse::Complete(read) = read else {
            panic!("a read is answered at once");
        };
        Ok(serde_json::to_value(read).unwrap()["contents"][0].clone())
    }
}

fn reason(error: &ErrorData) -> (i32, &str) {
    let data = error.data.as_ref().unwrap();
    (error.code.0, data["reason"].as_str().unwrap_or_default())
}

#[test]
fn capabilities_use_the_registered_keys() {
    let keys = McpExtension::Filesystems.spec().server_keys;
    let announced: Vec<_> = capabilities().into_iter().map(|(key, _)| key).collect();
    assert_eq!(announced, keys);
}

/// Off, nothing of it is on the wire: no capability, no method, no address.
#[tokio::test]
async fn off_by_default_and_then_absent() {
    let stash = stash().await;
    assert!(!is_enabled());
    let info = stash.running.service().get_info();
    let extensions = info.capabilities.extensions.unwrap();
    assert!(!extensions.contains_key(EXTENSION_KEY) && !extensions.contains_key(SEARCH_KEY));
    for method in [
        "resources/stat",
        "resources/write",
        "resources/delete",
        "ai.dinglebear.labby/resources/search",
    ] {
        let error = stash
            .call(method, json!({"uri": "stash://me"}))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::METHOD_NOT_FOUND, "{method}");
    }
    let listed = stash
        .running
        .service()
        .file_stash_resources(&stash.context("lab"))
        .await
        .unwrap();
    assert_eq!(listed, Vec::new());
}

#[tokio::test]
async fn a_file_is_written_listed_found_and_read_back() {
    switch(true);
    let stash = stash().await;
    let uri = "stash://me/tree/notes/plan.json";
    let made = stash
        .call(
            "resources/write",
            json!({
                "uri": uri,
                "contents": {"mimeType": "application/json", "text": "{\"walrus\": 1}"},
                "ifNoneMatch": "*",
            }),
        )
        .await
        .unwrap();
    let revision = made["revision"].as_str().unwrap();
    assert_eq!(
        made["changes"],
        json!([{"uri": uri, "effect": "created", "revision": revision}])
    );
    assert_eq!(made["resource"]["mimeType"], "application/json");
    assert_eq!(made["resource"]["size"], 13);
    assert!(made["resource"]["annotations"]["lastModified"].is_string());

    let stat = stash
        .call("resources/stat", json!({"uri": uri}))
        .await
        .unwrap();
    assert_eq!(stat["revision"], revision);
    assert_eq!(stat["cacheScope"], "private");
    let folder = stash
        .call("resources/stat", json!({"uri": "stash://me/tree/notes"}))
        .await
        .unwrap();
    assert_eq!(folder["resource"]["mimeType"], DIRECTORY_TYPE);

    let read = stash.read(uri).await.unwrap();
    assert_eq!(read["text"], "{\"walrus\": 1}");
    assert_eq!(read["_meta"][REVISION_META], revision);
    let lasting = made["resource"]["_meta"][FILE_META].as_str().unwrap();
    assert_eq!(
        stash.read(lasting).await.unwrap()["_meta"][REVISION_META],
        revision
    );

    let found = stash
        .call(
            "ai.dinglebear.labby/resources/search",
            json!({"uri": "stash://me/tree", "glob": "**/*.json"}),
        )
        .await
        .unwrap();
    assert_eq!(found["resources"][0]["uri"], uri);
    assert_eq!(found["resources"][0]["_meta"][REVISION_META], revision);

    let updated = stash
        .call(
            "resources/write",
            json!({"uri": uri, "contents": {"blob": "e30="}, "ifMatch": revision}),
        )
        .await
        .unwrap();
    assert_eq!(updated["changes"][0]["effect"], "updated");
    assert_eq!(updated["changes"][0]["previousRevision"], revision);
    assert_eq!(stash.read(uri).await.unwrap()["text"], "{}");

    let error = stash
        .call(
            "resources/write",
            json!({"uri": uri, "contents": {"text": "lost"}, "ifMatch": revision}),
        )
        .await
        .unwrap_err();
    assert_eq!(reason(&error), (-32010, "revisionMismatch"));
    let data = error.data.unwrap();
    assert_eq!(data["currentRevision"], updated["revision"]);
    assert_eq!(data["uri"], uri);
}

/// Through the SDK's own request, which it gates on the Skills capability.
#[cfg(feature = "skills")]
#[tokio::test]
async fn directories_are_read_through_the_method_skills_share() {
    switch(true);
    let stash = stash().await;
    for path in ["a/one.md", "two.md"] {
        stash
            .call(
                "resources/write",
                json!({
                    "uri": format!("stash://me/tree/{path}"),
                    "contents": {"text": "x"},
                    "ifNoneMatch": "*",
                }),
            )
            .await
            .unwrap();
    }
    let read = async |uri: &str| {
        stash
            .running
            .service()
            .read_resource_directory(
                rmcp::model::ReadResourceDirectoryRequestParams::new(uri),
                stash.context("lab:read"),
            )
            .await
    };
    let page = serde_json::to_value(read("stash://me/tree").await.unwrap()).unwrap();
    assert_eq!(page["resources"][0]["uri"], "stash://me/tree/a");
    assert_eq!(page["resources"][0]["mimeType"], DIRECTORY_TYPE);
    assert!(page["resources"][0].get("_meta").is_none());
    assert_eq!(page["resources"][1]["name"], "two.md");
    assert!(page["resources"][1]["_meta"][REVISION_META].is_string());
    let error = read("stash://me/tree/two.md").await.unwrap_err();
    assert_eq!(reason(&error), (-32602, "invalidUri"));
    let error = read("stash://me/tree/none").await.unwrap_err();
    assert_eq!(reason(&error), (-32602, "notFound"));
}

/// The SDK lets the method in only while the extension is on, and a client is
/// never told that skill directories can be read when they cannot.
#[cfg(feature = "skills")]
#[tokio::test]
async fn the_gate_for_directory_reads_opens_with_the_extension() {
    use rmcp::ServiceExt as _;
    let ask = async || {
        let (near, far) = tokio::io::duplex(64 * 1024);
        let mut server = blocked();
        // Without Skills of its own, this route reads no skill directory.
        server.route_scope = reading_route(["none"]);
        tokio::spawn(async move {
            if let Ok(running) = server.serve(near).await {
                drop(running.waiting().await);
            }
        });
        let client = ().serve(far).await.unwrap();
        let told = client
            .peer_info()
            .unwrap()
            .capabilities
            .extensions
            .clone()
            .unwrap();
        let asked = client
            .send_request(rmcp::model::ClientRequest::ReadResourceDirectoryRequest(
                rmcp::model::Request::new(rmcp::model::ReadResourceDirectoryRequestParams::new(
                    "stash://me",
                )),
            ))
            .await;
        let Err(rmcp::ServiceError::McpError(error)) = asked else {
            panic!("there is no Stash here");
        };
        (told, error.code)
    };
    let (told, code) = ask().await;
    assert!(!told.contains_key(EXTENSION_KEY));
    assert_eq!(code, ErrorCode::METHOD_NOT_FOUND);
    switch(true);
    let (told, code) = ask().await;
    assert_eq!(told[EXTENSION_KEY][DIRECTORY_READ], true);
    assert!(!told[SKILLS_KEY].contains_key(DIRECTORY_READ), "{told:?}");
    assert_eq!(code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn a_write_names_exactly_one_precondition() {
    switch(true);
    let stash = stash().await;
    let uri = "stash://me/tree/new.md";
    for extra in [
        json!({}),
        json!({"ifMatch": "1", "ifNoneMatch": "*"}),
        json!({"ifNoneMatch": "1"}),
        json!({"ifNoneMatch": "*", "contents": {}}),
        json!({"ifNoneMatch": "*", "contents": {"text": "a", "blob": "YQ=="}}),
        json!({"ifNoneMatch": "*", "contents": {"blob": "not base64!"}}),
        json!({"ifNoneMatch": "*", "contents": null}),
    ] {
        let mut params = json!({"uri": uri, "contents": {"text": "x"}});
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let error = stash.call("resources/write", params).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS, "{extra}");
    }
    let error = stash
        .call("resources/delete", json!({"uri": uri}))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    let error = stash
        .call("resources/stat", json!({"uri": uri}))
        .await
        .unwrap_err();
    assert_eq!(reason(&error), (-32602, "notFound"), "nothing was stored");
}

#[tokio::test]
async fn a_reader_may_look_but_not_write() {
    switch(true);
    let stash = stash().await;
    let uri = "stash://me/tree/new.md";
    let write = json!({"uri": uri, "contents": {"text": "x"}, "ifNoneMatch": "*"});
    let error = stash
        .call_as("lab:read", "resources/write", write)
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_REQUEST);
    assert_eq!(error.data.unwrap()["kind"], "forbidden");
    let look = json!({"uri": "stash://me/tree"});
    stash
        .call_as("lab:read", "resources/stat", look.clone())
        .await
        .unwrap();
    // No read scope and no identity both look like nothing there.
    let error = stash
        .call_as("other", "resources/stat", look.clone())
        .await
        .unwrap_err();
    assert_eq!(reason(&error), (-32602, "notFound"));
    let running = run(blocked());
    let context = RequestContext::new(NumberOrString::Number(1), running.peer().clone());
    let error = running
        .service()
        .resource_operation(Method::Stat, look, &context)
        .await
        .unwrap_err();
    assert_eq!(reason(&error), (-32602, "notFound"));
}

/// A route without tools never let anyone save to the Stash.
#[tokio::test]
async fn a_route_without_tools_takes_no_write() {
    switch(true);
    let stash = stash_on(reading_route(["stash"])).await;
    let uri = "stash://me/tree/new.md";
    let write = json!({"uri": uri, "contents": {"text": "x"}, "ifNoneMatch": "*"});
    let error = stash.call("resources/write", write).await.unwrap_err();
    assert_eq!(reason(&error), (-32011, "notSupported"));
    let delete = json!({"uri": uri, "ifMatch": "1"});
    let error = stash.call("resources/delete", delete).await.unwrap_err();
    assert_eq!(reason(&error), (-32011, "notSupported"));
    stash
        .call("resources/stat", json!({"uri": "stash://me/tree"}))
        .await
        .unwrap();
}

/// A delete waits for the person's yes on Labby's own page, and only takes the
/// revision that they were asked about.
#[tokio::test]
async fn a_delete_waits_for_the_persons_yes() {
    switch(true);
    let stash = stash_with(McpRouteScope::Root, Some("https://labby.example")).await;
    let uri = "stash://me/tree/new.md";
    let save = async |text: &str, mut condition: Value| {
        condition["uri"] = uri.into();
        condition["contents"] = json!({"text": text});
        stash.call("resources/write", condition).await.unwrap()["revision"].clone()
    };
    let delete = async |revision: &Value| {
        let params = json!({"uri": uri, "ifMatch": revision});
        stash.call("resources/delete", params).await
    };
    let service = stash.running.service();
    let person = service
        .access_runtime
        .resolve_file_stash_principal(stash.identity.clone())
        .await
        .unwrap();
    let approvals = service.file_stash_runtime.approvals();
    let asked = |error: ErrorData| {
        let data = error.data.unwrap();
        assert_eq!(data["kind"], "confirmation_required");
        assert_eq!(data["uri"], uri);
        let url = data["approval_url"].as_str().unwrap();
        assert!(error.message.contains(url));
        url.strip_prefix("https://labby.example/approve/?id=")
            .unwrap()
            .to_owned()
    };

    let first = save("x", json!({"ifNoneMatch": "*"})).await;
    let question = asked(delete(&first).await.unwrap_err());
    assert_eq!(asked(delete(&first).await.unwrap_err()), question);
    let shown = approvals.view(person.as_str(), &question).unwrap().question;
    assert!(shown.contains("\"new.md\""), "{shown}");
    approvals.answer(person.as_str(), &question, true).unwrap();
    // The yes was for what the file was then.
    let second = save("y", json!({"ifMatch": first})).await;
    let error = delete(&first).await.unwrap_err();
    assert_eq!(reason(&error), (-32010, "revisionMismatch"));
    assert_eq!(error.data.unwrap()["currentRevision"], second);
    let next = asked(delete(&second).await.unwrap_err());
    assert_ne!(next, question);
    approvals.answer(person.as_str(), &next, false).unwrap();
    assert!(
        delete(&second)
            .await
            .unwrap_err()
            .message
            .contains("said no")
    );
    assert_eq!(stash.read(uri).await.unwrap()["text"], "y");

    let last = asked(delete(&second).await.unwrap_err());
    approvals.answer(person.as_str(), &last, true).unwrap();
    assert_eq!(
        delete(&second).await.unwrap(),
        json!({"changes": [{"uri": uri, "effect": "deleted", "previousRevision": second}]})
    );
    let error = delete(&second).await.unwrap_err();
    assert_eq!(reason(&error), (-32602, "notFound"));
    let error = stash
        .call_as(
            "lab:read",
            "resources/delete",
            json!({"uri": uri, "ifMatch": "1"}),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_REQUEST);
}

#[tokio::test]
async fn without_a_public_address_deletes_go_to_the_stash_tool() {
    switch(true);
    let stash = stash().await;
    let uri = "stash://me/tree/new.md";
    let write = json!({"uri": uri, "contents": {"text": "x"}, "ifNoneMatch": "*"});
    let made = stash.call("resources/write", write).await.unwrap();
    let error = stash
        .call(
            "resources/delete",
            json!({"uri": uri, "ifMatch": made["revision"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(reason(&error), (-32011, "notSupported"));
    assert!(error.message.contains("stash.delete"));
    assert_eq!(stash.read(uri).await.unwrap()["text"], "x");
    let error = stash
        .call("resources/stat", json!({"uri": "file:///etc/passwd"}))
        .await
        .unwrap_err();
    assert_eq!(reason(&error), (-32011, "notSupported"));
}

//! What an agent's stash calls ask the person, and how it saves real files.

use std::collections::BTreeMap;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientCapabilities, ElicitationCapability,
    FormElicitationCapability, Implementation, NumberOrString, ProtocolVersion,
    ReadResourceResponse, RequestMetaObject,
};
use rmcp::service::RunningService;
use serde_json::{Value, json};

use super::*;

struct Fixture {
    running: RunningService<RoleServer, LabMcpServer>,
    access: Arc<crate::access::AccessRuntime>,
    runtime: Arc<crate::file_stash::FileStashRuntime>,
    identity: labby_auth::VerifiedIdentity,
    directory: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    fixture_with(Default::default()).await
}

async fn fixture_with(route_runtime: Arc<crate::mcp::runtime::McpRouteRuntime>) -> Fixture {
    build_fixture(route_runtime, None, None).await
}

async fn fixture_with_public_url(public_url: &str) -> Fixture {
    build_fixture(Default::default(), Some(public_url), None).await
}

/// With a `runner`, scripts really run.
async fn build_fixture(
    route_runtime: Arc<crate::mcp::runtime::McpRouteRuntime>,
    public_url: Option<&str>,
    runner: Option<labby_gateway::gateway::code_mode::RunnerSpawn>,
) -> Fixture {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = tempfile::tempdir().unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let access = Arc::new(
        crate::access::AccessRuntime::initialize(directory.path().join("access.db")).await,
    );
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
    access
        .store()
        .await
        .unwrap()
        .execute_test_statement(
            "INSERT INTO principals VALUES('eli','bootstrap-local','user','active','Eli B',1,1)",
        )
        .await
        .unwrap();
    let runtime = Arc::new(
        crate::file_stash::FileStashRuntime::initialize(directory.path().join("stash"))
            .await
            .with_public_url(public_url),
    );
    let manager = crate::dispatch::gateway::config_store::test_gateway_manager(
        directory.path().join("config.toml"),
        crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
    );
    let manager = Arc::new(
        match runner {
            Some(runner) => manager.with_code_mode_runner_spawn(runner),
            None => manager,
        }
        .with_code_mode_native_provider(Arc::new(
            crate::mcp::codemode_native::CanonicalNativeProvider,
        )),
    );
    let mut config = crate::config::LabConfig::default();
    config.code_mode.enabled = true;
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    let server = LabMcpServer {
        registry: Arc::new(crate::registry::build_default_registry()),
        access_runtime: Arc::clone(&access),
        installation_id: None,
        file_stash_runtime: Arc::clone(&runtime),
        gateway_manager: Some(manager),
        peers: Default::default(),
        code_mode_app_state: Default::default(),
        last_listed_tool_contract: Default::default(),
        route_runtime,
        client_registry: Default::default(),
        transport_label: "http",
        route_scope: crate::mcp::route_scope::McpRouteScope::Root,
        relay_session_id: 0,
        noted_caller: Default::default(),
        code_mode_widget_callbacks_enabled_for_test: false,
    };
    let (transport, _client) = tokio::io::duplex(64);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    Fixture {
        running,
        access,
        runtime,
        identity,
        directory,
    }
}

impl Fixture {
    fn context(&self) -> RequestContext<RoleServer> {
        self.context_as(&self.identity, "owner")
    }

    /// A request from someone else who signs in the same way.
    fn context_as(
        &self,
        identity: &labby_auth::VerifiedIdentity,
        sub: &str,
    ) -> RequestContext<RoleServer> {
        let mut context =
            RequestContext::new(NumberOrString::Number(1), self.running.peer().clone());
        let (mut parts, ()) = axum::http::Request::new(()).into_parts();
        parts.extensions.insert(identity.clone());
        parts
            .extensions
            .insert(labby_auth::auth_context::AuthContext {
                sub: sub.into(),
                issuer: "https://accounts.google.com".into(),
                scopes: vec!["lab".into()],
                actor_key: None,
                email: None,
                via_session: false,
                csrf_token: None,
            });
        context.extensions.insert(parts);
        context
    }

    /// The same person through an agent's own OAuth client, which is what
    /// gives a caller a notification inbox.
    fn agent_context(&self) -> RequestContext<RoleServer> {
        let mut context = self.context();
        let parts = context
            .extensions
            .get_mut::<axum::http::request::Parts>()
            .unwrap();
        parts
            .extensions
            .get_mut::<labby_auth::auth_context::AuthContext>()
            .unwrap()
            .actor_key = Some("owner-agent".into());
        parts
            .extensions
            .insert(labby_auth::auth_context::AuthorizedClientId(
                "fixture-client".into(),
            ));
        context
    }

    fn request(action: &str, params: &Value) -> CallToolRequestParams {
        let mut request =
            CallToolRequestParams::new("stash").with_arguments(serde_json::Map::from_iter([
                ("action".to_owned(), action.into()),
                ("params".to_owned(), params.clone()),
            ]));
        request.meta = Some(RequestMetaObject::with_client_context(
            ProtocolVersion::V_2026_07_28,
            Implementation::new("test-client", "1.0.0"),
            ClientCapabilities::builder()
                .enable_elicitation_with(
                    ElicitationCapability::new().with_form(FormElicitationCapability::new()),
                )
                .build(),
        ));
        request
    }

    async fn send(&self, request: CallToolRequestParams) -> CallToolResponse {
        let mut context = self.context();
        context.meta = request.meta.clone().unwrap_or_default();
        self.running
            .service()
            .boxed_call_tool_response_impl(request, context)
            .await
            .unwrap()
    }

    /// A call that needs no question: whether it failed, and what it said.
    async fn call(&self, action: &str, params: Value) -> (bool, Value) {
        complete(self.send(Self::request(action, &params)).await)
    }

    /// A call that must ask first: the question, and the state to answer with.
    async fn asked(&self, action: &str, params: &Value) -> (String, Option<String>) {
        let CallToolResponse::InputRequired(required) =
            self.send(Self::request(action, params)).await
        else {
            panic!("{action} did not ask");
        };
        let requests = serde_json::to_value(required.input_requests).unwrap();
        let message = requests
            .pointer("/destructive_confirmation/params/message")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("no message in {requests}"))
            .to_owned();
        (message, required.request_state)
    }

    async fn answer(
        &self,
        action: &str,
        params: &Value,
        state: Option<String>,
        yes: bool,
    ) -> (bool, Value) {
        let mut request = Self::request(action, params);
        request.request_state = state;
        let answer = if yes {
            json!({"action":"accept","content":{"confirm":true}})
        } else {
            json!({"action":"decline"})
        };
        request.input_responses = Some(BTreeMap::from([(
            "destructive_confirmation".to_owned(),
            answer,
        )]));
        complete(self.send(request).await)
    }

    async fn save(&self, filename: &str, folder: &str) -> String {
        let (failed, saved) = self
            .call(
                "stash.save_file",
                json!({"filename":filename,"folder":folder,"data":"iVBORw=="}),
            )
            .await;
        assert!(!failed, "{saved}");
        found(&saved, "file_id").as_str().unwrap().to_owned()
    }

    async fn count(&self) -> u64 {
        let (_, stats) = self.call("stash.stats", json!({})).await;
        found(&stats, "owned_file_count").as_u64().unwrap()
    }

    async fn close(self) {
        self.running.cancel().await.unwrap();
        self.runtime.shutdown().await;
        drop(self.access);
        drop(self.directory);
    }
}

fn complete(response: CallToolResponse) -> (bool, Value) {
    let CallToolResponse::Complete(result) = response else {
        panic!("expected a completed call");
    };
    let failed = result.is_error == Some(true);
    let value = result.structured_content.clone().unwrap_or_else(|| {
        serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap()
    });
    (failed, value)
}

/// The first `key` anywhere in `value`, whatever envelope is around it.
fn found<'a>(value: &'a Value, key: &str) -> &'a Value {
    fn search<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
        match value {
            Value::Object(fields) => fields
                .get(key)
                .or_else(|| fields.values().find_map(|value| search(value, key))),
            Value::Array(items) => items.iter().find_map(|value| search(value, key)),
            _ => None,
        }
    }
    search(value, key).unwrap_or_else(|| panic!("no {key} in {value}"))
}

#[tokio::test]
async fn a_delete_names_its_files_and_asks_once_for_a_whole_folder() {
    let fixture = fixture().await;
    let one = fixture.save("ta.png", "triage-temp").await;
    let single = json!({"file_id":one});
    let (question, state) = fixture.asked("stash.delete", &single).await;
    assert_eq!(
        question,
        "Delete \"ta.png\" (4 bytes) in the stash folder \"triage-temp\"? This can't be undone. Set `confirm` to true to proceed."
    );
    let (failed, error) = fixture.answer("stash.delete", &single, state, false).await;
    assert!(failed);
    assert_eq!(found(&error, "kind"), "confirmation_required");
    assert_eq!(fixture.count().await, 1);

    fixture.save("tb.png", "triage-temp").await;
    fixture.save("keep.png", "kept").await;
    let folder = json!({"folder":"triage-temp"});
    let (question, state) = fixture.asked("stash.delete", &folder).await;
    assert!(
        question.starts_with("Delete 2 files (8 bytes)"),
        "{question}"
    );
    assert!(question.contains("\"ta.png\", \"tb.png\""), "{question}");
    // A yes covers the files it was asked about, not one added since.
    fixture.save("tc.png", "triage-temp").await;
    let (failed, _) = fixture.answer("stash.delete", &folder, state, true).await;
    assert!(failed);
    assert_eq!(fixture.count().await, 4);
    let (_, state) = fixture.asked("stash.delete", &folder).await;
    let (failed, deleted) = fixture.answer("stash.delete", &folder, state, true).await;
    assert!(!failed, "{deleted}");
    assert_eq!(found(&deleted, "deleted_count"), 3);
    assert_eq!(fixture.count().await, 1);

    // Nobody is asked about a delete that cannot work.
    for params in [folder, single, json!({})] {
        let (failed, _) = fixture.call("stash.delete", params).await;
        assert!(failed);
    }
    fixture.close().await;
}

#[tokio::test]
async fn sharing_asks_first_and_names_the_file_and_the_person() {
    let fixture = fixture().await;
    let id = fixture.save("ta.png", "triage-temp").await;
    let share = json!({"file_id":id,"grantee_principal_id":"eli"});
    let grants = async || {
        let (_, page) = fixture
            .call("stash.grants.list", json!({"file_id":id}))
            .await;
        found(&page, "grants").as_array().unwrap().len()
    };
    let (question, state) = fixture.asked("stash.grants.create", &share).await;
    assert_eq!(
        question,
        "Share \"ta.png\" (4 bytes) in the stash folder \"triage-temp\" with \"Eli B\"? They can read it until you stop sharing it. Set `confirm` to true to proceed."
    );
    let (failed, _) = fixture
        .answer("stash.grants.create", &share, state, false)
        .await;
    assert!(failed);
    assert_eq!(grants().await, 0);
    let (_, state) = fixture.asked("stash.grants.create", &share).await;
    let (failed, granted) = fixture
        .answer("stash.grants.create", &share, state, true)
        .await;
    assert!(!failed, "{granted}");
    assert_eq!(grants().await, 1);

    // Without a client that can ask, nothing is shared.
    let mut mute = Fixture::request("stash.grants.create", &share);
    mute.meta = None;
    assert!(complete(fixture.send(mute).await).0);
    let (failed, _) = fixture
        .call(
            "stash.grants.create",
            json!({"file_id":id,"grantee_principal_id":"nobody"}),
        )
        .await;
    assert!(failed);
    fixture.close().await;
}

/// A picture's first bytes are enough to be one.
const PNG: &str = "iVBORw0KGgo=";

/// Labby asks nobody here, so a client that cannot show a question gets its link.
#[tokio::test]
async fn an_agent_makes_a_public_link_in_any_client_but_not_for_a_file_that_is_off() {
    let fixture = fixture_with_public_url("https://labby.example").await;
    let id = fixture.save("plan.png", "").await;
    let params = json!({"file_id":id,"expires_in_seconds":3600});
    let lasts = |link: &Value| {
        found(link, "expires_at").as_i64().unwrap() - found(link, "created_at").as_i64().unwrap()
    };
    let mut mute = Fixture::request("stash.public_links.create", &params);
    mute.meta = None;
    for request in [Fixture::request("stash.public_links.create", &params), mute] {
        let (failed, link) = complete(fixture.send(request).await);
        assert!(!failed, "{link}");
        let url = found(&link, "url").as_str().unwrap();
        assert!(url.starts_with("https://labby.example/s/"), "{url}");
        assert_eq!(lasts(&link), 3600);
    }
    // One that says nothing about its end still gets one.
    let (failed, link) = fixture
        .call("stash.public_links.create", json!({"file_id":id}))
        .await;
    assert!(!failed, "{link}");
    assert_eq!(lasts(&link), 7 * 86_400);
    let links = async || {
        let (_, page) = fixture.call("stash.public_links.list", json!({})).await;
        found(&page, "links").as_array().unwrap().len()
    };
    assert_eq!(links().await, 3);

    let (failed, _) = fixture
        .call(
            "stash.set_agent_access",
            json!({"file_id":id,"allowed":false}),
        )
        .await;
    assert!(!failed);
    let (failed, error) = fixture.call("stash.public_links.create", params).await;
    assert!(failed);
    assert_eq!(found(&error, "kind"), "not_found");
    fixture.close().await;
}

/// Where the app cannot show the question, the person answers it on Labby's page.
#[tokio::test]
async fn a_person_approves_by_address_what_their_app_could_not_ask() {
    let fixture = fixture_with_public_url("https://labby.example").await;
    let id = fixture.save("ta.png", "temp").await;
    let folder = json!({"folder":"temp"});
    let person = fixture
        .access
        .resolve_file_stash_principal(fixture.identity.clone())
        .await
        .unwrap();
    let approvals = fixture.runtime.approvals();
    let mute = async |action: &str, params: &Value| {
        let mut request = Fixture::request(action, params);
        request.meta = None;
        complete(fixture.send(request).await)
    };
    let asked = |error: &Value| {
        assert_eq!(found(error, "kind"), "confirmation_required");
        let url = found(error, "approval_url").as_str().unwrap();
        let message = found(error, "message").as_str().unwrap();
        assert!(message.contains(url), "{message}");
        assert_eq!(found(error, "same_arguments"), "conditional");
        url.strip_prefix("https://labby.example/approve/?id=")
            .unwrap()
            .to_owned()
    };

    let (failed, error) = mute("stash.delete", &folder).await;
    assert!(failed);
    let first = asked(&error);
    assert_eq!(
        approvals.view(person.as_str(), &first).unwrap().question,
        "Delete \"ta.png\" (4 bytes) in the stash folder \"temp\"? This can't be undone."
    );
    // Until they answer, every try gets the same address and does nothing.
    assert_eq!(asked(&mute("stash.delete", &folder).await.1), first);
    approvals.answer(person.as_str(), &first, true).unwrap();
    // A yes covers the files it was asked about, not one added since.
    fixture.save("tb.png", "temp").await;
    let second = asked(&mute("stash.delete", &folder).await.1);
    assert_ne!(second, first);
    assert_eq!(fixture.count().await, 2);
    approvals.answer(person.as_str(), &second, false).unwrap();
    let (failed, error) = mute("stash.delete", &folder).await;
    assert!(failed);
    assert!(
        found(&error, "message")
            .as_str()
            .unwrap()
            .contains("said no")
    );

    // An app that closes the question unseen gets an address too, and a yes
    // there is enough: the app is not asked again.
    let share = json!({"file_id":id,"grantee_principal_id":"eli"});
    let (_, state) = fixture.asked("stash.grants.create", &share).await;
    let mut closed = Fixture::request("stash.grants.create", &share);
    closed.request_state = state;
    closed.input_responses = Some(BTreeMap::from([(
        "destructive_confirmation".to_owned(),
        json!({"action":"cancel"}),
    )]));
    let share_id = asked(&complete(fixture.send(closed).await).1);
    approvals.answer(person.as_str(), &share_id, true).unwrap();
    let (failed, granted) = fixture.call("stash.grants.create", share.clone()).await;
    assert!(!failed, "{granted}");

    let third = asked(&mute("stash.delete", &folder).await.1);
    approvals.answer(person.as_str(), &third, true).unwrap();
    let (failed, deleted) = mute("stash.delete", &folder).await;
    assert!(!failed, "{deleted}");
    assert_eq!(found(&deleted, "deleted_count"), 2);
    fixture.close().await;
}

#[tokio::test]
async fn a_saved_file_says_who_saved_it() {
    let fixture = fixture().await;
    for (saved_by, label) in [
        (None, "test-client"),
        (Some("triage"), "triage (test-client)"),
    ] {
        let mut params = json!({"filename":format!("{label}.png"),"data":PNG});
        if let Some(saved_by) = saved_by {
            params["saved_by"] = saved_by.into();
        }
        let (failed, saved) = fixture.call("stash.save_file", params).await;
        assert!(!failed, "{saved}");
        assert_eq!(found(&saved, "saved_by"), label);
    }
    let wrong = json!({"filename":"a.png","data":PNG,"saved_by":7});
    assert!(fixture.call("stash.save_file", wrong).await.0);
    fixture.close().await;
}

#[tokio::test]
async fn an_agent_sees_a_picture_and_a_run_reads_any_file() {
    use labby_gateway::gateway::code_mode::native::CodeModeNativeProvider as _;
    let fixture = fixture().await;
    let (_, saved) = fixture
        .call("stash.save_file", json!({"filename":"a.png","data":PNG}))
        .await;
    let look = json!({"file_id":found(&saved, "file_id")});
    let uri = found(&saved, "uri").as_str().unwrap();
    let pictures = |content: &[rmcp::model::ContentBlock]| {
        content
            .iter()
            .filter_map(|block| block.as_image())
            .map(|image| (image.mime_type.clone(), image.data.clone()))
            .collect::<Vec<_>>()
    };
    let png = ("image/png".to_owned(), PNG.to_owned());

    let CallToolResponse::Complete(seen) =
        fixture.send(Fixture::request("stash.view", &look)).await
    else {
        panic!("expected a completed call");
    };
    assert_eq!(pictures(&seen.content), std::slice::from_ref(&png));
    // The picture is in the answer once, and not as text.
    assert!(!seen.content[0].as_text().unwrap().text.contains(PNG));
    assert!(
        !seen
            .structured_content
            .unwrap_or_default()
            .to_string()
            .contains(PNG)
    );

    let provider = crate::mcp::codemode_native::CanonicalNativeProvider;
    let context = fixture.context();
    let guard =
        crate::mcp::codemode_native::register_native_request(fixture.running.service(), &context);
    let look = async || {
        let request = Fixture::request("stash.view", &look);
        provider
            .call(guard.token(), request, false, None, None)
            .await
    };
    for _ in 0..4 {
        let CallToolResponse::Complete(result) = look().await.unwrap() else {
            panic!("expected a completed call");
        };
        assert_eq!(pictures(&result.content).len(), 0);
        assert_eq!(result.content.len(), 1);
    }
    assert_eq!(look().await.unwrap_err().kind(), "quota_exceeded");
    let shown = crate::mcp::codemode_native::take_pictures(guard.token());
    assert_eq!(pictures(&shown), vec![png; 4]);
    let shown = crate::mcp::codemode_native::take_pictures(guard.token());
    assert_eq!(shown.len(), 0);

    // Two pictures near the size limit are more than one answer can carry.
    let large = [&b"\x89PNG\r\n\x1a\n"[..], &vec![0; 3_700_000]].concat();
    let large = base64::engine::general_purpose::STANDARD.encode(large);
    let (_, saved) = fixture
        .call("stash.save_file", json!({"filename":"b.png","data":large}))
        .await;
    let view = json!({"file_id":found(&saved, "file_id")});
    let view = async || {
        let request = Fixture::request("stash.view", &view);
        provider
            .call(guard.token(), request, false, None, None)
            .await
    };
    view().await.unwrap();
    assert_eq!(view().await.unwrap_err().kind(), "quota_exceeded");
    look().await.unwrap();
    let shown = crate::mcp::codemode_native::take_pictures(guard.token());
    assert_eq!(shown.len(), 2);

    let read = provider.read_resource(guard.token(), uri).await.unwrap();
    let read = serde_json::to_value(read).unwrap();
    assert_eq!(read["contents"][0]["blob"], PNG);
    let unknown = "stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV";
    assert!(
        provider
            .read_resource(guard.token(), unknown)
            .await
            .is_err()
    );
    let token = guard.token().to_owned();
    drop(guard);
    assert!(provider.read_resource(&token, uri).await.is_err());
    fixture.close().await;
}

#[tokio::test]
async fn a_code_mode_artifact_is_saved_whole_and_read_back_as_a_picture() {
    let fixture = fixture().await;
    let png = [0x89, b'P', b'N', b'G', 0xff, 0x00];
    let artifacts = labby_codemode::file_handles::RunArtifacts::new(
        fixture
            .directory
            .path()
            .join("artifacts")
            .join(ulid::Ulid::new().to_string()),
        labby_codemode::CodeModeCaller::TrustedLocal,
        labby_codemode::ToolScope::default(),
    );
    let artifact = artifacts
        .save(Some("ta.png"), "image/png", &png)
        .await
        .unwrap()
        .artifact_id
        .unwrap();
    let service = fixture.running.service();
    let save = async |params: Value, inside: bool| {
        let mut context = fixture.context();
        if inside {
            context.extensions.insert(artifacts.clone());
        }
        service
            .dispatch_caller_bound_service("stash", "stash.save_file", params, &context)
            .await
    };
    let saved = save(json!({"artifact":artifact,"folder":"triage"}), true)
        .await
        .unwrap();
    assert!(saved["display_name"].as_str().unwrap().ends_with("ta.png"));
    let handle = json!({"filename":"b.png","artifact":{"artifact":artifact}});
    assert_eq!(
        save(handle, true).await.unwrap()["content_type"],
        "image/png"
    );
    let read = service
        .read_file_stash_resource(saved["uri"].as_str().unwrap(), &fixture.context())
        .await
        .unwrap();
    let ReadResourceResponse::Complete(read) = read else {
        panic!("expected a complete read");
    };
    let read = serde_json::to_value(read).unwrap();
    assert_eq!(read["contents"][0]["mimeType"], "image/png");
    assert_eq!(
        read["contents"][0]["blob"],
        base64::engine::general_purpose::STANDARD.encode(png)
    );

    let both = json!({"artifact":artifact,"data":"AA=="});
    assert_eq!(save(both, true).await.unwrap_err().kind(), "invalid_param");
    let unknown = json!({"artifact":"01ARZ3NDEKTSV4RRFFQ69G5FAV:01ARZ3NDEKTSV4RRFFQ69G5FAV"});
    assert_eq!(save(unknown, true).await.unwrap_err().kind(), "not_found");
    let outside = json!({"artifact":artifact,"filename":"c.png"});
    assert_eq!(
        save(outside, false).await.unwrap_err().kind(),
        "invalid_param"
    );
    fixture.close().await;
}

fn images(content: &[rmcp::model::ContentBlock]) -> Vec<(String, String)> {
    content
        .iter()
        .filter_map(|block| block.as_image())
        .map(|image| (image.mime_type.clone(), image.data.clone()))
        .collect()
}

#[tokio::test]
async fn an_agent_sees_two_pictures_side_by_side_before_first() {
    use labby_gateway::gateway::code_mode::native::CodeModeNativeProvider as _;
    let fixture = fixture().await;
    // A GIF and a PNG, so that the order shows.
    let gif = base64::engine::general_purpose::STANDARD.encode(b"GIF89a\x02\0\x03\0");
    let (_, before) = fixture
        .call(
            "stash.save_file",
            json!({"filename":"before.gif","data":gif}),
        )
        .await;
    let (_, after) = fixture
        .call(
            "stash.save_file",
            json!({"filename":"after.png","data":PNG}),
        )
        .await;
    let compare = json!({
        "file_id": found(&before, "file_id"),
        "other_file_id": found(&after, "file_id"),
    });
    let both = vec![
        ("image/gif".to_owned(), gif.clone()),
        ("image/png".to_owned(), PNG.to_owned()),
    ];

    let CallToolResponse::Complete(seen) = fixture
        .send(Fixture::request("stash.compare", &compare))
        .await
    else {
        panic!("expected a completed call");
    };
    assert_ne!(seen.is_error, Some(true));
    assert_eq!(images(&seen.content), both);
    // The pictures are in the answer once each, and not as text.
    let text = &seen.content[0].as_text().unwrap().text;
    assert!(!text.contains(PNG) && !text.contains(&gif), "{text}");
    let facts = seen
        .structured_content
        .clone()
        .unwrap_or_else(|| serde_json::from_str(text).unwrap());
    assert!(!facts.to_string().contains(PNG));
    assert!(facts.to_string().contains("\"same_type\":false"), "{facts}");
    assert_eq!(found(&facts, "before")["width"], 2);
    assert_eq!(found(&facts, "before")["height"], 3);
    assert_eq!(found(&facts, "identical"), false);

    // In one run a comparison counts as the two pictures it is.
    let provider = crate::mcp::codemode_native::CanonicalNativeProvider;
    let context = fixture.context();
    let guard =
        crate::mcp::codemode_native::register_native_request(fixture.running.service(), &context);
    let run = async |action: &str, params: &Value| {
        let request = Fixture::request(action, params);
        provider
            .call(guard.token(), request, false, None, None)
            .await
    };
    for _ in 0..2 {
        let CallToolResponse::Complete(result) = run("stash.compare", &compare).await.unwrap()
        else {
            panic!("expected a completed call");
        };
        assert_eq!(images(&result.content).len(), 0);
    }
    assert_eq!(
        run("stash.compare", &compare).await.unwrap_err().kind(),
        "quota_exceeded"
    );
    let look = json!({"file_id":found(&after, "file_id")});
    assert_eq!(
        run("stash.view", &look).await.unwrap_err().kind(),
        "quota_exceeded"
    );
    let shown = crate::mcp::codemode_native::take_pictures(guard.token());
    assert_eq!(images(&shown), [both.clone(), both].concat());
    // With three shown, a comparison no longer fits, and a single look does.
    for _ in 0..3 {
        run("stash.view", &look).await.unwrap();
    }
    assert_eq!(
        run("stash.compare", &compare).await.unwrap_err().kind(),
        "quota_exceeded"
    );
    run("stash.view", &look).await.unwrap();
    drop(guard);
    fixture.close().await;
}

#[tokio::test]
async fn an_agent_that_watches_a_folder_is_told_in_its_own_inbox() {
    use labby_gateway::gateway::code_mode::native::CodeModeNativeProvider as _;
    let store = crate::dispatch::codemode_notices::NoticeStore::memory().unwrap();
    let fixture = fixture_with(Arc::new(
        crate::mcp::runtime::McpRouteRuntime::with_notification_store(store.clone()),
    ))
    .await;
    let service = fixture.running.service();
    let watch = json!({"folder":"vml","valid_for_seconds":600});

    // A caller that no inbox can be made for is told so, and watches nothing.
    let refused = service
        .dispatch_caller_bound_service("stash", "stash.watch", watch.clone(), &fixture.context())
        .await
        .unwrap_err();
    assert_eq!(refused.kind(), "forbidden");

    let context = fixture.agent_context();
    let mut request = Fixture::request("stash.watch", &watch);
    let mut sent = context.clone();
    sent.meta = request.meta.take().unwrap_or_default();
    request.meta = Some(sent.meta.clone());
    let (failed, watching) = complete(
        service
            .boxed_call_tool_response_impl(request, sent)
            .await
            .unwrap(),
    );
    assert!(!failed, "{watching}");
    assert_eq!(found(&watching, "watching"), true);
    assert_eq!(found(&watching, "folder"), "vml");
    let inbox = found(&watching, "inbox").as_str().unwrap().to_owned();
    assert!(inbox.starts_with("inbox_"), "{inbox}");

    // Inside a Code Mode run the same caller has the same inbox.
    let provider = crate::mcp::codemode_native::CanonicalNativeProvider;
    let guard = crate::mcp::codemode_native::register_native_request(service, &context);
    let request = Fixture::request("stash.watch", &watch);
    let CallToolResponse::Complete(again) = provider
        .call(guard.token(), request, false, None, None)
        .await
        .unwrap()
    else {
        panic!("expected a completed call");
    };
    let again = again.structured_content.unwrap_or_else(|| {
        serde_json::from_str(&again.content[0].as_text().unwrap().text).unwrap()
    });
    assert_eq!(found(&again, "inbox"), inbox.as_str());
    drop(guard);

    // Someone else saves into the folder: here the person, in their browser.
    let id = fixture.save("shot.png", "vml/shots").await;
    fixture.save("other.png", "elsewhere").await;
    fixture.runtime.watches().settled().await;
    let recipient =
        crate::mcp::notice_identity::legacy_notice_recipient(service, &context).unwrap();
    let told = store
        .deliver(recipient, |batch| {
            Some((
                batch.notifications.len() + batch.notifications_remaining,
                batch.notifications[0].clone(),
            ))
        })
        .await
        .unwrap();
    let (count, notice) = told.expect("one notice waits for the watching agent");
    assert_eq!(count, 1);
    assert_eq!(notice.source, "labby.stash");
    assert_eq!(
        notice.message,
        format!(
            "A file landed in your stash folder \"vml/shots\": \"shot.png\" (4 bytes). Its ID is {id}."
        )
    );
    fixture.close().await;
}

#[tokio::test]
async fn a_labby_without_agent_notifications_cannot_watch() {
    let fixture = fixture().await;
    let refused = fixture
        .running
        .service()
        .dispatch_caller_bound_service(
            "stash",
            "stash.watch",
            json!({"folder":"vml"}),
            &fixture.agent_context(),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.kind(), "service_unavailable");
    assert!(refused.to_string().contains("notifications"), "{refused}");
    fixture.close().await;
}

#[tokio::test]
async fn a_run_hands_a_file_to_a_tool_as_its_owner_or_someone_it_is_shared_with() {
    use labby_gateway::gateway::code_mode::native::CodeModeNativeProvider as _;
    let fixture = fixture().await;
    let id = fixture.save("ta.png", "triage-temp").await;
    let provider = crate::mcp::codemode_native::CanonicalNativeProvider;

    // The owner's run gets the whole file under its own name, in a private
    // copy that goes away with the call.
    let context = fixture.context();
    let owner =
        crate::mcp::codemode_native::register_native_request(fixture.running.service(), &context);
    let handed = provider.open_stash_file(owner.token(), &id).await.unwrap();
    assert_eq!(handed.name, "ta.png");
    assert_eq!(handed.content_type, "image/png");
    assert_eq!(handed.size, 4);
    let bytes = std::fs::read(&handed.spool).unwrap();
    assert_eq!(bytes, [0x89, b'P', b'N', b'G']);
    assert_eq!(
        handed.sha256,
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes))
    );
    let copy = handed.spool.to_path_buf();
    drop(handed);
    assert!(!copy.exists());

    // Someone else signs in; the file is not theirs.
    fixture
        .access
        .store()
        .await
        .unwrap()
        .execute_test_statement(
            "INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES('eli-link','eli','external','https://accounts.google.com','eli',NULL,'active',1,1,1,1)",
        )
        .await
        .unwrap();
    let eli = labby_auth::VerifiedIdentity::external(
        labby_auth::Authenticator::BrowserSession,
        "https://accounts.google.com",
        "eli",
    )
    .unwrap();
    let context = fixture.context_as(&eli, "eli");
    let other =
        crate::mcp::codemode_native::register_native_request(fixture.running.service(), &context);
    let refused = async |token: &str, file_id: &str| {
        let error = provider.open_stash_file(token, file_id).await.unwrap_err();
        (error.kind().to_owned(), error.to_string())
    };
    let unknown = refused(other.token(), "01ARZ3NDEKTSV4RRFFQ69G5FAV").await;
    assert_eq!(unknown.0, "not_found");
    assert_eq!(refused(other.token(), &id).await, unknown, "not shared yet");
    assert_eq!(
        refused(owner.token(), "01ARZ3NDEKTSV4RRFFQ69G5FAV").await,
        unknown
    );

    // Shared, they can hand it over; once sharing stops, it is unknown again.
    let share = json!({"file_id":id,"grantee_principal_id":"eli"});
    let (_, state) = fixture.asked("stash.grants.create", &share).await;
    let (failed, granted) = fixture
        .answer("stash.grants.create", &share, state, true)
        .await;
    assert!(!failed, "{granted}");
    let shared = provider.open_stash_file(other.token(), &id).await.unwrap();
    assert_eq!(shared.name, "ta.png");
    assert_eq!(std::fs::read(&shared.spool).unwrap(), bytes);
    drop(shared);
    let revoke = json!({"file_id":id,"grant_id":found(&granted, "grant_id")});
    let (failed, revoked) = fixture.call("stash.grants.revoke", revoke).await;
    assert!(!failed, "{revoked}");
    assert_eq!(
        refused(other.token(), &id).await,
        unknown,
        "no longer shared"
    );

    // A run that has ended hands nothing over.
    let token = owner.token().to_owned();
    drop(owner);
    assert!(provider.open_stash_file(&token, &id).await.is_err());
    drop(other);
    fixture.close().await;
}

#[tokio::test]
async fn someone_who_left_the_team_is_told_nothing_more_by_a_running_watch() {
    let store = crate::dispatch::codemode_notices::NoticeStore::memory().unwrap();
    let fixture = fixture_with(Arc::new(
        crate::mcp::runtime::McpRouteRuntime::with_notification_store(store.clone()),
    ))
    .await;
    let access = fixture.access.store().await.unwrap();
    access
        .create_team(
            crate::access::CreateTeamInput::new(fixture.identity.clone(), "crew", "Crew").unwrap(),
        )
        .await
        .unwrap();
    access
        .execute_test_statement(
            "INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES('eli-link','eli','external','https://accounts.google.com','eli',NULL,'active',1,1,2,2)",
        )
        .await
        .unwrap();
    access
        .add_team_member(
            crate::access::AddTeamMemberInput::new(
                fixture.identity.clone(),
                "crew",
                "eli",
                crate::access::TeamRole::Member,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let eli = labby_auth::VerifiedIdentity::external(
        labby_auth::Authenticator::BrowserSession,
        "https://accounts.google.com",
        "eli",
    )
    .unwrap();
    let mut context = fixture.agent_context();
    let parts = context
        .extensions
        .get_mut::<axum::http::request::Parts>()
        .unwrap();
    parts.extensions.insert(eli);
    let auth = parts
        .extensions
        .get_mut::<labby_auth::auth_context::AuthContext>()
        .unwrap();
    auth.sub = "eli".into();
    auth.actor_key = Some("eli-agent".into());

    let service = fixture.running.service();
    let watch = json!({"folder":"vml","owner_kind":"team","owner_id":"crew"});
    service
        .dispatch_caller_bound_service("stash", "stash.watch", watch, &context)
        .await
        .unwrap();
    let save = async |name: &str| {
        let params = json!({
            "filename":name,"content":"x","folder":"vml","owner_kind":"team","owner_id":"crew"
        });
        let (failed, saved) = fixture.call("stash.save_text", params).await;
        assert!(!failed, "{saved}");
        fixture.runtime.watches().settled().await;
    };
    // What came since the last look: a notice comes again only after 30 seconds.
    let told = async || {
        let recipient =
            crate::mcp::notice_identity::legacy_notice_recipient(service, &context).unwrap();
        store
            .deliver(recipient, |batch| {
                let all = batch.notifications.iter();
                Some(all.map(|notice| notice.message.clone()).collect::<String>())
            })
            .await
            .unwrap()
            .unwrap_or_default()
    };
    save("before.md").await;
    assert!(told().await.contains("before.md"));
    access
        .execute_test_statement(
            "UPDATE team_memberships SET status='suspended' WHERE principal_id='eli'",
        )
        .await
        .unwrap();
    save("after.md").await;
    assert!(!told().await.contains("after.md"));
    // The watch itself still runs: it was only Eli who was not to hear.
    access
        .execute_test_statement(
            "UPDATE team_memberships SET status='active' WHERE principal_id='eli'",
        )
        .await
        .unwrap();
    save("again.md").await;
    let last = told().await;
    assert!(
        last.contains("again.md") && !last.contains("after.md"),
        "{last}"
    );
    fixture.close().await;
}

/// A snippet hands over what it looked at as a Code Mode run does.
#[tokio::test]
async fn a_picture_that_a_snippet_looks_at_comes_with_its_result() {
    let runner = crate::dispatch::gateway::config_store::test_labby_runner_spawn();
    let fixture = build_fixture(Default::default(), None, Some(runner)).await;
    let (_, saved) = fixture
        .call("stash.save_file", json!({"filename":"a.png","data":PNG}))
        .await;
    let source = "---\nname: look\ndescription: Looks at a picture\n---\n```js\nasync (input) => { await callTool('labby::stash', { action: 'stash.view', params: { file_id: input.id } }); return 'seen'; }\n```";
    let mut request =
        CallToolRequestParams::new("snippets").with_arguments(serde_json::Map::from_iter([
            ("action".to_owned(), "snippets.exec".into()),
            (
                "params".to_owned(),
                json!({"name":"look","body":source,"source_format":"markdown","params":{"id":found(&saved, "file_id")}}),
            ),
        ]));
    request.meta = Fixture::request("stash.view", &json!({})).meta;
    let CallToolResponse::Complete(result) = fixture.send(request).await else {
        panic!("expected a completed call");
    };
    assert_ne!(result.is_error, Some(true), "{result:?}");
    let pictures: Vec<_> = result
        .content
        .iter()
        .filter_map(|block| block.as_image())
        .map(|image| (&*image.mime_type, &*image.data))
        .collect();
    assert_eq!(pictures, [("image/png", PNG)]);
    fixture.close().await;
}

/// The sidebar page and the @-mentions show a person their own files only.
#[tokio::test]
async fn the_sidebar_page_and_mentions_offer_the_callers_own_files() {
    async fn ask(
        fixture: &Fixture,
        context: RequestContext<RoleServer>,
        tool: &'static str,
        arguments: Value,
    ) -> Value {
        let request = CallToolRequestParams::new(tool)
            .with_arguments(arguments.as_object().cloned().unwrap());
        let (failed, answer) = complete(
            fixture
                .running
                .service()
                .boxed_call_tool_response_impl(request, context)
                .await
                .unwrap(),
        );
        assert!(!failed, "{answer}");
        answer
    }
    let names = |answer: &Value, list: &str| {
        let mut names = answer[list]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    let fixture = fixture().await;
    let plan = fixture.save("plan.png", "work").await;
    fixture.save("photo.png", "").await;

    let home = ask(&fixture, fixture.context(), "labby_home", json!({})).await;
    assert_eq!(names(&home, "files"), ["photo.png", "plan.png"]);
    let search = json!({"query":"plan"});
    let home = ask(&fixture, fixture.context(), "labby_home", search.clone()).await;
    assert_eq!(names(&home, "files"), ["plan.png"]);
    assert_eq!(home["files"][0]["id"], plan.as_str());
    let mentions = ask(
        &fixture,
        fixture.context(),
        "labby_mentions",
        search.clone(),
    )
    .await;
    assert_eq!(
        mentions["items"][0]["uri"],
        format!("stash://me/files/{plan}")
    );

    fixture
        .access
        .store()
        .await
        .unwrap()
        .execute_test_statement(
            "INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES('eli-link','eli','external','https://accounts.google.com','eli',NULL,'active',1,1,1,1)",
        )
        .await
        .unwrap();
    let eli = labby_auth::VerifiedIdentity::external(
        labby_auth::Authenticator::BrowserSession,
        "https://accounts.google.com",
        "eli",
    )
    .unwrap();
    let context = fixture.context_as(&eli, "eli");
    let home = ask(&fixture, context.clone(), "labby_home", json!({})).await;
    assert_eq!(home["files"], json!([]));
    let mentions = ask(&fixture, context, "labby_mentions", search).await;
    assert!(!mentions.to_string().contains("stash://"), "{mentions}");
    fixture.close().await;
}

/// A script's delete asks in the run's own app, as `stash.delete` does, and the
/// run goes on once the person has answered.
#[tokio::test]
async fn a_script_deletes_a_resource_once_the_person_agrees() {
    drop(labby_runtime::mcp_extensions::install(
        &labby_runtime::mcp_extensions::McpExtensionsPreferences {
            filesystems: labby_runtime::mcp_extensions::ExtensionSwitch {
                enabled: Some(true),
            },
            ..Default::default()
        },
    ));
    let runner = crate::dispatch::gateway::config_store::test_labby_runner_spawn();
    let fixture = build_fixture(Default::default(), None, Some(runner)).await;
    let code = r#"async () => {
        const uri = "stash://me/tree/a.md";
        const made = await codemode.writeResource(uri, "x", { ifNoneMatch: "*" });
        const attempt = async (ifMatch) => {
            try { await codemode.deleteResource(uri, { ifMatch }); } catch (error) { return; }
        };
        await attempt("0");
        await attempt(made.revision);
        const kept = (await codemode.readResource(uri)).contents[0].text;
        const gone = await codemode.deleteResource(uri, { ifMatch: made.revision });
        return { kept, effect: gone.changes[0].effect };
    }"#;
    let request = || {
        let mut request = CallToolRequestParams::new("codemode").with_arguments(
            serde_json::Map::from_iter([("code".to_owned(), code.into())]),
        );
        request.meta = Fixture::request("stash.view", &json!({})).meta;
        request
    };
    let mut response = fixture.send(request()).await;
    for answer in [
        json!({"action":"decline"}),
        json!({"action":"accept","content":{"confirm":true}}),
    ] {
        let CallToolResponse::InputRequired(required) = response else {
            panic!("the run did not ask: {response:?}");
        };
        let asked = required.input_requests.unwrap();
        let (key, question) = asked.iter().next().unwrap();
        let question = serde_json::to_string(question).unwrap();
        assert!(question.contains("a.md"), "{question}");
        let mut next = request();
        next.request_state = required.request_state;
        next.input_responses = Some(BTreeMap::from([(key.clone(), answer)]));
        response = fixture.send(next).await;
    }
    let (failed, result) = complete(response);
    assert!(!failed, "{result}");
    let result = result.to_string();
    for part in [
        r#""error_kind":"conflict""#,
        r#""error_kind":"confirmation_required""#,
        r#""kept":"x""#,
        r#""effect":"deleted""#,
    ] {
        assert!(result.contains(part), "{part} in {result}");
    }
    assert_eq!(fixture.count().await, 0);
    fixture.close().await;
}

/// A delete goes to the Team's Stash that the request selected, like a write.
#[tokio::test]
async fn a_teams_file_is_deleted_as_a_resource() {
    use crate::mcp::resource_operations::Method;
    let fixture = fixture_with_public_url("https://labby.example").await;
    fixture
        .access
        .store()
        .await
        .unwrap()
        .create_team(
            crate::access::CreateTeamInput::new(fixture.identity.clone(), "crew", "Crew").unwrap(),
        )
        .await
        .unwrap();
    let mut context = fixture.context();
    context.meta.0.0.insert(
        OWNER_META_KEY.to_owned(),
        json!({"kind":"team","id":"crew"}),
    );
    let service = fixture.running.service();
    let uri = "stash://me/tree/plan.md";
    let write = json!({"uri":uri,"contents":{"text":"x"},"ifNoneMatch":"*"});
    let made = service
        .resource_operation(Method::Write, write, &context)
        .await
        .unwrap();
    assert_eq!(fixture.count().await, 0);
    let delete = async || {
        let params = json!({"uri":uri,"ifMatch":made["revision"]});
        service
            .resource_operation(Method::Delete, params, &context)
            .await
    };
    let error = delete().await.unwrap_err().data.unwrap();
    assert_eq!(error["kind"], "confirmation_required", "{error}");
    let address = error["approval_url"].as_str().unwrap();
    let person = fixture
        .access
        .resolve_file_stash_principal(fixture.identity.clone())
        .await
        .unwrap();
    fixture
        .runtime
        .approvals()
        .answer(person.as_str(), address.split_once("id=").unwrap().1, true)
        .unwrap();
    assert_eq!(delete().await.unwrap()["changes"][0]["effect"], "deleted");
    fixture.close().await;
}

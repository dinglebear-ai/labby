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
        crate::file_stash::FileStashRuntime::initialize(directory.path().join("stash")).await,
    );
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            directory.path().join("config.toml"),
            crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
        ),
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
        route_runtime: Default::default(),
        client_registry: Default::default(),
        transport_label: "http",
        route_scope: crate::mcp::route_scope::McpRouteScope::Root,
        relay_session_id: 0,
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
        let mut context =
            RequestContext::new(NumberOrString::Number(1), self.running.peer().clone());
        let (mut parts, ()) = axum::http::Request::new(()).into_parts();
        parts.extensions.insert(self.identity.clone());
        parts
            .extensions
            .insert(labby_auth::auth_context::AuthContext {
                sub: "owner".into(),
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
        provider.call(guard.token(), request, false, None).await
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
        provider.call(guard.token(), request, false, None).await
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

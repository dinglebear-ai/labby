//! Where an agent's saved output goes, asked the way a script's run asks.

use std::sync::Arc;

use labby_codemode::file_handles::RunArtifacts;
use labby_gateway::gateway::code_mode::native::CodeModeNativeProvider as _;
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, NumberOrString, ProtocolVersion, RequestMetaObject,
};
use rmcp::service::RunningService;
use serde_json::json;

use super::*;

struct Fixture {
    running: RunningService<RoleServer, LabMcpServer>,
    runtime: Arc<crate::file_stash::FileStashRuntime>,
    identity: labby_auth::VerifiedIdentity,
    directory: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = tempfile::tempdir().unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let access = crate::access::AccessRuntime::initialize(directory.path().join("access.db")).await;
    let access = Arc::new(access);
    let identity = labby_auth::VerifiedIdentity::external(
        labby_auth::Authenticator::BrowserSession,
        "https://accounts.google.com",
        "owner",
    )
    .unwrap();
    let owner = crate::access::BootstrapOwnerInput::new(identity.clone(), "Local", "Default");
    access.bootstrap_owner(owner.unwrap()).await.unwrap();
    let stash = directory.path().join("stash");
    let runtime = crate::file_stash::FileStashRuntime::initialize(stash).await;
    let runtime = Arc::new(runtime.with_public_url(Some("https://labby.example/")));
    let manager = crate::dispatch::gateway::config_store::test_gateway_manager(
        directory.path().join("config.toml"),
        crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
    );
    let mut config = crate::config::LabConfig::default();
    config.code_mode.enabled = true;
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    let server = LabMcpServer {
        noted_caller: Default::default(),
        registry: Arc::new(crate::registry::build_default_registry()),
        access_runtime: access,
        installation_id: None,
        file_stash_runtime: Arc::clone(&runtime),
        gateway_manager: Some(Arc::new(manager)),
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
        runtime,
        identity,
        directory,
    }
}

impl Fixture {
    fn context(&self) -> RequestContext<RoleServer> {
        let mut context =
            RequestContext::new(NumberOrString::Number(1), self.running.peer().clone());
        context.meta = RequestMetaObject::with_client_context(
            ProtocolVersion::V_2026_07_28,
            Implementation::new("test-client", "1.0.0"),
            ClientCapabilities::default(),
        );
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

    /// An agent's own stash call, and the data that it got.
    async fn call(&self, action: &str, params: Value) -> Value {
        let arguments = json!({"action": action, "params": params});
        let request = CallToolRequestParams::new("stash")
            .with_arguments(arguments.as_object().unwrap().clone());
        let service = self.running.service();
        let answer = service
            .boxed_call_tool_response_impl(request, self.context())
            .await
            .unwrap();
        let CallToolResponse::Complete(result) = answer else {
            panic!("{action} asked a question");
        };
        assert_ne!(result.is_error, Some(true), "{action}: {result:?}");
        let answer = result.structured_content.unwrap();
        answer.get("data").unwrap_or(&answer).clone()
    }

    async fn close(self) {
        self.running.cancel().await.unwrap();
        self.runtime.shutdown().await;
        drop(self.directory);
    }
}

fn run(fixture: &Fixture) -> RunArtifacts {
    let store = fixture.directory.path().join("artifacts");
    RunArtifacts::new(
        store.join(ulid::Ulid::new().to_string()),
        labby_codemode::CodeModeCaller::TrustedLocal,
        labby_codemode::ToolScope::default(),
    )
}

/// What a script hears of an artifact that it saved at `path`.
async fn keep(
    token: &str,
    artifacts: &RunArtifacts,
    path: &str,
    text: &str,
    choice: StashChoice,
) -> Result<Option<Value>, ToolError> {
    let saved = artifacts.save(None, "text/html", text.as_bytes()).await;
    let keep = ArtifactToKeep {
        artifact_id: saved.unwrap().artifact_id.unwrap(),
        path: path.into(),
        content_type: "text/html".into(),
        choice,
        in_chat: None,
    };
    let provider = crate::mcp::codemode_native::CanonicalNativeProvider;
    provider.keep_artifact(token, keep, artifacts.clone()).await
}

#[tokio::test]
async fn what_an_agent_makes_is_in_its_own_part_of_the_stash() {
    let fixture = fixture().await;
    let context = fixture.context();
    let guard =
        crate::mcp::codemode_native::register_native_request(fixture.running.service(), &context);
    let artifacts = run(&fixture);
    let keep = async |path: &str, text: &str, choice: StashChoice| {
        keep(guard.token(), &artifacts, path, text, choice)
            .await
            .unwrap()
            .unwrap()
    };
    let first = keep("reports/week.html", "<p>1", StashChoice::Unsaid).await;
    assert_eq!(first["folder"], "agents/test-client/reports");
    assert_eq!(first["display_name"], "week.html");
    assert!(first["expires_at"].is_i64(), "{first}");

    // The agent can use it at once, and the same path is its next version.
    let second = keep("reports/week.html", "<p>2", StashChoice::Unsaid).await;
    assert_eq!(second["file_id"], first["file_id"]);
    let id = json!({"file_id": first["file_id"]});
    let file = fixture.call("stash.metadata", id).await;
    assert_eq!(file["version_count"], 1);
    assert_eq!(file["saved_by"], "test-client");

    // Nobody asked to change one that was made to stay.
    let stays = json!({"filename":"plan.html","folder":"agents/test-client","data":"AAAA"});
    fixture.call("stash.save_file", stays).await;
    let plan = keep("plan.html", "<p>", StashChoice::Unsaid).await;
    assert_eq!(plan["display_name"], "plan (2).html");
    assert!(plan["expires_at"].is_i64(), "{plan}");
    let again = keep("plan.html", "<p>", StashChoice::Unsaid).await;
    assert_eq!(again["file_id"], plan["file_id"]);

    // Nor one that others can open.
    let link = json!({"file_id": first["file_id"]});
    fixture.call("stash.public_links.create", link).await;
    let third = keep("reports/week.html", "<p>3", StashChoice::Unsaid).await;
    assert_eq!(third["display_name"], "week (2).html");

    // A name too long to search for is kept too.
    let long = format!("{}.html", "n".repeat(200));
    let long = keep(&long, "<p>", StashChoice::Unsaid).await;
    assert!(long["file_id"].is_string(), "{long}");

    let choice = |folder: Option<&str>, expires_in_seconds| StashChoice::Yes {
        folder: folder.map(str::to_owned),
        expires_in_seconds,
    };
    let asked = keep("a/b.html", "<p>", choice(Some("reports"), None)).await;
    assert_eq!(
        (&asked["folder"], &asked["display_name"]),
        (&json!("reports"), &json!("b.html"))
    );
    assert!(asked.get("expires_at").is_none());
    assert!(keep("c.html", "<p>", choice(None, Some(60))).await["expires_at"].is_i64());
    fixture.close().await;
}

#[tokio::test]
async fn a_copy_that_was_asked_for_says_what_went_wrong() {
    let fixture = fixture().await;
    let context = fixture.context();
    let guard =
        crate::mcp::codemode_native::register_native_request(fixture.running.service(), &context);
    let artifacts = run(&fixture);
    let asked = || StashChoice::Yes {
        folder: Some("a//b".into()),
        expires_in_seconds: None,
    };
    let refused = keep(guard.token(), &artifacts, "a.html", "<p>", asked()).await;
    assert_eq!(refused.unwrap_err().kind(), "invalid_param");

    // Without a Stash, only a script that asked hears of it.
    for (choice, told) in [(StashChoice::Unsaid, false), (asked(), true)] {
        let answer = keep("nativectx_gone", &artifacts, "a.html", "<p>", choice).await;
        assert_eq!(answer.is_err(), told);
        assert_eq!(answer.unwrap_or_default(), None);
    }
    let stats = fixture.call("stash.stats", json!({})).await;
    assert_eq!(stats["owned_file_count"], 0);
    fixture.close().await;
}

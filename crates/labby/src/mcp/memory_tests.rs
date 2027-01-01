use std::sync::Arc;

use labby_auth::{Authenticator, VerifiedIdentity};
use rmcp::RoleServer;
use rmcp::model::NumberOrString;
use rmcp::service::{RequestContext, RunningService};
use serde_json::{Value, json};

use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::TestLabHomeGuard;
use crate::mcp::route_scope::McpRouteScope;
use crate::mcp::server::LabMcpServer;

struct Labby {
    running: RunningService<RoleServer, LabMcpServer>,
    _home: TestLabHomeGuard,
    _folder: tempfile::TempDir,
}

fn person(name: &str) -> VerifiedIdentity {
    VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        name,
    )
    .unwrap()
}

async fn labby(route_scope: McpRouteScope) -> Labby {
    use std::os::unix::fs::PermissionsExt as _;
    let folder = tempfile::tempdir().unwrap();
    std::fs::set_permissions(folder.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = std::fs::canonicalize(folder.path()).unwrap();
    let access = Arc::new(crate::access::AccessRuntime::initialize(root.join("access.db")).await);
    access
        .bootstrap_owner(
            crate::access::BootstrapOwnerInput::new(person("owner"), "Local", "Default").unwrap(),
        )
        .await
        .unwrap();
    crate::access::test_support::add_eli(&access).await;
    let server = LabMcpServer {
        registry: Arc::new(crate::registry::build_default_registry()),
        access_runtime: access,
        installation_id: None,
        file_stash_runtime: Arc::new(
            crate::file_stash::FileStashRuntime::initialize(root.join("stash")).await,
        ),
        gateway_manager: None,
        peers: Default::default(),
        code_mode_app_state: Default::default(),
        last_listed_tool_contract: Default::default(),
        route_runtime: Default::default(),
        client_registry: Default::default(),
        transport_label: "http",
        route_scope,
        relay_session_id: 0,
        noted_caller: Default::default(),
        code_mode_widget_callbacks_enabled_for_test: false,
    };
    let (transport, _client) = tokio::io::duplex(64);
    Labby {
        running: rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        ),
        _home: TestLabHomeGuard::set(root),
        _folder: folder,
    }
}

impl Labby {
    async fn call(
        &self,
        who: Option<&str>,
        action: &str,
        params: Value,
    ) -> Result<Value, ToolError> {
        let mut context =
            RequestContext::new(NumberOrString::Number(1), self.running.peer().clone());
        if let Some(who) = who {
            let (mut parts, ()) = axum::http::Request::new(()).into_parts();
            parts.extensions.insert(person(who));
            parts
                .extensions
                .insert(labby_auth::auth_context::AuthContext {
                    sub: who.into(),
                    issuer: "https://accounts.google.com".into(),
                    scopes: vec!["lab".into()],
                    actor_key: None,
                    email: None,
                    via_session: false,
                    csrf_token: None,
                });
            context.extensions.insert(parts);
        }
        self.running
            .service()
            .dispatch_caller_bound_service("memory", action, params, &context)
            .await
    }
}

#[tokio::test]
async fn an_agent_reaches_the_facts_of_its_own_person_only() {
    let labby = labby(McpRouteScope::Root).await;
    let text = "Billing questions go to Riley";
    let saved = labby
        .call(Some("owner"), "memory.save", json!({"text": text}))
        .await
        .unwrap();
    assert_eq!(saved["saved"], true);
    let query = json!({"query": "billing"});
    let found = labby
        .call(Some("owner"), "memory.search", query.clone())
        .await;
    assert_eq!(found.unwrap()["facts"][0]["text"], text);
    let found = labby
        .call(Some("eli"), "memory.search", query.clone())
        .await;
    assert_eq!(found.unwrap()["facts"], json!([]));
    let denied = labby.call(None, "memory.search", query).await;
    assert_eq!(denied.unwrap_err().kind(), "forbidden");
    let off = labby
        .call(Some("owner"), "memory.settings", json!({"on": false}))
        .await;
    assert_eq!(off.unwrap_err().kind(), "forbidden");
}

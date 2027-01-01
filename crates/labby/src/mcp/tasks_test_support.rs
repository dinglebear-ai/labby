//! MCP Task test fixtures shared by the tool task and Code Mode input suites.
use std::sync::Arc;

use rmcp::RoleServer;
use rmcp::model::{
    ClientCapabilities, Implementation, NumberOrString, ProtocolVersion, RequestMetaObject,
};
use rmcp::service::RequestContext;

use crate::access::test_support::fixture;
use crate::mcp::server::LabMcpServer;

pub(crate) async fn server_fixture() -> (
    tempfile::TempDir,
    LabMcpServer,
    crate::access::AccessStore,
    labby_auth::VerifiedIdentity,
) {
    let (directory, store, owner) = fixture().await;
    let server = LabMcpServer {
        registry: Arc::new(crate::registry::build_default_registry()),
        access_runtime: Arc::new(
            crate::access::AccessRuntime::initialize(directory.path().join("access.db")).await,
        ),
        installation_id: None,
        file_stash_runtime: Arc::new(crate::file_stash::FileStashRuntime::blocked()),
        #[cfg(feature = "gateway")]
        gateway_manager: None,
        peers: Default::default(),
        code_mode_app_state: Default::default(),
        last_listed_tool_contract: Default::default(),
        route_runtime: Default::default(),
        #[cfg(feature = "gateway")]
        client_registry: Default::default(),
        transport_label: "http",
        route_scope: Default::default(),
        relay_session_id: 0,
        noted_caller: Default::default(),
        code_mode_widget_callbacks_enabled_for_test: false,
    };
    (directory, server, store, owner)
}

pub(crate) fn context(
    peer: rmcp::service::Peer<RoleServer>,
    identity: &labby_auth::VerifiedIdentity,
    tasks: bool,
) -> RequestContext<RoleServer> {
    let mut context = RequestContext::new(NumberOrString::Number(1), peer);
    context.extensions.insert(identity.clone());
    let (mut parts, _) = axum::http::Request::new(()).into_parts();
    parts
        .extensions
        .insert(labby_auth::auth_context::AuthContext {
            sub: "owner-subject".into(),
            issuer: "https://accounts.google.com".into(),
            scopes: vec!["lab".into()],
            actor_key: None,
            email: None,
            via_session: false,
            csrf_token: None,
        });
    context.extensions.insert(parts);
    context.meta = RequestMetaObject::with_client_context(
        ProtocolVersion::V_2026_07_28,
        Implementation::new("task-test", "1"),
        if tasks {
            ClientCapabilities::builder().enable_tasks().build()
        } else {
            ClientCapabilities::default()
        },
    );
    context
}

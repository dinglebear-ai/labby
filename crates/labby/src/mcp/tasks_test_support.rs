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
        access_runtime: Arc::new(
            crate::access::AccessRuntime::initialize(directory.path().join("access.db")).await,
        ),
        transport_label: "http",
        route_scope: Default::default(),
        ..LabMcpServer::for_test()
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
        .insert(labby_auth::auth_context::AuthContext::new(
            "owner-subject",
            vec!["lab".into()],
            "https://accounts.google.com",
        ));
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

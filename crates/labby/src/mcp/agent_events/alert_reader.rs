//! Which of Labby's servers and runs a caller may be told about.

use std::sync::Arc;

use futures::future::BoxFuture;
use labby_auth::auth_context::AuthContext;
use rmcp::{RoleServer, service::RequestContext};

use super::proxy::{Access, upstream_visible};
use crate::dispatch::agent_events::AlertReader;
use crate::dispatch::gateway::manager::GatewayManager;
use crate::mcp::{context, notice_identity, route_scope::McpRouteScope, server::LabMcpServer};

/// The facts of one caller's request that decide it. They outlive the request
/// without holding on to the server it came through.
pub(super) struct McpAlertReader {
    manager: Option<Arc<GatewayManager>>,
    route_scope: McpRouteScope,
    access_runtime: Arc<crate::access::AccessRuntime>,
    auth: Option<AuthContext>,
    subject: Option<String>,
    actor: Option<String>,
}

impl McpAlertReader {
    pub(super) fn new(server: &LabMcpServer, context: &RequestContext<RoleServer>) -> Self {
        Self {
            manager: server.gateway_manager.clone(),
            route_scope: server.route_scope.clone(),
            access_runtime: Arc::clone(&server.access_runtime),
            auth: context::auth_context_from_extensions(&context.extensions).cloned(),
            subject: server
                .event_subject(context)
                .map(|subject| subject.into_owned()),
            actor: notice_identity::run_owner(server, context),
        }
    }
}

impl AlertReader for McpAlertReader {
    fn sees<'a>(&'a self, server: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let Some(manager) = &self.manager else {
                return false;
            };
            let Some(config) = manager.upstream_config(server).await else {
                return false;
            };
            upstream_visible(
                &self.route_scope,
                &self.access_runtime,
                &config,
                self.auth.as_ref(),
                Access::Read,
            )
            .await
        })
    }

    fn subject(&self) -> Option<&str> {
        self.subject.as_deref()
    }

    fn actor(&self) -> Option<&str> {
        self.actor.as_deref()
    }
}

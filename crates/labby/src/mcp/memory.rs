//! Memory over MCP: an agent reads and keeps the facts of the person that it
//! works for.

use rmcp::RoleServer;
use rmcp::service::RequestContext;
use serde_json::Value;

use crate::dispatch::error::ToolError;
use crate::dispatch::memory::{Caller, authorize, dispatch_for_owner};
use crate::mcp::context::{auth_context_from_extensions, verified_identity_from_extensions};
use crate::mcp::server::LabMcpServer;
use crate::memory::Memory;

impl LabMcpServer {
    pub(super) async fn dispatch_memory(
        &self,
        action: &str,
        params: Value,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ToolError> {
        let forbidden = |message: &str| ToolError::Forbidden {
            message: message.to_owned(),
            required_scopes: Vec::new(),
        };
        // A team's endpoint is shared, and a person's facts are not.
        if self.route_scope.bound_team_id().is_some() {
            return Err(forbidden("memory is not there on a team's endpoint"));
        }
        let identity = verified_identity_from_extensions(&context.extensions)
            .cloned()
            .ok_or_else(|| forbidden("memory needs a verified person"))?;
        let ceiling = self
            .caller_ceiling(auth_context_from_extensions(&context.extensions))
            .ok_or_else(|| forbidden("memory needs a verified person"))?;
        let owner = authorize(&self.access_runtime, identity, ceiling, action, &params).await?;
        dispatch_for_owner(
            &Memory::of_installation()?,
            owner.as_str(),
            Caller::Agent,
            action,
            params,
        )
        .await
    }
}

#[cfg(all(test, feature = "gateway", target_os = "linux"))]
#[path = "memory_tests.rs"]
mod tests;

//! MCP adapter for snippets-specific request context.
//!
//! Saved snippet execution and promotion must preserve the MCP route authority.
//! This adapter threads the live gateway manager plus the route-derived Code Mode
//! capability scope into dispatch so snippets can only narrow caller authority.

use std::time::Instant;

use rmcp::ErrorData;
use rmcp::RoleServer;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use serde_json::{Map, Value};

use crate::dispatch::error::ToolError;
use crate::dispatch::snippets::dispatch::SnippetDispatchContext;
use crate::mcp::context::auth_context_from_extensions;
use crate::mcp::envelope::build_error;
use crate::mcp::result_format::{
    error_result_from_envelope, estimate_tokens_args, format_dispatch_result,
};
use crate::mcp::server::LabMcpServer;

fn execution_scope_for_route(
    route_scope: &crate::mcp::route_scope::McpRouteScope,
) -> crate::dispatch::gateway::code_mode::ToolScope {
    let scope = route_scope
        .protected_upstreams()
        .map(|allowed| {
            crate::dispatch::gateway::code_mode::ToolScope::scoped_namespaces(
                allowed.iter().cloned().collect(),
                Vec::new(),
            )
        })
        .unwrap_or_default()
        .with_resources_visible(route_scope.exposes_resources());
    route_scope.limit_tool_scope(scope)
}

impl LabMcpServer {
    /// This request's authority over snippets. Keep the guard for as long as
    /// the context is in use.
    async fn snippet_dispatch_context(
        &self,
        actor_key: Option<&str>,
        context: &RequestContext<RoleServer>,
    ) -> (SnippetDispatchContext, impl Send + use<>) {
        let auth = auth_context_from_extensions(&context.extensions);
        let authenticated_principal = self.request_subject(context).map(ToOwned::to_owned);
        let execution_scope = execution_scope_for_route(&self.route_scope);
        let capability_filter_fingerprint = execution_scope.fingerprint();
        let execution_scope = self.bind_linked_scope(execution_scope, context).await;
        let (execution_caller, execution_scope, request_grants) = self
            .mcp_code_mode_caller(context, false, execution_scope)
            .await;
        let dispatch_context = SnippetDispatchContext {
            actor_key: actor_key.map(ToOwned::to_owned),
            authenticated_principal,
            is_admin: auth.is_none_or(|auth| auth.scopes.iter().any(|scope| scope == "lab:admin")),
            route_scope: self.route_scope.label(),
            capability_filter_fingerprint,
            execution_scope,
            execution_caller,
            execution_surface: crate::dispatch::gateway::code_mode::CodeModeSurface::Mcp,
        };
        (dispatch_context, request_grants)
    }

    /// The snippets `snippets.list` shows this caller.
    pub(crate) async fn caller_snippets(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<Vec<labby_codemode::snippet::store::SnippetInfo>, ToolError> {
        #[derive(serde::Deserialize)]
        struct Listing {
            snippets: Vec<labby_codemode::snippet::store::SnippetInfo>,
        }
        let Some(manager) = &self.gateway_manager else {
            return Ok(Vec::new());
        };
        if !self.route_team_credentials_current().await {
            return Ok(Vec::new());
        }
        let actor_key = self.request_actor_key(context).map(ToOwned::to_owned);
        let (dispatch_context, _request_grants) = self
            .snippet_dispatch_context(actor_key.as_deref(), context)
            .await;
        let listed = crate::dispatch::snippets::dispatch::dispatch_with_manager_and_context(
            manager,
            "snippets.list",
            serde_json::json!({}),
            Some(dispatch_context),
        )
        .await?;
        serde_json::from_value::<Listing>(listed)
            .map(|listing| listing.snippets)
            .map_err(|error| ToolError::internal_message(error.to_string()))
    }

    pub(crate) async fn call_snippets_contextual_impl(
        &self,
        action: &str,
        params: Value,
        args: &Map<String, Value>,
        start: Instant,
        subject: &str,
        actor_key: Option<&str>,
        context: &RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let service = "snippets";
        let Some(manager) = &self.gateway_manager else {
            let envelope = build_error(
                service,
                action,
                "internal_error",
                "gateway manager not wired",
            );
            return Ok(error_result_from_envelope(envelope));
        };

        // A captured namespace ceiling does not establish that its team binding
        // is still current. Match the generic Code Mode execution gate.
        if !self.route_team_credentials_current().await {
            return Ok(error_result_from_envelope(build_error(
                service,
                action,
                "forbidden",
                "Gateway credential is unavailable",
            )));
        }

        let (dispatch_context, _request_grants) =
            self.snippet_dispatch_context(actor_key, context).await;
        let native_token = dispatch_context
            .execution_scope
            .request_native_context()
            .map(str::to_owned);

        let mut result = crate::dispatch::snippets::dispatch::dispatch_with_manager_and_context(
            manager,
            action,
            params,
            Some(dispatch_context),
        )
        .await;
        let labels = match &mut result {
            Ok(response) => crate::dispatch::snippets::take_run_meta(response),
            Err(error) => crate::dispatch::snippets::take_error_meta(error),
        };
        let result = result.map_err(anyhow::Error::from);
        let elapsed_ms = start.elapsed().as_millis();
        let input_tokens = estimate_tokens_args(args);
        let (mut result, outcome) = format_dispatch_result(
            result,
            service,
            action,
            elapsed_ms,
            subject,
            actor_key,
            input_tokens,
        );
        let max_bytes = manager
            .code_mode_config()
            .await
            .response_envelope_max_bytes();
        crate::mcp::labels::label_run(&mut result, labels, max_bytes);
        self.trace_dispatch_outcome(context, service, action, elapsed_ms, outcome);
        // What a snippet looked at comes beside its result, as for `codemode`.
        if let Some(token) = &native_token
            && result.is_error != Some(true)
        {
            let pictures = crate::mcp::codemode_native::take_pictures(token);
            result.content.extend(pictures);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::call_tool_codemode::execution_caller_for_mcp;
    use crate::mcp::route_scope::McpRouteScope;

    #[test]
    fn protected_route_becomes_a_namespace_scoped_snippet_authority() {
        let route = McpRouteScope::protected_subset("team-route", ["alpha"], ["snippets"], true);

        let scope = execution_scope_for_route(&route);

        assert!(scope.is_scoped());
        assert!(scope.allows("alpha", "tool1"));
        assert!(!scope.allows("beta", "tool2"));
    }

    #[test]
    fn root_route_keeps_trusted_local_snippet_authority_unscoped() {
        let scope = execution_scope_for_route(&McpRouteScope::Root);

        assert!(!scope.is_scoped());
        assert!(scope.allows("alpha", "tool1"));
        assert!(scope.allows("beta", "tool2"));
    }

    #[test]
    fn authenticated_mcp_snippet_caller_preserves_identity_instead_of_becoming_trusted_local() {
        let scopes = vec!["lab:admin".to_string()];
        let caller = execution_caller_for_mcp(Some(&scopes), Some("alice".to_string()), None, None);

        assert!(!matches!(
            caller,
            crate::dispatch::gateway::code_mode::CodeModeCaller::TrustedLocal
        ));
        assert_eq!(caller.subject(), Some("alice"));
        assert!(caller.is_admin());
    }

    #[test]
    fn authenticated_mcp_snippet_caller_preserves_host_provider_context() {
        let scopes = vec!["lab:admin".to_string()];
        let caller = execution_caller_for_mcp(
            Some(&scopes),
            Some("alice".to_string()),
            Some(("provider-secret", "request-7")),
            Some("scope-token"),
        );

        assert_eq!(caller.subject(), Some("alice"));
        assert_eq!(caller.host_provider_token(), Some("provider-secret"));
    }
}

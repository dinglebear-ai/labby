//! Serving a Labby that links to this one.
//!
//! It asks what its caller could reach here through `codemode`
//! (`ai.dinglebear.labby/linked/list`) and then calls one of those tools by the
//! name it was given, with the same key in `_meta`. Both are held to what a
//! `codemode` run by the same caller may do: the marker opens no tool that
//! `codemode` would not.

use labby_codemode::ToolScope;
use labby_gateway::gateway::sign_in::is_sign_in_kind;
use labby_gateway::upstream::pool::linked_wire::{
    LinkedListParams, LinkedListResult, MAX_LINK_HOPS, instance_id,
};
use rmcp::RoleServer;
use rmcp::model::{CustomRequest, CustomResult, ErrorData};
use rmcp::service::RequestContext;
use serde_json::Value;

use crate::dispatch::error::ToolError;
use crate::mcp::call_tool_upstream::PreResolvedUpstreamTool;
use crate::mcp::context::{
    AbsentAuth, auth_context_from_extensions, code_mode_read_scope_allowed,
    oauth_upstream_subject_for_request, tool_execute_scope_allowed, upstream_tool_is_read_only,
};
use crate::mcp::server::LabMcpServer;

/// Name of the route of a call that another Labby marked.
pub(crate) const LINKED_ROUTE: &str = "linked_labby";

/// How much of Code Mode a caller may use here.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    Full,
    ReadOnly,
}

fn forbidden(message: &str) -> ToolError {
    ToolError::Forbidden {
        message: message.to_owned(),
        required_scopes: vec!["lab".to_owned(), "lab:admin".to_owned()],
    }
}

/// Refuse a call of NAME that came through too many links.
pub(crate) fn check_hops(name: &str, hops: u64) -> Result<(), ToolError> {
    if hops <= MAX_LINK_HOPS {
        return Ok(());
    }
    Err(ToolError::Sdk {
        sdk_kind: "invalid_param".to_owned(),
        message: format!(
            "`{name}` was passed through more than {MAX_LINK_HOPS} linked Labbys; check them for a loop"
        ),
    })
}

fn as_error_data(error: &ToolError) -> ErrorData {
    let data = serde_json::to_value(error).ok();
    let message = error.user_message().to_owned();
    match error.kind() {
        "invalid_param" => ErrorData::invalid_params(message, data),
        "forbidden" => ErrorData::invalid_request(message, data),
        _ => ErrorData::internal_error(message, data),
    }
}

impl LabMcpServer {
    /// What the caller may do through `codemode` or `codemode_read` on this
    /// route, or `None` when neither is open to it.
    async fn linked_reach(&self, context: &RequestContext<RoleServer>) -> Option<Reach> {
        let manager = self.gateway_manager.as_ref()?;
        let auth = auth_context_from_extensions(&context.extensions);
        if auth.is_none() && self.absent_auth_trust() == AbsentAuth::Untrusted {
            return None;
        }
        if tool_execute_scope_allowed(auth) {
            return Some(Reach::Full);
        }
        (code_mode_read_scope_allowed(auth) && manager.code_mode_read_tool_enabled().await)
            .then_some(Reach::ReadOnly)
    }

    /// The scope of a `codemode` run by this caller on this route.
    fn linked_scope(&self, reach: Reach) -> ToolScope {
        let scope = self
            .route_scope
            .protected_upstreams()
            .map(|allowed| {
                ToolScope::scoped_namespaces(allowed.iter().cloned().collect(), Vec::new())
            })
            .unwrap_or_default();
        let scope = self
            .route_scope
            .limit_tool_scope(scope)
            .with_resources_visible(self.route_scope.exposes_resources());
        match reach {
            Reach::Full => scope,
            Reach::ReadOnly => scope.read_only(),
        }
    }

    /// Answer `ai.dinglebear.labby/linked/list`.
    pub(crate) async fn handle_linked_list(
        &self,
        request: &CustomRequest,
        context: &RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        let params = request
            .params_as::<LinkedListParams>()
            .map_err(|error| ErrorData::invalid_params(error.to_string(), None))?
            .unwrap_or_default();
        let result = Box::pin(self.linked_list(params, context))
            .await
            .map_err(|error| as_error_data(&error))?;
        serde_json::to_value(result)
            .map(CustomResult::new)
            .map_err(|error| ErrorData::internal_error(error.to_string(), None))
    }

    async fn linked_list(
        &self,
        params: LinkedListParams,
        context: &RequestContext<RoleServer>,
    ) -> Result<LinkedListResult, ToolError> {
        let empty = LinkedListResult {
            instance: instance_id().to_owned(),
            revision: "empty".to_owned(),
            ..LinkedListResult::default()
        };
        // Without Code Mode, `tools/list` already holds every tool here. A
        // loadout without direct tools has none to list.
        if !self.code_mode_visibility().await.hides_raw_tools() || !self.route_scope.exposes_tools()
        {
            return Ok(empty);
        }
        let Some(manager) = &self.gateway_manager else {
            return Ok(empty);
        };
        let reach = self
            .linked_reach(context)
            .await
            .ok_or_else(|| forbidden("listing what is behind this Labby requires a lab scope"))?;
        if !self.route_team_credentials_current().await {
            return Err(forbidden("Gateway credential is unavailable"));
        }
        let scope = self.linked_scope(reach);
        let (caller, scope, _request_grants) = self
            .mcp_code_mode_caller(context, reach == Reach::ReadOnly, scope)
            .await;
        manager
            .list_for_linked_labby(
                params,
                &caller,
                self.code_mode_surface(),
                &scope,
                self.route_scope.exposes_resources(),
            )
            .await
    }

    /// The tool named by a call that a linked Labby marked, or why it may not
    /// run. HOPS counts the Labbys the call already passed through. READ_ONLY
    /// says that it comes from a run that may only read. An error names the
    /// upstream whose sign-in lapsed, if that is why.
    pub(crate) async fn resolve_marked_call(
        &self,
        id: &str,
        hops: u64,
        read_only: bool,
        context: &RequestContext<RoleServer>,
    ) -> Result<PreResolvedUpstreamTool, (ToolError, Option<String>)> {
        let plain = |error| (error, None);
        check_hops(id, hops).map_err(plain)?;
        let reach = self.linked_reach(context).await.ok_or_else(|| {
            plain(forbidden(
                "calling a tool behind this Labby requires a lab scope",
            ))
        })?;
        let reach = if read_only { Reach::ReadOnly } else { reach };
        let Some(manager) = &self.gateway_manager else {
            return Err(plain(ToolError::Sdk {
                sdk_kind: "unknown_tool".to_owned(),
                message: format!("unknown tool `{id}`"),
            }));
        };
        let owner = self.request_runtime_owner(context);
        let subject = self.route_oauth_subject(oauth_upstream_subject_for_request(
            auth_context_from_extensions(&context.extensions),
            self.request_subject(context),
        ));
        let scope = self.linked_scope(reach);
        let found = manager
            .resolve_marked_tool(id, &scope, Some(&owner), subject.as_deref())
            .await;
        let (upstream_name, tool) = match found {
            Ok(found) => found,
            Err(error) if is_sign_in_kind(error.kind()) => {
                return Err((error, manager.marked_tool_upstream(id, &scope).await));
            }
            Err(error) => return Err(plain(error)),
        };
        if reach == Reach::ReadOnly && !upstream_tool_is_read_only(&tool.tool) {
            return Err(plain(forbidden(&format!(
                "`{id}` is not read-only; it requires a run that may write and one of scopes: lab, lab:admin"
            ))));
        }
        Ok(PreResolvedUpstreamTool {
            upstream_name,
            tool,
            route: LINKED_ROUTE,
        })
    }

    /// Names that a namespace filter of this run may use for what is behind a
    /// link its route allows.
    pub(crate) async fn linked_filter_names(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> std::collections::BTreeSet<String> {
        let Some(manager) = &self.gateway_manager else {
            return Default::default();
        };
        manager
            .linked_namespace_names(
                self.route_scope.allowed_upstreams(),
                self.linked_subject(context).as_deref(),
            )
            .await
    }

    /// Tell SCOPE what is behind the links it names.
    pub(crate) async fn bind_linked_scope(
        &self,
        scope: ToolScope,
        context: &RequestContext<RoleServer>,
    ) -> ToolScope {
        match &self.gateway_manager {
            Some(manager) => {
                manager
                    .bind_linked_namespaces(scope, self.linked_subject(context).as_deref())
                    .await
            }
            None => scope,
        }
    }

    fn linked_subject(&self, context: &RequestContext<RoleServer>) -> Option<String> {
        self.route_oauth_subject(oauth_upstream_subject_for_request(
            auth_context_from_extensions(&context.extensions),
            self.request_subject(context),
        ))
        .map(std::borrow::Cow::into_owned)
    }
}

/// Settings of the extension in this server's capabilities.
pub(crate) fn extension_settings() -> serde_json::Map<String, Value> {
    labby_gateway::upstream::pool::linked_wire::linked_extension_settings()
}

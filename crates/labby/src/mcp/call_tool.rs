//! `call_tool` dispatch entry: arg parse + service lookup, the gateway
//! meta-tool routing, the post-meta-tool gates
//! (visibility / action-allowed / code_mode-hidden / admin-scope /
//! destructive elicitation), the builtin dispatch branch, and the
//! fall-through to the upstream proxy tail.
//!
//! Extracted from `server.rs` (bead `lab-kvji.24.1.5`) as an inherent
//! `impl LabMcpServer` method. The `ServerHandler` trait impl in
//! `server.rs` keeps a one-line delegator.
//!
//! Registered built-ins reach destructive confirmation after the route, visibility,
//! action policy, Code Mode and caller-scope gates. The Code Mode and upstream
//! branches live in `call_tool_codemode.rs` / `call_tool_upstream.rs`.

#[cfg(feature = "gateway")]
use std::time::SystemTime;
use std::{future::Future, pin::Pin, sync::Arc, time::Instant};

use rmcp::ErrorData;
use rmcp::RoleServer;
use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock};
use rmcp::service::RequestContext;
use serde_json::Value;
#[cfg(feature = "gateway")]
use tracing::Instrument as _;

#[cfg(test)]
const MAX_DEPOT_PUBLISH_ARCHIVE_BYTES: usize = crate::dispatch::depot_publish::MAX_ARCHIVE_BYTES;
#[cfg(test)]
const MAX_DEPOT_PUBLISH_BASE64_BYTES: usize = crate::dispatch::depot_publish::MAX_BASE64_BYTES;

#[cfg(test)]
fn depot_publish_params(params: &Value) -> Result<(String, Vec<u8>, Option<String>), ToolError> {
    let request = crate::dispatch::depot_publish::PublishRequest::from_wire(params)?;
    Ok((request.filename, request.archive, request.namespace))
}

fn depot_publish_grant(
    context: &RequestContext<RoleServer>,
) -> Option<&labby_primitives::product_credential::BoundAccessGrant> {
    let parts = context.extensions.get::<axum::http::request::Parts>()?;
    let auth = parts
        .extensions
        .get::<labby_auth::auth_context::AuthContext>()?;
    if !auth
        .scopes
        .iter()
        .any(|scope| matches!(scope.as_str(), "lab" | "lab:admin"))
    {
        return None;
    }
    parts.extensions.get()
}

#[cfg(feature = "gateway")]
async fn project_depot_publish_authorized(
    server: &LabMcpServer,
    context: &RequestContext<RoleServer>,
) -> bool {
    let ProjectExecutionBinding::Bound {
        transport,
        identity,
    } = project_execution_binding(&context.extensions, SystemTime::now())
    else {
        return false;
    };
    let Some(manager) = server.gateway_manager.as_deref() else {
        return false;
    };
    crate::mcp::bound_access::bind_artifact_publish_access_context(
        server.access_runtime.as_ref(),
        manager,
        identity.clone(),
        transport.core().route().route_name(),
        transport.core().route().resource(),
        transport.core().route().project_id(),
    )
    .await
    .is_ok_and(|publish| publish.authorizes_publish_from(transport.core()))
}

#[cfg(feature = "gateway")]
fn depot_publish_revalidator(
    extensions: &rmcp::model::Extensions,
) -> Option<&crate::mcp::bound_access::DepotPublishRevalidator> {
    extensions
        .get::<axum::http::request::Parts>()?
        .extensions
        .get()
}

#[cfg(feature = "gateway")]
async fn revalidate_depot_publish(
    server: &LabMcpServer,
    context: &RequestContext<RoleServer>,
) -> Result<
    labby_primitives::product_credential::BoundAccessGrant,
    crate::dispatch::depot::DepotError,
> {
    use crate::dispatch::depot::DepotError;
    let original = depot_publish_grant(context).ok_or(DepotError::DelegationUnavailable)?;
    let revalidator =
        depot_publish_revalidator(&context.extensions).ok_or(DepotError::DelegationUnavailable)?;
    let current = revalidator.authorize().await?;
    if current != *original
        || !server
            .route_scope
            .allows_service(crate::dispatch::depot_publish::SERVICE)
        || !project_depot_publish_authorized(server, context).await
    {
        return Err(DepotError::DelegationUnavailable);
    }
    Ok(current)
}

use crate::dispatch::error::ToolError;
#[cfg(feature = "gateway")]
use crate::dispatch::gateway::manager::CallbackToolLookup;
#[cfg(feature = "gateway")]
use crate::dispatch::upstream::types::UpstreamTool;
#[cfg(feature = "gateway")]
use crate::mcp::bound_access::{ProjectExecutionBinding, project_execution_binding};
#[cfg(feature = "gateway")]
use crate::mcp::call_tool_upstream::PreResolvedUpstreamTool;
use crate::mcp::catalog::SERVER_LOGS_TOOL_NAME;
#[cfg(feature = "gateway")]
use crate::mcp::catalog::{
    ADD_SERVER_TOOL_NAME, CODE_MODE_READ_TOOL_NAME, CODE_MODE_TOOL_NAME, CODE_MODE_UI_TOOL_NAME,
    GATEWAY_STATUS_TOOL_NAME, MCP_APP_TOOL_NAME, SETTINGS_TOOL_NAME,
};
#[cfg(feature = "gateway")]
use crate::mcp::catalog_coalesce::schedule_catalog_notification;
#[cfg(feature = "gateway")]
use crate::mcp::catalog_notifications::CatalogNotificationChanges;
use crate::mcp::context::{
    auth_context_from_extensions, code_mode_read_scope_allowed, openai_session_fingerprint,
    propagated_caller_auth, resolve_caller_authorization, tool_execute_builtin_action_allowed,
    tool_execute_scope_allowed,
};
use crate::mcp::envelope::{build_error, build_error_extra};
#[cfg(feature = "gateway")]
use crate::mcp::handlers_resources::admin_app_resources_visible;
use crate::mcp::logging::{DispatchLogOutcome, LoggingLevel};
#[cfg(feature = "gateway")]
use crate::mcp::permanent_tools::PermanentToolId;
use crate::mcp::result_format::{
    error_result_from_envelope, estimate_tokens_args, format_dispatch_result, tool_error_envelope,
};
use crate::mcp::server::LabMcpServer;

#[cfg(feature = "gateway")]
async fn synthetic_gateway_authority(
    server: &LabMcpServer,
    context: &RequestContext<RoleServer>,
    action: &str,
) -> Result<Option<crate::access::GatewayActionAuthorization>, ToolError> {
    let denied = || ToolError::Forbidden {
        message: "Gateway operation is not authorized".into(),
        required_scopes: Vec::new(),
    };
    // The stdio owner has no access-store principal; it holds the CLI's
    // authority over this installation (see `is_stdio_local_owner`).
    if server.is_stdio_local_owner(context) {
        return Ok(None);
    }
    let identity = crate::mcp::context::verified_identity_from_extensions(&context.extensions)
        .cloned()
        .ok_or_else(denied)?;
    let ceiling = match (
        auth_context_from_extensions(&context.extensions),
        server.absent_auth_trust(),
    ) {
        (Some(auth), _) => crate::access::AuthorityCeiling::from_auth_context(auth),
        (None, crate::mcp::context::AbsentAuth::TrustedLocal) => {
            crate::access::AuthorityCeiling::trusted_local()
        }
        (None, crate::mcp::context::AbsentAuth::Untrusted) => return Err(denied()),
    };
    let authority = crate::access::authorize_gateway_action(
        &server.access_runtime,
        identity,
        ceiling,
        None,
        None,
        action,
    )
    .await?
    .ok_or_else(denied)?;
    authority.validate_before_external_effect().await?;
    Ok(Some(authority))
}

#[cfg(feature = "skills")]
pub(super) struct SkillLibraryCallbackBoundary {
    pub(super) identity: labby_auth::VerifiedIdentity,
    pub(super) scopes: Vec<String>,
    pub(super) product_credential_bound: bool,
}

#[cfg(feature = "skills")]
impl std::fmt::Debug for SkillLibraryCallbackBoundary {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SkillLibraryCallbackBoundary")
            .field("authenticator", &self.identity.authenticator())
            .field("scope_count", &self.scopes.len())
            .field("product_bound", &self.product_credential_bound)
            .finish()
    }
}

/// Project only host-established authentication facts into the Skill Library
/// app callback. Browser bridge metadata and cookies are deliberately outside
/// this boundary: an MCP App iframe can request an action, but it cannot mint
/// identity, scopes, or callback provenance.
#[cfg(feature = "skills")]
pub(super) fn skill_library_callback_boundary(
    parts: &axum::http::request::Parts,
) -> Result<SkillLibraryCallbackBoundary, ToolError> {
    use axum::http::header::COOKIE;

    let auth = parts
        .extensions
        .get::<labby_auth::auth_context::AuthContext>()
        .ok_or_else(|| ToolError::Forbidden {
            message: "Skill Library requires host-established authentication".to_owned(),
            required_scopes: Vec::new(),
        })?;
    if auth.via_session || parts.headers.contains_key(COOKIE) {
        return Err(ToolError::Forbidden {
            message: "Skill Library app callbacks require bearer authentication".to_owned(),
            required_scopes: vec![
                "lab:read".to_owned(),
                "lab".to_owned(),
                "lab:admin".to_owned(),
            ],
        });
    }
    let identity = parts
        .extensions
        .get::<labby_auth::VerifiedIdentity>()
        .cloned()
        .ok_or_else(|| ToolError::Forbidden {
            message: "Skill Library requires a verified host identity".to_owned(),
            required_scopes: Vec::new(),
        })?;
    let product_credential_bound =
        if identity.authenticator() == labby_auth::Authenticator::ProductCredential {
            let source = parts
                .extensions
                .get::<labby_primitives::product_credential::ProductCredentialGrant>();
            let bound = parts
                .extensions
                .get::<labby_primitives::product_credential::BoundAccessGrant>();
            match source.zip(bound) {
                Some((source, bound))
                    if crate::dispatch::skill_library::auth::product_grants_are_route_bound(
                        source, bound,
                    ) =>
                {
                    true
                }
                _ => {
                    return Err(ToolError::Forbidden {
                        message: "Skill Library product credential binding is invalid".to_owned(),
                        required_scopes: Vec::new(),
                    });
                }
            }
        } else {
            false
        };
    Ok(SkillLibraryCallbackBoundary {
        identity,
        scopes: auth.scopes.clone(),
        product_credential_bound,
    })
}

#[cfg(feature = "skills")]
pub(super) fn skill_library_callback_correlation(
    _client_request_id: Option<&str>,
) -> Result<crate::dispatch::skill_library::audit::SkillLibraryCorrelationId, ToolError> {
    Ok(
        crate::dispatch::skill_library::audit::SkillLibraryCorrelationId::server(
            "mcp-skill-library",
        ),
    )
}

#[cfg(feature = "skills")]
fn skill_library_safe_callback_correlation(_context: &RequestContext<RoleServer>) -> String {
    crate::dispatch::skill_library::audit::SkillLibraryCorrelationId::server(
        "mcp-skill-library-rejection",
    )
    .as_str()
    .to_owned()
}

#[cfg(feature = "gateway")]
enum WidgetCallbackGate {
    Allowed {
        resolved: Box<PreResolvedUpstreamTool>,
        /// True when the callback target is a tool that Code Mode keeps hidden
        /// from `list_tools` (an MCP App sibling, or any exposed tool surfaced
        /// only through the legacy `LABBY_CODE_MODE_WIDGET_CALLBACKS` bypass).
        /// Calling such a hidden tool via the bypass requires the `lab`/
        /// `lab:admin` scope check below. It is `false` only for `DirectMcpApp`
        /// candidates, which are already advertised in `list_tools`.
        requires_scope_check: bool,
    },
    Destructive {
        resolved: Box<PreResolvedUpstreamTool>,
    },
    Ambiguous {
        valid: Vec<String>,
    },
}

fn route_scope_denied_result(service: &str, action: &str, message: String) -> CallToolResult {
    let envelope = build_error(service, action, "route_scope_denied", &message);
    error_result_from_envelope(envelope)
}

#[cfg(feature = "gateway")]
fn retain_route_visible_gateway_status_rows(
    value: &mut Value,
    route_scope: &crate::mcp::route_scope::McpRouteScope,
) {
    let Value::Array(rows) = value else {
        return;
    };
    rows.retain(|row| {
        let id = row.get("id").and_then(Value::as_str).unwrap_or_default();
        let name = row.get("name").and_then(Value::as_str).unwrap_or_default();
        match row.get("source").and_then(Value::as_str) {
            Some("custom_gateway") => route_scope.allows_upstream(id),
            Some("in_process") => {
                route_scope.allows_service(id) || route_scope.allows_service(name)
            }
            _ => false,
        }
    });
}

/// Attach the authenticated MCP subject to gateway mutations without replacing caller values.
#[cfg(feature = "gateway")]
fn inject_gateway_origin_param(action: &str, params: Value, subject: Option<&str>) -> Value {
    if !crate::dispatch::gateway::shared::action_accepts_runtime_owner(action) {
        return params;
    }
    let raw = subject
        .map(|value| format!("mcp:{value}"))
        .unwrap_or_else(|| "mcp:anonymous".to_string());
    let Some(mut object) = params.as_object().cloned() else {
        return params;
    };
    object.insert(
        "owner".to_string(),
        serde_json::json!({
            "surface": "mcp",
            "subject": subject,
            "raw": raw,
        }),
    );
    object.insert("origin".to_string(), Value::String(raw));
    Value::Object(object)
}

#[cfg(all(test, feature = "gateway"))]
mod gateway_origin_tests {
    use serde_json::json;

    use super::inject_gateway_origin_param;

    #[test]
    fn strict_read_only_gateway_actions_do_not_receive_runtime_owner_params() {
        let params = json!({"upstream": "fixture"});
        assert_eq!(
            inject_gateway_origin_param("gateway.skills.list", params.clone(), Some("alice")),
            params
        );
    }

    #[test]
    fn gateway_mutations_keep_mcp_runtime_owner_provenance() {
        let enriched =
            inject_gateway_origin_param("gateway.add", json!({"spec": {}}), Some("alice"));
        assert_eq!(enriched["owner"]["surface"], "mcp");
        assert_eq!(enriched["owner"]["subject"], "alice");
        assert_eq!(enriched["origin"], "mcp:alice");
    }
}

impl LabMcpServer {
    /// Whether this request may receive the HTTP-only Skill Library management
    /// projection. This is an advertisement/admission gate, not authorization:
    /// every action still resolves canonical Access policy in shared dispatch.
    #[cfg(feature = "skills")]
    pub(crate) fn skill_library_http_management_visible(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> bool {
        if self.transport_label != "http" {
            return false;
        }
        let Some(parts) = context.extensions.get::<axum::http::request::Parts>() else {
            return false;
        };
        parts
            .headers
            .get("x-labby-project-id")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| !value.trim().is_empty())
            && skill_library_callback_boundary(parts).is_ok()
    }

    #[cfg(feature = "skills")]
    async fn skill_library_http_action_allowed(
        &self,
        context: &RequestContext<RoleServer>,
        action: &str,
    ) -> bool {
        self.skill_library_http_management_visible(context)
            && crate::dispatch::artifacts::ACTIONS
                .iter()
                .any(|spec| spec.name == action)
            && self.action_allowed_on_mcp("artifacts", action).await
    }

    async fn mcp_action_policy_denial(
        &self,
        context: &RequestContext<RoleServer>,
        service: &str,
        action: &str,
        registered: bool,
    ) -> Option<CallToolResponse> {
        #[cfg(not(feature = "skills"))]
        let _ = context;

        let action_allowed = if service == "artifacts" && action.starts_with("artifacts.") {
            #[cfg(feature = "skills")]
            {
                self.skill_library_http_action_allowed(context, action)
                    .await
            }
            #[cfg(not(feature = "skills"))]
            {
                false
            }
        } else {
            self.action_allowed_on_mcp(service, action).await
        };
        if !registered || action_allowed {
            return None;
        }

        let mut extra = serde_json::Map::new();
        if let Some(valid) = self.allowed_mcp_actions(service).await {
            extra.insert(
                "valid".to_string(),
                serde_json::to_value(valid).unwrap_or(Value::Array(Vec::new())),
            );
        }
        #[cfg(feature = "skills")]
        if service == "artifacts" && action.starts_with("artifacts.") {
            extra.insert(
                "correlation_id".to_owned(),
                Value::String(skill_library_safe_callback_correlation(context)),
            );
        }
        let envelope = build_error_extra(
            service,
            action,
            "unknown_action",
            &format!("action `{action}` is not exposed for service `{service}`"),
            &Value::Object(extra),
        );
        Some(error_result_from_envelope(envelope).into())
    }

    #[cfg(feature = "gateway")]
    /// Record one structured failure event for a handled Add Server callback.
    async fn log_add_server_failure(
        &self,
        context: &RequestContext<RoleServer>,
        action: &str,
        kind: &'static str,
        message: &str,
        elapsed_ms: u128,
    ) {
        let subject = self.request_subject_log_tag(context);
        if kind == "internal_error" {
            tracing::error!(
                surface = "mcp",
                service = ADD_SERVER_TOOL_NAME,
                action,
                subject,
                elapsed_ms,
                kind,
                error = %message,
                "Add Server dispatch error"
            );
        } else {
            tracing::warn!(
                surface = "mcp",
                service = ADD_SERVER_TOOL_NAME,
                action,
                subject,
                elapsed_ms,
                kind,
                error = %message,
                "Add Server dispatch error"
            );
        }
        self.trace_dispatch_outcome(
            context,
            ADD_SERVER_TOOL_NAME,
            action,
            elapsed_ms,
            DispatchLogOutcome::Failure {
                level: if kind == "internal_error" {
                    LoggingLevel::Error
                } else {
                    LoggingLevel::Warning
                },
                kind: kind.into(),
            },
        );
    }

    pub(crate) fn log_route_scope_denial(
        &self,
        context: &RequestContext<RoleServer>,
        service: &str,
        action: &str,
        message: &str,
        elapsed_ms: u128,
    ) {
        let subject = self.request_subject_log_tag(context);
        tracing::warn!(
            surface = "mcp",
            service,
            action,
            subject,
            route_scope = %self.route_scope.label(),
            elapsed_ms,
            kind = "route_scope_denied",
            error = %message,
            "MCP call denied by protected route scope"
        );
    }

    pub(crate) fn boxed_call_tool_response_impl<'a>(
        &'a self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Pin<Box<dyn Future<Output = Result<CallToolResponse, ErrorData>> + Send + 'a>> {
        #[cfg(feature = "gateway")]
        {
            return Box::pin(async move {
                let mut context = context;
                let inbound =
                    crate::mcp::trace_context::resolve_inbound_trace(request.meta.as_ref())
                        .map_err(|error| {
                            tracing::error!(
                                surface = "mcp",
                                service = "trace_context",
                                action = "inbound.create",
                                error = %error,
                                "failed to establish request trace context"
                            );
                            ErrorData::internal_error(
                                "request tracing could not be initialized",
                                None,
                            )
                        })?;
                let trace_id = inbound.context.trace_id().to_hex();
                let span_id = inbound.context.span_id().to_hex();
                context
                    .extensions
                    .insert(crate::mcp::trace_context::RequestTraceContext(Arc::clone(
                        &inbound.context,
                    )));
                self.call_tool_response_impl_inner(request, context)
                    .instrument(tracing::info_span!(
                        "mcp.request",
                        trace_id = %trace_id,
                        span_id = %span_id,
                    ))
                    .await
            });
        }
        #[cfg(not(feature = "gateway"))]
        {
            Box::pin(self.call_tool_response_impl_inner(request, context))
        }
    }

    #[cfg(feature = "gateway")]
    fn direct_tool_route_scope_denial(
        &self,
        context: &RequestContext<RoleServer>,
        service: &str,
    ) -> Option<CallToolResponse> {
        let is_pre_gate_tool = matches!(
            self.registry.permanent_tools().resolve(service),
            Some(PermanentToolId::CodeMode | PermanentToolId::CodeModeRead)
        ) || service == CODE_MODE_UI_TOOL_NAME
            || service == MCP_APP_TOOL_NAME;
        if self.route_scope.exposes_tools() || is_pre_gate_tool {
            return None;
        }

        const MESSAGE: &str = "MCP Tools are disabled by this loadout; use Code Mode if it is exposed, or ask the operator to enable Tools for this loadout";
        self.log_route_scope_denial(context, service, "call_tool", MESSAGE, 0);
        Some(route_scope_denied_result(service, "call_tool", MESSAGE.to_string()).into())
    }

    #[cfg(test)]
    pub(crate) async fn call_tool_response_impl(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.boxed_call_tool_response_impl(request, context).await
    }

    #[cfg(feature = "gateway")]
    async fn call_project_regular_tool_terminal(
        &self,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
        binding: Option<(
            &crate::mcp::bound_access::TransportBoundAccessContext,
            &labby_auth::VerifiedIdentity,
        )>,
    ) -> Result<CallToolResponse, ErrorData> {
        let start = Instant::now();
        let _in_flight = crate::mcp::catalog_churn::InFlightToolCall::enter();
        let service = request.name.to_string();
        let subject = self.request_subject_log_tag(context);
        let actor_key = self.request_actor_key(context);
        let openai_session_key = openai_session_fingerprint(request.meta.as_ref());
        let param_key_count = request.arguments.as_ref().map_or(0, serde_json::Map::len);
        tracing::info!(
            surface = "mcp",
            service,
            action = "call_tool",
            subject,
            actor_key,
            openai_session_key = openai_session_key.as_deref().unwrap_or("<none>"),
            tool = %service,
            param_key_count,
            route = "project_exact_complete",
            "dispatch start"
        );
        let access_context_unavailable = binding.is_none();
        let execution = async {
            match (binding, self.gateway_manager.as_deref()) {
                (Some((transport, identity)), Some(manager)) => {
                    #[cfg(feature = "tailcat")]
                    let cleanup = context
                        .extensions
                        .get::<axum::http::request::Parts>()
                        .and_then(|parts| {
                            parts
                                .extensions
                                .get::<Arc<crate::dispatch::tailcat::cleanup::CleanupSession>>()
                        });
                    #[cfg(feature = "tailcat")]
                    if let Some(cleanup) = cleanup {
                        crate::mcp::tool_execution::execute_tailcat_project_complete_tool(
                            self.access_runtime.as_ref(),
                            manager,
                            transport,
                            identity,
                            request,
                            cleanup,
                        )
                        .await
                    } else {
                        crate::mcp::tool_execution::execute_transport_bound_project_complete_tool(
                            self.access_runtime.as_ref(),
                            manager,
                            transport,
                            identity,
                            request,
                        )
                        .await
                    }
                    #[cfg(not(feature = "tailcat"))]
                    crate::mcp::tool_execution::execute_transport_bound_project_complete_tool(
                        self.access_runtime.as_ref(),
                        manager,
                        transport,
                        identity,
                        request,
                    )
                    .await
                }
                _ => Err(crate::mcp::tool_execution::ToolExecutionResolutionError::Unavailable),
            }
        };
        let cancellation = super::call_tool_upstream::request_cancellation_token(context);
        let result = tokio::select! {
            biased;
            () = cancellation.cancelled() => Err(crate::mcp::tool_execution::ToolExecutionResolutionError::Cancelled),
            result = execution => result,
        };
        let elapsed_ms = start.elapsed().as_millis();
        match result {
            Ok(result) => {
                self.trace_dispatch_outcome(
                    context,
                    &service,
                    "call_tool",
                    elapsed_ms,
                    DispatchLogOutcome::Success,
                );
                Ok(CallToolResponse::Complete(result))
            }
            Err(error) => {
                use crate::mcp::tool_execution::ToolExecutionResolutionError as E;
                let (kind, message, extra, level) = match error {
                    E::Unavailable => (
                        "not_found",
                        "Tool is unavailable.",
                        None,
                        LoggingLevel::Warning,
                    ),
                    E::AuthorityChanged => (
                        "authority_changed",
                        "Tool authority changed after dispatch. The result is unavailable.",
                        None,
                        LoggingLevel::Warning,
                    ),
                    E::QueueUnavailable => (
                        "service_unavailable",
                        "Tool execution is temporarily unavailable.",
                        None,
                        LoggingLevel::Error,
                    ),
                    E::Mcp { kind, code } => (
                        kind,
                        "Upstream tool rejected the call.",
                        Some(serde_json::json!({ "upstream_code": code })),
                        LoggingLevel::Warning,
                    ),
                    E::Transport => (
                        "network_error",
                        "Upstream tool transport failed.",
                        None,
                        LoggingLevel::Error,
                    ),
                    E::Protocol
                    | E::InputRequiredRoundsExceeded
                    | E::UnsupportedTerminalResponse => (
                        "upstream_error",
                        "Upstream tool returned an unsupported response.",
                        None,
                        LoggingLevel::Error,
                    ),
                    E::Timeout => (
                        "timeout",
                        "Upstream tool call timed out.",
                        None,
                        LoggingLevel::Error,
                    ),
                    E::Cancelled => (
                        "cancelled",
                        "Tool execution was cancelled.",
                        None,
                        LoggingLevel::Warning,
                    ),
                    E::Other => (
                        "internal_error",
                        "Tool execution failed.",
                        None,
                        LoggingLevel::Error,
                    ),
                    E::TooLarge => (
                        "response_too_large",
                        "Upstream tool response was too large.",
                        None,
                        LoggingLevel::Error,
                    ),
                };
                self.trace_dispatch_outcome(
                    context,
                    &service,
                    "call_tool",
                    elapsed_ms,
                    DispatchLogOutcome::Failure {
                        level,
                        kind: if access_context_unavailable {
                            "access_context_unavailable".into()
                        } else {
                            kind.into()
                        },
                    },
                );
                let envelope = extra.as_ref().map_or_else(
                    || build_error(&service, "call_tool", kind, message),
                    |extra| build_error_extra(&service, "call_tool", kind, message, extra),
                );
                Ok(CallToolResponse::Complete(error_result_from_envelope(
                    envelope,
                )))
            }
        }
    }

    async fn call_tool_response_impl_inner(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if self.registry.is_proxy_aggregate() && !request.name.contains("::") {
            return Err(ErrorData::invalid_params(
                "proxy tools require an advertised upstream-qualified name",
                None,
            ));
        }
        #[cfg(feature = "gateway")]
        match project_execution_binding(&context.extensions, SystemTime::now()) {
            ProjectExecutionBinding::Legacy => {}
            ProjectExecutionBinding::Unavailable => {
                return self
                    .call_project_regular_tool_terminal(request, &context, None)
                    .await;
            }
            // Project discovery proves only AssetDiscover. Every Bound call enters the exact
            // AssetUse seam; owned built-ins and synthetics fail closed there until they have
            // their own exact execution authorization.
            ProjectExecutionBinding::Bound {
                transport,
                identity,
            } => {
                if request.name.as_ref() == super::session_messages::TOOL_NAME {
                    return Box::pin(self.call_messages(request, &context)).await;
                }
                // The owned shims honor the route's loadout like every other
                // direct tool call: a loadout that disables Tools disables them.
                #[cfg(feature = "skills")]
                let owned_shim = is_project_depot_publish_call(&request)
                    || is_project_artifact_management_call(&request);
                #[cfg(not(feature = "skills"))]
                let owned_shim = is_project_depot_publish_call(&request);
                if owned_shim
                    && let Some(response) =
                        self.direct_tool_route_scope_denial(&context, request.name.as_ref())
                {
                    return Ok(response);
                }
                if is_project_depot_publish_call(&request) {
                    return Box::pin(self.call_tool_response_dispatch_impl(request, context, true))
                        .await;
                }
                #[cfg(feature = "skills")]
                if is_project_artifact_management_call(&request) {
                    return Box::pin(self.call_tool_response_dispatch_impl(request, context, true))
                        .await;
                }
                return self
                    .call_project_regular_tool_terminal(
                        request,
                        &context,
                        Some((transport, identity)),
                    )
                    .await;
            }
        }
        #[cfg(feature = "gateway")]
        if request.name.as_ref() == super::session_messages::TOOL_NAME {
            return Box::pin(self.call_messages(request, &context)).await;
        }
        let project_owned = false;
        #[cfg(feature = "gateway")]
        if let Some(response) = self.direct_tool_route_scope_denial(&context, request.name.as_ref())
        {
            return Ok(response);
        }
        Box::pin(self.call_tool_response_dispatch_impl(request, context, project_owned)).await
    }

    async fn call_tool_response_dispatch_impl(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
        project_owned: bool,
    ) -> Result<CallToolResponse, ErrorData> {
        let start = Instant::now();
        // Marks the caller's turn as open for the whole dispatch, including
        // every early return below. A catalog notification emitted while this
        // is held invalidates a binding the caller is actively using, so the
        // fanout reports it as `during_tool_call` — the signal that separates
        // harmless catalog movement from the flapping clients actually feel.
        let _in_flight = crate::mcp::catalog_churn::InFlightToolCall::enter();
        let wire_name = request.name.as_ref().to_string();
        let openai_session_key = openai_session_fingerprint(request.meta.as_ref());
        // This request remains live until the upstream tail. Keep its large
        // serde value off this already broad dispatch future's stack frame.
        let upstream_request = Box::new(request.clone());
        let args = request.arguments.unwrap_or_default();
        let atomic_target = self.registry.resolve_atomic_action(&wire_name);
        let is_atomic = atomic_target.is_some();
        let (mut service, mut action, params) = match atomic_target {
            Some((service, action)) => (
                service.name.to_string(),
                action.name.to_string(),
                Value::Object(args.clone()),
            ),
            None => (
                wire_name,
                args.get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                args.get("params").cloned().unwrap_or(Value::Null),
            ),
        };
        if !is_atomic
            && crate::dispatch::depot_publish::resolve_call(&service, &action)
                == crate::dispatch::depot_publish::CallResolution::Legacy
        {
            service = crate::dispatch::depot_publish::SERVICE.to_owned();
            action = crate::dispatch::depot_publish::ACTION.to_owned();
        }
        let instance = params
            .get("instance")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let param_key_count = params.as_object().map_or(0, serde_json::Map::len);

        let svc = self.registry.services().iter().find(|s| s.name == service);

        #[cfg(feature = "gateway")]
        {
            // ── MCP App control + telemetry tool. Runtime telemetry is safe on
            // read-scoped protected routes; status and visibility mutations remain
            // root-gateway-only so a subset cannot inspect or mutate global UI state.
            if service == MCP_APP_TOOL_NAME {
                let auth = auth_context_from_extensions(&context.extensions);
                let synthetic_action = match args.get("action") {
                    None => "status",
                    Some(Value::String(value)) if value.is_empty() => "status",
                    Some(Value::String(value)) => value.as_str(),
                    Some(_) => {
                        let envelope = build_error_extra(
                            &service,
                            "call_tool",
                            "invalid_param",
                            "MCP App action must be a string",
                            &serde_json::json!({ "param": "action", "expected": "string" }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    }
                };
                let params_object = match args.get("params") {
                    None | Some(Value::Null) => None,
                    Some(Value::Object(value)) => Some(value),
                    Some(_) => {
                        let envelope = build_error_extra(
                            &service,
                            synthetic_action,
                            "invalid_param",
                            "MCP App params must be an object",
                            &serde_json::json!({ "param": "params", "expected": "object" }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    }
                };
                if synthetic_action == "event" {
                    if !code_mode_read_scope_allowed(auth) && !tool_execute_scope_allowed(auth) {
                        let envelope = build_error_extra(
                            &service,
                            synthetic_action,
                            "forbidden",
                            "MCP App runtime telemetry requires one of scopes: lab:read, lab, lab:admin",
                            &serde_json::json!({
                                "required_scopes": ["lab:read", "lab", "lab:admin"]
                            }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    }
                    let Some(event_params) = params_object else {
                        let envelope = build_error_extra(
                            &service,
                            synthetic_action,
                            "invalid_param",
                            "MCP App runtime telemetry requires params",
                            &serde_json::json!({ "param": "params", "expected": "object" }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    };
                    for field in [
                        "app",
                        "event",
                        "level",
                        "message",
                        "stack",
                        "service",
                        "operation",
                        "mode",
                        "widget_session",
                    ] {
                        if event_params
                            .get(field)
                            .is_some_and(|value| !value.is_string())
                        {
                            let envelope = build_error_extra(
                                &service,
                                synthetic_action,
                                "invalid_param",
                                &format!("MCP App telemetry field {field} must be a string"),
                                &serde_json::json!({
                                    "param": format!("params.{field}"),
                                    "expected": "string"
                                }),
                            );
                            return Ok(error_result_from_envelope(envelope).into());
                        }
                    }
                    let app = event_params
                        .get("app")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    let event_name = event_params
                        .get("event")
                        .and_then(Value::as_str)
                        .unwrap_or("runtime.event");
                    let level = event_params
                        .get("level")
                        .and_then(Value::as_str)
                        .unwrap_or("info");
                    let message = event_params
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let stack = event_params
                        .get("stack")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let app_service = event_params
                        .get("service")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let operation = event_params
                        .get("operation")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let mode = event_params
                        .get("mode")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    let widget_session = event_params
                        .get("widget_session")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    for (field, value, max_len) in [
                        ("app", app, 128usize),
                        ("event", event_name, 96),
                        ("message", message, 2048),
                        ("stack", stack, 4096),
                        ("service", app_service, 128),
                        ("operation", operation, 128),
                        ("mode", mode, 16),
                        ("widget_session", widget_session, 256),
                    ] {
                        if value.len() > max_len {
                            let envelope = build_error_extra(
                                &service,
                                synthetic_action,
                                "invalid_param",
                                &format!("MCP App telemetry field {field} exceeds {max_len} bytes"),
                                &serde_json::json!({
                                    "param": format!("params.{field}"),
                                    "max_bytes": max_len
                                }),
                            );
                            return Ok(error_result_from_envelope(envelope).into());
                        }
                    }
                    if !matches!(level, "debug" | "info" | "warn" | "error") {
                        let envelope = build_error_extra(
                            &service,
                            synthetic_action,
                            "invalid_param",
                            "MCP App telemetry level must be debug, info, warn, or error",
                            &serde_json::json!({
                                "param": "params.level",
                                "valid": ["debug", "info", "warn", "error"]
                            }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    }
                    if !matches!(mode, "chatgpt" | "mcp" | "browser" | "unknown") {
                        let envelope = build_error_extra(
                            &service,
                            synthetic_action,
                            "invalid_param",
                            "MCP App telemetry mode must be chatgpt, mcp, browser, or unknown",
                            &serde_json::json!({
                                "param": "params.mode",
                                "valid": ["chatgpt", "mcp", "browser", "unknown"]
                            }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    }

                    let subject = self.request_subject_log_tag(&context);
                    let widget_session_key = (!widget_session.is_empty())
                        .then(|| labby_auth::util::fingerprint(widget_session));
                    let telemetry_message = labby_runtime::redact::sanitize_log_text(message, 2048);
                    let telemetry_stack = labby_runtime::redact::sanitize_log_text(stack, 4096);
                    match level {
                        "error" => tracing::error!(
                            surface = "mcp_app",
                            service = MCP_APP_TOOL_NAME,
                            action = "event",
                            subject,
                            openai_session_key = openai_session_key.as_deref().unwrap_or("<none>"),
                            widget_session_key = widget_session_key.as_deref().unwrap_or("<none>"),
                            app,
                            event = event_name,
                            telemetry_level = level,
                            telemetry_message = %telemetry_message,
                            telemetry_stack = %telemetry_stack,
                            app_service,
                            operation,
                            mode,
                            "Labby MCP App runtime event"
                        ),
                        "warn" => tracing::warn!(
                            surface = "mcp_app",
                            service = MCP_APP_TOOL_NAME,
                            action = "event",
                            subject,
                            openai_session_key = openai_session_key.as_deref().unwrap_or("<none>"),
                            widget_session_key = widget_session_key.as_deref().unwrap_or("<none>"),
                            app,
                            event = event_name,
                            telemetry_level = level,
                            telemetry_message = %telemetry_message,
                            telemetry_stack = %telemetry_stack,
                            app_service,
                            operation,
                            mode,
                            "Labby MCP App runtime event"
                        ),
                        "debug" => tracing::debug!(
                            surface = "mcp_app",
                            service = MCP_APP_TOOL_NAME,
                            action = "event",
                            subject,
                            openai_session_key = openai_session_key.as_deref().unwrap_or("<none>"),
                            widget_session_key = widget_session_key.as_deref().unwrap_or("<none>"),
                            app,
                            event = event_name,
                            telemetry_level = level,
                            telemetry_message = %telemetry_message,
                            telemetry_stack = %telemetry_stack,
                            app_service,
                            operation,
                            mode,
                            "Labby MCP App runtime event"
                        ),
                        _ => tracing::info!(
                            surface = "mcp_app",
                            service = MCP_APP_TOOL_NAME,
                            action = "event",
                            subject,
                            openai_session_key = openai_session_key.as_deref().unwrap_or("<none>"),
                            widget_session_key = widget_session_key.as_deref().unwrap_or("<none>"),
                            app,
                            event = event_name,
                            telemetry_level = level,
                            telemetry_message = %telemetry_message,
                            telemetry_stack = %telemetry_stack,
                            app_service,
                            operation,
                            mode,
                            "Labby MCP App runtime event"
                        ),
                    }

                    let payload = serde_json::json!({
                        "kind": "mcp_app_event",
                        "accepted": true,
                        "app": app,
                        "event": event_name,
                    });
                    let mut result =
                        CallToolResult::success(vec![ContentBlock::text(payload.to_string())]);
                    result.structured_content = Some(payload);
                    return Ok(result.into());
                }

                if !self.route_scope.is_root() {
                    let elapsed_ms = start.elapsed().as_millis();
                    self.log_route_scope_denial(
                        &context,
                        &service,
                        "call_tool",
                        "MCP App management is only available on the root gateway route",
                        elapsed_ms,
                    );
                    return Ok(route_scope_denied_result(
                        &service,
                        "call_tool",
                        "MCP App management is only available on the root gateway route"
                            .to_string(),
                    )
                    .into());
                }

                if !tool_execute_scope_allowed(auth) {
                    let envelope = build_error_extra(
                        &service,
                        synthetic_action,
                        "forbidden",
                        "mcp_app requires one of scopes: lab, lab:admin",
                        &serde_json::json!({ "required_scopes": ["lab", "lab:admin"] }),
                    );
                    return Ok(error_result_from_envelope(envelope).into());
                }

                if let (Some(top), Some(nested)) = (
                    args.get("target"),
                    params_object.and_then(|params| params.get("target")),
                ) {
                    let Some(top) = top.as_str() else {
                        let envelope = build_error_extra(
                            &service,
                            synthetic_action,
                            "invalid_param",
                            "MCP App target must be a string",
                            &serde_json::json!({ "param": "target", "expected": "string" }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    };
                    let Some(nested) = nested.as_str() else {
                        let envelope = build_error_extra(
                            &service,
                            synthetic_action,
                            "invalid_param",
                            "MCP App target must be a string",
                            &serde_json::json!({ "param": "params.target", "expected": "string" }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    };
                    if top != nested {
                        let envelope = build_error_extra(
                            &service,
                            synthetic_action,
                            "invalid_param",
                            "conflicting MCP App targets were provided",
                            &serde_json::json!({ "param": "target" }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    }
                }

                let target = if let Some(value) = args.get("target") {
                    let Some(target) = value.as_str() else {
                        let envelope = build_error_extra(
                            &service,
                            synthetic_action,
                            "invalid_param",
                            "MCP App target must be a string",
                            &serde_json::json!({ "param": "target", "expected": "string" }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    };
                    target
                } else if let Some(value) = params_object.and_then(|params| params.get("target")) {
                    let Some(target) = value.as_str() else {
                        let envelope = build_error_extra(
                            &service,
                            synthetic_action,
                            "invalid_param",
                            "MCP App target must be a string",
                            &serde_json::json!({ "param": "params.target", "expected": "string" }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    };
                    target
                } else {
                    "codemode"
                };
                if !matches!(
                    target,
                    "manager"
                        | "codemode"
                        | "skill_library"
                        | "gateway_status"
                        | "server_logs"
                        | "add_server"
                        | "settings"
                        | "all"
                ) {
                    let envelope = build_error_extra(
                        &service,
                        synthetic_action,
                        "invalid_param",
                        &format!("unsupported MCP App target `{target}`"),
                        &serde_json::json!({
                            "valid": ["manager", "codemode", "skill_library", "gateway_status", "server_logs", "add_server", "settings", "all"]
                        }),
                    );
                    return Ok(error_result_from_envelope(envelope).into());
                }

                let desired = match synthetic_action {
                    "status" => None,
                    "enable" => Some(true),
                    "disable" => Some(false),
                    _ => {
                        let envelope = build_error_extra(
                            &service,
                            synthetic_action,
                            "unknown_action",
                            &format!("unknown MCP App action `{synthetic_action}`"),
                            &serde_json::json!({ "valid": ["status", "enable", "disable"] }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    }
                };

                if desired.is_some() && !admin_app_resources_visible(auth) {
                    let envelope = build_error_extra(
                        &service,
                        synthetic_action,
                        "forbidden",
                        "changing MCP App state requires lab:admin scope",
                        &serde_json::json!({ "required_scopes": ["lab:admin"] }),
                    );
                    return Ok(error_result_from_envelope(envelope).into());
                }

                let previous_config = match self.gateway_manager.as_ref() {
                    Some(manager) => Some(Box::new(manager.current_config().await)),
                    None => None,
                };
                let previous_code_mode = previous_config.as_ref().map_or_else(
                    || self.code_mode_app_state.is_enabled(),
                    |cfg| cfg.code_mode.mcp_ui_enabled,
                );
                let previous_apps = previous_config.as_ref().map_or_else(
                    labby_runtime::gateway_config::McpAppsConfig::default,
                    |cfg| cfg.mcp_apps,
                );

                let current_config = if let Some(desired) = desired {
                    if let Some(manager) = self.gateway_manager.as_ref() {
                        match manager
                            .set_mcp_app_visibility(
                                target,
                                desired,
                                Some(labby_runtime::catalog_notify::SOURCE_MCP_CALL_MCP_APP),
                            )
                            .await
                        {
                            Ok(current) => Some(Box::new(current)),
                            Err(error) => {
                                let envelope =
                                    tool_error_envelope(&service, synthetic_action, &error);
                                return Ok(error_result_from_envelope(envelope).into());
                            }
                        }
                    } else if target == "codemode" {
                        self.code_mode_app_state.set_enabled(desired);
                        if previous_code_mode != desired {
                            schedule_catalog_notification(
                                &self.peers,
                                CatalogNotificationChanges::new(true, true, false),
                                labby_runtime::catalog_notify::SOURCE_MCP_CALL_MCP_APP,
                            );
                        }
                        None
                    } else {
                        let envelope = build_error_extra(
                            &service,
                            synthetic_action,
                            "gateway_unavailable",
                            "non-Code-Mode MCP App visibility requires a live gateway manager",
                            &serde_json::json!({ "target": target }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    }
                } else {
                    previous_config.clone()
                };

                let enabled_code_mode = current_config.as_ref().map_or_else(
                    || self.code_mode_app_state.is_enabled(),
                    |cfg| cfg.code_mode.mcp_ui_enabled,
                );
                let enabled_apps = current_config
                    .as_ref()
                    .map_or(previous_apps, |cfg| cfg.mcp_apps);
                let enabled = match target {
                    "manager" => enabled_apps.manager,
                    "codemode" => enabled_code_mode,
                    "skill_library" => enabled_apps.skill_library,
                    "gateway_status" => enabled_apps.gateway_status,
                    "server_logs" => enabled_apps.server_logs,
                    "add_server" => enabled_apps.add_server,
                    "settings" => enabled_apps.settings,
                    "all" => {
                        enabled_apps.manager
                            && enabled_code_mode
                            && enabled_apps.skill_library
                            && enabled_apps.gateway_status
                            && enabled_apps.server_logs
                            && enabled_apps.add_server
                            && enabled_apps.settings
                    }
                    _ => unreachable!("target validated above"),
                };
                let changed = desired.is_some()
                    && match target {
                        "manager" => previous_apps.manager != enabled_apps.manager,
                        "codemode" => previous_code_mode != enabled_code_mode,
                        "skill_library" => {
                            previous_apps.skill_library != enabled_apps.skill_library
                        }
                        "gateway_status" => {
                            previous_apps.gateway_status != enabled_apps.gateway_status
                        }
                        "server_logs" => previous_apps.server_logs != enabled_apps.server_logs,
                        "add_server" => previous_apps.add_server != enabled_apps.add_server,
                        "settings" => previous_apps.settings != enabled_apps.settings,
                        "all" => {
                            previous_code_mode != enabled_code_mode || previous_apps != enabled_apps
                        }
                        _ => false,
                    };
                let notification_scheduled = changed;
                tracing::info!(
                    surface = "mcp",
                    service = MCP_APP_TOOL_NAME,
                    action = synthetic_action,
                    subject = self.request_subject_log_tag(&context),
                    target,
                    enabled,
                    changed,
                    notification_scheduled,
                    elapsed_ms = start.elapsed().as_millis(),
                    "Labby MCP App state evaluated"
                );
                let payload = serde_json::json!({
                    "kind": "mcp_app_control",
                    "target": target,
                    "enabled": enabled,
                    "changed": changed,
                    "scope": "gateway",
                    "manager_tool": MCP_APP_TOOL_NAME,
                    "text_tool": CODE_MODE_TOOL_NAME,
                    "ui_tool": CODE_MODE_UI_TOOL_NAME,
                    "apps": {
                        "manager": {
                            "enabled": enabled_apps.manager,
                            "tool": MCP_APP_TOOL_NAME,
                        },
                        "codemode": {
                            "enabled": enabled_code_mode,
                            "tool": CODE_MODE_UI_TOOL_NAME,
                            "text_tool": CODE_MODE_TOOL_NAME,
                        },
                        "skill_library": {
                            "enabled": enabled_apps.skill_library,
                            "tool": "artifacts",
                        },
                        "gateway_status": {
                            "enabled": enabled_apps.gateway_status,
                            "tool": GATEWAY_STATUS_TOOL_NAME,
                        },
                        "server_logs": {
                            "enabled": enabled_apps.server_logs,
                            "tool": SERVER_LOGS_TOOL_NAME,
                        },
                        "add_server": {
                            "enabled": enabled_apps.add_server,
                            "tool": ADD_SERVER_TOOL_NAME,
                        },
                        "settings": {
                            "enabled": enabled_apps.settings,
                            "tool": SETTINGS_TOOL_NAME,
                        },
                    },
                    "notification_scheduled": notification_scheduled,
                });
                let mut result =
                    CallToolResult::success(vec![ContentBlock::text(payload.to_string())]);
                result.structured_content = Some(payload);
                return Ok(result.into());
            }

            // ── Gateway Code Mode execution. Both public names share one backend;
            // only `codemode_ui` is advertised with MCP App metadata. The
            // text-only name resolves through the permanent tool registry so its
            // identity survives upstream churn.
            if matches!(
                self.registry.permanent_tools().resolve(&service),
                Some(PermanentToolId::CodeMode | PermanentToolId::CodeModeRead)
            ) || service == CODE_MODE_UI_TOOL_NAME
            {
                if !self.route_scope.exposes_code_mode() {
                    let elapsed_ms = start.elapsed().as_millis();
                    self.log_route_scope_denial(
                        &context,
                        &service,
                        "call_tool",
                        "Code Mode is not exposed on this MCP route",
                        elapsed_ms,
                    );
                    return Ok(route_scope_denied_result(
                        &service,
                        "call_tool",
                        "Code Mode is not exposed on this MCP route".to_string(),
                    )
                    .into());
                }
                if service == CODE_MODE_UI_TOOL_NAME && !self.code_mode_app_enabled_on_mcp().await {
                    let envelope = build_error_extra(
                        &service,
                        "call_tool",
                        "app_disabled",
                        "the Code Mode MCP App is disabled; use codemode for text-only execution or mcp_app to re-enable it",
                        &serde_json::json!({
                            "text_tool": CODE_MODE_TOOL_NAME,
                            "read_tool": CODE_MODE_READ_TOOL_NAME,
                            "control_tool": MCP_APP_TOOL_NAME,
                        }),
                    );
                    return Ok(error_result_from_envelope(envelope).into());
                }
                if service == CODE_MODE_READ_TOOL_NAME
                    && !self.code_mode_read_tool_enabled_on_mcp().await
                {
                    let envelope = build_error_extra(
                        &service,
                        "call_tool",
                        "unknown_tool",
                        "codemode_read is disabled on this gateway; use codemode, which requires lab or lab:admin",
                        &serde_json::json!({
                            "text_tool": CODE_MODE_TOOL_NAME,
                            "setting": "code_mode.read_tool_enabled",
                        }),
                    );
                    return Ok(error_result_from_envelope(envelope).into());
                }
                let promote_after = match &self.gateway_manager {
                    Some(manager)
                        if crate::mcp::native_tasks::native_tasks_negotiated(&context) =>
                    {
                        let config = manager.code_mode_config().await;
                        config
                            .task_promotion
                            .then(|| std::time::Duration::from_millis(config.task_after_ms))
                    }
                    _ => None,
                };
                if let Some(promote_after) = promote_after {
                    // The run owns its own cancellation. Before promotion a
                    // request cancel is forwarded to it; after promotion only
                    // tasks/cancel (or the task TTL) stops it.
                    let cancel = tokio_util::sync::CancellationToken::new();
                    let run_context = crate::mcp::tool_tasks::run_context(&context, &cancel);
                    let server = self.clone();
                    let run_service = service.clone();
                    let run_args = args.clone();
                    let run = async move {
                        server
                            .call_tool_codemode_impl(&run_service, &run_args, &run_context)
                            .await
                    };
                    return self
                        .complete_or_promote_to_task(&context, cancel, promote_after, run)
                        .await;
                }
                return self
                    .call_tool_codemode_impl(&service, &args, &context)
                    .await
                    .map(Into::into);
            }

            let handles_add_server = service == ADD_SERVER_TOOL_NAME
                && admin_app_resources_visible(auth_context_from_extensions(&context.extensions))
                && self.add_server_app_available_on_mcp().await;
            if handles_add_server {
                let synthetic_action = if action.is_empty() {
                    "open"
                } else {
                    action.as_str()
                };
                let auth = auth_context_from_extensions(&context.extensions);
                let result = match synthetic_action {
                    "open" => Ok(serde_json::json!({
                        "kind": "add_server",
                        "status": "ready",
                    })),
                    "test" | "create" => {
                        let Some(manager) = &self.gateway_manager else {
                            let message = "gateway manager not wired";
                            self.log_add_server_failure(
                                &context,
                                synthetic_action,
                                "internal_error",
                                message,
                                start.elapsed().as_millis(),
                            )
                            .await;
                            let envelope =
                                build_error(&service, synthetic_action, "internal_error", message);
                            return Ok(error_result_from_envelope(envelope).into());
                        };
                        let gateway_action = if synthetic_action == "test" {
                            "gateway.test"
                        } else {
                            "gateway.add"
                        };
                        if !self.action_allowed_on_mcp("gateway", gateway_action).await {
                            let message = format!(
                                "action `{gateway_action}` is not exposed for service `gateway`"
                            );
                            self.log_add_server_failure(
                                &context,
                                synthetic_action,
                                "unknown_action",
                                &message,
                                start.elapsed().as_millis(),
                            )
                            .await;
                            let envelope = build_error_extra(
                                &service,
                                synthetic_action,
                                "unknown_action",
                                &message,
                                &serde_json::json!({
                                    "canonical_action": gateway_action,
                                    "valid": self.allowed_mcp_actions("gateway").await,
                                }),
                            );
                            return Ok(error_result_from_envelope(envelope).into());
                        }
                        let gateway_entry = self
                            .registry
                            .services()
                            .iter()
                            .find(|entry| entry.name == "gateway");
                        let Some(gateway_entry) = gateway_entry else {
                            let message = "gateway registry entry not wired";
                            self.log_add_server_failure(
                                &context,
                                synthetic_action,
                                "internal_error",
                                message,
                                start.elapsed().as_millis(),
                            )
                            .await;
                            let envelope =
                                build_error(&service, synthetic_action, "internal_error", message);
                            return Ok(error_result_from_envelope(envelope).into());
                        };
                        if !tool_execute_builtin_action_allowed(
                            gateway_entry,
                            gateway_action,
                            &resolve_caller_authorization(
                                auth,
                                self.absent_auth_trust(),
                                propagated_caller_auth(request.meta.as_ref()),
                            ),
                        ) {
                            let message =
                                format!("action `{gateway_action}` requires `lab:admin` scope");
                            self.log_add_server_failure(
                                &context,
                                synthetic_action,
                                "forbidden",
                                &message,
                                start.elapsed().as_millis(),
                            )
                            .await;
                            let envelope = build_error_extra(
                                &service,
                                synthetic_action,
                                "forbidden",
                                &message,
                                &serde_json::json!({ "required_scopes": ["lab:admin"] }),
                            );
                            return Ok(error_result_from_envelope(envelope).into());
                        }
                        let authority =
                            match synthetic_gateway_authority(self, &context, gateway_action).await
                            {
                                Ok(authority) => authority,
                                Err(error) => {
                                    return Ok(error_result_from_envelope(tool_error_envelope(
                                        &service,
                                        synthetic_action,
                                        &error,
                                    ))
                                    .into());
                                }
                            };
                        if let Some(response) = Box::pin(
                            self.destructive_confirmation_response(&upstream_request, &context),
                        )
                        .await
                        {
                            return Ok(response);
                        }
                        let params = inject_gateway_origin_param(
                            gateway_action,
                            params,
                            self.request_subject(&context),
                        );
                        let enrichment_scope = crate::dispatch::gateway::GatewayEnrichmentScope {
                            route_visible_upstreams: self.route_scope.allowed_upstreams().cloned(),
                            oauth_subject: self
                                .route_oauth_subject(
                                    crate::mcp::context::oauth_upstream_subject_for_request(
                                        auth_context_from_extensions(&context.extensions),
                                        self.request_subject(&context),
                                    ),
                                )
                                .map(std::borrow::Cow::into_owned),
                        };
                        let response =
                            Box::pin(crate::dispatch::gateway::dispatch_with_manager_scoped(
                                manager,
                                gateway_action,
                                params,
                                enrichment_scope,
                            ))
                            .await;
                        match authority {
                            Some(authority) => authority
                                .validate_after_external_effect()
                                .await
                                .and(response),
                            None => response,
                        }
                    }
                    _ => Err(ToolError::UnknownAction {
                        message: format!("unknown Add Server action `{synthetic_action}`"),
                        valid: vec!["open".to_string(), "test".to_string(), "create".to_string()],
                        hint: None,
                    }),
                };
                let error_envelope = result.as_ref().err().map(|error| {
                    let mut envelope = tool_error_envelope(&service, synthetic_action, error);
                    if error.kind() == "authority_changed" {
                        envelope["error"]["canonical_action"] =
                            serde_json::json!(if synthetic_action == "test" {
                                "gateway.test"
                            } else {
                                "gateway.add"
                            });
                    }
                    envelope
                });
                let result = result.map_err(anyhow::Error::from);
                let elapsed_ms = start.elapsed().as_millis();
                let input_tokens = estimate_tokens_args(&args);
                let (mut result, outcome) = format_dispatch_result(
                    result,
                    &service,
                    synthetic_action,
                    elapsed_ms,
                    &self.request_subject_log_tag(&context),
                    self.request_actor_key(&context),
                    input_tokens,
                );
                if let Some(envelope) = error_envelope {
                    result = error_result_from_envelope(envelope);
                }
                self.trace_dispatch_outcome(
                    &context,
                    &service,
                    synthetic_action,
                    elapsed_ms,
                    outcome,
                );
                return Ok(result.into());
            }

            let handles_gateway_status = service == GATEWAY_STATUS_TOOL_NAME
                && admin_app_resources_visible(auth_context_from_extensions(&context.extensions))
                && self.gateway_status_app_available_on_mcp().await;
            if handles_gateway_status {
                let synthetic_action = if action.is_empty() {
                    "open"
                } else {
                    action.as_str()
                };
                let result = match synthetic_action {
                    "open" | "refresh" => {
                        async {
                            let authority =
                                synthetic_gateway_authority(self, &context, "gateway.list").await?;
                            let manager = self
                                .gateway_manager
                                .as_ref()
                                .expect("availability requires a gateway manager");
                            let enrichment_scope =
                                crate::dispatch::gateway::GatewayEnrichmentScope {
                                    route_visible_upstreams: self
                                        .route_scope
                                        .allowed_upstreams()
                                        .cloned(),
                                    oauth_subject: self
                                        .route_oauth_subject(
                                            crate::mcp::context::oauth_upstream_subject_for_request(
                                                auth_context_from_extensions(&context.extensions),
                                                self.request_subject(&context),
                                            ),
                                        )
                                        .map(std::borrow::Cow::into_owned),
                                };
                            if synthetic_action == "refresh" {
                                manager
                                    .refresh_gateway_status_catalog(&enrichment_scope, None)
                                    .await?;
                            }
                            let response =
                                Box::pin(crate::dispatch::gateway::dispatch_with_manager_scoped(
                                    manager,
                                    "gateway.list",
                                    serde_json::json!({}),
                                    enrichment_scope,
                                ))
                                .await;
                            if let Some(authority) = authority {
                                authority.validate_after_external_effect().await?;
                            }
                            response.map(|mut value| {
                                retain_route_visible_gateway_status_rows(
                                    &mut value,
                                    &self.route_scope,
                                );
                                value
                            })
                        }
                        .await
                    }
                    _ => Err(ToolError::UnknownAction {
                        message: format!("unknown Gateway Status action `{synthetic_action}`"),
                        valid: vec!["open".to_string(), "refresh".to_string()],
                        hint: None,
                    }),
                };
                let error_envelope = result.as_ref().err().map(|error| {
                    let mut envelope = tool_error_envelope(&service, synthetic_action, error);
                    if error.kind() == "authority_changed" {
                        envelope["error"]["canonical_action"] = serde_json::json!("gateway.list");
                    }
                    envelope
                });
                let result = result.map_err(anyhow::Error::from);
                let elapsed_ms = start.elapsed().as_millis();
                let input_tokens = estimate_tokens_args(&args);
                let (mut result, outcome) = format_dispatch_result(
                    result,
                    &service,
                    synthetic_action,
                    elapsed_ms,
                    &self.request_subject_log_tag(&context),
                    self.request_actor_key(&context),
                    input_tokens,
                );
                if let Some(envelope) = error_envelope {
                    result = error_result_from_envelope(envelope);
                }
                self.trace_dispatch_outcome(
                    &context,
                    &service,
                    synthetic_action,
                    elapsed_ms,
                    outcome,
                );
                return Ok(result.into());
            }

            let handles_settings = service == SETTINGS_TOOL_NAME
                && self.mcp_apps_config().await.settings
                && admin_app_resources_visible(auth_context_from_extensions(&context.extensions))
                && self.route_scope.allows_service("setup")
                && self.service_visible_on_mcp("setup").await;
            if handles_settings {
                let synthetic_action = if action.is_empty() {
                    "open"
                } else {
                    action.as_str()
                };
                let setup_action = match synthetic_action {
                    "open" | "schema" => Some("settings.schema"),
                    "state" => Some("settings.state"),
                    "config.update" => Some("settings.config.update"),
                    "env.update" => Some("settings.env.update"),
                    _ => None,
                };
                let result = if let Some(setup_action) = setup_action {
                    if !self.action_allowed_on_mcp("setup", setup_action).await {
                        return Ok(error_result_from_envelope(build_error(
                            &service,
                            synthetic_action,
                            "unknown_action",
                            "Settings action is not exposed",
                        ))
                        .into());
                    }
                    if !self.registry.service("setup").is_some_and(|entry| {
                        tool_execute_builtin_action_allowed(
                            entry,
                            setup_action,
                            &resolve_caller_authorization(
                                auth_context_from_extensions(&context.extensions),
                                self.absent_auth_trust(),
                                propagated_caller_auth(request.meta.as_ref()),
                            ),
                        )
                    }) {
                        return Ok(error_result_from_envelope(build_error_extra(
                            &service,
                            synthetic_action,
                            "forbidden",
                            "Settings action requires administrator access",
                            &serde_json::json!({"required_scopes":["lab:admin"]}),
                        ))
                        .into());
                    }

                    if let Some(response) = Box::pin(
                        self.destructive_confirmation_response(&upstream_request, &context),
                    )
                    .await
                    {
                        return Ok(response);
                    }
                    Box::pin(crate::dispatch::setup::dispatch(setup_action, params)).await
                } else {
                    Err(ToolError::UnknownAction {
                        message: format!("unknown Settings action `{synthetic_action}`"),
                        valid: vec!["open", "schema", "state", "config.update", "env.update"]
                            .into_iter()
                            .map(str::to_string)
                            .collect(),
                        hint: None,
                    })
                };
                let result = result.map_err(anyhow::Error::from);
                let elapsed_ms = start.elapsed().as_millis();
                let input_tokens = estimate_tokens_args(&args);
                let (result, outcome) = format_dispatch_result(
                    result,
                    &service,
                    synthetic_action,
                    elapsed_ms,
                    &self.request_subject_log_tag(&context),
                    self.request_actor_key(&context),
                    input_tokens,
                );
                self.trace_dispatch_outcome(
                    &context,
                    &service,
                    synthetic_action,
                    elapsed_ms,
                    outcome,
                );
                return Ok(result.into());
            }
        }

        if svc.is_some() && !self.route_scope.allows_service(&service) {
            let elapsed_ms = start.elapsed().as_millis();
            let message = format!("service `{service}` is not exposed on this MCP route");
            self.log_route_scope_denial(&context, &service, &action, &message, elapsed_ms);
            return Ok(route_scope_denied_result(&service, &action, message).into());
        }

        if svc.is_some() && !self.service_visible_on_mcp(&service).await {
            let envelope = build_error(
                &service,
                &action,
                "not_found",
                &format!("service `{service}` is not enabled on the mcp surface"),
            );
            return Ok(error_result_from_envelope(envelope).into());
        }

        if service == "skills" && svc.is_none() {
            let envelope = build_error(
                &service,
                &action,
                "not_found",
                "service `skills` is not enabled on the mcp surface",
            );
            return Ok(error_result_from_envelope(envelope).into());
        }

        if let Some(response) =
            Box::pin(self.mcp_action_policy_denial(&context, &service, &action, svc.is_some()))
                .await
        {
            return Ok(response);
        }

        // Upstream widget-callback resolution is a gateway-only concern (it
        // proxies to upstream MCP tools). Without the gateway feature there are
        // no upstream tools, so this resolution and the upstream tail below are
        // both compiled out.
        #[cfg(feature = "gateway")]
        let mut resolved_upstream_tool = None;
        #[cfg(feature = "gateway")]
        let raw_tool_visibility = self.code_mode_visibility().await;
        #[cfg(feature = "gateway")]
        if raw_tool_visibility.hides_raw_tools()
            && !(svc.is_some()
                && crate::mcp::peer_contract::native_router_visible(
                    raw_tool_visibility,
                    &service,
                    self.native_stash_caller(&context),
                ))
        {
            let widget_callback = if svc.is_none() {
                match self.resolve_widget_callback_gate(&service, &context).await {
                    Ok(gate) => gate,
                    Err(err) => {
                        let envelope = tool_error_envelope(&service, "call_tool", &err);
                        return Ok(error_result_from_envelope(envelope).into());
                    }
                }
            } else {
                None
            };
            match widget_callback {
                Some(WidgetCallbackGate::Destructive { resolved }) => {
                    if !tool_execute_scope_allowed(auth_context_from_extensions(
                        &context.extensions,
                    )) {
                        let envelope = build_error_extra(
                            &service,
                            &action,
                            "forbidden",
                            "destructive MCP App callbacks require one of scopes: lab, lab:admin",
                            &serde_json::json!({
                                "required_scopes": ["lab", "lab:admin"],
                            }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    }
                    resolved_upstream_tool = Some(*resolved);
                }
                Some(WidgetCallbackGate::Ambiguous { valid }) => {
                    let envelope = build_error_extra(
                        &service,
                        &action,
                        "ambiguous_tool",
                        &format!("tool `{service}` matched multiple MCP App sibling tools"),
                        &serde_json::json!({ "valid": valid }),
                    );
                    return Ok(error_result_from_envelope(envelope).into());
                }
                Some(WidgetCallbackGate::Allowed {
                    resolved,
                    requires_scope_check,
                }) => {
                    if requires_scope_check
                        && !tool_execute_scope_allowed(auth_context_from_extensions(
                            &context.extensions,
                        ))
                    {
                        let envelope = build_error_extra(
                            &service,
                            &action,
                            "forbidden",
                            "hidden-tool widget callbacks require one of scopes: lab, lab:admin",
                            &serde_json::json!({
                                "required_scopes": ["lab", "lab:admin"],
                            }),
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    }
                    tracing::info!(
                        surface = "mcp",
                        service = %service,
                        action = %action,
                        upstream = %resolved.upstream_name,
                        route = resolved.route,
                        "code_mode raw-tool gate bypassed for MCP App widget callback"
                    );
                    resolved_upstream_tool = Some(*resolved);
                }
                None => {
                    let envelope = build_error(
                        &service,
                        &action,
                        "not_found",
                        &format!("tool `{service}` is hidden while code_mode mode is enabled"),
                    );
                    return Ok(error_result_from_envelope(envelope).into());
                }
            }
        }

        if matches!(service.as_str(), "skills" | "artifacts")
            && !matches!(action.as_str(), "help" | "schema")
            && !resolve_caller_authorization(
                auth_context_from_extensions(&context.extensions),
                self.absent_auth_trust(),
                propagated_caller_auth(request.meta.as_ref()),
            )
            .can_read()
        {
            let envelope = build_error_extra(
                &service,
                &action,
                "forbidden",
                "skills require one of scopes: lab:read, lab, lab:admin",
                &serde_json::json!({
                    "required_scopes": ["lab:read", "lab", "lab:admin"]
                }),
            );
            return Ok(error_result_from_envelope(envelope).into());
        }

        if let Some(entry) = svc
            && !tool_execute_builtin_action_allowed(
                entry,
                &action,
                &resolve_caller_authorization(
                    auth_context_from_extensions(&context.extensions),
                    self.absent_auth_trust(),
                    propagated_caller_auth(request.meta.as_ref()),
                ),
            )
        {
            // This return precedes the `dispatch start` log, so without this
            // the denial produces NO server-side telemetry at all. `transport`
            // is the field that makes it diagnosable: the in-process peer
            // transport denies every `requires_admin` builtin by design, and
            // "why is gateway.add forbidden under codemode" is otherwise
            // unanswerable from the logs.
            tracing::warn!(
                surface = "mcp",
                service = %service,
                action = %action,
                subject = self.request_subject_log_tag(&context),
                transport = self.transport_label,
                elapsed_ms = start.elapsed().as_millis(),
                kind = "forbidden",
                "builtin action denied by admin gate"
            );
            let envelope = build_error_extra(
                &service,
                &action,
                "forbidden",
                &format!("action `{action}` for service `{service}` requires `lab:admin` scope"),
                &serde_json::json!({ "required_scopes": ["lab:admin"] }),
            );
            return Ok(error_result_from_envelope(envelope).into());
        }

        let subject = self.request_subject_log_tag(&context);
        let actor_key = self.request_actor_key(&context);
        let dispatch_action = if svc.is_some() {
            action.as_str()
        } else {
            "call_tool"
        };
        tracing::info!(
            surface = "mcp",
            service,
            action = dispatch_action,
            subject,
            actor_key,
            openai_session_key = openai_session_key.as_deref().unwrap_or("<none>"),
            tool = %service,
            instance = instance.as_deref(),
            param_key_count,
            "dispatch start"
        );

        // Try built-in dispatch first.
        if let Some(entry) = svc {
            if let Some(response) =
                Box::pin(self.destructive_confirmation_response(&upstream_request, &context)).await
            {
                return Ok(response);
            }

            let mut native_task = None;
            tracing::info!(
                surface = "mcp",
                service,
                action = action.as_str(),
                tool = %service,
                route = "builtin",
                "dispatch route selected"
            );
            let result = if cfg!(feature = "gateway")
                && crate::dispatch::depot_publish::is_publish_call(&service, &action)
            {
                #[cfg(feature = "gateway")]
                {
                    match (
                    self.route_scope
                        .allows_service(crate::dispatch::depot_publish::SERVICE),
                    project_depot_publish_authorized(self, &context).await,
                    depot_publish_grant(&context),
                    self.route_runtime.depot(),
                ) {
                    (true, true, Some(_), Some(depot)) => match crate::dispatch::depot_publish::PublishRequest::from_wire(&params) {
                        Ok(request) => crate::dispatch::depot_publish::publish(
                                depot,
                                request,
                                || revalidate_depot_publish(self, &context),
                            )
                            .await
                            .map_err(crate::dispatch::depot::publish_tool_error),
                        Err(error) => Err(error),
                    },
                    _ => Err(ToolError::Forbidden {
                        message: "Depot publishing requires a protected team route and a current project grant".into(),
                        required_scopes: vec!["lab".into()],
                    }),
                }
                }
                #[cfg(not(feature = "gateway"))]
                unreachable!("Depot publishing is gateway-only")
            } else if cfg!(feature = "gateway") && service == "snippets" && {
                #[cfg(feature = "gateway")]
                {
                    crate::dispatch::snippets::dispatch::requires_execution_context(&action)
                }
                #[cfg(not(feature = "gateway"))]
                {
                    false
                }
            } {
                #[cfg(feature = "gateway")]
                return self
                    .call_snippets_contextual_impl(
                        &action, params, &args, start, &subject, actor_key, &context,
                    )
                    .await
                    .map(Into::into);
                #[cfg(not(feature = "gateway"))]
                unreachable!("snippet promotion is gateway-only")
            } else if matches!(action.as_str(), "help" | "schema") {
                if entry
                    .actions
                    .iter()
                    .any(|spec| crate::catalog::http_only_action(entry.name, spec.name))
                {
                    let actions: Vec<_> = entry
                        .actions
                        .iter()
                        .copied()
                        .filter(|spec| !crate::catalog::http_only_action(entry.name, spec.name))
                        .collect();
                    if action == "help" {
                        Ok(crate::dispatch::helpers::help_payload(entry.name, &actions))
                    } else {
                        crate::dispatch::helpers::require_str(&params, "action").and_then(|name| {
                            crate::dispatch::helpers::action_schema(&actions, name)
                        })
                    }
                } else {
                    (entry.dispatch)(action.clone(), params).await
                }
            } else if service == "access" {
                let auth = auth_context_from_extensions(&context.extensions);
                let identity =
                    crate::mcp::context::verified_identity_from_extensions(&context.extensions)
                        .cloned();
                let bound_installation_id =
                    crate::mcp::context::bound_access_grant_from_extensions(&context.extensions)
                        .map(|grant| grant.installation_id.clone());
                match identity {
                    Some(identity) => {
                        // Store lifecycle failures are typed outages, never
                        // authorization decisions.
                        match self.access_runtime.store().await {
                            Ok(store) => match self.caller_ceiling(auth) {
                                Some(ceiling) => {
                                    // A route-bound grant pins administration
                                    // to the installation it was issued for.
                                    // Otherwise this is the installation the
                                    // process bound at startup — the same
                                    // binding the HTTP surface dispatches with,
                                    // so one identity governs both adapters.
                                    let installation_id = match bound_installation_id {
                                        Some(value) => value,
                                        None => self
                                            .installation_id
                                            .as_deref()
                                            .unwrap_or_default()
                                            .to_owned(),
                                    };
                                    if installation_id.is_empty()
                                        && crate::dispatch::access::required_capability(&action)
                                            .is_some_and(
                                                labby_primitives::access::Capability::is_platform,
                                            )
                                    {
                                        tracing::warn!(
                                            surface = "mcp",
                                            service = %service,
                                            action = %action,
                                            kind = "service_unavailable",
                                            "installation identity is not bound on this process"
                                        );
                                        Err(ToolError::Sdk {
                                                sdk_kind: "service_unavailable".to_owned(),
                                                message:
                                                    "installation-bound access administration is unavailable"
                                                        .to_owned(),
                                            })
                                    } else {
                                        crate::dispatch::access::dispatch(
                                            crate::dispatch::access::AccessDispatchContext {
                                                store,
                                                identity,
                                                ceiling,
                                                installation_id,
                                                #[cfg(feature = "gateway")]
                                                gateway_manager: self.gateway_manager.clone(),
                                            },
                                            &action,
                                            params,
                                        )
                                        .await
                                    }
                                }
                                None => Err(ToolError::Forbidden {
                                    message:
                                        "access administration requires host-established identity"
                                            .to_owned(),
                                    required_scopes: Vec::new(),
                                }),
                            },
                            Err(error) => Err(crate::dispatch::access_errors::map_runtime_error(
                                "access", error,
                            )),
                        }
                    }
                    None => Err(ToolError::Forbidden {
                        message: "access administration requires host-established identity"
                            .to_owned(),
                        required_scopes: Vec::new(),
                    }),
                }
            } else if service == "dev_containers" {
                let auth = auth_context_from_extensions(&context.extensions);
                let identity =
                    crate::mcp::context::verified_identity_from_extensions(&context.extensions)
                        .cloned();
                match (identity, self.caller_ceiling(auth)) {
                    (Some(identity), Some(ceiling)) => {
                        crate::dispatch::dev_containers::dispatch(
                            crate::dispatch::dev_containers::DevContainerDispatchContext {
                                access_runtime: Arc::clone(&self.access_runtime),
                                identity,
                                ceiling,
                            },
                            &action,
                            params,
                        )
                        .await
                    }
                    _ => Err(ToolError::Forbidden {
                        message: "Dev Container operation is not authorized".to_owned(),
                        required_scopes: Vec::new(),
                    }),
                }
            } else if service == "artifacts" {
                #[cfg(feature = "skills")]
                {
                    self.dispatch_artifact_tool_boxed(&context, &action, params)
                        .await
                }
                #[cfg(not(feature = "skills"))]
                {
                    (entry.dispatch)(action.clone(), params).await
                }
            } else if self.registry.dispatch_capability(&service)
                == Some(crate::registry::DispatchCapability::CallerBound)
            {
                let seed = if service == "tasks"
                    && action == "tasks.queue"
                    && crate::mcp::native_tasks::native_tasks_negotiated(&context)
                {
                    Box::pin(self.native_task_seed(&params, &context))
                        .await
                        .map(Some)
                } else {
                    Ok(None)
                };
                match seed {
                    Ok(seed) => {
                        native_task = seed;
                        self.dispatch_caller_bound_service(&service, &action, params, &context)
                            .await
                    }
                    Err(error) => Err(error),
                }
            } else if service == "gateway" {
                #[cfg(feature = "gateway")]
                {
                    let Some(manager) = &self.gateway_manager else {
                        let envelope = build_error(
                            &service,
                            &action,
                            "internal_error",
                            "gateway manager not wired",
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    };
                    let auth = auth_context_from_extensions(&context.extensions);
                    let identity =
                        crate::mcp::context::verified_identity_from_extensions(&context.extensions)
                            .cloned();
                    // The stdio owner has no access-store principal; it holds
                    // the CLI's authority over this installation, but never a
                    // Team's (see `is_stdio_local_owner`).
                    let local_owner = self.is_stdio_local_owner(&context)
                        && params.get("team_id").is_none()
                        && self.route_scope.bound_team_id().is_none();
                    if identity.is_none() && !local_owner {
                        return Ok(error_result_from_envelope(build_error(
                            &service,
                            &action,
                            "forbidden",
                            "Gateway operation is not authorized",
                        ))
                        .into());
                    }
                    // A protected route bound to a Team Loadout is the
                    // authoritative selector; `params.team_id` may only
                    // agree with it. Root/unbound routes take the parameter.
                    let requested_team_id = params
                        .get("team_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let team_id = match (self.route_scope.bound_team_id(), requested_team_id) {
                        (Some(bound), Some(requested)) if requested != bound => {
                            tracing::warn!(
                                surface = "mcp",
                                service = %service,
                                action = %action,
                                kind = "invalid_param",
                                "team_id parameter disagrees with the route's bound Team"
                            );
                            return Ok(error_result_from_envelope(build_error_extra(
                                &service,
                                &action,
                                "invalid_param",
                                "team_id must match the Team bound to this route",
                                &serde_json::json!({ "param": "team_id" }),
                            ))
                            .into());
                        }
                        (Some(bound), _) => Some(bound.to_owned()),
                        (None, requested) => requested,
                    };
                    // Absent auth is trusted only on transports that imply
                    // local stdio; everywhere else it is a denial. The
                    // transport ceiling is passed as such: trusted local stdio
                    // is the full ceiling, never a synthesized AuthContext.
                    let ceiling = match (auth, self.absent_auth_trust()) {
                        (Some(auth), _) => crate::access::AuthorityCeiling::from_auth_context(auth),
                        (None, crate::mcp::context::AbsentAuth::TrustedLocal) => {
                            crate::access::AuthorityCeiling::trusted_local()
                        }
                        (None, crate::mcp::context::AbsentAuth::Untrusted) => {
                            return Ok(error_result_from_envelope(build_error(
                                &service,
                                &action,
                                "forbidden",
                                "Gateway operation is not authorized",
                            ))
                            .into());
                        }
                    };
                    let authorized = match identity {
                        Some(identity) => {
                            crate::access::authorize_gateway_action(
                                &self.access_runtime,
                                identity,
                                ceiling,
                                None,
                                team_id.as_deref(),
                                &action,
                            )
                            .await
                        }
                        None => Ok(None),
                    };
                    let gateway_authority = match authorized {
                        Ok(authority) => authority,
                        Err(error) => {
                            // Authorization errors carry fixed caller-safe
                            // messages; reuse them so an outage or setup gate is
                            // not reported as a denial.
                            return Ok(error_result_from_envelope(build_error(
                                &service,
                                &action,
                                error.kind(),
                                error.user_message(),
                            ))
                            .into());
                        }
                    };
                    let params = match crate::access::prepare_gateway_action_params(
                        gateway_authority.as_ref(),
                        &action,
                        team_id.as_deref(),
                        params,
                    )
                    .await
                    {
                        Ok(params) => params,
                        Err(error) => {
                            return Ok(error_result_from_envelope(build_error_extra(
                                &service,
                                &action,
                                error.kind(),
                                error.user_message(),
                                &error.extra_fields(),
                            ))
                            .into());
                        }
                    };
                    let params = inject_gateway_origin_param(
                        &action,
                        params,
                        self.request_subject(&context),
                    );
                    let enrichment_scope = crate::dispatch::gateway::GatewayEnrichmentScope {
                        route_visible_upstreams: self.route_scope.allowed_upstreams().cloned(),
                        oauth_subject: crate::access::gateway_runtime_subject(
                            &action,
                            team_id.as_deref(),
                            crate::mcp::context::oauth_upstream_subject_for_request(
                                auth_context_from_extensions(&context.extensions),
                                self.request_subject(&context),
                            )
                            .as_deref(),
                        ),
                    };
                    if let Some(authority) = gateway_authority.as_ref()
                        && let Err(error) = authority.validate_before_external_effect().await
                    {
                        return Ok(error_result_from_envelope(build_error(
                            &service,
                            &action,
                            error.kind(),
                            "Gateway operation is not authorized",
                        ))
                        .into());
                    }
                    let response =
                        Box::pin(crate::dispatch::gateway::dispatch_with_manager_scoped(
                            manager,
                            &action,
                            params,
                            enrichment_scope,
                        ))
                        .await;
                    let response = match gateway_authority.as_ref() {
                        Some(authority) => authority
                            .validate_after_external_effect()
                            .await
                            .and(response),
                        None => response,
                    };
                    response.map(|mut response| {
                        // Only Team-scoped policy responses are projected
                        // through the Team namespace; platform responses stay
                        // complete for an administrator with a Team selected.
                        if crate::dispatch::gateway::team_scoped_gateway_action(&action) {
                            crate::access::filter_team_gateway_projection(
                                team_id.as_deref(),
                                &mut response,
                            );
                        }
                        response
                    })
                }
                #[cfg(not(feature = "gateway"))]
                {
                    (entry.dispatch)(action.clone(), params).await
                }
            } else {
                (entry.dispatch)(action.clone(), params).await
            };
            let result = result.map_err(anyhow::Error::from);
            let elapsed_ms = start.elapsed().as_millis();
            let input_tokens = estimate_tokens_args(&args);
            let (result, outcome) = format_dispatch_result(
                result,
                &service,
                &action,
                elapsed_ms,
                &subject,
                actor_key,
                input_tokens,
            );
            self.trace_dispatch_outcome(&context, &service, &action, elapsed_ms, outcome);
            if result.is_error != Some(true)
                && let Some(task) = native_task
            {
                return Ok(CallToolResponse::Task(rmcp::model::CreateTaskResult::new(
                    task,
                )));
            }
            return Ok(result.into());
        }

        // Fall through to upstream proxy dispatch (raw + subject-scoped +
        // no-dispatcher-wired fallback). The helper returns unconditionally.
        // The upstream proxy only exists with the gateway feature; without it an
        // unresolved service name is simply not found.
        #[cfg(feature = "gateway")]
        {
            if project_owned {
                let elapsed_ms = start.elapsed().as_millis();
                let envelope =
                    build_error(&service, "call_tool", "not_found", "Tool is unavailable.");
                self.trace_dispatch_outcome(
                    &context,
                    &service,
                    "call_tool",
                    elapsed_ms,
                    DispatchLogOutcome::Failure {
                        level: LoggingLevel::Warning,
                        kind: "not_found".into(),
                    },
                );
                return Ok(error_result_from_envelope(envelope).into());
            }
            self.boxed_call_tool_upstream_impl(
                &service,
                &action,
                *upstream_request,
                resolved_upstream_tool,
                start,
                &subject,
                actor_key,
                &context,
            )
            .await
        }
        #[cfg(not(feature = "gateway"))]
        {
            let _ = (upstream_request, actor_key, start);
            let envelope = build_error(
                &service,
                &action,
                "not_found",
                &format!("service `{service}` not found"),
            );
            Ok(error_result_from_envelope(envelope).into())
        }
    }

    async fn destructive_confirmation_response(
        &self,
        request: &CallToolRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> Option<CallToolResponse> {
        if !self.tool_request_is_destructive(request, context).await {
            return None;
        }

        self.confirm_destructive_request(request, context)
    }

    pub(super) fn confirm_destructive_request(
        &self,
        request: &CallToolRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> Option<CallToolResponse> {
        let service = request.name.as_ref();
        let action = request
            .arguments
            .as_ref()
            .and_then(|arguments| arguments.get("action"))
            .and_then(Value::as_str)
            .unwrap_or("call_tool");
        let auth = auth_context_from_extensions(&context.extensions);
        let catalog = self
            .registry
            .services()
            .iter()
            .flat_map(|entry| {
                entry.actions.iter().map(move |candidate| {
                    format!(
                        "{}:{}:{}:{}",
                        entry.name, candidate.name, candidate.requires_admin, candidate.destructive
                    )
                })
            })
            .collect::<Vec<_>>();
        let material = serde_json::json!({
            "service": service, "action": action, "arguments": request.arguments,
            "issuer": auth.map(|value| value.issuer.as_str()),
            "subject": auth.map(|value| value.sub.as_str()),
            "actor": auth.and_then(|value| value.actor_key.as_deref()),
            "scopes": auth.map(|value| value.scopes.as_slice()),
            "transport": self.transport_label,
            // Streamable HTTP constructs a fresh LabMcpServer per POST, so its
            // relay id is request-scoped rather than session-scoped. Binding it
            // would reject the protocol-mandated input_required retry.
            "mcp_session": (self.transport_label != "http").then_some(self.relay_session_id),
            "route": format!("{:?}", self.route_scope), "catalog": catalog,
        });
        let binding = labby_runtime::artifacts::canonical_json::digest(&material)
            .unwrap_or_else(|_| "invalid-confirmation-binding".to_string());
        let owner_material = serde_json::json!({
            "issuer": auth.map(|value| value.issuer.as_str()),
            "subject": auth.map(|value| value.sub.as_str()),
            "actor": auth.and_then(|value| value.actor_key.as_deref()),
            "transport": self.transport_label,
            "mcp_session": (self.transport_label != "http").then_some(self.relay_session_id),
            "route": format!("{:?}", self.route_scope),
        });
        let owner = labby_runtime::artifacts::canonical_json::digest(&owner_material)
            .unwrap_or_else(|_| "invalid-confirmation-owner".to_string());
        match crate::mcp::elicitation::destructive_confirmation(
            request, service, action, &binding, &owner,
        ) {
            crate::mcp::elicitation::DestructiveConfirmation::Proceed => None,
            crate::mcp::elicitation::DestructiveConfirmation::InputRequired(result) => {
                Some(CallToolResponse::InputRequired(result))
            }
            crate::mcp::elicitation::DestructiveConfirmation::AtCapacity => {
                let envelope = build_error(
                    service,
                    action,
                    "rate_limited",
                    "Too many confirmations are pending. Complete a pending confirmation or retry after it expires.",
                );
                Some(error_result_from_envelope(envelope).into())
            }
            crate::mcp::elicitation::DestructiveConfirmation::Refused => {
                let envelope = build_error(
                    service,
                    action,
                    "confirmation_required",
                    &format!("action `{action}` is destructive — confirm to proceed"),
                );
                Some(error_result_from_envelope(envelope).into())
            }
        }
    }

    /// Complete-only test/internal adapter. Protocol callers use
    /// [`Self::call_tool_response_impl`] so MRTR and task result variants are
    /// preserved on the wire.
    #[cfg(test)]
    pub(crate) async fn call_tool_impl(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        match self.call_tool_response_impl(request, context).await? {
            CallToolResponse::Complete(result) => Ok(result),
            CallToolResponse::InputRequired(_) => Err(ErrorData::internal_error(
                "complete-only call adapter received input_required",
                None,
            )),
            CallToolResponse::Task(_) => Err(ErrorData::internal_error(
                "complete-only call adapter received task result",
                None,
            )),
            _ => Err(ErrorData::internal_error(
                "complete-only call adapter received unknown result type",
                None,
            )),
        }
    }
}

fn is_project_depot_publish_call(request: &CallToolRequestParams) -> bool {
    request
        .arguments
        .as_ref()
        .and_then(|arguments| arguments.get("action"))
        .and_then(Value::as_str)
        .is_some_and(|action| {
            crate::dispatch::depot_publish::is_publish_call(request.name.as_ref(), action)
        })
}

#[cfg(not(feature = "gateway"))]
impl LabMcpServer {
    /// Resolve whether a built-in tool call needs RC-native MRTR elicitation.
    ///
    /// Gateway-only synthetic and upstream tools are unavailable in this
    /// feature slice, so the registry is the complete classification source.
    pub(crate) async fn tool_request_is_destructive(
        &self,
        request: &CallToolRequestParams,
        _context: &RequestContext<RoleServer>,
    ) -> bool {
        let service = request.name.as_ref();
        if let Some((_, action)) = self.registry.resolve_atomic_action(service) {
            return action.destructive;
        }
        let action = request
            .arguments
            .as_ref()
            .and_then(|arguments| arguments.get("action"))
            .and_then(Value::as_str)
            .unwrap_or("");

        self.registry
            .services()
            .iter()
            .find(|entry| entry.name == service)
            .is_some_and(|entry| {
                entry
                    .actions
                    .iter()
                    .any(|candidate| candidate.name == action && candidate.destructive)
            })
    }
}

#[cfg(feature = "gateway")]
impl LabMcpServer {
    /// Resolve whether a tool call needs RC-native MRTR elicitation.
    ///
    /// This is deliberately classification-only. The protocol handler returns
    /// `input_required`; the normal dispatcher never starts an in-flight
    /// server-to-client elicitation RPC.
    pub(crate) async fn tool_request_is_destructive(
        &self,
        request: &CallToolRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> bool {
        let service = request.name.as_ref();
        if let Some((_, action)) = self.registry.resolve_atomic_action(service) {
            return action.destructive;
        }
        let action = request
            .arguments
            .as_ref()
            .and_then(|arguments| arguments.get("action"))
            .and_then(Value::as_str)
            .unwrap_or("");

        let caller = resolve_caller_authorization(
            auth_context_from_extensions(&context.extensions),
            self.absent_auth_trust(),
            propagated_caller_auth(request.meta.as_ref()),
        );
        // A destructive action the caller can never run is not elicited: the
        // route-scope or admin gate in dispatch answers it with the real cause
        // instead of asking a human to approve an impossible operation.
        let destructive_and_permitted = |entry: &crate::registry::RegisteredService,
                                         action: &str| {
            entry
                .actions
                .iter()
                .any(|candidate| candidate.name == action && candidate.destructive)
                && self.route_scope.allows_service(&entry.name)
                && tool_execute_builtin_action_allowed(entry, action, &caller)
        };

        if let Some(entry) = self
            .registry
            .services()
            .iter()
            .find(|entry| entry.name == service)
        {
            return destructive_and_permitted(entry, action);
        }

        #[cfg(feature = "gateway")]
        {
            if service == ADD_SERVER_TOOL_NAME {
                let gateway_action = match action {
                    "test" => Some("gateway.test"),
                    "create" => Some("gateway.add"),
                    _ => None,
                };
                return gateway_action.is_some_and(|gateway_action| {
                    self.registry
                        .services()
                        .iter()
                        .find(|entry| entry.name == "gateway")
                        .is_some_and(|entry| destructive_and_permitted(entry, gateway_action))
                });
            }

            if service == SETTINGS_TOOL_NAME {
                let setup_action = match action {
                    "config.update" => Some("settings.config.update"),
                    "env.update" => Some("settings.env.update"),
                    _ => None,
                };
                return setup_action.is_some_and(|setup_action| {
                    self.registry
                        .services()
                        .iter()
                        .find(|entry| entry.name == "setup")
                        .is_some_and(|entry| destructive_and_permitted(entry, setup_action))
                });
            }

            if self.code_mode_visibility().await.hides_raw_tools()
                && service != SERVER_LOGS_TOOL_NAME
            {
                return matches!(
                    self.resolve_widget_callback_gate(service, context).await,
                    Ok(Some(WidgetCallbackGate::Destructive { .. }))
                );
            }

            let Some(manager) = &self.gateway_manager else {
                return false;
            };
            let owner = self.request_runtime_owner(context);
            let oauth_subject =
                self.route_oauth_subject(crate::mcp::context::oauth_upstream_subject_for_request(
                    auth_context_from_extensions(&context.extensions),
                    self.request_subject(context),
                ));
            return manager
                .resolve_raw_upstream_tool_scoped(
                    service,
                    self.route_scope.allowed_upstreams(),
                    Some(&owner),
                    oauth_subject.as_deref(),
                )
                .await
                .is_ok_and(|(_, tool)| tool.destructive);
        }

        #[cfg(not(feature = "gateway"))]
        false
    }

    async fn resolve_widget_callback_gate(
        &self,
        service: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<WidgetCallbackGate>, ToolError> {
        let Some(manager) = &self.gateway_manager else {
            return Ok(None);
        };
        let owner = self.request_runtime_owner(context);
        let oauth_subject =
            self.route_oauth_subject(crate::mcp::context::oauth_upstream_subject_for_request(
                auth_context_from_extensions(&context.extensions),
                self.request_subject(context),
            ));
        let allowed = self.route_scope.allowed_upstreams();
        let sole_trusted = manager.sole_trusted_app_upstream(allowed).await;

        if self.code_mode_widget_callbacks_enabled() {
            let candidates = manager
                .resolve_widget_callback_tool_candidates_scoped(
                    service,
                    allowed,
                    Some(&owner),
                    oauth_subject.as_deref(),
                    CallbackToolLookup::LegacyAnyExposed,
                )
                .await?;
            // Legacy mode surfaces ANY exposed non-destructive upstream tool,
            // including ones with no MCP App UI resource that are therefore NOT
            // advertised in `list_tools`. Calling such a hidden tool through the
            // bypass must require the `lab`/`lab:admin` scope check, so this path
            // sets `requires_scope_check = true` (matching the sibling path),
            // rather than the `false` that is only correct for advertised
            // `DirectMcpApp` candidates.
            return Ok(classify_widget_callback_candidates(
                "upstream_widget_callback_legacy",
                true,
                candidates,
                sole_trusted.as_deref(),
            ));
        }

        let direct_candidates = manager
            .resolve_widget_callback_tool_candidates_scoped(
                service,
                allowed,
                Some(&owner),
                oauth_subject.as_deref(),
                CallbackToolLookup::DirectMcpApp,
            )
            .await?;
        if !direct_candidates.is_empty() {
            return Ok(classify_widget_callback_candidates(
                "upstream_widget_callback",
                false,
                direct_candidates,
                sole_trusted.as_deref(),
            ));
        }

        let sibling_candidates = manager
            .resolve_widget_callback_tool_candidates_scoped(
                service,
                allowed,
                Some(&owner),
                oauth_subject.as_deref(),
                CallbackToolLookup::SiblingOfMcpApp,
            )
            .await?;
        Ok(classify_widget_callback_candidates(
            "upstream_widget_sibling_callback",
            true,
            sibling_candidates,
            sole_trusted.as_deref(),
        ))
    }

    fn code_mode_widget_callbacks_enabled(&self) -> bool {
        #[cfg(test)]
        if self.code_mode_widget_callbacks_enabled_for_test {
            return true;
        }

        crate::config::code_mode_widget_callbacks_enabled()
    }
}

#[cfg(feature = "skills")]
fn is_project_artifact_management_call(request: &CallToolRequestParams) -> bool {
    request.name.as_ref() == "artifacts"
        && request
            .arguments
            .as_ref()
            .and_then(|arguments| arguments.get("action"))
            .and_then(Value::as_str)
            .is_some_and(|action| {
                crate::dispatch::skill_library::catalog::LOCAL_ACTIONS
                    .iter()
                    .any(|candidate| candidate.name == action)
            })
}

#[cfg(all(test, feature = "skills"))]
mod project_artifact_routing_tests {
    use rmcp::model::CallToolRequestParams;
    use serde_json::json;

    use super::is_project_artifact_management_call;

    fn request(name: &str, action: &str) -> CallToolRequestParams {
        CallToolRequestParams::new(name.to_owned()).with_arguments(
            json!({"action": action, "params": {}})
                .as_object()
                .expect("fixture arguments")
                .clone(),
        )
    }

    #[test]
    fn project_artifact_library_calls_use_the_access_authorized_builtin_path() {
        assert!(is_project_artifact_management_call(&request(
            "artifacts",
            "artifacts.import",
        )));
        assert!(!is_project_artifact_management_call(&request(
            "artifacts",
            "artifacts.search_remote",
        )));
        assert!(!is_project_artifact_management_call(&request(
            "gateway",
            "artifacts.import",
        )));
    }
}

#[cfg(test)]
mod depot_publish_shim_tests {
    use base64::Engine as _;
    use rmcp::model::CallToolRequestParams;
    use serde_json::json;

    use super::{
        MAX_DEPOT_PUBLISH_ARCHIVE_BYTES, MAX_DEPOT_PUBLISH_BASE64_BYTES, depot_publish_params,
        is_project_depot_publish_call,
    };

    #[test]
    fn archive_limit_rejects_one_extra_byte_before_decoding() {
        let encoded = base64::engine::general_purpose::STANDARD.encode(vec![
            0_u8;
            MAX_DEPOT_PUBLISH_ARCHIVE_BYTES
                + 1
        ]);
        assert!(encoded.len() > MAX_DEPOT_PUBLISH_BASE64_BYTES);
        assert!(
            depot_publish_params(&json!({
                "filename": "skill.zip", "archive_base64": encoded,
            }))
            .is_err()
        );
    }

    #[tokio::test]
    async fn maximum_archive_reaches_handler_through_default_http_body_limit() {
        use axum::{body::Body, http::Request};
        use rmcp::model::{CallToolResponse, CallToolResult, ContentBlock};
        use rmcp::transport::streamable_http_server::{
            StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
        };
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        use tower::ServiceExt as _;

        #[derive(Clone)]
        struct ArchiveProbe(Arc<AtomicBool>);
        impl rmcp::ServerHandler for ArchiveProbe {
            async fn call_tool(
                &self,
                request: CallToolRequestParams,
                _context: rmcp::service::RequestContext<rmcp::RoleServer>,
            ) -> Result<CallToolResponse, rmcp::ErrorData> {
                let arguments = request.arguments.expect("arguments");
                let (_, archive, _) =
                    depot_publish_params(&arguments["params"]).expect("maximum archive is valid");
                assert_eq!(archive.len(), MAX_DEPOT_PUBLISH_ARCHIVE_BYTES);
                self.0.store(true, Ordering::SeqCst);
                Ok(CallToolResult::success(vec![ContentBlock::text("accepted")]).into())
            }
        }

        let reached = Arc::new(AtomicBool::new(false));
        let probe = ArchiveProbe(Arc::clone(&reached));
        let config = StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true);
        let encoded = base64::engine::general_purpose::STANDARD
            .encode(vec![0_u8; MAX_DEPOT_PUBLISH_ARCHIVE_BYTES]);
        assert_eq!(encoded.len(), MAX_DEPOT_PUBLISH_BASE64_BYTES);
        let body = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "depot_publish", "arguments": {
                "action": "depot.publish_skill_archive",
                "params": {
                    "filename": format!("{}.zip", "a".repeat(251)),
                    "namespace": "n".repeat(128),
                    "archive_base64": encoded,
                },
            }},
        }))
        .unwrap();
        assert!(body.len() < config.max_request_body_bytes);
        let service = StreamableHttpService::new(
            move || Ok(probe.clone()),
            Arc::new(NeverSessionManager::default()),
            config,
        );
        let response = service
            .oneshot(
                Request::post("http://localhost/mcp")
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2025-11-25")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        // Drain the response so a lazy transport cannot make this a size-only assertion.
        axum::body::to_bytes(Body::new(response.into_body()), 8192)
            .await
            .unwrap();
        assert!(reached.load(Ordering::SeqCst));
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn publish_revalidator_requires_server_owned_transport_extension() {
        use crate::mcp::bound_access::DepotPublishRevalidator;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let mut extensions = rmcp::model::Extensions::default();
        assert!(super::depot_publish_revalidator(&extensions).is_none());
        let (mut parts, _) = axum::http::Request::new(()).into_parts();
        parts
            .extensions
            .insert(json!({"depotPublishRevalidator":true,"grant":"invented"}));
        extensions.insert(parts.clone());
        assert!(super::depot_publish_revalidator(&extensions).is_none());
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        parts
            .extensions
            .insert(DepotPublishRevalidator::new(move || {
                observed.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Err(crate::dispatch::depot::DepotError::DelegationUnavailable) })
            }));
        extensions.insert(parts);
        let revalidator = super::depot_publish_revalidator(&extensions).unwrap();
        assert!(revalidator.authorize().await.is_err());
        assert!(revalidator.authorize().await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn only_exact_archive_publish_calls_enter_the_owned_path() {
        let request = CallToolRequestParams::new("artifact_publish".to_owned()).with_arguments(
            json!({"action":"artifacts.publish_skill_archive","params":{}})
                .as_object()
                .unwrap()
                .clone(),
        );
        assert!(is_project_depot_publish_call(&request));
        let legacy = CallToolRequestParams::new("depot_publish".to_owned()).with_arguments(
            json!({"action":"depot.publish_skill_archive","params":{}})
                .as_object()
                .unwrap()
                .clone(),
        );
        assert!(is_project_depot_publish_call(&legacy));
        for (service, action) in [
            ("depot_publish", "depot.tokens.create"),
            ("team-depot", "depot.publish_skill_archive"),
            ("artifact_publish", "depot.publish_skill_archive"),
            ("depot_publish", "artifacts.publish_skill_archive"),
        ] {
            let request = CallToolRequestParams::new(service.to_owned()).with_arguments(
                json!({"action":action,"params":{}})
                    .as_object()
                    .unwrap()
                    .clone(),
            );
            assert!(!is_project_depot_publish_call(&request));
        }
    }

    #[test]
    fn publish_params_are_archive_only_and_fail_closed() {
        let encoded = base64::engine::general_purpose::STANDARD.encode(b"archive");
        let parsed = depot_publish_params(&json!({
            "filename":"skill.zip",
            "archive_base64":encoded,
            "namespace":"team"
        }))
        .unwrap();
        assert_eq!(parsed.0, "skill.zip");
        assert_eq!(parsed.1, b"archive");
        assert_eq!(parsed.2.as_deref(), Some("team"));

        for params in [
            json!({"filename":"skill.zip","archive_base64":"!!!"}),
            json!({"filename":"../skill.zip","archive_base64":"YQ=="}),
            json!({"filename":"skill.zip","archive_base64":"YQ==","source":"https://example.test"}),
            json!({"filename":"skill.zip","archive_base64":""}),
        ] {
            assert!(depot_publish_params(&params).is_err(), "{params}");
        }
    }
}

#[cfg(feature = "gateway")]
fn classify_widget_callback_candidates(
    route: &'static str,
    requires_scope_check: bool,
    candidates: Vec<(String, UpstreamTool)>,
    sole_trusted_app_upstream: Option<&str>,
) -> Option<WidgetCallbackGate> {
    if candidates.is_empty() {
        return None;
    }
    if candidates.len() > 1 {
        let valid = candidates
            .iter()
            .map(|(upstream, tool)| format!("{upstream}::{}", tool.tool.name))
            .collect();
        return Some(WidgetCallbackGate::Ambiguous { valid });
    }
    let (upstream_name, tool) = candidates.into_iter().next().expect("checked len");
    let resolved: Box<PreResolvedUpstreamTool> = PreResolvedUpstreamTool {
        upstream_name,
        tool,
        route,
    }
    .into();
    if resolved.tool.destructive
        && !app_only_confirmation_exempt(
            &resolved.upstream_name,
            &resolved.tool.tool,
            sole_trusted_app_upstream,
        )
    {
        return Some(WidgetCallbackGate::Destructive { resolved });
    }

    Some(WidgetCallbackGate::Allowed {
        resolved,
        requires_scope_check,
    })
}

/// Whether a destructive app-only upstream tool may skip confirmation.
///
/// Only when its upstream is the sole trusted MCP App source on the route
/// (see `GatewayManager::sole_trusted_app_upstream`). Labby aggregates every
/// widget under one connection, so with several trusted UI upstreams the
/// "the human is the caller" argument below no longer identifies *which*
/// upstream's widget the human is driving.
#[cfg(feature = "gateway")]
pub(super) fn app_only_confirmation_exempt(
    upstream: &str,
    tool: &rmcp::model::Tool,
    sole_trusted_app_upstream: Option<&str>,
) -> bool {
    sole_trusted_app_upstream == Some(upstream) && upstream_tool_is_app_only(tool)
}

/// True when an upstream tool declares itself callable only by its MCP App
/// (`_meta.ui.visibility` lists `app` and not `model`).
///
/// Such tools are never advertised to the model — not in `list_tools`, not
/// through Code Mode — so the only caller that can reach them is the app the
/// user is driving, and the upstream already authorizes that caller with its
/// own per-session credential. The destructive-confirmation gate exists to
/// interpose a human between the model and a side-effecting call; on this
/// path the human *is* the caller, and the widget callback has no elicitation
/// channel with which to answer the prompt. Gating it does not add a control,
/// it only turns the app's fallback transport into a dead end (see #207 and
/// the connexin `write_connexin_input` case).
///
/// Tools that also list `model` keep the gate: those are reachable by the
/// model and the confirmation is meaningful there.
pub(super) fn upstream_tool_is_app_only(tool: &rmcp::model::Tool) -> bool {
    let Some(meta) = tool.meta.as_ref() else {
        return false;
    };
    let Some(visibility) = meta
        .0
        .get("ui")
        .and_then(|ui| ui.get("visibility"))
        .and_then(Value::as_array)
    else {
        return false;
    };
    let mut app = false;
    for entry in visibility {
        match entry.as_str() {
            Some("app") => app = true,
            Some("model") => return false,
            _ => {}
        }
    }
    app
}

#[cfg(all(test, feature = "gateway"))]
#[path = "call_tool/widget_callback_gate_tests.rs"]
mod widget_callback_gate_tests;

#[cfg(all(test, feature = "skills"))]
#[path = "call_tool/skill_library_callback_tests.rs"]
mod skill_library_callback_tests;

#[cfg(all(test, feature = "gateway"))]
#[path = "call_tool/atomic_gateway_save_tests.rs"]
mod atomic_gateway_save_tests;

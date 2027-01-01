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

use crate::dispatch::error::ToolError;
#[cfg(feature = "gateway")]
use crate::dispatch::gateway::manager::{CallbackLookupError, CallbackToolLookup};
use crate::dispatch::helpers::require_params_object;
#[cfg(feature = "gateway")]
use crate::dispatch::upstream::types::UpstreamTool;
#[cfg(feature = "gateway")]
use crate::mcp::bound_access::{ProjectExecutionBinding, project_execution_binding};
#[cfg(feature = "gateway")]
use crate::mcp::call_tool_upstream::{PreResolvedUpstreamTool, UpstreamTarget};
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
use crate::mcp::envelope::{build_error, build_error_extra, build_error_with_context};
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
use crate::mcp::sign_in::SignInNeeded;

/// Check the `action` + `params` envelope of one of Labby's own tools.
///
/// A missing or `null` field keeps its default; any other type is refused, so
/// a call never runs with defaults in place of what the caller sent.
fn require_envelope_types(args: &serde_json::Map<String, Value>) -> Result<(), ToolError> {
    if args
        .get("action")
        .is_some_and(|action| !action.is_null() && !action.is_string())
    {
        return Err(ToolError::InvalidParam {
            message: "action must be a string".to_string(),
            param: "action".to_string(),
        });
    }
    args.get("params").map_or(Ok(()), require_params_object)
}

#[cfg(feature = "gateway")]
async fn synthetic_gateway_authority(
    server: &LabMcpServer,
    context: &RequestContext<RoleServer>,
    action: &str,
) -> Result<Option<crate::access::GatewayActionAuthorization>, ToolError> {
    let denied = || ToolError::Forbidden {
        message: crate::access::gateway_denial_message(action).into(),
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
    /// A destructive callback target. This is authorization only: the caller
    /// needs an execute scope. Labby never confirms the call itself.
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
    pub(super) fn skill_library_http_action_allowed(
        &self,
        context: &RequestContext<RoleServer>,
        action: &str,
    ) -> bool {
        self.skill_library_http_management_visible(context)
            && crate::dispatch::artifacts::ACTIONS
                .iter()
                .any(|spec| spec.name == action)
    }

    fn mcp_action_policy_denial(
        &self,
        context: &RequestContext<RoleServer>,
        service: &str,
        action: &str,
        registered: bool,
    ) -> Option<CallToolResponse> {
        if !registered || service != "artifacts" || !action.starts_with("artifacts.") {
            return None;
        }
        #[cfg(not(feature = "skills"))]
        let extra = {
            let _ = context;
            serde_json::Map::new()
        };
        #[cfg(feature = "skills")]
        let extra = {
            if self.skill_library_http_action_allowed(context, action) {
                return None;
            }
            serde_json::Map::from_iter([(
                "correlation_id".to_owned(),
                Value::String(skill_library_safe_callback_correlation(context)),
            )])
        };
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

    /// The logged refusal of a call to one of Labby's own tools whose `action`
    /// or `params` has the wrong type, or `None` when both are usable.
    fn mistyped_envelope_refusal(
        &self,
        context: &RequestContext<RoleServer>,
        service: &str,
        action: &str,
        args: &serde_json::Map<String, Value>,
        start: Instant,
    ) -> Option<CallToolResult> {
        let error = require_envelope_types(args).err()?;
        tracing::warn!(
            surface = "mcp",
            service,
            action,
            subject = self.request_subject_log_tag(context),
            elapsed_ms = start.elapsed().as_millis(),
            kind = error.kind(),
            error = error.user_message(),
            "MCP call rejected: mistyped action or params"
        );
        let envelope = tool_error_envelope(service, action, &error);
        Some(error_result_from_envelope(envelope))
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
                self.call_tool_intercepted(request, context)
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
        tracing::debug!(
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
        let execution =
            async {
                match (binding, self.gateway_manager.as_deref()) {
                    (Some((transport, identity)), Some(manager)) => Box::pin(
                        crate::mcp::tool_execution::execute_transport_bound_project_complete_tool(
                            self.access_runtime.as_ref(),
                            manager,
                            transport,
                            identity,
                            request,
                        ),
                    )
                    .await,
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
                let mut result = result;
                super::labels::drop_forged_account(&mut result.meta);
                Ok(CallToolResponse::Complete(result))
            }
            Err(crate::mcp::tool_execution::ToolExecutionResolutionError::Interceptor(refusal)) => {
                Err(self.interceptor_refusal(&refusal, &service, start, context))
            }
            Err(error) => {
                use crate::mcp::tool_execution::ToolExecutionResolutionError as E;
                let (kind, message, extra, level) = match error {
                    E::Interceptor(_) => unreachable!("handled above"),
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

    /// The rows of `gateway.list` this caller may see on this route.
    #[cfg(feature = "gateway")]
    pub(super) async fn gateway_status_rows(
        &self,
        context: &RequestContext<RoleServer>,
        refresh: bool,
    ) -> Result<Value, ToolError> {
        let authority = synthetic_gateway_authority(self, context, "gateway.list").await?;
        let manager = self
            .gateway_manager
            .as_ref()
            .expect("availability requires a gateway manager");
        let enrichment_scope = crate::dispatch::gateway::GatewayEnrichmentScope {
            route_visible_upstreams: self.route_scope.allowed_upstreams().cloned(),
            oauth_subject: self
                .route_oauth_subject(crate::mcp::context::oauth_upstream_subject_for_request(
                    auth_context_from_extensions(&context.extensions),
                    self.request_subject(context),
                ))
                .map(std::borrow::Cow::into_owned),
        };
        if refresh {
            manager
                .refresh_gateway_status_catalog(&enrichment_scope, None)
                .await?;
        }
        let response = Box::pin(crate::dispatch::gateway::dispatch_with_manager_scoped(
            manager,
            "gateway.list",
            serde_json::json!({}),
            enrichment_scope,
        ))
        .await;
        if let Some(authority) = authority {
            authority.validate_after_external_effect().await?;
        }
        let mut rows = response?;
        retain_route_visible_gateway_status_rows(&mut rows, &self.route_scope);
        Ok(rows)
    }

    pub(super) async fn call_tool_response_impl_inner(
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
                return Box::pin(self.call_project_regular_tool_terminal(request, &context, None))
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
                // The owned call honors the route's loadout like every other
                // direct tool call: a loadout that disables Tools disables them.
                #[cfg(feature = "skills")]
                let owned_shim = is_project_artifact_management_call(&request);
                #[cfg(feature = "skills")]
                if owned_shim
                    && let Some(response) =
                        self.direct_tool_route_scope_denial(&context, request.name.as_ref())
                {
                    return Ok(response);
                }
                #[cfg(feature = "skills")]
                if is_project_artifact_management_call(&request) {
                    return Box::pin(self.call_tool_response_dispatch_impl(request, context, true))
                        .await;
                }
                return Box::pin(self.call_project_regular_tool_terminal(
                    request,
                    &context,
                    Some((transport, identity)),
                ))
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
        // An atomic tool's arguments are the action's own, not an envelope.
        let has_envelope = atomic_target.is_none();
        let (service, action, mut params) = match atomic_target {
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

                if desired.is_some() {
                    // `codemode` stays each Labby's own, and `all` covers the others.
                    let shared = if target == "all" { "manager" } else { target };
                    let shared = format!("mcp_apps.{shared}");
                    if let Err(error) = crate::config::followed::may_change(&[&shared]) {
                        let envelope = tool_error_envelope(&service, synthetic_action, &error);
                        return Ok(error_result_from_envelope(envelope).into());
                    }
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
                return Box::pin(crate::mcp::codemode_progress::reporting(
                    context,
                    |context| {
                        // Boxed here, so that the large future is not copied
                        // through the frames that wrap it.
                        Box::pin(self.call_tool_codemode_routed(
                            service,
                            args,
                            context,
                            upstream_request.request_state.clone(),
                            upstream_request.input_responses.clone(),
                        ))
                    },
                ))
                .await;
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
                if let Err(error) = require_envelope_types(&args) {
                    self.log_add_server_failure(
                        &context,
                        synthetic_action,
                        "invalid_param",
                        error.user_message(),
                        start.elapsed().as_millis(),
                    )
                    .await;
                    let envelope = tool_error_envelope(&service, synthetic_action, &error);
                    return Ok(error_result_from_envelope(envelope).into());
                }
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

            if super::openai::is_tool(&service) && self.openai_visible(&context) {
                return Ok(Box::pin(self.call_openai_tool(&upstream_request, &context))
                    .await
                    .into());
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
                if let Some(refusal) = self.mistyped_envelope_refusal(
                    &context,
                    &service,
                    synthetic_action,
                    &args,
                    start,
                ) {
                    return Ok(refusal.into());
                }
                let result = match synthetic_action {
                    "open" | "refresh" => {
                        self.gateway_status_rows(&context, synthetic_action == "refresh")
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
                && self.service_visible_on_mcp("setup");
            if handles_settings {
                let synthetic_action = if action.is_empty() {
                    "open"
                } else {
                    action.as_str()
                };
                if let Some(refusal) = self.mistyped_envelope_refusal(
                    &context,
                    &service,
                    synthetic_action,
                    &args,
                    start,
                ) {
                    return Ok(refusal.into());
                }
                let setup_action = match synthetic_action {
                    "open" | "schema" => Some("settings.schema"),
                    "state" => Some("settings.state"),
                    "config.update" => Some("settings.config.update"),
                    "env.update" => Some("settings.env.update"),
                    _ => None,
                };
                let result = if let Some(setup_action) = setup_action {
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

        if svc.is_some() && !self.service_visible_on_mcp(&service) {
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
            self.mcp_action_policy_denial(&context, &service, &action, svc.is_some())
        {
            return Ok(response);
        }

        // Upstream widget-callback resolution is a gateway-only concern (it
        // proxies to upstream MCP tools). Without the gateway feature there are
        // no upstream tools, so this and the upstream tail below are both
        // compiled out.
        #[cfg(feature = "gateway")]
        let hides_raw_tools = {
            let raw_tool_visibility = self.code_mode_visibility().await;
            let hides = raw_tool_visibility.hides_raw_tools();
            if hides
                && svc.is_some()
                && !crate::mcp::peer_contract::native_router_callable(
                    raw_tool_visibility,
                    &service,
                    self.native_stash_caller(&context),
                )
                && !crate::mcp::codemode_native::is_native_code_mode_dispatch(&context)
            {
                let message = format!("tool `{service}` is hidden while code_mode mode is enabled");
                let envelope = build_error(&service, &action, "not_found", &message);
                return Ok(error_result_from_envelope(envelope).into());
            }
            hides
        };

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

        // These services decide authority from the action's name, so a mistyped
        // action would otherwise come back as something the caller may not do.
        if let Some(entry) = svc
            && matches!(entry.name, "artifacts" | "gateway" | "stash")
            && let Err(error) =
                crate::dispatch::helpers::require_known_action(entry.name, entry.actions, &action)
        {
            return Ok(
                error_result_from_envelope(tool_error_envelope(&service, &action, &error)).into(),
            );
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

        // Only Labby's own services have this envelope: an upstream tool's
        // `action` and `params` are its own and pass through untouched.
        if svc.is_some()
            && has_envelope
            && let Some(refusal) =
                self.mistyped_envelope_refusal(&context, &service, &action, &args, start)
        {
            return Ok(refusal.into());
        }

        let subject = self.request_subject_log_tag(&context);
        let actor_key = self.request_actor_key(&context);
        let dispatch_action = if svc.is_some() {
            action.as_str()
        } else {
            "call_tool"
        };
        tracing::debug!(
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
            // The stash says which files it is about to delete or share.
            if service == "stash" {
                match Box::pin(self.file_stash_question(&action, &params, &context)).await {
                    Ok(None) => {}
                    Ok(Some((question, person))) => {
                        if let Some(response) = self.confirm_with_person(
                            &upstream_request,
                            &context,
                            Some((&question, &person)),
                        ) {
                            return Ok(response);
                        }
                        params = question.params;
                    }
                    Err(error) => {
                        return Ok(error_result_from_envelope(tool_error_envelope(
                            &service, &action, &error,
                        ))
                        .into());
                    }
                }
            } else if let Some(response) =
                Box::pin(self.destructive_confirmation_response(&upstream_request, &context)).await
            {
                return Ok(response);
            }

            tracing::debug!(
                surface = "mcp",
                service,
                action = action.as_str(),
                tool = %service,
                route = "builtin",
                "dispatch route selected"
            );
            let result = if cfg!(feature = "gateway") && service == "snippets" && {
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
                return Box::pin(self.call_snippets_contextual_impl(
                    &action, params, &args, start, &subject, actor_key, &context,
                ))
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
                                                sign_ins: self.access_runtime.sign_ins(),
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
                Box::pin(self.dispatch_caller_bound_service(&service, &action, params, &context))
                    .await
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
                    let reserved = crate::mcp::context::upstreams_not_shareable_by(
                        manager,
                        auth,
                        crate::mcp::context::access_token_id_from_extensions(&context.extensions),
                    )
                    .await;
                    let params = match crate::access::prepare_gateway_action_params(
                        gateway_authority.as_ref(),
                        &action,
                        team_id.as_deref(),
                        params,
                        &reserved,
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
            } else if service == "discover" {
                #[cfg(feature = "gateway")]
                {
                    Box::pin(crate::dispatch::discover::dispatch_for_agent(
                        &action, params,
                    ))
                    .await
                }
                #[cfg(not(feature = "gateway"))]
                {
                    (entry.dispatch)(action.clone(), params).await
                }
            } else if service == "skill_sources" {
                #[cfg(feature = "skills")]
                {
                    Box::pin(crate::dispatch::skill_sources::dispatch_for_agent(
                        &action, params,
                    ))
                    .await
                }
                #[cfg(not(feature = "skills"))]
                {
                    (entry.dispatch)(action.clone(), params).await
                }
            } else {
                (entry.dispatch)(action.clone(), params).await
            };
            let mut result = result.map_err(anyhow::Error::from);
            // Pictures go out as pictures, not as text inside the envelope.
            let pictures =
                if service == "stash" && crate::dispatch::file_stash::shows_pictures(&action) {
                    result
                        .as_mut()
                        .map(crate::dispatch::file_stash::take_pictures)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
            #[cfg(feature = "gateway")]
            let surface = if service == crate::dispatch::a2ui::META.name
                && action == crate::dispatch::a2ui::SHOW
            {
                result.as_mut().ok().and_then(|shown| {
                    crate::mcp::a2ui_extension::take_drawn_surface(shown, &context)
                })
            } else {
                None
            };
            let elapsed_ms = start.elapsed().as_millis();
            let input_tokens = estimate_tokens_args(&args);
            let (mut result, outcome) = format_dispatch_result(
                result,
                &service,
                &action,
                elapsed_ms,
                &subject,
                actor_key,
                input_tokens,
            );
            #[cfg(feature = "gateway")]
            if result.is_error != Some(true) {
                super::labels::label_own_answer(&service, &action, &mut result.meta);
            }
            for (mime_type, data) in pictures {
                result.content.push(ContentBlock::image(data, mime_type));
            }
            #[cfg(feature = "gateway")]
            if let Some(surface) = surface {
                crate::mcp::a2ui_extension::attach(&mut result, surface);
            }
            self.trace_dispatch_outcome(&context, &service, &action, elapsed_ms, outcome);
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
                if hides_raw_tools {
                    UpstreamTarget::BehindCodeMode
                } else {
                    UpstreamTarget::Named
                },
                start,
                &subject,
                actor_key,
                &context,
            )
            .await
            .map(|mut response| {
                if let CallToolResponse::Complete(result) = &mut response {
                    super::labels::drop_forged_account(&mut result.meta);
                }
                response
            })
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

        self.confirm_with_person(request, context, None)
    }

    /// Ask the person behind the client before `request` runs. `None` means
    /// they said yes. An answer counts only for the question it was given to:
    /// what `question` says and covers must still be the same. Where the client
    /// cannot ask, the person in `question` answers on Labby's own page instead.
    pub(super) fn confirm_with_person(
        &self,
        request: &CallToolRequestParams,
        context: &RequestContext<RoleServer>,
        question: Option<(
            &crate::dispatch::file_stash::Question,
            &crate::file_stash::PrincipalId,
        )>,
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
            "question": question.map(|(question, _)| (&question.text, &question.params)),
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
        let text = question.map_or_else(
            || crate::mcp::elicitation::default_question(service, action),
            |(question, _)| question.text.clone(),
        );
        // Someone who answered on Labby's page is not asked again here.
        if let Some((question, person)) = question
            && let Some(base) = self.file_stash_runtime.public_url()
            && self
                .file_stash_runtime
                .approvals()
                .answered(person.as_str(), &binding)
        {
            return self.approval_by_address(service, action, &binding, question, person, base);
        }
        match crate::mcp::elicitation::destructive_confirmation(request, &text, &binding, &owner) {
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
            crate::mcp::elicitation::DestructiveConfirmation::NotAsked
                if let Some((question, person)) = question
                    && let Some(base) = self.file_stash_runtime.public_url() =>
            {
                self.approval_by_address(service, action, &binding, question, person, base)
            }
            crate::mcp::elicitation::DestructiveConfirmation::Refused
            | crate::mcp::elicitation::DestructiveConfirmation::NotAsked => {
                let envelope = build_error(
                    service,
                    action,
                    "confirmation_required",
                    &if question.is_some() {
                        format!(
                            "`{action}` needs a yes from the person, and either did not get one or what it covers has changed since it asked; nothing was done"
                        )
                    } else {
                        format!("action `{action}` is destructive — confirm to proceed")
                    },
                );
                Some(error_result_from_envelope(envelope).into())
            }
        }
    }

    /// Hand out the address where `person` answers, or go by their answer.
    fn approval_by_address(
        &self,
        service: &str,
        action: &str,
        binding: &str,
        question: &crate::dispatch::file_stash::Question,
        person: &crate::file_stash::PrincipalId,
        base: &str,
    ) -> Option<CallToolResponse> {
        use crate::file_stash::Asked;
        let approvals = self.file_stash_runtime.approvals();
        let envelope = match approvals.ask(person.as_str(), binding, &question.text) {
            Asked::Approved => return None,
            Asked::Declined => build_error(
                service,
                action,
                "confirmation_required",
                &format!("the person said no to `{action}`; nothing was done"),
            ),
            Asked::Full => build_error(
                service,
                action,
                "rate_limited",
                "Too many approvals are waiting. Ask the person to answer one, or retry after it expires.",
            ),
            Asked::Waiting { id, seconds } => {
                use labby_runtime::agent_error::{
                    AgentErrorContext, AgentRecoveryAction, AgentRecoveryAdvice,
                    AgentSameArgumentsRetry,
                };
                let address = format!("{base}/approve/?id={id}");
                // Unlike other refused confirmations, the very same call works later.
                let mut context = AgentErrorContext::for_service_action(service, action);
                context.recovery = Some(AgentRecoveryAdvice {
                    action: AgentRecoveryAction::Confirm,
                    same_arguments: AgentSameArgumentsRetry::Conditional,
                    guidance: "Give the person `approval_url`. After they approve there, make the same call again.".into(),
                    retry_after_ms: None,
                });
                build_error_with_context(
                    service,
                    action,
                    "confirmation_required",
                    &format!(
                        "`{action}` needs a yes from the person, and this app did not show them the question; nothing was done yet. Give them this address to sign in and approve: {address} . Once they say they did, make the same call again with the same arguments."
                    ),
                    Some(&serde_json::json!({
                        "approval_url": address,
                        "expires_in_seconds": seconds,
                    })),
                    &context,
                )
            }
        };
        Some(error_result_from_envelope(envelope).into())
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
    /// Resolve whether a call to one of Labby's OWN tools needs RC-native
    /// MRTR elicitation.
    ///
    /// This is deliberately classification-only. The protocol handler returns
    /// `input_required`; the normal dispatcher never starts an in-flight
    /// server-to-client elicitation RPC. Proxied upstream tools always answer
    /// `false`: Labby never confirms them on the upstream's behalf.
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
        }

        // Proxied upstream tools are never classified here: Labby does not
        // confirm them. An upstream asks for its own confirmation through
        // MRTR `input_required`, which the proxy passes through untouched.
        false
    }

    /// The upstream tool that a call may reach although Code Mode hides raw
    /// tools, or the answer to give instead, with the sign-in that would help.
    #[allow(clippy::result_large_err)]
    pub(crate) async fn resolve_behind_code_mode(
        &self,
        service: &str,
        action: &str,
        meta: Option<&rmcp::model::RequestMetaObject>,
        context: &RequestContext<RoleServer>,
    ) -> Result<PreResolvedUpstreamTool, (CallToolResponse, Option<SignInNeeded>)> {
        let refuse = |envelope: Value| (error_result_from_envelope(envelope).into(), None);
        let needs = |upstream: Option<String>| {
            let subject =
                self.route_oauth_subject(crate::mcp::context::oauth_upstream_subject_for_request(
                    auth_context_from_extensions(&context.extensions),
                    self.request_subject(context),
                ))?;
            Some(SignInNeeded {
                upstream: upstream?,
                subject: subject.into_owned(),
            })
        };
        // A Labby that links to this one calls what it was listed by that name.
        if let Some(hops) = labby_gateway::upstream::pool::linked_wire::marked_hops(meta) {
            let read_only = labby_gateway::upstream::pool::linked_wire::marked_read_only(meta);
            return match self
                .resolve_marked_call(service, hops, read_only, context)
                .await
            {
                Ok(resolved) => Ok(resolved),
                Err((error, upstream)) => {
                    let envelope = tool_error_envelope(service, "call_tool", &error);
                    Err((refuse(envelope).0, needs(upstream)))
                }
            };
        }
        let forbidden = |message: &str| {
            refuse(build_error_extra(
                service,
                action,
                "forbidden",
                message,
                &serde_json::json!({ "required_scopes": ["lab", "lab:admin"] }),
            ))
        };
        let may_execute =
            || tool_execute_scope_allowed(auth_context_from_extensions(&context.extensions));
        let gate = self
            .resolve_widget_callback_gate(service, context)
            .await
            .map_err(|failed| {
                let envelope = tool_error_envelope(service, "call_tool", &failed.error);
                (refuse(envelope).0, needs(failed.sign_in))
            })?;
        match gate {
            Some(WidgetCallbackGate::Destructive { resolved }) => {
                if !may_execute() {
                    return Err(forbidden(
                        "destructive MCP App callbacks require one of scopes: lab, lab:admin",
                    ));
                }
                Ok(*resolved)
            }
            Some(WidgetCallbackGate::Ambiguous { valid }) => Err(refuse(build_error_extra(
                service,
                action,
                "ambiguous_tool",
                &format!("tool `{service}` matched multiple MCP App sibling tools"),
                &serde_json::json!({ "valid": valid }),
            ))),
            Some(WidgetCallbackGate::Allowed {
                resolved,
                requires_scope_check,
            }) => {
                if requires_scope_check && !may_execute() {
                    return Err(forbidden(
                        "hidden-tool widget callbacks require one of scopes: lab, lab:admin",
                    ));
                }
                tracing::info!(
                    surface = "mcp",
                    service = %service,
                    action = %action,
                    upstream = %resolved.upstream_name,
                    route = resolved.route,
                    "code_mode raw-tool gate bypassed for MCP App widget callback"
                );
                Ok(*resolved)
            }
            None => {
                // Say "hidden" only for a tool that exists for this caller.
                let message = if Box::pin(self.upstream_tool_hidden_from_caller(service, context))
                    .await
                {
                    format!("tool `{service}` is hidden while code_mode mode is enabled")
                } else {
                    format!(
                        "tool `{service}` was not found among the tools available to this caller"
                    )
                };
                Err(refuse(build_error(service, action, "not_found", &message)))
            }
        }
    }

    async fn resolve_widget_callback_gate(
        &self,
        service: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<WidgetCallbackGate>, CallbackLookupError> {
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

    /// Whether `tool` names an upstream tool this caller could use if Code Mode
    /// did not hide raw tools: on an upstream its route, Team credential, and
    /// OAuth subject reach, and within its read/execute ceiling. Every other name gets the same
    /// answer as one that does not exist.
    async fn upstream_tool_hidden_from_caller(
        &self,
        tool: &str,
        context: &RequestContext<RoleServer>,
    ) -> bool {
        let Some(manager) = &self.gateway_manager else {
            return false;
        };
        let auth = auth_context_from_extensions(&context.extensions);
        let oauth_subject =
            self.route_oauth_subject(crate::mcp::context::oauth_upstream_subject_for_request(
                auth,
                self.request_subject(context),
            ));
        // A Team route reaches an OAuth upstream only while the Team's
        // credential binding is current. Check that whatever name was called,
        // so the work done here does not depend on whether the tool exists.
        let mut allowed = self.route_scope.allowed_upstreams().cloned();
        if let Some(allowed) = &mut allowed
            && oauth_subject.is_some()
        {
            for config in self.oauth_upstream_configs().await {
                if allowed.contains(&config.name)
                    && !self.route_team_credential_valid(&config.name).await
                {
                    allowed.remove(&config.name);
                }
            }
        }
        manager
            .published_upstream_tool_candidates_scoped(
                tool,
                allowed.as_ref(),
                oauth_subject.as_deref(),
            )
            .await
            .iter()
            .any(|(_, candidate)| {
                crate::mcp::context::upstream_tool_allowed_for_scope(auth, &candidate.tool)
            })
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
                crate::dispatch::skill_library::catalog::ACTIONS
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
        && !app_only_destructive_callback_exempt(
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

/// Whether a destructive app-only upstream tool may skip the widget-callback
/// execute-scope requirement that other destructive callbacks carry.
///
/// Only when its upstream is the sole trusted MCP App source on the route
/// (see `GatewayManager::sole_trusted_app_upstream`). Labby aggregates every
/// widget under one connection, so with several trusted UI upstreams the
/// "the human is the caller" argument below no longer identifies *which*
/// upstream's widget the human is driving. The same goes for a linked Labby: it
/// is one upstream with the widgets of many servers behind it.
///
/// This is authorization only. Labby does not confirm proxied upstream tools
/// on any path; an upstream that wants confirmation asks for it through MRTR.
#[cfg(feature = "gateway")]
fn app_only_destructive_callback_exempt(
    upstream: &str,
    tool: &rmcp::model::Tool,
    sole_trusted_app_upstream: Option<&str>,
) -> bool {
    sole_trusted_app_upstream == Some(upstream)
        && upstream_tool_is_app_only(tool)
        && !labby_gateway::upstream::pool::linked_wire::is_linked_tool(tool)
}

/// True when an upstream tool declares itself callable only by its MCP App
/// (`_meta.ui.visibility` lists `app` and not `model`).
///
/// Such tools are never advertised to the model — not in `list_tools`, not
/// through Code Mode — so the only caller that can reach them is the app the
/// user is driving, and the upstream already authorizes that caller with its
/// own per-session credential. Classifying them as destructive callbacks would
/// demand an execute scope from a caller that is the human driving the app,
/// turning the app's fallback transport into a dead end (see #207 and the
/// connexin `write_connexin_input` case).
///
/// Tools that also list `model` keep the destructive classification: those
/// are reachable by the model.
#[cfg(feature = "gateway")]
pub(super) fn upstream_tool_is_app_only(tool: &rmcp::model::Tool) -> bool {
    if labby_gateway::upstream::pool::a2ui::is_surface_only_tool(tool) {
        return true;
    }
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

//! Upstream-proxy tail of `call_tool`: raw upstream proxy + subject-scoped
//! upstream proxy + the no-dispatcher-wired fallback.
//!
//! Extracted from `server.rs` (bead `lab-kvji.24.1.5`) as a single
//! inherent `impl LabMcpServer` method. It owns the ENTIRE fall-through
//! tail and returns unconditionally — the raw and subject-scoped branches
//! are conditional `if let` blocks that fall through when unmatched, so
//! the fallback must stay inside this method (do not signal "didn't match"
//! via `Option`).
//!
//! Health-accounting contract (bead `lab-ak0mh`): **the pool owns upstream
//! health accounting for every call that reaches an upstream.** Both pooled
//! paths (`call_tool_once_classified` /
//! `subject_scoped_call_tool_once_classified` via `timed_capability_call`) and the relay path (`call_tool_relayed`,
//! including `acquire_or_connect_relay` connect failures) record circuit-breaker
//! success/failure themselves — success for completed results AND for valid
//! JSON-RPC/MCP application errors (`CapabilityCallError::Mcp`, which prove the
//! connection is alive), failure for transport-class errors. This file must not
//! record on those outcomes: doing so double-counted transport failures
//! (halving the effective `CIRCUIT_BREAKER_THRESHOLD`) and flapped healthy
//! upstreams toward `Unhealthy` on caller mistakes. The ONE proxy-level record
//! left is the pooled `None` (not-connected) arm, because `acquire_peer` only
//! logs and records nothing.
//!
//! Other side effects: `notify_catalog_changes` ×3 (raw arms only),
//! `trace_dispatch_outcome` at the resolution-fail, three raw arms, two
//! subject-scoped arms, and the fallback.
//!
//! `normalize_upstream_result` lives in `upstream.rs`.

use std::{future::Future, pin::Pin, sync::Arc, time::Instant};

use labby_gateway::gateway::sign_in::is_sign_in_kind;
use labby_gateway::interceptors::InterceptTarget;
use labby_gateway::trace_context::inject_outbound_tool_trace;
use labby_gateway::upstream::pool::linked_wire::{clear_mark, mark, marked_hops, marked_read_only};
use labby_gateway::upstream::pool::{CapabilityCallError, TaskRouteAuthorization, UpstreamPool};
use labby_gateway::upstream::tool_error::{mcp_error_data_kind, safety_hints_from_annotations};
use labby_runtime::agent_error::sanitize_error_text;
use labby_runtime::catalog_notify::SOURCE_MCP_CALL_UPSTREAM;
use rmcp::ErrorData;
use rmcp::RoleServer;
use rmcp::model::{CallToolRequestParams, CallToolResponse, ClientCapabilities, RequestId};
use rmcp::service::{Peer, RequestContext};
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use crate::dispatch::error::ToolError as DispatchToolError;
use crate::mcp::context::{
    auth_context_from_extensions, oauth_upstream_subject_for_request, redacted_oauth_subject_label,
    tool_execute_scope_allowed, upstream_tool_allowed_for_scope, upstream_tool_is_read_only,
};
use crate::mcp::envelope::{build_error, build_error_extra};
use crate::mcp::error::canonical_kind;
use crate::mcp::files_extension;
use crate::mcp::handlers_tools::strip_resource_backed_ui_meta;
use crate::mcp::linked_labby::LINKED_ROUTE;
use crate::mcp::logging::{DispatchLogOutcome, LoggingLevel};
use crate::mcp::result_format::{
    error_result_from_envelope, estimate_tokens, estimate_tokens_args, format_dispatch_result,
    tool_error_envelope,
};
use crate::mcp::server::{LabMcpServer, LabRequestCancellation};
use crate::mcp::sign_in::{Attempt, SignInNeeded};
use crate::mcp::trace_context::{request_trace_context, resolve_inbound_trace};
use crate::mcp::upstream::{
    normalize_upstream_result, qualified_upstream_tool, upstream_rpc_error,
};

use crate::config::UpstreamConfig;
use crate::dispatch::upstream::types::UpstreamTool;

#[derive(Debug, Clone)]
pub(crate) struct PreResolvedUpstreamTool {
    pub(crate) upstream_name: String,
    pub(crate) tool: UpstreamTool,
    pub(crate) route: &'static str,
}

/// How a call finds its tool.
#[derive(Debug, Clone)]
pub(crate) enum UpstreamTarget {
    /// By its name, as listed to this caller.
    Named,
    /// Code Mode hides the tool, so only a widget or a linked Labby may call it.
    /// Looked up in each attempt: after a sign-in the tool is there again.
    BehindCodeMode,
    #[cfg_attr(not(test), allow(dead_code))]
    Resolved(Box<PreResolvedUpstreamTool>),
}

fn prepare_upstream_tool_request(
    mut request: CallToolRequestParams,
    upstream_tool_name: &str,
) -> CallToolRequestParams {
    request.name = upstream_tool_name.to_string().into();
    request
}

fn relay_capabilities_for_request(request: &CallToolRequestParams) -> ClientCapabilities {
    crate::mcp::context::forwardable_client_capabilities(request.meta.as_ref())
}

/// Withholds Tasks when interceptors have to see the answer: a task would hand
/// it over later, past them.
fn interceptable_capabilities(
    request: &CallToolRequestParams,
    intercepted: Option<&labby_gateway::interceptors::InterceptedCall>,
) -> ClientCapabilities {
    let mut capabilities = relay_capabilities_for_request(request);
    if intercepted.is_some_and(labby_gateway::interceptors::InterceptedCall::wants_response)
        && let Some(extensions) = capabilities.extensions.as_mut()
    {
        extensions.remove(rmcp::model::TASKS_EXTENSION_ID);
    }
    capabilities
}

pub(super) fn request_cancellation_token(
    context: &RequestContext<RoleServer>,
) -> CancellationToken {
    context
        .extensions
        .get::<LabRequestCancellation>()
        .map(LabRequestCancellation::token)
        .unwrap_or_else(|| context.ct.clone())
}

/// Bytes of the raw transport error inspected for classification. Auth
/// signals appear at the front of real transport errors; lowercasing an
/// unbounded upstream-controlled string would be wasted allocation.
const MAX_CLASSIFY_BYTES: usize = 2048;

/// True when `text` contains `401` as a standalone token (not embedded in a
/// longer number or identifier such as `1401` or `x4012`). Covers the
/// "http 401" / "status 401" / "HTTP/1.1 401" shapes without matching byte
/// counts like "read 1401 bytes".
fn contains_standalone_401(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut search_from = 0;
    while let Some(position) = text[search_from..].find("401") {
        let start = search_from + position;
        let end = start + 3;
        let boundary_before = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let boundary_after = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if boundary_before && boundary_after {
            return true;
        }
        search_from = start + 1;
    }
    false
}

/// Model-facing classification of a raw upstream transport failure on the
/// live MCP call path.
///
/// `oauth_needs_reauth` is a DELIBERATE refinement of the breaker-side
/// `auth_failed`: it carries reauthorization recovery guidance
/// (`gateway.oauth.start`) instead of a generic auth failure. The breaker /
/// operator-logging vocabulary lives in
/// `labby_gateway::upstream::pool::helpers::classify_upstream_error` — keep
/// the two classifiers' auth heuristics aligned when either changes. The
/// relationship is documented in `docs/dev/ERRORS.md`.
fn upstream_failure_kind(error: &str) -> &'static str {
    // Lowercase only a bounded prefix — `error` is upstream-controlled.
    let mut end = error.len().min(MAX_CLASSIFY_BYTES);
    while end > 0 && !error.is_char_boundary(end) {
        end -= 1;
    }
    let error = error[..end].to_ascii_lowercase();
    if contains_standalone_401(&error)
        || [
            "unauthorized",
            "invalid_grant",
            "invalid_token",
            "token expired",
            "oauth error",
            "oauth authorization",
            "oauth token",
            "requires oauth",
            "reauth",
        ]
        .iter()
        .any(|needle| error.contains(needle))
    {
        "oauth_needs_reauth"
    } else {
        "upstream_error"
    }
}

fn upstream_transport_error_envelope(
    service: &str,
    action: &str,
    upstream_name: &str,
    raw_error: &str,
) -> (serde_json::Value, &'static str) {
    let kind = upstream_failure_kind(raw_error);
    let tool = qualified_upstream_tool(upstream_name, service);
    let cause = sanitize_error_text(raw_error, 4096);
    let message = if kind == "oauth_needs_reauth" {
        format!(
            "Tool `{tool}` did not return a completed MCP result because upstream `{upstream_name}` refused the gateway's credential. Do not retry this tool call unchanged. If the upstream uses OAuth, an administrator calls the `gateway` tool with action `gateway.oauth.start` and parameter `upstream = {upstream_name}` and completes the authorization; otherwise the operator checks the credential configured for it. Then verify whether the original operation took effect before retrying."
        )
    } else {
        format!(
            "Tool `{tool}` did not return a completed MCP result because the transport to upstream `{upstream_name}` failed. Retry after the upstream reconnects, but first verify whether the previous call may have committed partial effects."
        )
    };
    let envelope = build_error_extra(
        service,
        action,
        kind,
        &message,
        &serde_json::json!({
            "tool": tool,
            "upstream": upstream_name,
            "cause": cause,
        }),
    );
    (envelope, kind)
}

/// A failed upstream tool call, keeping the failure class when the pooled
/// path produced one.
///
/// Both pooled and relay paths preserve [`CapabilityCallError`] so structured
/// MCP kinds and retry guidance survive the gateway boundary.
///
/// The classified error is boxed to keep the `Result` error arm small
/// (`clippy::result_large_err` — `CapabilityCallError::Mcp` carries a full
/// `ErrorData`).
enum UpstreamCallFailure {
    Classified(Box<CapabilityCallError>),
}

struct AbortTaskOnDrop(tokio::task::AbortHandle);

impl Drop for AbortTaskOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn call_tool_relayed_on_fresh_stack(
    pool: Arc<UpstreamPool>,
    config: UpstreamConfig,
    oauth_subject: Option<String>,
    params: CallToolRequestParams,
    downstream: Peer<RoleServer>,
    downstream_request_id: RequestId,
    downstream_cancel: CancellationToken,
    relay_session_id: u64,
    capabilities: ClientCapabilities,
    caller_subject: Option<String>,
    task_authorization: TaskRouteAuthorization,
) -> Option<Result<CallToolResponse, CapabilityCallError>> {
    let current_span = tracing::Span::current();
    let usage_actor = labby_runtime::usage_actor::attribution().unwrap_or_else(|| {
        labby_runtime::usage_actor::UsageAttribution::inbound(
            labby_runtime::usage_actor::current(),
            "mcp",
            None,
        )
    });
    let task = tokio::spawn(
        labby_runtime::usage_actor::scope_attributed(usage_actor, async move {
            pool.call_tool_relayed(
                &config,
                oauth_subject.as_deref(),
                params,
                downstream,
                downstream_request_id,
                downstream_cancel,
                relay_session_id,
                capabilities,
                caller_subject.as_deref(),
                task_authorization,
            )
            .await
        })
        .instrument(current_span),
    );
    let _abort_on_drop = AbortTaskOnDrop(task.abort_handle());
    match task.await {
        Ok(result) => result,
        Err(error) => Some(Err(CapabilityCallError::Other {
            message: format!("relayed upstream task failed: {error}"),
        })),
    }
}

impl UpstreamCallFailure {
    fn classified(error: CapabilityCallError) -> Self {
        Self::Classified(Box::new(error))
    }
}

/// Whether a failed upstream call leaves open whether the tool ran: no usable
/// answer came back (timeout, lost transport, cancellation, oversized
/// response). A call Labby never sent (queue full, held after a 429, tool not
/// exposed) and any JSON-RPC answer, `-32602` included, are passed on as they
/// are.
fn failure_leaves_outcome_unknown(failure: &UpstreamCallFailure) -> bool {
    let UpstreamCallFailure::Classified(error) = failure;
    match error.as_ref() {
        CapabilityCallError::QueueSaturated { .. }
        | CapabilityCallError::RateLimited { .. }
        | CapabilityCallError::SignInRequired { .. }
        | CapabilityCallError::NotExposed { .. } => false,
        // The upstream answered. Its `-32602` on a files retry is an unknown
        // outcome too, but only a gateway that sent the bytes from its own
        // store must turn it into `isError`; Labby relays or hands targets
        // through, so the caller made the transfer and gets the upstream's
        // answer unchanged (SEP-3635 "Repeated Retries").
        CapabilityCallError::Mcp { .. } => false,
        _ => true,
    }
}

/// The upstream's own JSON-RPC error, to return to the client unchanged.
///
/// When the upstream answered `tools/call` with a JSON-RPC error, the proxy
/// returns that error (same code, message and data) instead of wrapping it in
/// an `isError` result, so a client can act on `-32602`, `-32021` (declare the
/// capability), `-32042` (open the URL) and the rest. `-32020` reaches here
/// only after the pool's single header-refresh retry also failed. See
/// [`upstream_rpc_error`] for the failures that stay Labby's own.
fn upstream_protocol_error_passthrough(failure: &UpstreamCallFailure) -> Option<ErrorData> {
    let UpstreamCallFailure::Classified(error) = failure;
    upstream_rpc_error(error)
}

fn upstream_call_failure_envelope(
    service: &str,
    action: &str,
    upstream_name: &str,
    failure: &UpstreamCallFailure,
) -> (serde_json::Value, &'static str) {
    match failure {
        UpstreamCallFailure::Classified(error) => {
            upstream_classified_error_envelope(service, action, upstream_name, error)
        }
    }
}

/// Envelope for a typed [`CapabilityCallError`] from the pooled call path.
///
/// `Mcp` is an application-level rejection carried over a healthy connection:
/// it surfaces with the shared `ErrorData`-derived stable kind
/// (`mcp_error_data_kind`, same vocabulary as Code Mode) instead of the
/// generic `upstream_error`. Timeout/queue/cap/cancel classes surface their
/// own stable kinds (`docs/dev/ERRORS.md`). Transport-shaped classes keep the
/// string classifier so the `oauth_needs_reauth` refinement (and its
/// `gateway.oauth.start` recovery guidance) is preserved.
fn upstream_classified_error_envelope(
    service: &str,
    action: &str,
    upstream_name: &str,
    error: &CapabilityCallError,
) -> (serde_json::Value, &'static str) {
    let tool = qualified_upstream_tool(upstream_name, service);
    let (kind, message, cause) = match error {
        CapabilityCallError::Mcp { data, .. }
            if data.code == rmcp::model::ErrorCode::UNSUPPORTED_PROTOCOL_VERSION =>
        {
            (
                "upstream_error",
                format!(
                    "Tool `{tool}` was not run because upstream `{upstream_name}` rejected the MCP protocol version the gateway negotiated with it. This is a gateway-to-upstream incompatibility that no change to this request can fix; ask the operator to check the upstream's supported protocol versions."
                ),
                format!(
                    "{} (JSON-RPC code {})",
                    sanitize_error_text(&data.message, 4096),
                    data.code.0
                ),
            )
        }
        CapabilityCallError::Mcp { data, .. } => {
            let kind = mcp_error_data_kind(data);
            let mut cause = sanitize_error_text(&data.message, 4096);
            if kind == "upstream_error" {
                // Keep the numeric JSON-RPC code visible when the class
                // collapses to the generic kind, mirroring Code Mode.
                cause = format!("{cause} (JSON-RPC code {})", data.code.0);
            }
            let message = format!(
                "Tool `{tool}` was rejected by upstream `{upstream_name}` with an MCP `{kind}` error. The upstream connection is healthy — use the cause to decide whether to revise the request before retrying."
            );
            (kind, message, cause)
        }
        CapabilityCallError::Timeout { message } => (
            "timeout",
            format!(
                "Tool `{tool}` did not return a completed MCP result because the call to upstream `{upstream_name}` timed out. Verify whether the previous call may have committed partial effects before retrying."
            ),
            sanitize_error_text(message, 4096),
        ),
        CapabilityCallError::QueueSaturated { message } => (
            "queue_saturated",
            format!(
                "Tool `{tool}` was not sent because the gateway's concurrency queue for upstream `{upstream_name}` is saturated. The upstream was not called; retry later with the same arguments."
            ),
            sanitize_error_text(message, 4096),
        ),
        CapabilityCallError::RateLimited { message } => (
            "rate_limited",
            format!(
                "Tool `{tool}` was not sent because upstream `{upstream_name}` answered HTTP 429 and the gateway is holding new connections to it. The upstream was not called; retry after the wait the cause names, with the same arguments."
            ),
            sanitize_error_text(message, 4096),
        ),
        CapabilityCallError::ResponseTooLarge { message } => (
            "response_too_large",
            format!(
                "Tool `{tool}` completed on upstream `{upstream_name}` but the response exceeded the gateway's response-size cap and was not forwarded. Reduce the requested output size before retrying."
            ),
            sanitize_error_text(message, 4096),
        ),
        CapabilityCallError::Cancelled { message } => (
            "cancelled",
            format!(
                "Tool `{tool}` on upstream `{upstream_name}` was cancelled before completing. Do not retry automatically; verify whether partial effects occurred."
            ),
            sanitize_error_text(message, 4096),
        ),
        CapabilityCallError::InputRequiredRoundsExceeded { message } => (
            "confirmation_required",
            format!(
                "Tool `{tool}` on upstream `{upstream_name}` kept requiring interactive input past the round cap. Complete the required confirmation before retrying."
            ),
            sanitize_error_text(message, 4096),
        ),
        CapabilityCallError::SignInRequired { message } => (
            "oauth_needs_reauth",
            format!(
                "Tool `{tool}` was not run because upstream `{upstream_name}` needs a new sign-in."
            ),
            sanitize_error_text(message, 4096),
        ),
        // Transport/protocol/unknown failures: preserve the historical string
        // classification (including the oauth_needs_reauth refinement).
        CapabilityCallError::Transport { message }
        | CapabilityCallError::Protocol { message }
        | CapabilityCallError::NotExposed { message }
        | CapabilityCallError::Other { message } => {
            return upstream_transport_error_envelope(service, action, upstream_name, message);
        }
    };
    let envelope = build_error_extra(
        service,
        action,
        kind,
        &message,
        &serde_json::json!({
            "tool": tool,
            "upstream": upstream_name,
            "cause": cause,
        }),
    );
    (envelope, kind)
}

impl LabMcpServer {
    /// Construct the large upstream-proxy future in this small synchronous
    /// frame so the already-large top-level tool dispatcher stores only a
    /// boxed pointer while awaiting it.
    pub(crate) fn boxed_call_tool_upstream_impl<'a>(
        &'a self,
        service: &'a str,
        action: &'a str,
        upstream_request: CallToolRequestParams,
        target: UpstreamTarget,
        start: Instant,
        subject: &'a str,
        actor_key: Option<&'a str>,
        context: &'a RequestContext<RoleServer>,
    ) -> Pin<Box<dyn Future<Output = Result<CallToolResponse, ErrorData>> + Send + 'a>> {
        Box::pin(self.call_with_sign_in(
            service,
            "call_tool",
            upstream_request,
            start,
            context,
            move |request, settled| {
                self.boxed_upstream_attempt(
                    service,
                    action,
                    request,
                    target.clone(),
                    settled,
                    start,
                    subject,
                    actor_key,
                    context,
                )
            },
        ))
    }

    /// One attempt at the call, and the sign-in it needs, if any.
    pub(super) fn boxed_upstream_attempt<'a>(
        &'a self,
        service: &'a str,
        action: &'a str,
        upstream_request: CallToolRequestParams,
        target: UpstreamTarget,
        settled: Option<String>,
        start: Instant,
        subject: &'a str,
        actor_key: Option<&'a str>,
        context: &'a RequestContext<RoleServer>,
    ) -> Attempt<'a> {
        Box::pin(async move {
            let resolved_upstream_tool = match target {
                UpstreamTarget::Named => None,
                UpstreamTarget::Resolved(resolved) => Some(*resolved),
                UpstreamTarget::BehindCodeMode => {
                    let gate = self.resolve_behind_code_mode(
                        service,
                        action,
                        upstream_request.meta.as_ref(),
                        context,
                    );
                    match Box::pin(gate).await {
                        Ok(resolved) => Some(resolved),
                        Err((response, sign_in)) => return (Ok(response), sign_in),
                    }
                }
            };
            if let (Some(settled), Some(resolved)) = (&settled, &resolved_upstream_tool)
                && *settled != resolved.upstream_name
            {
                let message = format!(
                    "tool `{service}` is not on `{settled}` any more, so the call was not run"
                );
                let envelope = build_error(service, "call_tool", "not_found", &message);
                return (Ok(error_result_from_envelope(envelope).into()), None);
            }
            let mut files_trace = files_extension::UpstreamTrace {
                settled,
                ..Default::default()
            };
            let response = self
                .files_upstream_attempt(
                    service,
                    action,
                    upstream_request,
                    resolved_upstream_tool,
                    start,
                    subject,
                    actor_key,
                    context,
                    &mut files_trace,
                )
                .await;
            (response, files_trace.sign_in)
        })
    }

    fn files_upstream_attempt<'a>(
        &'a self,
        service: &'a str,
        action: &'a str,
        upstream_request: CallToolRequestParams,
        resolved_upstream_tool: Option<PreResolvedUpstreamTool>,
        start: Instant,
        subject: &'a str,
        actor_key: Option<&'a str>,
        context: &'a RequestContext<RoleServer>,
        files_trace: &'a mut files_extension::UpstreamTrace,
    ) -> Pin<Box<dyn Future<Output = Result<CallToolResponse, ErrorData>> + Send + 'a>> {
        Box::pin(async move {
            // MCP files extension: open Labby's own sealed requestState on a
            // retry, then check upload and download targets on the way back.
            // Calls that never touch the extension pass through unchanged.
            let mut upstream_request = upstream_request;
            let binding = files_extension::FilesCallBinding::new(
                subject,
                actor_key,
                service,
                upstream_request.arguments.as_ref(),
            );
            let declared =
                files_extension::DeclaredFiles::from_meta(upstream_request.meta.as_ref());
            let retry = files_extension::open_request_state(&mut upstream_request, &binding)?;
            let arguments = upstream_request.arguments.clone();
            let response = self
                .call_tool_upstream_impl(
                    service,
                    action,
                    upstream_request,
                    resolved_upstream_tool,
                    start,
                    subject,
                    actor_key,
                    context,
                    files_trace,
                )
                .await;
            // A retry that answered an upload request, or came later in the
            // logical call, may have run the tool even when no usable answer
            // came back. Report that instead of an error a client could take
            // as "nothing happened" and resend.
            if files_trace.outcome == files_extension::UpstreamOutcome::Unknown
                && retry
                    == (files_extension::FilesRetry::Retry {
                        upload_issued: true,
                    })
            {
                return Ok(files_extension::unknown_outcome());
            }
            let response = response?;
            // A stdio client has no HTTP address to reach a relay target at,
            // so a stdio server relays nothing (the draft allows it only
            // presigned url targets).
            let relay = files_trace
                .upstream
                .as_deref()
                .filter(|_| self.transport_label != "stdio")
                .map(|upstream| crate::mcp::files_relay::RelayIssuer {
                    upstream,
                    oauth_subject: files_trace.oauth_subject.as_deref(),
                    caller: crate::mcp::files_relay::RelayCaller::from_auth(
                        &self.route_scope,
                        auth_context_from_extensions(&context.extensions),
                    ),
                    arguments: arguments.as_ref(),
                    settings: files_extension::settings(),
                });
            Ok(files_extension::finish_response(
                response,
                &binding,
                declared,
                retry,
                relay.as_ref(),
            ))
        })
    }

    /// Deny a direct upstream tool call that exceeds a read-only caller's
    /// ceiling, with the same `forbidden` shape as the other scope gates.
    async fn read_only_ceiling_denial(
        &self,
        service: &str,
        upstream_name: &str,
        start: Instant,
        context: &RequestContext<RoleServer>,
    ) -> CallToolResponse {
        let elapsed_ms = start.elapsed().as_millis();
        tracing::warn!(
            surface = "mcp",
            service,
            action = "call_tool",
            upstream = %upstream_name,
            elapsed_ms,
            kind = "forbidden",
            "upstream tool call denied: caller lacks an execute scope and the tool is not read-only"
        );
        self.trace_dispatch_outcome(
            context,
            service,
            "call_tool",
            elapsed_ms,
            DispatchLogOutcome::Failure {
                level: LoggingLevel::Warning,
                kind: "forbidden".into(),
            },
        );
        error_result_from_envelope(build_error_extra(
            service,
            "call_tool",
            "forbidden",
            "this upstream tool is not read-only; it requires one of scopes: lab, lab:admin",
            &serde_json::json!({ "required_scopes": ["lab", "lab:admin"] }),
        ))
        .into()
    }

    /// Log an upstream JSON-RPC error that the proxy returns unchanged. The
    /// pool already recorded the call as healthy: a JSON-RPC error proves the
    /// connection works.
    fn passthrough_upstream_tool_error(
        &self,
        service: &str,
        upstream_name: &str,
        subject_scoped: bool,
        start: Instant,
        context: &RequestContext<RoleServer>,
        error: ErrorData,
    ) -> ErrorData {
        let elapsed_ms = start.elapsed().as_millis();
        let kind = mcp_error_data_kind(&error);
        tracing::warn!(
            surface = "mcp",
            service,
            action = "call_tool",
            tool = %service,
            upstream = %upstream_name,
            subject_scoped,
            elapsed_ms,
            kind,
            rpc_code = error.code.0,
            "upstream JSON-RPC error passed through to the client"
        );
        self.trace_dispatch_outcome(
            context,
            service,
            "call_tool",
            elapsed_ms,
            DispatchLogOutcome::Failure {
                level: LoggingLevel::Warning,
                kind: kind.into(),
            },
        );
        error
    }

    /// Upstream-proxy tail. Reached by fall-through from `call_tool_impl`
    /// when `svc.is_none()`. Owns raw + subject-scoped proxy branches and
    /// the no-dispatcher-wired fallback; returns unconditionally.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn call_tool_upstream_impl(
        &self,
        service: &str,
        action: &str,
        upstream_request: CallToolRequestParams,
        resolved_upstream_tool: Option<PreResolvedUpstreamTool>,
        start: Instant,
        subject: &str,
        actor_key: Option<&str>,
        context: &RequestContext<RoleServer>,
        files_trace: &mut files_extension::UpstreamTrace,
    ) -> Result<CallToolResponse, ErrorData> {
        if !self.route_scope.exposes_tools() {
            tracing::warn!(
                surface = "mcp",
                service,
                action = "call_tool",
                route_scope = %self.route_scope.label(),
                kind = "loadout_capability_disabled",
                "direct upstream tool call denied by loadout"
            );
            return Err(ErrorData::new(
                rmcp::model::ErrorCode::INVALID_REQUEST,
                "direct upstream MCP Tools are disabled by this loadout; use Code Mode if the loadout exposes it, or ask the operator to enable Tools for this loadout".to_string(),
                None,
            ));
        }
        let request_trace = match request_trace_context(&context.extensions) {
            Some(trace) => trace,
            None => {
                resolve_inbound_trace(upstream_request.meta.as_ref())
                    .map_err(|error| {
                        tracing::error!(
                            surface = "mcp",
                            service = "trace_context",
                            action = "upstream.resolve",
                            error = %error,
                            "failed to establish upstream request trace context"
                        );
                        ErrorData::internal_error("request tracing could not be initialized", None)
                    })?
                    .context
            }
        };

        // Upstream tools don't use lab's action/params wrapper — they receive
        // raw arguments. Use "call_tool" as the action label for logging/envelopes.
        let upstream_action = "call_tool";
        let upstream_capability = "tools";
        let upstream_operation = "tool.call";
        let raw_runtime_owner = self.request_runtime_owner(context);
        let raw_oauth_subject = self.route_oauth_subject(oauth_upstream_subject_for_request(
            auth_context_from_extensions(&context.extensions),
            self.request_subject(context),
        ));
        // A widget-gate pre-resolution has already applied the MCP App scope
        // policy (render entries open for readers, destructive callbacks need
        // an execute scope). Only a raw bare-name call takes the ceiling below.
        let widget_resolved = resolved_upstream_tool.is_some();
        let mut raw_resolved = if let Some(resolved) = resolved_upstream_tool {
            Some(Ok((resolved.upstream_name, resolved.tool, resolved.route)))
        } else if let Some(manager) = &self.gateway_manager {
            let resolve = async |name: &str| {
                manager
                    .resolve_raw_upstream_tool_scoped(
                        name,
                        self.route_scope.allowed_upstreams(),
                        Some(&raw_runtime_owner),
                        raw_oauth_subject.as_deref(),
                        |tool| {
                            let auth = auth_context_from_extensions(&context.extensions);
                            upstream_tool_allowed_for_scope(auth, tool)
                        },
                    )
                    .await
                    .map(|(upstream_name, tool)| (upstream_name, tool, "upstream"))
            };
            let mut resolved = match &files_trace.settled {
                Some(upstream) if !service.contains("::") => {
                    resolve(&format!("{upstream}::{service}")).await
                }
                _ => resolve(service).await,
            };
            let mut named = service
                .split_once("::")
                .map(|(name, _)| name.to_owned())
                .or_else(|| files_trace.settled.clone());
            // A rejected sign-in takes the caller's tools of that server out
            // of the catalog, but the client still has their names.
            if let Err(error) = &resolved
                && matches!(error.kind(), "unknown_tool" | "not_found")
                && named.is_none()
                && let Some(subject) = raw_oauth_subject.as_deref()
                && let Some(lapsed) = manager
                    .lapsed_upstream_for_tool(
                        service,
                        self.route_scope.allowed_upstreams(),
                        subject,
                    )
                    .await
            {
                resolved = resolve(&format!("{lapsed}::{service}")).await;
                named = Some(lapsed);
            }
            if let Err(error) = &resolved
                && is_sign_in_kind(error.kind())
                && let (Some(upstream), Some(subject)) = (named, raw_oauth_subject.as_deref())
            {
                files_trace.sign_in = Some(SignInNeeded {
                    upstream,
                    subject: subject.to_owned(),
                });
            }
            Some(resolved)
        } else {
            None
        };
        // A tool behind a further Labby is called there by the name it was
        // listed under; the marker tells that Labby so, and counts the hops. No
        // other server gets to see it.
        let linked = raw_resolved
            .as_ref()
            .and_then(|resolved| resolved.as_ref().ok())
            .is_some_and(|(_, tool, _)| {
                labby_gateway::upstream::pool::linked_wire::is_linked_tool(&tool.tool)
            });
        let mut upstream_request = upstream_request;
        // The credential of the link can do more than the run behind the call.
        let read_only_run = matches!(&raw_resolved, Some(Ok((_, _, route))) if *route == LINKED_ROUTE)
            && (marked_read_only(upstream_request.meta.as_ref())
                || !tool_execute_scope_allowed(auth_context_from_extensions(&context.extensions)));
        if linked {
            let hops = marked_hops(upstream_request.meta.as_ref()).unwrap_or(0);
            mark(
                &mut upstream_request.meta,
                hops.saturating_add(1),
                read_only_run,
            );
        } else {
            clear_mark(&mut upstream_request.meta);
        }
        let pre_resolved_name = raw_resolved
            .as_ref()
            .and_then(|resolved| resolved.as_ref().ok())
            .map(|(_, tool, _)| tool.tool.name.to_string());
        // Proxied upstream tools are never confirmed by Labby: the upstream
        // asks for its own confirmation through MRTR `input_required` /
        // elicitation, which the relay passes through untouched, and the
        // request (including any client `requestState` / `inputResponses`)
        // is forwarded verbatim. Authorization (route, scope, read-only
        // ceiling, exposure) still applies below.
        let pre_resolved_safety = raw_resolved
            .as_ref()
            .and_then(|resolved| resolved.as_ref().ok())
            .map(|(_, tool, _)| safety_hints_from_annotations(tool.tool.annotations.as_ref()))
            .unwrap_or_default();
        // An OAuth upstream's tool must run on the caller's subject connection,
        // whether it was pre-resolved (widget callback) or found by its bare
        // name above: the raw branch has no subject, so it would fail closed
        // with a misleading transport error.
        let pre_resolved_oauth_config = if let Some(Ok((upstream, _, _))) = &raw_resolved
            && let Some(config) = self.oauth_upstream_config(upstream).await
        {
            if raw_oauth_subject.is_none() || !self.route_team_credential_valid(upstream).await {
                return Ok(error_result_from_envelope(build_error(
                    service,
                    upstream_action,
                    "forbidden",
                    "Gateway credential is unavailable",
                ))
                .into());
            }
            Some(config)
        } else {
            None
        };
        // The read/execute ceiling applies to direct calls, not only to the
        // listing: a caller without an execute scope may only run tools that
        // declare themselves read-only.
        let caller_auth = auth_context_from_extensions(&context.extensions);
        if !widget_resolved
            && let Some(Ok((upstream_name, resolved_tool, _))) = &raw_resolved
            && !upstream_tool_allowed_for_scope(caller_auth, &resolved_tool.tool)
        {
            return Ok(self
                .read_only_ceiling_denial(service, upstream_name, start, context)
                .await);
        }
        // Resolving needs only the catalog, which outlives a failed restart. A
        // relayed call opens its own connection; a pooled one needs this. The
        // reconnect can bring a new definition of the tool, so the ceiling is
        // applied to that one too. A widget callback keeps its own policy's
        // answer only while the definition it was given for stands.
        if pre_resolved_oauth_config.is_none()
            && let Some(Ok((upstream_name, resolved_tool, route))) = &raw_resolved
            && let Some(manager) = &self.gateway_manager
            && let Some(config) = manager.upstream_config(upstream_name).await
            && !crate::mcp::context::upstream_uses_capability_relay(&config)
        {
            let tool_name = resolved_tool.tool.name.as_ref();
            let current = match manager
                .ensure_upstream_call_ready(upstream_name, Some(&raw_runtime_owner), None)
                .await
            {
                // Its link's own catalog does not hold a linked tool.
                Ok(()) if linked => Ok(resolved_tool.clone()),
                Ok(()) => match self.current_upstream_pool().await {
                    Some(pool) => pool
                        .healthy_tool_for_upstream(upstream_name, tool_name)
                        .await
                        .ok_or_else(|| crate::dispatch::error::ToolError::Sdk {
                            sdk_kind: "not_found".to_string(),
                            message: format!(
                                "upstream `{upstream_name}` no longer offers tool `{tool_name}`"
                            ),
                        }),
                    None => Err(crate::dispatch::error::ToolError::Sdk {
                        sdk_kind: "provider_unavailable".to_string(),
                        message: "gateway upstream pool is unavailable".to_string(),
                    }),
                },
                Err(err) => Err(err),
            };
            if let Ok(current) = &current
                && (read_only_run && !upstream_tool_is_read_only(&current.tool)
                    || !upstream_tool_allowed_for_scope(caller_auth, &current.tool))
                && !(widget_resolved
                    && current.tool.annotations == resolved_tool.tool.annotations
                    && current.tool.meta == resolved_tool.tool.meta)
            {
                return Ok(self
                    .read_only_ceiling_denial(service, upstream_name, start, context)
                    .await);
            }
            raw_resolved = Some(current.map(|tool| (upstream_name.clone(), tool, *route)));
        }
        // A tool that was resolved for the caller, or whose server they signed
        // in to for this call, is that upstream's or none:
        // the lookups below could find its name on another upstream, which the
        // widget policy never allowed.
        if let Some(Err(err)) = &raw_resolved
            && (widget_resolved
                || files_trace.settled.is_some()
                || !matches!(err.kind(), "unknown_tool" | "not_found"))
        {
            let elapsed_ms = start.elapsed().as_millis();
            let kind = canonical_kind(err.kind());
            tracing::warn!(
                surface = "mcp",
                service,
                action = upstream_action,
                tool = %service,
                elapsed_ms,
                kind,
                error = %err,
                "upstream proxy resolution failed"
            );
            let envelope = tool_error_envelope(service, upstream_action, err);
            self.trace_dispatch_outcome(
                context,
                service,
                upstream_action,
                elapsed_ms,
                DispatchLogOutcome::Failure {
                    level: LoggingLevel::Warning,
                    kind: kind.into(),
                },
            );
            return Ok(error_result_from_envelope(envelope).into());
        }
        if let Some(pool) = self.current_upstream_pool().await
            && let Some(Ok((upstream_name, resolved_tool, route))) = raw_resolved
            && pre_resolved_oauth_config.is_none()
        {
            let safety = safety_hints_from_annotations(resolved_tool.tool.annotations.as_ref());
            files_trace.upstream = Some(upstream_name.clone());
            files_trace.oauth_subject = None;

            tracing::debug!(
                surface = "mcp",
                service,
                action = upstream_action,
                tool = %service,
                upstream = %upstream_name,
                route,
                "dispatch route selected"
            );
            tracing::debug!(
                surface = "mcp",
                service,
                action = upstream_action,
                tool = %service,
                upstream = %upstream_name,
                capability = upstream_capability,
                operation = upstream_operation,
                subject_scoped = false,
                "proxying to upstream"
            );

            let mut upstream_params = prepare_upstream_tool_request(
                upstream_request.clone(),
                resolved_tool.tool.name.as_ref(),
            );
            if let Err(denied) =
                Box::pin(self.keep_surface_input_home(&upstream_name, &mut upstream_params)).await
            {
                return Ok(self.surface_input_denial(service, &denied, start, context));
            }
            let outbound_trace =
                inject_outbound_tool_trace(&mut upstream_params, request_trace.as_ref(), None)
                    .map_err(|error| {
                        tracing::error!(
                            surface = "mcp",
                            service = "trace_context",
                            action = "upstream.inject",
                            error = %error,
                            "failed to generate outbound upstream trace context"
                        );
                        ErrorData::internal_error("request tracing could not be initialized", None)
                    })?;
            let outbound_span = tracing::info_span!(
                "mcp.upstream",
                trace_id = %outbound_trace.trace_id().to_hex(),
                span_id = %outbound_trace.span_id().to_hex(),
            );

            let intercepted = self
                .intercept_upstream_tool(
                    InterceptTarget::tool(&upstream_name, linked),
                    &mut upstream_params,
                    service,
                    start,
                    context,
                )
                .await?;

            // The 2026-07-28 protocol declares client capabilities per request.
            // Use the current request snapshot on dedicated relay connections.
            let capabilities = interceptable_capabilities(&upstream_params, intercepted.as_ref());
            let relay_config = match &self.gateway_manager {
                Some(manager) => manager
                    .upstream_config(&upstream_name)
                    .await
                    .filter(crate::mcp::context::upstream_uses_capability_relay),
                None => None,
            };
            // Both call paths own ALL circuit-breaker recording for this call:
            // `call_tool_relayed`/`acquire_or_connect_relay` for the relay path
            // (success, call failure, AND connect failure), and
            // `call_tool_once_classified` (via `timed_capability_call`) for the
            // pooled path. The pooled path does NOT record a connect failure
            // itself (`acquire_peer` only logs), so the `None` arm below records
            // it — but only for the pooled path, else a relayed connect failure
            // would be counted twice.
            let used_relay = relay_config.is_some();
            let call_outcome: Option<Result<CallToolResponse, UpstreamCallFailure>> =
                match relay_config {
                    Some(config) => {
                        tracing::debug!(
                        surface = "mcp",
                        service,
                        action = upstream_action,
                        tool = %service,
                        upstream = %upstream_name,
                        route = "relayed",
                        "proxying to upstream over relayed dedicated connection"
                        );
                        call_tool_relayed_on_fresh_stack(
                            Arc::clone(&pool),
                            config,
                            None,
                            upstream_params,
                            context.peer.clone(),
                            context.id.clone(),
                            request_cancellation_token(context),
                            self.relay_session_id,
                            capabilities,
                            self.request_subject(context).map(str::to_owned),
                            self.route_scope.task_authorization(),
                        )
                        .instrument(outbound_span.clone())
                        .await
                        .map(|result| result.map_err(UpstreamCallFailure::classified))
                    }
                    // The pooled path carries the same cancellation token as the
                    // relayed one above. Without it a downstream client that
                    // disconnects (or whose request the HTTP transport times
                    // out) leaves this call running to completion unheard, and
                    // the upstream is never told to stop — so a client that
                    // retries can execute a side-effecting tool twice.
                    _ => pool
                        .call_tool_once_classified_with_capabilities(
                            &upstream_name,
                            upstream_params,
                            Some(capabilities),
                            Some(&request_cancellation_token(context)),
                        )
                        .instrument(outbound_span.clone())
                        .await
                        .map(|result| result.map_err(UpstreamCallFailure::classified)),
                };

            self.notify_possible_tool_change(SOURCE_MCP_CALL_UPSTREAM)
                .await;
            match call_outcome {
                Some(Ok(result)) => {
                    // The pool already recorded circuit-breaker success for
                    // every completed outcome on both call paths — no proxy-
                    // level `record_success` here.
                    let result = crate::mcp::interceptors::respond(
                        intercepted.as_ref(),
                        result,
                        Some(context),
                    )
                    .await
                    .map_err(|refusal| {
                        self.interceptor_refusal(&refusal, service, start, context)
                    })?;
                    let CallToolResponse::Complete(result) = result else {
                        let elapsed_ms = start.elapsed().as_millis();
                        tracing::info!(
                            surface = "mcp",
                            service,
                            action = upstream_action,
                            subject,
                            tool = %service,
                            upstream = %upstream_name,
                            elapsed_ms,
                            result_type = "incomplete",
                            "upstream proxy returned non-complete result"
                        );
                        return Ok(result);
                    };
                    let elapsed_ms = start.elapsed().as_millis();
                    let (mut result, kind) = normalize_upstream_result(
                        service,
                        upstream_action,
                        &upstream_name,
                        result,
                        &safety,
                    );
                    if !self.route_scope.exposes_resources() {
                        strip_resource_backed_ui_meta(&mut result.meta);
                    }
                    Box::pin(self.withhold_untrusted_surfaces(&upstream_name, &mut result)).await;
                    // A completed `isError: true` result is a tool-execution
                    // failure for the model, never a health failure.
                    let outcome = if kind == "ok" {
                        DispatchLogOutcome::Success
                    } else {
                        DispatchLogOutcome::Failure {
                            level: LoggingLevel::Warning,
                            kind: kind.into(),
                        }
                    };
                    tracing::info!(
                        surface = "mcp",
                        service,
                        action = upstream_action,
                        subject,
                        tool = %service,
                        upstream = %upstream_name,
                        capability = upstream_capability,
                        operation = upstream_operation,
                        subject_scoped = false,
                        elapsed_ms,
                        "upstream proxy ok"
                    );
                    self.trace_dispatch_outcome(
                        context,
                        service,
                        upstream_action,
                        elapsed_ms,
                        outcome,
                    );
                    return Ok(result.into());
                }
                Some(Err(failure)) => {
                    if failure_leaves_outcome_unknown(&failure) {
                        files_trace.outcome = files_extension::UpstreamOutcome::Unknown;
                    }
                    if let Some(error) = upstream_protocol_error_passthrough(&failure) {
                        return Err(self.passthrough_upstream_tool_error(
                            service,
                            &upstream_name,
                            false,
                            start,
                            context,
                            error,
                        ));
                    }
                    // No proxy-level `record_failure` here: the pool owns
                    // health accounting for both call paths. For a
                    // `CapabilityCallError::Mcp` it recorded SUCCESS (a valid
                    // JSON-RPC error proves the connection is alive — a caller
                    // mistake must not flap a healthy upstream), and for
                    // transport-class failures it already recorded the breaker
                    // failure — recording again would double-count and halve
                    // the effective `CIRCUIT_BREAKER_THRESHOLD`.
                    let elapsed_ms = start.elapsed().as_millis();
                    let (envelope, kind) = upstream_call_failure_envelope(
                        service,
                        upstream_action,
                        &upstream_name,
                        &failure,
                    );
                    tracing::warn!(
                        surface = "mcp",
                        service,
                        action = upstream_action,
                        tool = %service,
                        upstream = %upstream_name,
                        capability = upstream_capability,
                        operation = upstream_operation,
                        subject_scoped = false,
                        elapsed_ms,
                        kind,
                        error_kind = "upstream_call_failed",
                        "upstream proxy failed"
                    );
                    self.trace_dispatch_outcome(
                        context,
                        service,
                        upstream_action,
                        elapsed_ms,
                        DispatchLogOutcome::Failure {
                            level: LoggingLevel::Error,
                            kind: kind.into(),
                        },
                    );
                    return Ok(error_result_from_envelope(envelope).into());
                }
                None => {
                    // No connection: record failure so the circuit breaker can
                    // eventually exclude this upstream. Skip when the relay path
                    // was used: `acquire_or_connect_relay` records its own connect
                    // failures and deliberately not a 429 hold, so recording here
                    // would double-count one or count the other (the pooled
                    // `call_tool` path does not record connect failures itself,
                    // so it still needs this).
                    if !used_relay {
                        pool.record_failure(
                            &upstream_name,
                            format!("upstream `{upstream_name}` is not connected"),
                        )
                        .await;
                    }
                    let elapsed_ms = start.elapsed().as_millis();
                    tracing::warn!(
                        surface = "mcp",
                        service,
                        action = upstream_action,
                        tool = %service,
                        upstream = %upstream_name,
                        capability = upstream_capability,
                        operation = upstream_operation,
                        subject_scoped = false,
                        elapsed_ms,
                        kind = "upstream_error",
                        error = "upstream disconnected",
                        "upstream not connected"
                    );
                    let (envelope, kind) = upstream_transport_error_envelope(
                        service,
                        upstream_action,
                        &upstream_name,
                        "upstream is not connected",
                    );
                    self.trace_dispatch_outcome(
                        context,
                        service,
                        upstream_action,
                        elapsed_ms,
                        DispatchLogOutcome::Failure {
                            level: LoggingLevel::Error,
                            kind: kind.into(),
                        },
                    );
                    return Ok(error_result_from_envelope(envelope).into());
                }
            }
        }

        let auth = auth_context_from_extensions(&context.extensions);
        if let Some(oauth_subject) = self.route_oauth_subject(oauth_upstream_subject_for_request(
            auth,
            self.request_subject(context),
        )) && let Some(pool) = self.current_upstream_pool().await
        {
            let mut owner_config = pre_resolved_oauth_config;
            let mut safety = pre_resolved_safety.clone();
            if owner_config.is_none() {
                let configs = self.route_scoped_oauth_upstream_configs().await;
                if let Some((name, candidate)) = pool
                    .cached_subject_tool_candidates(configs.iter(), oauth_subject.as_ref(), service)
                    .await
                    .into_iter()
                    .next()
                {
                    safety = safety_hints_from_annotations(candidate.tool.annotations.as_ref());
                    owner_config = configs.into_iter().find(|config| config.name == name);
                }
            }

            if !widget_resolved
                && let Some(config) = &owner_config
                && !tool_execute_scope_allowed(caller_auth)
                && !(safety.read_only_hint == Some(true) && safety.destructive_hint != Some(true))
            {
                return Ok(self
                    .read_only_ceiling_denial(service, &config.name, start, context)
                    .await);
            }
            if let Some(config) = owner_config {
                let upstream_name = config.name.clone();
                let upstream_tool = pre_resolved_name.unwrap_or_else(|| service.to_owned());
                files_trace.upstream = Some(upstream_name.clone());
                files_trace.oauth_subject = Some(oauth_subject.to_string());
                tracing::debug!(
                    surface = "mcp",
                    service,
                    action = upstream_action,
                    tool = %service,
                    upstream = %upstream_name,
                    route = "subject_scoped",
                    oauth_subject = redacted_oauth_subject_label(),
                    "dispatch route selected"
                );
                let input_tokens = upstream_request
                    .arguments
                    .as_ref()
                    .map_or(0, estimate_tokens_args);
                let mut upstream_params =
                    prepare_upstream_tool_request(upstream_request.clone(), &upstream_tool);
                if let Err(denied) =
                    Box::pin(self.keep_surface_input_home(&upstream_name, &mut upstream_params))
                        .await
                {
                    return Ok(self.surface_input_denial(service, &denied, start, context));
                }
                let outbound_trace =
                    inject_outbound_tool_trace(&mut upstream_params, request_trace.as_ref(), None)
                        .map_err(|error| {
                            tracing::error!(
                                surface = "mcp",
                                service = "trace_context",
                                action = "upstream.inject",
                                error = %error,
                                "failed to generate subject-scoped upstream trace context"
                            );
                            ErrorData::internal_error(
                                "request tracing could not be initialized",
                                None,
                            )
                        })?;
                let outbound_span = tracing::info_span!(
                    "mcp.upstream",
                    trace_id = %outbound_trace.trace_id().to_hex(),
                    span_id = %outbound_trace.span_id().to_hex(),
                );
                // Relay path: for OAuth/subject-scoped upstreams, route
                // over a dedicated relay-handled connection so the upstream's
                // MRTR input requirements are preserved for the downstream
                // agent. The relay connect forwards `oauth_subject` so the
                // dedicated connection authenticates as this caller.
                let intercepted = self
                    .intercept_upstream_tool(
                        InterceptTarget::upstream(&upstream_name),
                        &mut upstream_params,
                        service,
                        start,
                        context,
                    )
                    .await?;
                let capabilities =
                    interceptable_capabilities(&upstream_params, intercepted.as_ref());
                // Health accounting is owned by the callee on both paths
                // (`call_tool_relayed` / `timed_capability_call`); this branch
                // records nothing, as before.
                let mut connected = true;
                let call_result: Result<CallToolResponse, UpstreamCallFailure> =
                    if crate::mcp::context::upstream_uses_capability_relay(&config) {
                        tracing::debug!(
                            surface = "mcp",
                            service,
                            action = upstream_action,
                            tool = %service,
                            upstream = %upstream_name,
                            route = "subject_scoped_relayed",
                            "proxying to upstream over relayed dedicated connection"
                        );
                        match call_tool_relayed_on_fresh_stack(
                            Arc::clone(&pool),
                            config,
                            Some(oauth_subject.to_string()),
                            upstream_params,
                            context.peer.clone(),
                            context.id.clone(),
                            request_cancellation_token(context),
                            self.relay_session_id,
                            capabilities,
                            self.request_subject(context).map(str::to_owned),
                            self.route_scope.task_authorization(),
                        )
                        .instrument(outbound_span.clone())
                        .await
                        {
                            Some(result) => result.map_err(UpstreamCallFailure::classified),
                            None => {
                                // Nothing was sent without a connection.
                                connected = false;
                                Err(UpstreamCallFailure::classified(
                                    CapabilityCallError::Transport {
                                        message: format!(
                                            "relayed upstream `{upstream_name}` connect failed"
                                        ),
                                    },
                                ))
                            }
                        }
                    } else {
                        pool.subject_scoped_call_tool_once_classified(
                            &config,
                            oauth_subject.as_ref(),
                            upstream_params,
                            Some(&request_cancellation_token(context)),
                        )
                        .instrument(outbound_span.clone())
                        .await
                        .map_err(UpstreamCallFailure::classified)
                    };
                match call_result {
                    Ok(result) => {
                        let result = crate::mcp::interceptors::respond(
                            intercepted.as_ref(),
                            result,
                            Some(context),
                        )
                        .await
                        .map_err(|refusal| {
                            self.interceptor_refusal(&refusal, service, start, context)
                        })?;
                        let CallToolResponse::Complete(result) = result else {
                            return Ok(result);
                        };
                        let elapsed_ms = start.elapsed().as_millis();
                        let (mut result, kind) = normalize_upstream_result(
                            service,
                            upstream_action,
                            &upstream_name,
                            result,
                            &safety,
                        );
                        if !self.route_scope.exposes_resources() {
                            strip_resource_backed_ui_meta(&mut result.meta);
                        }
                        Box::pin(self.withhold_untrusted_surfaces(&upstream_name, &mut result))
                            .await;
                        let output_tokens = serde_json::to_string(&result)
                            .map(|output| estimate_tokens(&output))
                            .unwrap_or(0);
                        let outcome = if kind != "ok" {
                            tracing::warn!(
                                surface = "mcp",
                                service,
                                action = upstream_action,
                                tool = %service,
                                upstream = %upstream_name,
                                capability = upstream_capability,
                                operation = upstream_operation,
                                subject_scoped = true,
                                subject,
                                actor_key,
                                actor_label = subject,
                                agent_kind = "agent",
                                oauth_subject = redacted_oauth_subject_label(),
                                elapsed_ms,
                                input_tokens,
                                output_tokens,
                                kind,
                                "upstream dispatch error"
                            );
                            // A completed `isError: true` result is a tool-
                            // execution failure for the model, not an
                            // infrastructure error.
                            DispatchLogOutcome::Failure {
                                level: LoggingLevel::Warning,
                                kind: kind.into(),
                            }
                        } else {
                            tracing::info!(
                                surface = "mcp",
                                service,
                                action = upstream_action,
                                tool = %service,
                                upstream = %upstream_name,
                                capability = upstream_capability,
                                operation = upstream_operation,
                                subject_scoped = true,
                                subject,
                                actor_key,
                                actor_label = subject,
                                agent_kind = "agent",
                                oauth_subject = redacted_oauth_subject_label(),
                                elapsed_ms,
                                input_tokens,
                                output_tokens,
                                "upstream dispatch ok"
                            );
                            DispatchLogOutcome::Success
                        };
                        self.trace_dispatch_outcome(
                            context,
                            service,
                            upstream_action,
                            elapsed_ms,
                            outcome,
                        );
                        return Ok(result.into());
                    }
                    Err(failure) => {
                        let UpstreamCallFailure::Classified(error) = &failure;
                        if matches!(**error, CapabilityCallError::SignInRequired { .. }) {
                            files_trace.sign_in = Some(SignInNeeded {
                                upstream: upstream_name.clone(),
                                subject: oauth_subject.to_string(),
                            });
                        }
                        if connected && failure_leaves_outcome_unknown(&failure) {
                            files_trace.outcome = files_extension::UpstreamOutcome::Unknown;
                        }
                        if let Some(error) = upstream_protocol_error_passthrough(&failure) {
                            return Err(self.passthrough_upstream_tool_error(
                                service,
                                &upstream_name,
                                true,
                                start,
                                context,
                                error,
                            ));
                        }
                        let elapsed_ms = start.elapsed().as_millis();
                        let (envelope, kind) = upstream_call_failure_envelope(
                            service,
                            upstream_action,
                            &upstream_name,
                            &failure,
                        );
                        tracing::warn!(
                            surface = "mcp",
                            service,
                            action = upstream_action,
                            tool = %service,
                            upstream = %upstream_name,
                            capability = upstream_capability,
                            operation = upstream_operation,
                            subject_scoped = true,
                            subject,
                            actor_key,
                            actor_label = subject,
                            agent_kind = "agent",
                            elapsed_ms,
                            input_tokens,
                            output_tokens = 0,
                            kind,
                            error_kind = "upstream_call_failed",
                            "upstream dispatch error"
                        );
                        self.trace_dispatch_outcome(
                            context,
                            service,
                            upstream_action,
                            elapsed_ms,
                            DispatchLogOutcome::Failure {
                                level: LoggingLevel::Error,
                                kind: kind.into(),
                            },
                        );
                        return Ok(error_result_from_envelope(envelope).into());
                    }
                }
            }
        }

        // Neither built-in nor upstream.
        let elapsed_ms = start.elapsed().as_millis();
        let err = anyhow::Error::new(DispatchToolError::Sdk {
            sdk_kind: "unknown_tool".to_owned(),
            message: format!(
                "unknown tool `{service}`; use a name from tools/list, or `<server>::<tool>`"
            ),
        });
        let input_tokens = upstream_request
            .arguments
            .as_ref()
            .map_or(0, estimate_tokens_args);
        let (result, outcome) = format_dispatch_result(
            Err(err),
            service,
            action,
            elapsed_ms,
            subject,
            actor_key,
            input_tokens,
        );
        self.trace_dispatch_outcome(context, service, action, elapsed_ms, outcome);
        Ok(result.into())
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // test fixtures construct upstream Tool values directly
#[path = "call_tool_upstream"]
mod tests {
    use std::collections::BTreeMap;

    use rmcp::model::{
        CallToolRequestParams, ClientCapabilities, ElicitationCapability,
        FormElicitationCapability, Implementation, ProtocolVersion, RequestMetaObject,
    };
    use serde_json::json;

    use super::{
        CapabilityCallError, prepare_upstream_tool_request, redacted_oauth_subject_label,
        relay_capabilities_for_request, upstream_classified_error_envelope, upstream_failure_kind,
        upstream_transport_error_envelope,
    };

    fn interactive_request() -> CallToolRequestParams {
        let capabilities = ClientCapabilities::builder()
            .enable_elicitation_with(
                ElicitationCapability::new().with_form(FormElicitationCapability::new()),
            )
            .build();
        let mut meta = RequestMetaObject::with_client_context(
            ProtocolVersion::V_2026_07_28,
            Implementation::new("downstream-agent", "1.0.0"),
            capabilities,
        );
        meta.set_traceparent("00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01");
        let mut request = CallToolRequestParams::new("gateway/echo").with_arguments(
            serde_json::Map::from_iter([("value".to_string(), json!("hello"))]),
        );
        request.meta = Some(meta);
        request.input_responses = Some(BTreeMap::from([(
            "confirmation".to_string(),
            json!({"action": "accept", "content": {"confirm": true}}),
        )]));
        request.request_state = Some("opaque-upstream-state".to_string());
        request
    }

    #[test]
    fn upstream_request_preserves_mrtr_and_extension_metadata() {
        let request = interactive_request();

        let forwarded = prepare_upstream_tool_request(request.clone(), "echo");

        assert_eq!(forwarded.name.as_ref(), "echo");
        assert_eq!(forwarded.arguments, request.arguments);
        assert_eq!(forwarded.input_responses, request.input_responses);
        assert_eq!(forwarded.request_state, request.request_state);
        assert_eq!(
            forwarded
                .meta
                .as_ref()
                .and_then(|meta| meta.get_traceparent()),
            Some("00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01")
        );
    }

    #[test]
    fn relay_capabilities_come_from_the_current_request() {
        let request = interactive_request();
        let capabilities = relay_capabilities_for_request(&request);
        assert!(capabilities.elicitation.is_some());

        let no_capabilities = CallToolRequestParams::new("echo");
        assert_eq!(
            relay_capabilities_for_request(&no_capabilities),
            ClientCapabilities::default()
        );
    }

    #[test]
    fn oauth_transport_failure_is_course_correcting_and_redacted() {
        let raw = "401 unauthorized for user@example.com with sk-abcdefghijklmnopqrstuvwxyz123456";
        let (envelope, kind) =
            upstream_transport_error_envelope("create_issue", "call_tool", "github", raw);

        assert_eq!(kind, "oauth_needs_reauth");
        let error = &envelope["error"];
        assert_eq!(error["origin"], "policy");
        assert_eq!(error["recovery"]["action"], "reauthenticate");
        assert_eq!(error["tool"], "github::create_issue");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("gateway.oauth.start")
        );
        assert!(
            !envelope
                .to_string()
                .contains("sk-abcdefghijklmnopqrstuvwxyz")
        );
    }

    #[test]
    fn generic_transport_failure_stays_upstream_error() {
        assert_eq!(
            upstream_failure_kind("connection reset by peer"),
            "upstream_error"
        );
    }

    #[test]
    fn embedded_401_digits_do_not_classify_as_oauth() {
        assert_eq!(upstream_failure_kind("read 1401 bytes"), "upstream_error");
        assert_eq!(
            upstream_failure_kind("request id 84012 failed"),
            "upstream_error"
        );
    }

    #[test]
    fn standalone_401_tokens_classify_as_oauth() {
        assert_eq!(upstream_failure_kind("http 401"), "oauth_needs_reauth");
        assert_eq!(upstream_failure_kind("status 401"), "oauth_needs_reauth");
        assert_eq!(
            upstream_failure_kind("HTTP/1.1 401 Unauthorized"),
            "oauth_needs_reauth"
        );
        assert_eq!(
            upstream_failure_kind("error 401: nope"),
            "oauth_needs_reauth"
        );
    }

    #[test]
    fn classification_only_reads_a_bounded_prefix() {
        // An auth marker buried megabytes deep is not worth a full-string
        // lowercase; the bounded classifier treats it as a generic failure.
        let mut error = "x".repeat(1024 * 1024);
        error.push_str(" 401 unauthorized");
        assert_eq!(upstream_failure_kind(&error), "upstream_error");
    }

    #[test]
    fn oauth_subject_log_label_is_redacted() {
        let raw_subject = "user@example.com";

        let label = redacted_oauth_subject_label();

        assert_ne!(label, raw_subject);
        assert!(!label.contains("user@example.com"));
    }

    // ── Classified envelope mapping ──────────────────────────────────────────

    #[test]
    fn classified_mcp_error_surfaces_structured_kind_not_upstream_error() {
        let error = CapabilityCallError::Mcp {
            data: Box::new(rmcp::model::ErrorData::invalid_params(
                "unknown field `since`, expected project, tool, limit",
                None,
            )),
            message: "upstream call failed: unknown field `since`".to_string(),
        };

        let (envelope, kind) =
            upstream_classified_error_envelope("project_context", "call_tool", "cortex", &error);

        assert_eq!(kind, "invalid_param");
        let error = &envelope["error"];
        assert_eq!(error["kind"], "invalid_param");
        assert_eq!(error["tool"], "cortex::project_context");
        assert_eq!(error["upstream"], "cortex");
        assert!(
            error["cause"]
                .as_str()
                .expect("cause preserved")
                .contains("unknown field `since`")
        );
    }

    #[test]
    fn classified_timeout_maps_to_timeout_kind() {
        let error = CapabilityCallError::Timeout {
            message: "upstream call timed out after 30000ms".to_string(),
        };

        let (envelope, kind) =
            upstream_classified_error_envelope("slow_tool", "call_tool", "slowstream", &error);

        assert_eq!(kind, "timeout");
        assert_eq!(envelope["error"]["kind"], "timeout");
        assert!(
            envelope["error"]["cause"]
                .as_str()
                .expect("cause preserved")
                .contains("timed out")
        );
    }

    #[test]
    fn classified_transport_error_keeps_oauth_refinement() {
        let error = CapabilityCallError::Transport {
            message: "http 401 unauthorized".to_string(),
        };

        let (_envelope, kind) =
            upstream_classified_error_envelope("create_issue", "call_tool", "github", &error);

        assert_eq!(kind, "oauth_needs_reauth");
    }

    // ── Proxy-path health accounting (bead lab-ak0mh) ────────────────────────
    //
    // These drive the REAL `call_tool_upstream_impl` proxy tail over an
    // in-process upstream wired through the pool's registration seam, then
    // read the pool's circuit-breaker state back out.

    #[path = "."]
    mod proxy_health {
        mod regressions;

        use std::pin::Pin;
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        use futures::future::BoxFuture;
        use rmcp::model::{
            CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities,
            ContentBlock, ElicitRequest, ElicitRequestParams, ElicitationCapability,
            ElicitationSchema, ErrorData, FormElicitationCapability, Implementation, InputRequest,
            InputRequests, InputRequiredResult, InputResponses, NumberOrString,
            PrimitiveSchemaDefinition, ProtocolVersion, RequestMetaObject, ServerCapabilities,
            ServerConfig, Tool,
        };
        use rmcp::service::{ClientLifecycleMode, ClientServiceExt};
        use rmcp::{RoleClient, RoleServer, ServerHandler, ServiceExt};
        use serde_json::{Value, json};

        use labby_primitives::trace::TraceParent;

        use crate::dispatch::upstream::pool::{
            InProcessConnector, InProcessRegistration, UpstreamConnection, UpstreamPool,
        };
        use crate::dispatch::upstream::types::{
            UpstreamHealth, UpstreamRuntimeMetadata, UpstreamTool,
        };
        use crate::mcp::call_tool_upstream::PreResolvedUpstreamTool;
        use crate::mcp::server::LabMcpServer;

        const UPSTREAM_NAME: &str = "probe-upstream";
        const TOOL_NAME: &str = "probe_tool";

        /// Upstream whose tool call is rejected with a valid JSON-RPC error —
        /// a caller mistake carried over a healthy connection.
        struct McpRejectingServer;
        impl ServerHandler for McpRejectingServer {
            fn get_info(&self) -> ServerConfig {
                ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            }

            async fn call_tool(
                &self,
                _: CallToolRequestParams,
                _: rmcp::service::RequestContext<RoleServer>,
            ) -> Result<CallToolResponse, ErrorData> {
                Err(ErrorData::invalid_params(
                    "unknown field `since`, expected project, tool, limit",
                    None,
                ))
            }
        }

        /// Upstream whose every tool call fails with one fixed JSON-RPC error.
        struct FixedErrorServer {
            error: ErrorData,
            calls: Arc<std::sync::atomic::AtomicUsize>,
        }
        impl ServerHandler for FixedErrorServer {
            fn get_info(&self) -> ServerConfig {
                ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            }

            async fn call_tool(
                &self,
                _: CallToolRequestParams,
                _: rmcp::service::RequestContext<RoleServer>,
            ) -> Result<CallToolResponse, ErrorData> {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(self.error.clone())
            }
        }

        fn fixed_error_server(
            error: ErrorData,
        ) -> (FixedErrorServer, Arc<std::sync::atomic::AtomicUsize>) {
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            (
                FixedErrorServer {
                    error,
                    calls: Arc::clone(&calls),
                },
                calls,
            )
        }

        /// Upstream whose tool completes with a fixed `isError: true` result.
        struct IsErrorServer(CallToolResult);
        impl ServerHandler for IsErrorServer {
            fn get_info(&self) -> ServerConfig {
                ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            }

            async fn call_tool(
                &self,
                _: CallToolRequestParams,
                _: rmcp::service::RequestContext<RoleServer>,
            ) -> Result<CallToolResponse, ErrorData> {
                Ok(CallToolResponse::Complete(self.0.clone()))
            }
        }

        /// Upstream that records the actual request metadata received after the
        /// gateway has applied its child trace context.
        struct TraceRecordingServer {
            seen_meta: Arc<Mutex<Option<RequestMetaObject>>>,
        }

        impl ServerHandler for TraceRecordingServer {
            fn get_info(&self) -> ServerConfig {
                ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            }

            async fn call_tool(
                &self,
                _: CallToolRequestParams,
                context: rmcp::service::RequestContext<RoleServer>,
            ) -> Result<CallToolResponse, ErrorData> {
                // rmcp moves wire metadata from params into RequestContext.
                *self
                    .seen_meta
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(context.meta);
                Ok(CallToolResult::success(vec![]).into())
            }
        }

        /// Upstream whose tool call never completes — a genuine transport-class
        /// failure (timeout) that the pool records against the breaker.
        struct StallingServer;
        impl ServerHandler for StallingServer {
            fn get_info(&self) -> ServerConfig {
                ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            }

            async fn call_tool(
                &self,
                _: CallToolRequestParams,
                _: rmcp::service::RequestContext<RoleServer>,
            ) -> Result<CallToolResponse, ErrorData> {
                tokio::time::sleep(Duration::from_mins(10)).await;
                Ok(CallToolResult::success(vec![]).into())
            }
        }

        /// The upstream's own opaque MRTR state. Labby must neither mint nor
        /// consume it: the client echoes it back and Labby forwards it.
        const UPSTREAM_STATE: &str = "upstream-owned-opaque-state";
        const UPSTREAM_INPUT_KEY: &str = "upstream_confirm";

        /// Upstream that asks for its OWN confirmation through MRTR: round 1
        /// returns `input_required`; a retry that carries its `requestState`
        /// and an accepted answer completes. It records every request it sees.
        struct SelfConfirmingServer {
            seen: Arc<Mutex<Vec<CallToolRequestParams>>>,
        }

        impl ServerHandler for SelfConfirmingServer {
            fn get_info(&self) -> ServerConfig {
                ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            }

            async fn call_tool(
                &self,
                request: CallToolRequestParams,
                _: rmcp::service::RequestContext<RoleServer>,
            ) -> Result<CallToolResponse, ErrorData> {
                self.seen
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(request.clone());
                let confirmed = request.request_state.as_deref() == Some(UPSTREAM_STATE)
                    && request
                        .input_responses
                        .as_ref()
                        .and_then(|responses| responses.get(UPSTREAM_INPUT_KEY))
                        .is_some_and(|answer| answer["action"] == "accept");
                if confirmed {
                    return Ok(CallToolResult::success(vec![ContentBlock::text(
                        "upstream confirmed and ran",
                    )])
                    .into());
                }
                let schema = ElicitationSchema::builder()
                    .required_property(
                        "confirm",
                        PrimitiveSchemaDefinition::Boolean(rmcp::model::BooleanSchema::default()),
                    )
                    .build()
                    .expect("schema builds");
                let mut required =
                    InputRequiredResult::from_input_requests(InputRequests::from([(
                        UPSTREAM_INPUT_KEY.to_string(),
                        InputRequest::Elicitation(ElicitRequest::new(
                            ElicitRequestParams::FormElicitationParams {
                                meta: None,
                                message: "upstream asks: really delete?".to_string(),
                                requested_schema: schema,
                            },
                        )),
                    )]));
                required.request_state = Some(UPSTREAM_STATE.to_string());
                Ok(required.into())
            }
        }

        async fn in_process_connection<S>(server: S) -> UpstreamConnection
        where
            S: ServerHandler + Send + 'static,
        {
            in_process_connection_with_lifecycle(server, ClientLifecycleMode::Initialize).await
        }

        /// An in-process upstream negotiated on the 2026-07-28 protocol, so the
        /// upstream may answer with MRTR `input_required`.
        async fn in_process_modern_connection<S>(server: S) -> UpstreamConnection
        where
            S: ServerHandler + Send + 'static,
        {
            in_process_connection_with_lifecycle(
                server,
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            )
            .await
        }

        async fn in_process_connection_with_lifecycle<S>(
            server: S,
            lifecycle: ClientLifecycleMode,
        ) -> UpstreamConnection
        where
            S: ServerHandler + Send + 'static,
        {
            let (server_transport, client_transport) = tokio::io::duplex(4 * 1024 * 1024);
            let server_task = tokio::spawn(async move {
                let running = server
                    .serve(server_transport)
                    .await
                    .expect("in-process upstream server starts");
                running.waiting().await.ok();
            });
            let client_service: rmcp::service::RunningService<RoleClient, ()> = ()
                .serve_with_lifecycle(client_transport, lifecycle)
                .await
                .expect("in-process upstream client starts");
            let peer = client_service.peer().clone();
            UpstreamConnection::new(
                client_service,
                Some(server_task),
                peer,
                UpstreamRuntimeMetadata::default(),
            )
        }

        fn noop_dispatch(
            _action: String,
            _params: Value,
        ) -> Pin<Box<dyn Future<Output = Result<Value, crate::dispatch::error::ToolError>> + Send>>
        {
            Box::pin(async { Ok(Value::Null) })
        }

        /// A one-service registry that only exists to drive the pool's
        /// in-process registration seam (the sole public way to seed catalog
        /// entry + live connection together from this crate).
        fn seam_registry() -> crate::registry::ToolRegistry {
            static ACTIONS: &[labby_primitives::action::ActionSpec] =
                &[labby_primitives::action::ActionSpec {
                    name: "probe.call",
                    description: "Probe tool",
                    destructive: false,
                    requires_admin: false,
                    params: &[],
                    returns: "object",
                    output_schema: None,
                }];
            let mut registry = crate::registry::ToolRegistry::new();
            registry.register(crate::registry::RegisteredService {
                name: "probe_seed",
                description: "Registration seam seed",
                category: "test",
                kind: crate::registry::RegisteredServiceKind::BootstrapOperator,
                status: "available",
                actions: ACTIONS,
                dispatch: noop_dispatch,
            });
            registry
        }

        async fn pool_with_upstream(
            connection: UpstreamConnection,
            request_timeout: Option<Duration>,
        ) -> Arc<UpstreamPool> {
            let slot = Arc::new(Mutex::new(Some(connection)));
            let connector: InProcessConnector = Arc::new(move |_service| {
                let slot = Arc::clone(&slot);
                let future: BoxFuture<'static, anyhow::Result<InProcessRegistration>> =
                    Box::pin(async move {
                        let connection = slot
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take();
                        let entry_name: Arc<str> = Arc::from(UPSTREAM_NAME);
                        Ok(InProcessRegistration {
                            connection,
                            tools: vec![Tool::new(
                                TOOL_NAME,
                                "Probe tool",
                                Arc::new(serde_json::Map::new()),
                            )],
                            entry_name,
                            upstream_name: UPSTREAM_NAME.to_string(),
                        })
                    });
                future
            });
            let mut pool = UpstreamPool::new().with_in_process_connector(connector);
            if let Some(timeout) = request_timeout {
                pool = pool
                    .with_request_timeout(timeout)
                    .with_relay_timeout(timeout);
            }
            let pool = Arc::new(pool);
            pool.register_in_process_service_peers(&seam_registry())
                .await;
            pool
        }

        /// A `LabMcpServer` whose gateway manager holds `pool` and an EMPTY
        /// upstream config — so the raw proxy branch resolves via the
        /// pre-resolved tool and takes the pooled (non-relay) call path.
        async fn proxy_test_server(pool: Arc<UpstreamPool>) -> LabMcpServer {
            let runtime = crate::dispatch::gateway::manager::GatewayRuntimeHandle::default();
            runtime.swap(Some(pool)).await;
            let manager = Arc::new(
                crate::dispatch::gateway::config_store::test_gateway_manager(
                    std::path::PathBuf::from("config.toml"),
                    runtime,
                ),
            );
            manager
                .seed_config_unchecked_for_tests(
                    crate::config::LabConfig::default().to_gateway_config(),
                )
                .await;
            LabMcpServer {
                installation_id: None,
                registry: Arc::new(crate::registry::ToolRegistry::new()),
                access_runtime: Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
                file_stash_runtime: Arc::new(crate::file_stash::FileStashRuntime::blocked()),
                gateway_manager: Some(manager),
                peers: Default::default(),
                code_mode_app_state: Default::default(),
                last_listed_tool_contract: Default::default(),
                route_runtime: Default::default(),
                client_registry: Default::default(),
                transport_label: "test",
                route_scope: crate::mcp::route_scope::McpRouteScope::Root,
                relay_session_id: 0,
                noted_caller: Default::default(),
                code_mode_widget_callbacks_enabled_for_test: false,
            }
        }

        async fn call_through_proxy_response(
            server: LabMcpServer,
            request: CallToolRequestParams,
        ) -> CallToolResponse {
            call_through_proxy_response_with(server, request, false).await
        }

        /// `destructive` is Labby's derived authorization flag. A tool built
        /// with `Tool::new` carries no annotations at all, which Labby derives
        /// as destructive (`destructive: true`).
        async fn call_through_proxy_response_with(
            server: LabMcpServer,
            request: CallToolRequestParams,
            destructive: bool,
        ) -> CallToolResponse {
            call_through_proxy_result(server, request, destructive)
                .await
                .expect("proxy tail returns a result envelope")
        }

        /// The proxy tail's raw outcome, including a passed-through
        /// JSON-RPC error.
        async fn call_through_proxy_result(
            server: LabMcpServer,
            request: CallToolRequestParams,
            destructive: bool,
        ) -> Result<CallToolResponse, ErrorData> {
            let resolved = PreResolvedUpstreamTool {
                upstream_name: UPSTREAM_NAME.to_string(),
                tool: UpstreamTool {
                    tool: Tool::new(TOOL_NAME, "Probe tool", Arc::new(serde_json::Map::new())),
                    input_schema: None,
                    output_schema: None,
                    upstream_name: Arc::from(UPSTREAM_NAME),
                    destructive,
                },
                route: "upstream",
            };
            call_resolved_through_proxy(server, request, Some(resolved), None).await
        }

        /// `scope` makes the caller an authenticated one with that scope alone.
        async fn call_resolved_through_proxy(
            server: LabMcpServer,
            request: CallToolRequestParams,
            resolved: Option<PreResolvedUpstreamTool>,
            scope: Option<&str>,
        ) -> Result<CallToolResponse, ErrorData> {
            use labby_auth::auth_context::AuthContext;

            let (transport, _client_half) = tokio::io::duplex(4 * 1024 * 1024);
            let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
                server, transport, None,
            );
            let mut context = rmcp::service::RequestContext::new(
                NumberOrString::String(Arc::from("proxy-health-test")),
                running.peer().clone(),
            );
            if let Some(scope) = scope {
                let (mut parts, ()) = axum::http::Request::new(()).into_parts();
                parts.extensions.insert(AuthContext {
                    sub: "caller".to_owned(),
                    actor_key: None,
                    scopes: vec![scope.to_owned()],
                    issuer: "local".to_owned(),
                    via_session: false,
                    csrf_token: None,
                    email: None,
                });
                context.extensions.insert(parts);
            }
            running
                .service()
                .call_tool_upstream_impl(
                    TOOL_NAME,
                    "call_tool",
                    request,
                    resolved,
                    Instant::now(),
                    "test-subject",
                    None,
                    &context,
                    &mut crate::mcp::files_extension::UpstreamTrace::default(),
                )
                .await
        }

        /// Drive the real upstream-proxy tail and return the completed error
        /// envelope (`structured_content`).
        async fn call_through_proxy(server: LabMcpServer) -> Value {
            let response =
                call_through_proxy_response(server, CallToolRequestParams::new(TOOL_NAME)).await;
            let CallToolResponse::Complete(result) = response else {
                panic!("expected a completed result from the proxy tail");
            };
            assert_eq!(result.is_error, Some(true));
            result
                .structured_content
                .expect("error envelope in structured_content")
        }

        #[tokio::test]
        async fn proxy_derives_sep414_child_and_preserves_unrelated_meta() {
            const INBOUND: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
            let seen_meta = Arc::new(Mutex::new(None));
            let upstream = TraceRecordingServer {
                seen_meta: Arc::clone(&seen_meta),
            };
            let pool = pool_with_upstream(in_process_connection(upstream).await, None).await;
            let server = proxy_test_server(pool).await;

            let mut meta = RequestMetaObject::new();
            meta.set_traceparent(INBOUND);
            meta.set_tracestate("vendor=value");
            meta.set_baggage("userId=alice");
            meta.insert("custom".to_string(), json!({"keep": true}));
            let mut request = CallToolRequestParams::new(TOOL_NAME);
            request.meta = Some(meta);

            let response = call_through_proxy_response(server, request).await;
            let CallToolResponse::Complete(result) = response else {
                panic!("expected a completed result from the proxy tail");
            };
            assert_ne!(result.is_error, Some(true));

            let meta = seen_meta
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
                .expect("upstream received request metadata");
            let inbound = TraceParent::parse(INBOUND).expect("valid inbound traceparent");
            let outbound = TraceParent::parse(
                meta.get_traceparent()
                    .expect("gateway injected child traceparent"),
            )
            .expect("valid outbound traceparent");

            assert_eq!(outbound.trace_id(), inbound.trace_id());
            assert_ne!(
                outbound.parent_id(),
                inbound.parent_id(),
                "gateway must derive a fresh child span for the upstream operation"
            );
            assert_eq!(meta.get_tracestate(), Some("vendor=value"));
            assert_eq!(meta.get_baggage(), Some("userId=alice"));
            assert_eq!(meta.get("custom"), Some(&json!({"keep": true})));
            assert!(
                meta.get(labby_primitives::trace::MCP_LABBY_TRACE_META_KEY)
                    .is_none(),
                "direct calls do not invent Code Mode correlation"
            );
        }

        /// (a) A valid MCP application error through the proxy is returned to
        /// the client as the same JSON-RPC error, and leaves the upstream
        /// routable with no last-error — the pool recorded SUCCESS and the
        /// proxy must not record a failure on top (no false disconnect).
        #[tokio::test]
        async fn proxy_mcp_app_error_leaves_upstream_health_untouched() {
            let pool =
                pool_with_upstream(in_process_connection(McpRejectingServer).await, None).await;
            let server = proxy_test_server(Arc::clone(&pool)).await;

            let error =
                call_through_proxy_result(server, CallToolRequestParams::new(TOOL_NAME), false)
                    .await
                    .expect_err("upstream JSON-RPC error passes through");

            assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
            assert_eq!(
                error.message,
                "unknown field `since`, expected project, tool, limit"
            );
            assert_eq!(error.data, None);
            assert_eq!(
                pool.upstream_tool_last_error(UPSTREAM_NAME).await,
                None,
                "proxy must not set upstream_tool_last_error for a valid MCP error"
            );
            assert!(
                matches!(
                    pool.upstream_tool_health(UPSTREAM_NAME).await,
                    Some(UpstreamHealth::Healthy)
                ),
                "valid MCP error response must leave the upstream Healthy"
            );
        }

        /// (a) Codes a client acts on survive the proxy exactly: `-32042`
        /// keeps its consent URL in `data` byte for byte (no redaction or
        /// truncation), and `-32021` keeps its capability list.
        #[tokio::test]
        async fn proxy_passes_actionable_upstream_errors_through_unchanged() {
            for upstream_error in [
                ErrorData::new(
                    rmcp::model::ErrorCode(-32_042),
                    "This request requires more information.",
                    Some(json!({
                        "elicitations": [{
                            "mode": "url",
                            "elicitationId": "e-1",
                            "url": "https://idp.example.com/consent?state=abc&token=sk-live-123",
                            "message": "Authorize access"
                        }]
                    })),
                ),
                ErrorData::new(
                    rmcp::model::ErrorCode(-32_021),
                    "Missing required client capability",
                    Some(json!({"requiredCapabilities": {"sampling": {}}})),
                ),
            ] {
                let (upstream, _) = fixed_error_server(upstream_error.clone());
                let pool = pool_with_upstream(in_process_connection(upstream).await, None).await;
                let server = proxy_test_server(Arc::clone(&pool)).await;
                let error =
                    call_through_proxy_result(server, CallToolRequestParams::new(TOOL_NAME), false)
                        .await
                        .expect_err("upstream JSON-RPC error passes through");
                assert_eq!(error, upstream_error);
                assert!(matches!(
                    pool.upstream_tool_health(UPSTREAM_NAME).await,
                    Some(UpstreamHealth::Healthy)
                ));
            }
        }

        /// (a) `-32020` reaches the client only after the pool's single
        /// header-refresh retry also failed; it then passes through unchanged.
        #[tokio::test]
        async fn proxy_passes_header_mismatch_through_after_the_single_retry() {
            let upstream_error = ErrorData::header_mismatch(
                "Mcp-Name header does not match params.name",
                Some(json!({"header": "Mcp-Name"})),
            );
            let (upstream, calls) = fixed_error_server(upstream_error.clone());
            let pool = pool_with_upstream(in_process_connection(upstream).await, None).await;
            let server = proxy_test_server(pool).await;
            let error =
                call_through_proxy_result(server, CallToolRequestParams::new(TOOL_NAME), false)
                    .await
                    .expect_err("header mismatch passes through after the retry");
            assert_eq!(error, upstream_error);
            assert_eq!(
                calls.load(std::sync::atomic::Ordering::SeqCst),
                2,
                "exactly one retry after the first mismatch"
            );
        }

        /// (a) `-32022` concerns the version Labby negotiated with the
        /// upstream, not the client's session, so it stays Labby's own error
        /// envelope rather than asking the client to renegotiate.
        #[tokio::test]
        async fn proxy_keeps_upstream_unsupported_version_as_labby_error() {
            let (upstream, _) = fixed_error_server(ErrorData::new(
                rmcp::model::ErrorCode::UNSUPPORTED_PROTOCOL_VERSION,
                "Unsupported protocol version",
                Some(json!({"supported": ["2026-07-28"], "requested": "2025-11-25"})),
            ));
            let pool = pool_with_upstream(in_process_connection(upstream).await, None).await;
            let server = proxy_test_server(pool).await;
            let envelope = call_through_proxy(server).await;
            assert_eq!(envelope["error"]["kind"], "upstream_error", "{envelope}");
            assert!(
                envelope["error"]["cause"]
                    .as_str()
                    .is_some_and(|cause| cause.contains("-32022")),
                "{envelope}"
            );
        }

        /// (b) An upstream `isError: true` result comes back with `content`,
        /// `structuredContent` and `_meta` unchanged; Labby adds only its own
        /// namespaced `_meta` key.
        #[tokio::test]
        async fn proxy_returns_upstream_is_error_result_byte_identical() {
            let mut upstream_result = CallToolResult::error(vec![
                ContentBlock::text("quota exceeded for project p-1"),
                ContentBlock::text("{\"retry_after\": 30}"),
            ]);
            upstream_result.structured_content = Some(json!({
                "error": {"code": "quota", "retry_after": 30},
                "falsy": false
            }));
            let mut meta = rmcp::model::MetaObject::default();
            meta.0.insert("vendor.trace".to_string(), json!("t-9"));
            upstream_result.meta = Some(meta);

            let pool = pool_with_upstream(
                in_process_connection(IsErrorServer(upstream_result.clone())).await,
                None,
            )
            .await;
            let server = proxy_test_server(pool).await;
            let response =
                call_through_proxy_response(server, CallToolRequestParams::new(TOOL_NAME)).await;
            let CallToolResponse::Complete(result) = response else {
                panic!("expected a completed result from the proxy tail");
            };

            assert_eq!(result.is_error, Some(true));
            assert_eq!(
                serde_json::to_vec(&result.content).unwrap(),
                serde_json::to_vec(&upstream_result.content).unwrap()
            );
            assert_eq!(
                serde_json::to_vec(&result.structured_content).unwrap(),
                serde_json::to_vec(&upstream_result.structured_content).unwrap()
            );
            let meta = result.meta.expect("meta kept");
            assert_eq!(meta.0.get("vendor.trace"), Some(&json!("t-9")));
            let added: Vec<&String> = meta
                .0
                .keys()
                .filter(|key| key.as_str() != "vendor.trace")
                .collect();
            assert_eq!(
                added,
                vec![labby_gateway::upstream::tool_error::LABBY_ERROR_META_KEY],
                "Labby adds only its namespaced key"
            );
            assert!(added[0].starts_with("ai.dinglebear.labby/"));
        }

        #[tokio::test]
        async fn configured_relay_reports_hidden_oauth_tool_without_changing_health() {
            let pool =
                pool_with_upstream(in_process_connection(McpRejectingServer).await, None).await;
            let server = proxy_test_server(Arc::clone(&pool)).await;
            let manager = server.gateway_manager.as_ref().unwrap();
            let mut config = manager.current_config().await;
            config.upstream = vec![serde_json::from_value(json!({
                "name":UPSTREAM_NAME, "url":"http://127.0.0.1:1/mcp", "expose_tools":["allowed"],
                "oauth":{"mode":"authorization_code_pkce","registration":{"strategy":"preregistered","client_id":"fixture"}}
            })).unwrap()];
            pool.seed_lazy_upstreams(&config.upstream).await;
            manager.seed_config_unchecked_for_tests(config).await;
            let envelope = call_through_proxy(server).await;
            assert_eq!(envelope["error"]["kind"], "unknown_tool", "{envelope}");
            assert!(matches!(
                pool.upstream_tool_health(UPSTREAM_NAME).await,
                Some(UpstreamHealth::Healthy)
            ));
        }

        #[tokio::test]
        async fn configured_relay_connect_timeout_records_one_health_failure() {
            let stalled = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let pool = pool_with_upstream(
                in_process_connection(McpRejectingServer).await,
                Some(Duration::from_millis(300)),
            )
            .await;
            let server = proxy_test_server(Arc::clone(&pool)).await;
            let manager = server.gateway_manager.as_ref().unwrap();
            let mut config = manager.current_config().await;
            config.upstream = vec![serde_json::from_value(json!({
                "name":UPSTREAM_NAME, "url":format!("http://{}/mcp", stalled.local_addr().unwrap())
            })).unwrap()];
            pool.seed_lazy_upstreams(&config.upstream).await;
            manager.seed_config_unchecked_for_tests(config).await;
            let envelope = call_through_proxy(server).await;
            assert_eq!(envelope["error"]["kind"], "timeout", "{envelope}");
            assert!(matches!(
                pool.upstream_tool_health(UPSTREAM_NAME).await,
                Some(UpstreamHealth::Unhealthy {
                    consecutive_failures: 1
                })
            ));
        }

        /// A failed restart keeps the shared catalog and no connection. A
        /// relayed call opens its own; a pooled one has to reconnect first.
        #[tokio::test]
        async fn pooled_call_after_a_failed_restart_reconnects() {
            for (resolved, scope) in [(true, None), (false, None), (false, Some("lab:read"))] {
                let result = pooled_call_across_a_failed_restart(
                    resolved,
                    scope,
                    [Offered::ReadOnly; 2],
                    true,
                )
                .await;
                assert_ne!(result.is_error, Some(true), "{result:?}");
                // One that is still down is reported as that.
                let down = pooled_call_across_a_failed_restart(
                    resolved,
                    scope,
                    [Offered::ReadOnly; 2],
                    false,
                )
                .await;
                assert_eq!(down.is_error, Some(true), "{down:?}");
                let error = &down.structured_content.unwrap()["error"];
                assert_eq!(error["kind"], "upstream_connect_error", "{error}");
            }
        }

        /// The reconnect can bring a new definition of the tool, so what the
        /// caller may run is decided on that one, not on the retained one.
        #[tokio::test]
        async fn a_tool_that_reconnects_as_mutating_needs_an_execute_scope() {
            let changed = [Offered::ReadOnly, Offered::Mutating];
            for resolved in [true, false] {
                let denied =
                    pooled_call_across_a_failed_restart(resolved, Some("lab:read"), changed, true)
                        .await;
                assert_eq!(denied.is_error, Some(true), "{denied:?}");
                assert_eq!(
                    denied.structured_content.unwrap()["error"]["kind"],
                    "forbidden"
                );
                let allowed =
                    pooled_call_across_a_failed_restart(resolved, Some("lab"), changed, true).await;
                assert_ne!(allowed.is_error, Some(true), "{allowed:?}");
            }
        }

        /// The widget policy lets a reader run an MCP App tool that declares
        /// nothing, and an unchanged definition keeps that answer.
        #[tokio::test]
        async fn an_unchanged_app_tool_stays_open_to_a_reader() {
            for (resolved, reached) in [(true, true), (false, false)] {
                let result = pooled_call_across_a_failed_restart(
                    resolved,
                    Some("lab:read"),
                    [Offered::Unannotated; 2],
                    true,
                )
                .await;
                assert_eq!(result.is_error != Some(true), reached, "{result:?}");
            }
        }

        /// A tool resolved for a widget is that upstream's or none: another
        /// upstream's tool of the same name was never allowed.
        #[tokio::test]
        async fn an_app_tool_gone_after_the_reconnect_is_not_looked_up_elsewhere() {
            let gone = pooled_call_across_a_failed_restart(
                true,
                Some("lab:read"),
                [Offered::ReadOnly, Offered::Gone],
                true,
            )
            .await;
            assert_eq!(gone.is_error, Some(true), "{gone:?}");
            let error = &gone.structured_content.unwrap()["error"];
            assert_eq!(error["kind"], "not_found", "{error}");
            assert!(error.to_string().contains(UPSTREAM_NAME), "{error}");
        }

        /// How the upstream declares its one tool.
        #[derive(Clone, Copy, PartialEq)]
        enum Offered {
            ReadOnly,
            Mutating,
            Unannotated,
            Gone,
        }

        /// Call a tool across its upstream's failed restart, offered as given
        /// before and after it. When it is gone, an OAuth upstream has its name.
        /// `resolved` passes it already resolved, as an MCP App callback does.
        async fn pooled_call_across_a_failed_restart(
            resolved: bool,
            scope: Option<&str>,
            offered: [Offered; 2],
            recovers: bool,
        ) -> CallToolResult {
            use rmcp::transport::streamable_http_server::{
                StreamableHttpServerConfig, StreamableHttpService,
                session::never::NeverSessionManager,
            };
            use std::sync::atomic::{AtomicBool, Ordering};

            #[derive(Clone)]
            struct OneTool(Arc<Mutex<Offered>>);
            impl ServerHandler for OneTool {
                fn get_info(&self) -> ServerConfig {
                    ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
                }
                async fn list_tools(
                    &self,
                    _: Option<rmcp::model::PaginatedRequestParams>,
                    _: rmcp::service::RequestContext<RoleServer>,
                ) -> Result<rmcp::model::ListToolsResult, ErrorData> {
                    let offered = *self.0.lock().unwrap();
                    let tool = Tool::new(TOOL_NAME, "Probe tool", Arc::new(serde_json::Map::new()));
                    let read_only =
                        rmcp::model::ToolAnnotations::new().read_only(offered == Offered::ReadOnly);
                    Ok(rmcp::model::ListToolsResult::with_all_items(
                        match offered {
                            Offered::Gone => Vec::new(),
                            Offered::Unannotated => vec![tool],
                            _ => vec![tool.with_annotations(read_only)],
                        },
                    ))
                }
                async fn call_tool(
                    &self,
                    _: CallToolRequestParams,
                    _: rmcp::service::RequestContext<RoleServer>,
                ) -> Result<CallToolResponse, ErrorData> {
                    Ok(CallToolResult::success(vec![ContentBlock::text("reached")]).into())
                }
            }

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let offers = Arc::new(Mutex::new(offered[0]));
            let upstream_server = OneTool(Arc::clone(&offers));
            let service = StreamableHttpService::new(
                move || Ok(upstream_server.clone()),
                Arc::new(NeverSessionManager::default()),
                StreamableHttpServerConfig::default()
                    .with_allowed_hosts(vec![address.to_string()])
                    .with_json_response(true),
            );
            let failing = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&failing);
            let app =
                axum::Router::new()
                    .nest_service("/mcp", service)
                    .layer(axum::middleware::from_fn(
                        move |request: axum::extract::Request, next: axum::middleware::Next| {
                            let fail = flag.load(Ordering::SeqCst);
                            async move {
                                if fail {
                                    let status = axum::http::StatusCode::SERVICE_UNAVAILABLE;
                                    axum::response::IntoResponse::into_response(status)
                                } else {
                                    next.run(request).await
                                }
                            }
                        },
                    ));
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

            let pool = Arc::new(UpstreamPool::new());
            let server = proxy_test_server(Arc::clone(&pool)).await;
            let manager = Arc::clone(server.gateway_manager.as_ref().unwrap());
            let mut config = manager.current_config().await;
            config.upstream = vec![
                serde_json::from_value(json!({
                    "name": UPSTREAM_NAME, "url": format!("http://{address}/mcp"),
                    "env": {"MCP_UPSTREAM_RELAY_MODE": "pooled"}
                }))
                .unwrap(),
                serde_json::from_value(json!({
                    "name": "sibling", "url": "http://127.0.0.1:1/mcp",
                    "oauth": {"mode": "authorization_code_pkce",
                        "registration": {"strategy": "preregistered", "client_id": "fixture"}}
                }))
                .unwrap(),
            ];
            let upstream = config.upstream[0].clone();
            #[cfg(feature = "proxy-testkit")]
            if offered[1] == Offered::Gone {
                pool.install_test_subject_tools_for_upstream(
                    &config.upstream[1],
                    "caller",
                    vec![Tool::new(
                        TOOL_NAME,
                        "Same name",
                        Arc::new(serde_json::Map::new()),
                    )],
                )
                .await;
            }
            pool.seed_lazy_upstreams(&config.upstream).await;
            manager.seed_config_unchecked_for_tests(config).await;
            pool.ensure_tools_for_upstream(&upstream, None, None)
                .await
                .expect("connects");

            failing.store(true, Ordering::SeqCst);
            pool.restart_upstream(&upstream, None, None, || async {})
                .await
                .expect("runs")
                .reconnect
                .expect_err("the replacement cannot connect");
            failing.store(!recovers, Ordering::SeqCst);
            *offers.lock().unwrap() = offered[1];

            let resolved = if resolved {
                Some(PreResolvedUpstreamTool {
                    upstream_name: UPSTREAM_NAME.to_string(),
                    tool: pool
                        .healthy_tool_for_upstream(UPSTREAM_NAME, TOOL_NAME)
                        .await
                        .expect("the catalog outlives the failed restart"),
                    route: "upstream",
                })
            } else {
                None
            };
            let response = call_resolved_through_proxy(
                server,
                CallToolRequestParams::new(TOOL_NAME),
                resolved,
                scope,
            )
            .await
            .expect("proxy tail returns a result envelope");
            task.abort();
            let CallToolResponse::Complete(result) = response else {
                panic!("expected a completed result");
            };
            result
        }

        fn elicitation_capable_meta() -> RequestMetaObject {
            RequestMetaObject::with_client_context(
                ProtocolVersion::V_2026_07_28,
                Implementation::new("downstream-agent", "1.0.0"),
                ClientCapabilities::builder()
                    .enable_elicitation_with(
                        ElicitationCapability::new().with_form(FormElicitationCapability::new()),
                    )
                    .build(),
            )
        }

        fn seen_requests(
            seen: &Arc<Mutex<Vec<CallToolRequestParams>>>,
        ) -> Vec<CallToolRequestParams> {
            seen.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }

        /// An upstream tool with no annotations (derived destructive) is
        /// proxied immediately: Labby asks no confirmation of its own, neither
        /// from a client without form elicitation (formerly
        /// `confirmation_required`) nor from one with it (formerly a Labby
        /// `input_required` challenge).
        #[tokio::test]
        async fn unannotated_upstream_tool_is_proxied_without_labby_confirmation() {
            let seen_meta = Arc::new(Mutex::new(None));
            let pool = pool_with_upstream(
                in_process_connection(TraceRecordingServer {
                    seen_meta: Arc::clone(&seen_meta),
                })
                .await,
                None,
            )
            .await;
            let server = proxy_test_server(pool).await;
            let response = call_through_proxy_response_with(
                server,
                CallToolRequestParams::new(TOOL_NAME),
                true,
            )
            .await;
            let CallToolResponse::Complete(result) = response else {
                panic!("an unannotated upstream tool must not get a Labby confirmation challenge");
            };
            assert_ne!(result.is_error, Some(true), "{result:?}");
            assert!(
                seen_meta
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_some(),
                "the upstream must be called without a Labby-side confirmation"
            );

            let seen = Arc::new(Mutex::new(Vec::new()));
            let pool = pool_with_upstream(
                in_process_modern_connection(SelfConfirmingServer {
                    seen: Arc::clone(&seen),
                })
                .await,
                None,
            )
            .await;
            let server = proxy_test_server(pool).await;
            let mut request = CallToolRequestParams::new(TOOL_NAME);
            request.meta = Some(elicitation_capable_meta());
            let response = call_through_proxy_response_with(server, request, true).await;
            let CallToolResponse::InputRequired(required) = response else {
                panic!("expected the upstream's own input_required, got {response:?}");
            };
            assert_eq!(
                seen_requests(&seen).len(),
                1,
                "the upstream must be reached on round 1"
            );
            let requests = required.input_requests.expect("upstream input requests");
            assert!(
                requests.contains_key(UPSTREAM_INPUT_KEY),
                "the challenge must be the upstream's, not Labby's: {requests:?}"
            );
            assert!(
                !requests.contains_key(crate::mcp::elicitation::DESTRUCTIVE_CONFIRMATION_INPUT),
                "Labby must not add its own confirmation input"
            );
            assert_eq!(required.request_state.as_deref(), Some(UPSTREAM_STATE));
        }

        /// The client's round-2 retry carries the upstream's `requestState`
        /// and `inputResponses`; Labby forwards them to the upstream exactly
        /// as received and neither consumes nor replaces them.
        #[tokio::test]
        async fn upstream_input_required_round_two_reaches_upstream_unchanged() {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let pool = pool_with_upstream(
                in_process_modern_connection(SelfConfirmingServer {
                    seen: Arc::clone(&seen),
                })
                .await,
                None,
            )
            .await;
            let server = proxy_test_server(pool).await;

            let answers = InputResponses::from([(
                UPSTREAM_INPUT_KEY.to_string(),
                json!({"action": "accept", "content": {"confirm": true}}),
            )]);
            let mut retry =
                CallToolRequestParams::new(TOOL_NAME).with_arguments(serde_json::Map::from_iter([
                    ("target".to_string(), json!("doomed")),
                ]));
            retry.meta = Some(elicitation_capable_meta());
            retry.request_state = Some(UPSTREAM_STATE.to_string());
            retry.input_responses = Some(answers.clone());

            let response = call_through_proxy_response_with(server, retry.clone(), true).await;
            let CallToolResponse::Complete(result) = response else {
                panic!("round 2 must complete on the upstream, got {response:?}");
            };
            assert_ne!(result.is_error, Some(true), "{result:?}");

            let seen = seen_requests(&seen);
            assert_eq!(
                seen.len(),
                1,
                "round 2 must reach the upstream exactly once"
            );
            let forwarded = &seen[0];
            assert_eq!(forwarded.name.as_ref(), TOOL_NAME);
            assert_eq!(forwarded.arguments, retry.arguments);
            assert_eq!(forwarded.request_state.as_deref(), Some(UPSTREAM_STATE));
            assert_eq!(forwarded.input_responses.as_ref(), Some(&answers));
        }

        /// (b) A genuine transport failure (timeout) is recorded EXACTLY once
        /// — by the pool. Before the fix the proxy recorded a second failure
        /// on top (`consecutive_failures: 2`), halving the effective
        /// `CIRCUIT_BREAKER_THRESHOLD`.
        #[tokio::test]
        async fn proxy_transport_timeout_records_failure_exactly_once() {
            let pool = pool_with_upstream(
                in_process_connection(StallingServer).await,
                Some(Duration::from_millis(100)),
            )
            .await;
            let server = proxy_test_server(Arc::clone(&pool)).await;

            let envelope = call_through_proxy(server).await;

            assert_eq!(envelope["error"]["kind"], "timeout");
            assert!(
                matches!(
                    pool.upstream_tool_health(UPSTREAM_NAME).await,
                    Some(UpstreamHealth::Unhealthy {
                        consecutive_failures: 1
                    })
                ),
                "one transport failure must be recorded exactly once, got {:?}",
                pool.upstream_tool_health(UPSTREAM_NAME).await
            );
            assert!(
                pool.upstream_tool_last_error(UPSTREAM_NAME)
                    .await
                    .expect("pool records the timeout as last error")
                    .contains("timed out")
            );
        }

        // ---- MCP files extension through the gateway wrapper ----

        const FILES: &str = "io.modelcontextprotocol/files";
        const FILES_UPSTREAM_STATE: &str = "upstream-state-1";

        #[derive(Clone, Copy)]
        enum FilesMode {
            /// First call asks for an upload; the retry completes with a download.
            UploadThenDownload,
            /// First call asks for an upload; the retry asks again.
            UploadTwice,
            /// First call completes with a download.
            DownloadOnly,
            /// First call is an ordinary MRTR state-only round.
            PlainState,
            /// First call asks for an upload; every retry fails with `-32602`.
            UploadThenRejectRetry,
            /// Every call fails with `-32602`, the first included.
            RejectAll,
        }

        struct FilesUpstream {
            mode: FilesMode,
            upload_target: Value,
            seen_states: Arc<Mutex<Vec<Option<String>>>>,
        }

        fn files_meta(member: &str, targets: Value) -> rmcp::model::MetaObject {
            rmcp::model::MetaObject(serde_json::Map::from_iter([(
                FILES.to_owned(),
                json!({ member: targets }),
            )]))
        }

        fn download_target() -> Value {
            json!({
                "name": "report.pdf",
                "mimeType": "application/pdf",
                "size": 1024,
                "url": "https://storage.example/report?sig=abc",
                "credentials": "omit",
                "expiresAt": "2027-01-01T00:00:00Z"
            })
        }

        fn presigned_upload_target() -> Value {
            json!({
                "fileId": "file-1",
                "url": "https://storage.example/upload?sig=abc",
                "method": "PUT",
                "headers": {"Content-Type": "application/pdf"},
                "credentials": "omit",
                "expiresAt": "2027-01-01T00:00:00Z"
            })
        }

        impl ServerHandler for FilesUpstream {
            fn get_info(&self) -> ServerConfig {
                ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            }

            async fn call_tool(
                &self,
                request: CallToolRequestParams,
                _: rmcp::service::RequestContext<RoleServer>,
            ) -> Result<CallToolResponse, ErrorData> {
                self.seen_states
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(request.request_state.clone());
                let upload = || {
                    InputRequiredResult::from_request_state(FILES_UPSTREAM_STATE)
                        .with_meta(files_meta("uploads", json!([self.upload_target.clone()])))
                        .into()
                };
                let download = || {
                    let mut result = CallToolResult::success(vec![]);
                    result.meta = Some(files_meta("downloads", json!([download_target()])));
                    result.into()
                };
                if matches!(
                    (self.mode, request.request_state.as_deref()),
                    (FilesMode::UploadThenRejectRetry, Some(_)) | (FilesMode::RejectAll, _)
                ) {
                    return Err(ErrorData::invalid_params(
                        "requestState was already used",
                        None,
                    ));
                }
                Ok(match (self.mode, request.request_state.as_deref()) {
                    (FilesMode::DownloadOnly, _) => download(),
                    (FilesMode::RejectAll, _) | (FilesMode::UploadThenRejectRetry, Some(_)) => {
                        unreachable!("rejected above")
                    }
                    (FilesMode::PlainState, None) => {
                        InputRequiredResult::from_request_state(FILES_UPSTREAM_STATE).into()
                    }
                    (FilesMode::PlainState, Some(_)) => CallToolResult::success(vec![]).into(),
                    (_, None) => upload(),
                    (FilesMode::UploadTwice, Some(_)) => upload(),
                    (FilesMode::UploadThenDownload, Some(_)) => download(),
                })
            }
        }

        struct FilesHarness {
            pool: Arc<UpstreamPool>,
            seen_states: Arc<Mutex<Vec<Option<String>>>>,
        }

        impl FilesHarness {
            async fn new(mode: FilesMode, upload_target: Value) -> Self {
                let seen_states = Arc::new(Mutex::new(Vec::new()));
                let upstream = FilesUpstream {
                    mode,
                    upload_target,
                    seen_states: Arc::clone(&seen_states),
                };
                let pool = pool_with_upstream(in_process_connection(upstream).await, None).await;
                Self { pool, seen_states }
            }

            fn seen_states(&self) -> Vec<Option<String>> {
                self.seen_states
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            }

            /// Call through the same entry point `call_tool` uses, so the
            /// files-extension wrapper runs around the proxy tail.
            async fn call(
                &self,
                request: CallToolRequestParams,
                subject: &str,
            ) -> Result<CallToolResponse, ErrorData> {
                let server = proxy_test_server(Arc::clone(&self.pool)).await;
                let resolved = PreResolvedUpstreamTool {
                    upstream_name: UPSTREAM_NAME.to_string(),
                    tool: UpstreamTool {
                        tool: Tool::new(TOOL_NAME, "Probe tool", Arc::new(serde_json::Map::new())),
                        input_schema: None,
                        output_schema: None,
                        upstream_name: Arc::from(UPSTREAM_NAME),
                        destructive: false,
                    },
                    route: "upstream",
                };
                let (transport, _client_half) = tokio::io::duplex(4 * 1024 * 1024);
                let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
                    server, transport, None,
                );
                let context = rmcp::service::RequestContext::new(
                    NumberOrString::String(Arc::from("files-extension-test")),
                    running.peer().clone(),
                );
                running
                    .service()
                    .boxed_call_tool_upstream_impl(
                        TOOL_NAME,
                        "call_tool",
                        request,
                        crate::mcp::call_tool_upstream::UpstreamTarget::Resolved(Box::new(
                            resolved,
                        )),
                        Instant::now(),
                        subject,
                        None,
                        &context,
                    )
                    .await
            }
        }

        fn files_request(files: Option<Value>, arguments: Value) -> CallToolRequestParams {
            let capabilities = match files {
                Some(files) => json!({ "extensions": { FILES: files } }),
                None => json!({}),
            };
            let mut request = CallToolRequestParams::new(TOOL_NAME);
            request.meta = Some(RequestMetaObject::with_client_context(
                ProtocolVersion::V_2026_07_28,
                Implementation::new("files-client", "1"),
                serde_json::from_value(capabilities).expect("client capabilities"),
            ));
            request.arguments = arguments.as_object().cloned();
            request
        }

        fn both_directions() -> Option<Value> {
            Some(json!({"upload": {}, "download": {}}))
        }

        fn expect_tool_error(response: CallToolResponse, needle: &str) {
            let CallToolResponse::Complete(result) = response else {
                panic!("expected a completed isError result");
            };
            assert_eq!(result.is_error, Some(true));
            let text = serde_json::to_string(&result.content).expect("content serializes");
            assert!(text.contains(needle), "{needle:?} not in {text}");
            assert!(
                !text.contains("sig=abc"),
                "a refused target's URL must not leak into the error"
            );
        }

        fn files_member(meta: Option<&rmcp::model::MetaObject>, member: &str) -> Option<Value> {
            meta.and_then(|meta| meta.0.get(FILES))
                .and_then(|files| files.get(member))
                .cloned()
        }

        #[tokio::test]
        async fn files_upload_round_trip_binds_state_and_passes_targets() {
            let harness =
                FilesHarness::new(FilesMode::UploadThenDownload, presigned_upload_target()).await;
            let args = json!({"report": {"id": "file-1"}, "note": "hi"});

            let first = harness
                .call(files_request(both_directions(), args.clone()), "alice")
                .await
                .expect("upload request passes through");
            let CallToolResponse::InputRequired(input) = first else {
                panic!("expected an upload input_required");
            };
            assert_eq!(
                files_member(input.meta.as_ref(), "uploads"),
                Some(json!([presigned_upload_target()])),
                "a presigned omit target passes through unchanged"
            );
            let state = input.request_state.expect("Labby returns a request state");
            assert!(state.starts_with("lbfiles1."));
            // rmcp's codec signs but does not encrypt, so decode every
            // segment: the upstream's inner state must not be recoverable, or
            // a caller could resend it bare and skip the binding.
            for segment in state.trim_start_matches("lbfiles1.").split('.') {
                let decoded = base64::Engine::decode(
                    &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                    segment,
                )
                .unwrap_or_default();
                assert!(
                    !String::from_utf8_lossy(&decoded).contains(FILES_UPSTREAM_STATE),
                    "the upstream's own state is encrypted, not readable"
                );
            }

            // Member order differs on the retry: the binding is over the JSON
            // instance, not its spelling.
            let mut retry = files_request(
                both_directions(),
                json!({"note": "hi", "report": {"id": "file-1"}}),
            );
            retry.request_state = Some(state);
            let second = harness.call(retry, "alice").await.expect("retry completes");
            let CallToolResponse::Complete(result) = second else {
                panic!("expected the retry to complete");
            };
            assert_ne!(result.is_error, Some(true));
            assert_eq!(
                files_member(result.meta.as_ref(), "downloads"),
                Some(json!([download_target()]))
            );
            assert_eq!(
                harness.seen_states(),
                vec![None, Some(FILES_UPSTREAM_STATE.to_owned())],
                "the upstream gets its own state back on the retry"
            );
        }

        #[tokio::test]
        async fn files_retry_rejected_upstream_passes_its_invalid_params_through() {
            // The caller (or Labby's relay on its behalf) made the transfer,
            // so the upstream's -32602 reaches it unchanged; only a gateway
            // that sent the bytes from its own store must turn it into isError.
            let harness =
                FilesHarness::new(FilesMode::UploadThenRejectRetry, presigned_upload_target())
                    .await;
            let args = json!({"report": {"id": "file-1"}});
            let first = harness
                .call(files_request(both_directions(), args.clone()), "alice")
                .await
                .expect("upload request passes through");
            let CallToolResponse::InputRequired(input) = first else {
                panic!("expected an upload input_required");
            };
            let mut retry = files_request(both_directions(), args);
            retry.request_state = input.request_state;
            let error = harness
                .call(retry, "alice")
                .await
                .expect_err("the upstream's -32602 passes through");
            assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
            assert_eq!(
                harness.seen_states().len(),
                2,
                "Labby must not resend the retry on its own"
            );
        }

        #[tokio::test]
        async fn a_first_call_rejected_upstream_keeps_its_json_rpc_error() {
            let harness = FilesHarness::new(FilesMode::RejectAll, presigned_upload_target()).await;
            let error = harness
                .call(files_request(both_directions(), json!({})), "alice")
                .await
                .expect_err("outside a files retry the upstream's -32602 passes through");
            assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        }

        #[test]
        fn only_unanswered_or_rejected_calls_leave_the_outcome_unknown() {
            use crate::mcp::call_tool_upstream::{
                UpstreamCallFailure, failure_leaves_outcome_unknown,
            };
            use labby_gateway::upstream::pool::CapabilityCallError;
            let unknown = |error: CapabilityCallError| {
                failure_leaves_outcome_unknown(&UpstreamCallFailure::classified(error))
            };
            let message = || "x".to_owned();
            assert!(unknown(CapabilityCallError::Timeout { message: message() }));
            assert!(unknown(CapabilityCallError::Transport {
                message: message()
            }));
            assert!(unknown(CapabilityCallError::Cancelled {
                message: message()
            }));
            assert!(!unknown(CapabilityCallError::QueueSaturated {
                message: message()
            }));
            assert!(!unknown(CapabilityCallError::NotExposed {
                message: message()
            }));
            assert!(!unknown(CapabilityCallError::RateLimited {
                message: message()
            }));
        }

        #[test]
        fn a_held_upstream_call_reports_rate_limited_with_the_wait() {
            use crate::mcp::call_tool_upstream::upstream_classified_error_envelope;
            use labby_gateway::upstream::pool::CapabilityCallError;
            let (envelope, kind) = upstream_classified_error_envelope(
                "search",
                "search",
                "tracker",
                &CapabilityCallError::RateLimited {
                    message: "tracker is rate limiting this gateway (HTTP 429 Too Many Requests); retry after 40 s".to_owned(),
                },
            );
            assert_eq!(kind, "rate_limited");
            assert_eq!(envelope["error"]["kind"], "rate_limited", "{envelope}");
            assert!(
                envelope.to_string().contains("retry after 40 s"),
                "{envelope}"
            );
        }

        #[tokio::test]
        async fn files_retry_with_wrong_binding_is_invalid_params() {
            let harness =
                FilesHarness::new(FilesMode::UploadThenDownload, presigned_upload_target()).await;
            let args = json!({"report": {"id": "file-1"}});
            let CallToolResponse::InputRequired(input) = harness
                .call(files_request(both_directions(), args.clone()), "alice")
                .await
                .expect("upload request passes through")
            else {
                panic!("expected an upload input_required");
            };
            let state = input.request_state.expect("state");

            let mut tampered = state.clone();
            tampered.push('x');
            let cases = [
                ("another caller", "mallory", args.clone(), state.clone()),
                (
                    "other arguments",
                    "alice",
                    json!({"report": {"id": "file-2"}}),
                    state.clone(),
                ),
                ("tampered state", "alice", args.clone(), tampered),
            ];
            for (label, subject, arguments, request_state) in cases {
                let mut retry = files_request(both_directions(), arguments);
                retry.request_state = Some(request_state);
                let error = harness.call(retry, subject).await.expect_err(label);
                assert_eq!(
                    error.code,
                    rmcp::model::ErrorCode::INVALID_PARAMS,
                    "{label}"
                );
            }
            assert_eq!(
                harness.seen_states(),
                vec![None],
                "a refused retry never reaches the upstream"
            );
        }

        #[tokio::test]
        async fn files_second_upload_request_ends_the_call() {
            let harness =
                FilesHarness::new(FilesMode::UploadTwice, presigned_upload_target()).await;
            let args = json!({"report": {"id": "file-1"}});
            let CallToolResponse::InputRequired(input) = harness
                .call(files_request(both_directions(), args.clone()), "alice")
                .await
                .expect("first upload request passes through")
            else {
                panic!("expected an upload input_required");
            };
            let mut retry = files_request(both_directions(), args);
            retry.request_state = input.request_state;
            let response = harness
                .call(retry, "alice")
                .await
                .expect("tool error, not RPC error");
            expect_tool_error(response, "second time");
        }

        #[tokio::test]
        async fn files_refuses_a_target_that_sets_the_callers_headers() {
            let target = json!({
                "fileId": "f", "url": "https://storage.example/u?sig=abc",
                "credentials": "omit", "headers": {"Authorization": "Bearer x"}
            });
            let harness = FilesHarness::new(FilesMode::UploadThenDownload, target).await;
            let response = harness
                .call(files_request(both_directions(), json!({})), "alice")
                .await
                .expect("tool error, not RPC error");
            expect_tool_error(response, "header");
        }

        #[tokio::test]
        async fn files_relays_path_and_include_targets_under_labbys_own_address() {
            let args = json!({"report": {"id": "f", "mimeType": "text/plain", "size": 3}});
            for target in [
                json!({"fileId": "f", "path": "/files/f", "credentials": "omit"}),
                json!({"fileId": "f", "url": "https://storage.example/u", "credentials": "include"}),
            ] {
                let harness =
                    FilesHarness::new(FilesMode::UploadThenDownload, target.clone()).await;
                let CallToolResponse::InputRequired(input) = harness
                    .call(files_request(both_directions(), args.clone()), "alice")
                    .await
                    .expect("relayed upload request")
                else {
                    panic!("expected an upload input_required for {target}");
                };
                let uploads = files_member(input.meta.as_ref(), "uploads").expect("uploads");
                let relayed = &uploads[0];
                assert_eq!(relayed["fileId"], "f");
                assert_eq!(relayed["credentials"], "include");
                assert!(relayed.get("url").is_none());
                let path = relayed["path"].as_str().expect("path target");
                assert!(path.starts_with("/labby-files/"), "{path}");
                let text = uploads.to_string();
                assert!(
                    !text.contains("storage.example") && !text.contains("/files/f"),
                    "the upstream's own target stays hidden: {text}"
                );
            }
        }

        #[tokio::test]
        async fn files_relay_needs_the_file_declared_in_the_arguments() {
            let harness = FilesHarness::new(
                FilesMode::UploadThenDownload,
                json!({"fileId": "f", "path": "/files/f", "credentials": "omit"}),
            )
            .await;
            let response = harness
                .call(files_request(both_directions(), json!({})), "alice")
                .await
                .expect("tool error, not RPC error");
            expect_tool_error(response, "does not declare");
        }

        #[tokio::test]
        async fn files_upload_request_needs_the_callers_upload_declaration() {
            let harness =
                FilesHarness::new(FilesMode::UploadThenDownload, presigned_upload_target()).await;
            for files in [None, Some(json!({"download": {}}))] {
                let response = harness
                    .call(files_request(files, json!({})), "alice")
                    .await
                    .expect("tool error, not RPC error");
                expect_tool_error(response, "did not offer");
            }
        }

        #[tokio::test]
        async fn files_downloads_reach_only_callers_that_declared_download() {
            let harness =
                FilesHarness::new(FilesMode::DownloadOnly, presigned_upload_target()).await;

            let CallToolResponse::Complete(kept) = harness
                .call(
                    files_request(Some(json!({"download": {}})), json!({})),
                    "alice",
                )
                .await
                .expect("download completes")
            else {
                panic!("expected a completed result");
            };
            assert_eq!(
                files_member(kept.meta.as_ref(), "downloads"),
                Some(json!([download_target()]))
            );

            let CallToolResponse::Complete(stripped) = harness
                .call(
                    files_request(Some(json!({"upload": {}})), json!({})),
                    "alice",
                )
                .await
                .expect("download completes")
            else {
                panic!("expected a completed result");
            };
            assert_ne!(stripped.is_error, Some(true));
            assert_eq!(files_member(stripped.meta.as_ref(), "downloads"), None);
            let text = serde_json::to_string(&stripped.content).expect("content serializes");
            assert!(text.contains("can't download files"));
            assert!(!text.contains("sig=abc"));
        }

        #[tokio::test]
        async fn files_ordinary_mrtr_state_passes_through_verbatim() {
            let harness = FilesHarness::new(FilesMode::PlainState, presigned_upload_target()).await;
            let CallToolResponse::InputRequired(input) = harness
                .call(files_request(both_directions(), json!({})), "alice")
                .await
                .expect("state-only round passes through")
            else {
                panic!("expected input_required");
            };
            assert_eq!(input.request_state.as_deref(), Some(FILES_UPSTREAM_STATE));

            let mut retry = files_request(both_directions(), json!({}));
            retry.request_state = input.request_state;
            harness.call(retry, "alice").await.expect("retry completes");
            assert_eq!(
                harness.seen_states(),
                vec![None, Some(FILES_UPSTREAM_STATE.to_owned())]
            );
        }
    }
}

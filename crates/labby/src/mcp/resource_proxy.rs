//! `read_resource` proxy branch bodies: gateway-synthetic, upstream,
//! and subject-scoped resource proxying.
//!
//! Extracted from `server.rs` (bead `lab-kvji.24.1.3`) as inherent
//! `impl LabMcpServer` methods. `read_resource_impl` in
//! `handlers_resources.rs` keeps the prefix-dispatch skeleton and the
//! local `lab://catalog` / `lab://<svc>/actions` branch; these helpers
//! own each proxy branch.
//!
//! Seam discipline (Revision 2 finding #4): the resolved `pool`,
//! `oauth_subject`, and `config` are threaded in from the caller's
//! guards so the three-branch ordering and per-branch side effects
//! (structured logging + `pool.read_upstream_resource` ordering — no
//! circuit-breaker `record_*`) are byte-identical to the original.

use std::sync::Arc;
use std::time::Instant;

use rmcp::ErrorData;
use rmcp::RoleServer;
use rmcp::model::{
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, ResourceContents,
};
use rmcp::service::RequestContext;

use crate::config::UpstreamConfig;
use crate::dispatch::upstream::pool::{
    CapabilityCallError, UpstreamPool, redact_resource_uri_for_logging,
};
use crate::mcp::context::{
    auth_context_from_extensions, forwardable_client_capabilities,
    oauth_upstream_subject_for_request, redacted_oauth_subject_label,
};
use crate::mcp::logging::{DispatchLogOutcome, LoggingLevel};
use crate::mcp::resource_errors::{
    classify_fetch_failure as classify_resource_fetch_failure,
    fetch_classified as resource_fetch_classified,
};
use crate::mcp::server::LabMcpServer;

/// The client-facing error for a failed upstream `resources/read`.
///
/// The upstream's own JSON-RPC error goes back with its code, message and
/// data. A not-found from the upstream (`-32002`, or the 2026-07-28 `-32602`
/// shape) is re-expressed as `-32002` with the upstream message and data, so
/// rmcp answers each session with the code its protocol version expects.
/// Labby's own failures (exposure denial, timeout, queue, size, cancellation,
/// transport) keep Labby's envelopes.
fn classified_resource_fetch_error(
    uri: &str,
    error: &CapabilityCallError,
) -> (
    LoggingLevel,
    &'static str,
    std::borrow::Cow<'static, str>,
    ErrorData,
) {
    let (kind, summary) = classify_resource_fetch_failure(error);
    if let Some(upstream) = crate::mcp::upstream::upstream_rpc_error(error) {
        let upstream = if kind == "not_found" {
            crate::mcp::resource_errors::as_resource_not_found(upstream)
        } else {
            upstream
        };
        return (LoggingLevel::Warning, kind, summary, upstream);
    }
    if kind == "not_found" {
        return (
            LoggingLevel::Warning,
            kind,
            summary,
            crate::mcp::resource_errors::unknown(uri, false),
        );
    }
    let level = match kind {
        "cancelled" | "response_too_large" => LoggingLevel::Warning,
        _ => LoggingLevel::Error,
    };
    let rendered = resource_fetch_classified(uri, kind, &summary);
    (level, kind, summary, rendered)
}

impl LabMcpServer {
    /// Warm only regular resource upstreams before taking a listing snapshot.
    /// Relay and OAuth peers are separate and must not become global discovery.
    pub(crate) async fn ensure_resource_upstreams_ready(&self, pool: &Arc<UpstreamPool>) {
        let Some(manager) = &self.gateway_manager else {
            return;
        };
        manager
            .ensure_resource_upstreams_ready(pool, self.route_scope.allowed_upstreams())
            .await;
    }

    /// The same for an answer to the linked Labbys in VIA.
    pub(crate) async fn ensure_resource_upstreams_ready_for(
        &self,
        pool: &Arc<UpstreamPool>,
        via: &[String],
    ) {
        if via.is_empty() {
            return self.ensure_resource_upstreams_ready(pool).await;
        }
        let allowed = self.route_scope.allowed_upstreams();
        let (here, links) = pool.split_links(allowed, via).await;
        if let Some(manager) = &self.gateway_manager {
            manager
                .ensure_resource_upstreams_ready(pool, Some(&here))
                .await;
        }
        pool.ensure_resource_snapshots_allowed(Some(&links)).await;
    }

    /// The caller of a document that only administrators read. Their right to
    /// read it is the caller's to check.
    pub(crate) fn operator_caller(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> labby_codemode::CodeModeCaller {
        let auth = auth_context_from_extensions(&context.extensions);
        if auth.is_none() {
            labby_codemode::CodeModeCaller::TrustedLocal
        } else {
            labby_codemode::CodeModeCaller::Scoped {
                host_context: Default::default(),
                sub: self.request_subject(context).map(str::to_owned),
                capabilities: labby_codemode::CodeModeCallerCapabilities {
                    can_read: true,
                    can_execute: true,
                    can_use_snippets: true,
                    is_admin: true,
                },
            }
        }
    }

    /// What this caller sees of the connected servers.
    pub(crate) async fn gateway_document_scope(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> crate::dispatch::gateway::GatewayEnrichmentScope {
        let auth = auth_context_from_extensions(&context.extensions);
        crate::dispatch::gateway::GatewayEnrichmentScope {
            route_visible_upstreams: self
                .route_upstreams_with_valid_team_credential()
                .await
                .or_else(|| self.route_scope.allowed_upstreams().cloned()),
            oauth_subject: self
                .route_oauth_subject(oauth_upstream_subject_for_request(
                    auth,
                    self.request_subject(context),
                ))
                .map(std::borrow::Cow::into_owned),
        }
    }

    /// Gateway-synthetic resource branch (`lab://gateway/...`). Returns
    /// unconditionally; the caller invokes this only when the URI prefix
    /// matches.
    pub(crate) async fn read_gateway_resource_impl(
        &self,
        uri: &str,
        subject: &str,
        start: Instant,
        context: &RequestContext<RoleServer>,
    ) -> Result<ReadResourceResult, ErrorData> {
        tracing::debug!(
            surface = "mcp",
            service = "labby",
            action = "read_resource",
            subject,
            resource_uri = redact_resource_uri_for_logging(&uri),
            route = "gateway",
            "dispatch route selected"
        );
        let Some(manager) = &self.gateway_manager else {
            let elapsed_ms = start.elapsed().as_millis();
            tracing::warn!(
                surface = "mcp",
                service = "labby",
                action = "read_resource",
                subject,
                resource_uri = redact_resource_uri_for_logging(&uri),
                route = "gateway",
                elapsed_ms,
                kind = "unavailable",
                "upstream pool not configured"
            );
            self.trace_dispatch_outcome(
                context,
                "lab",
                "read_resource",
                elapsed_ms,
                DispatchLogOutcome::Failure {
                    level: LoggingLevel::Warning,
                    kind: "unavailable".into(),
                },
            );
            return Err(crate::mcp::resource_errors::unknown(uri, false));
        };

        let auth = auth_context_from_extensions(&context.extensions);
        if matches!(
            uri,
            "lab://gateway/status" | "lab://gateway/limits" | "lab://capabilities"
        ) {
            if !self.route_scope.is_root()
                || !crate::mcp::handlers_resources::admin_app_resources_visible(auth)
            {
                return Err(ErrorData::invalid_params(
                    "operator resource requires unscoped admin access",
                    None,
                ));
            }
            let caller = self.operator_caller(context);
            let value = manager
                .read_code_mode_operator_resource(
                    uri,
                    &caller,
                    &labby_codemode::ToolScope::default(),
                )
                .await
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
            return serde_json::from_value(value).map_err(|_| {
                ErrorData::internal_error("cannot serialize operator resource", None)
            });
        }
        let scope = self.gateway_document_scope(context).await;
        let json = if uri == "lab://gateway/servers" {
            manager
                .gateway_servers_doc_scoped(&scope)
                .await
                .map(|servers| {
                    manager.observe_operator_document(uri, &scope, &servers);
                    Some(servers)
                })
        } else if let Some(name) = uri
            .strip_prefix("lab://gateway/")
            .and_then(|rest| rest.strip_suffix("/schema"))
            .filter(|name| !name.is_empty() && !name.contains('/'))
        {
            manager
                .gateway_server_schema_scoped(name, &scope)
                .await
                .map(Some)
        } else {
            Ok(None)
        };
        let json = match json {
            Ok(json) => json,
            Err(error) if matches!(error.kind(), "not_found" | "unknown_upstream") => None,
            Err(error) => {
                let elapsed_ms = start.elapsed().as_millis();
                let error_kind = error.kind();
                tracing::warn!(
                    surface = "mcp",
                    service = "labby",
                    action = "read_resource",
                    subject,
                    resource_uri = redact_resource_uri_for_logging(&uri),
                    route = "gateway",
                    elapsed_ms,
                    kind = error_kind,
                    error = %error,
                    "synthetic gateway resource discovery failed"
                );
                self.trace_dispatch_outcome(
                    context,
                    "lab",
                    "read_resource",
                    elapsed_ms,
                    DispatchLogOutcome::Failure {
                        level: LoggingLevel::Warning,
                        kind: error_kind.to_owned().into(),
                    },
                );
                return Err(resource_fetch_classified(uri, error_kind, "lookup failed"));
            }
        };

        let elapsed_ms = start.elapsed().as_millis();
        match json {
            Some(value) => {
                let text = match serde_json::to_string_pretty(&value) {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::error!(
                            surface = "mcp",
                            service = "labby",
                            action = "read_resource",
                            resource_uri = redact_resource_uri_for_logging(&uri),
                            error = %e,
                            "failed to serialize synthetic gateway resource"
                        );
                        return Err(ErrorData::internal_error(
                            format!("failed to serialize resource: {e}"),
                            None,
                        ));
                    }
                };
                tracing::info!(
                    surface = "mcp",
                    service = "labby",
                    action = "read_resource",
                    subject,
                    resource_uri = redact_resource_uri_for_logging(&uri),
                    route = "gateway",
                    elapsed_ms,
                    "synthetic resource ok"
                );
                self.trace_dispatch_outcome(
                    context,
                    "lab",
                    "read_resource",
                    elapsed_ms,
                    DispatchLogOutcome::Success,
                );
                Ok(ReadResourceResult::new(vec![
                    ResourceContents::text(text, uri.to_string())
                        .with_mime_type("application/json"),
                ]))
            }
            None => {
                tracing::warn!(
                    surface = "mcp",
                    service = "labby",
                    action = "read_resource",
                    subject,
                    resource_uri = redact_resource_uri_for_logging(&uri),
                    route = "gateway",
                    elapsed_ms,
                    kind = "not_found",
                    "synthetic resource not found"
                );
                self.trace_dispatch_outcome(
                    context,
                    "lab",
                    "read_resource",
                    elapsed_ms,
                    DispatchLogOutcome::Failure {
                        level: LoggingLevel::Warning,
                        kind: "not_found".into(),
                    },
                );
                Err(crate::mcp::resource_errors::unknown(uri, false))
            }
        }
    }

    /// Upstream resource proxy branch (`lab://upstream/...`). The caller
    /// passes the already-resolved `pool` and invokes this only when the
    /// pool is present and the URI prefix matches.
    pub(crate) async fn read_upstream_resource_impl(
        &self,
        pool: &Arc<UpstreamPool>,
        request: ReadResourceRequestParams,
        subject: &str,
        start: Instant,
        context: &RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let uri = request.uri.clone();
        tracing::debug!(
            surface = "mcp",
            service = "labby",
            action = "read_resource",
            resource_uri = redact_resource_uri_for_logging(&uri),
            route = "upstream",
            "dispatch route selected"
        );
        let upstream_name = uri
            .strip_prefix("lab://upstream/")
            .and_then(|rest| rest.split('/').next())
            .unwrap_or("unknown")
            .to_string();
        // Enforce the route on the direct read, not only on listing: a caller
        // that knows or guesses a URI must not reach an upstream outside its
        // route. Both the relay and pooled branches sit behind this gate. An
        // out-of-route upstream reads as an unknown resource (no existence
        // leak); a Team credential that cannot be validated is reported as
        // `forbidden`, like the same condition on upstream tool calls.
        let route_allows = self.route_scope.allows_upstream(&upstream_name);
        if route_allows && !self.route_team_credential_valid(&upstream_name).await {
            let elapsed_ms = start.elapsed().as_millis();
            tracing::warn!(
                surface = "mcp",
                service = "labby",
                action = "read_resource",
                upstream = %upstream_name,
                resource_uri = redact_resource_uri_for_logging(&uri),
                elapsed_ms,
                kind = "credential_unavailable",
                "upstream resource read denied: route Team credential is unavailable"
            );
            self.trace_dispatch_outcome(
                context,
                "lab",
                "read_resource",
                elapsed_ms,
                DispatchLogOutcome::Failure {
                    level: LoggingLevel::Warning,
                    kind: "forbidden".into(),
                },
            );
            return Err(crate::mcp::resource_errors::forbidden(
                &uri,
                "Gateway credential is unavailable",
                &[],
            ));
        }
        let capabilities = forwardable_client_capabilities(request.meta.as_ref());
        let relay_config = match &self.gateway_manager {
            Some(manager) => manager
                .upstream_config(&upstream_name)
                .await
                // A tools-only (`proxy_resources = false`) or disabled
                // upstream must not become readable by URI through the
                // relay; the pooled branch already refuses both.
                .filter(UpstreamConfig::serves_resources)
                .filter(crate::mcp::context::upstream_uses_capability_relay),
            None => None,
        };
        let result = if !route_allows {
            None
        } else {
            match relay_config {
                Some(config) => {
                    pool.read_resource_relayed_typed(
                        &config,
                        None,
                        request,
                        context.peer.clone(),
                        context.id.clone(),
                        context.ct.clone(),
                        self.relay_session_id,
                        capabilities,
                        self.request_subject(context),
                    )
                    .await
                }
                _ => tokio::select! {
                    biased;
                    () = context.ct.cancelled() => Some(Err(CapabilityCallError::Cancelled {
                        message: "downstream resource read cancelled".into(),
                    })),
                    result = pool.read_upstream_resource_request_allowed_typed(
                        request,
                        self.route_scope.allowed_upstreams(),
                    ) => result.map(|outcome| outcome.map(Into::into)),
                },
            }
        };
        match result {
            Some(Ok(result)) => {
                let elapsed_ms = start.elapsed().as_millis();
                let upstream = uri
                    .strip_prefix("lab://upstream/")
                    .and_then(|rest| rest.split('/').next())
                    .unwrap_or("unknown");
                tracing::info!(
                    surface = "mcp",
                    service = "labby",
                    action = "read_resource",
                    subject,
                    upstream,
                    resource_uri = redact_resource_uri_for_logging(&uri),
                    elapsed_ms,
                    "resource proxy ok"
                );
                self.trace_dispatch_outcome(
                    context,
                    "lab",
                    "read_resource",
                    elapsed_ms,
                    DispatchLogOutcome::Success,
                );
                Ok(result)
            }
            Some(Err(message)) => {
                let elapsed_ms = start.elapsed().as_millis();
                let (level, kind, summary, error) = classified_resource_fetch_error(&uri, &message);
                let upstream = uri
                    .strip_prefix("lab://upstream/")
                    .and_then(|rest| rest.split('/').next())
                    .unwrap_or("unknown");
                tracing::warn!(
                    surface = "mcp",
                    service = "labby",
                    action = "read_resource",
                    upstream,
                    resource_uri = redact_resource_uri_for_logging(&uri),
                    elapsed_ms,
                    kind,
                    failure_summary = summary.as_ref(),
                    "resource proxy failed"
                );
                self.trace_dispatch_outcome(
                    context,
                    "lab",
                    "read_resource",
                    elapsed_ms,
                    DispatchLogOutcome::Failure {
                        level,
                        kind: kind.into(),
                    },
                );
                Err(error)
            }
            None => {
                let elapsed_ms = start.elapsed().as_millis();
                let upstream = uri
                    .strip_prefix("lab://upstream/")
                    .and_then(|rest| rest.split('/').next())
                    .unwrap_or("unknown");
                if route_allows {
                    tracing::warn!(
                        surface = "mcp",
                        service = "labby",
                        action = "read_resource",
                        upstream,
                        resource_uri = redact_resource_uri_for_logging(&uri),
                        elapsed_ms,
                        kind = "not_found",
                        "upstream not connected for resource"
                    );
                } else {
                    tracing::info!(
                        surface = "mcp",
                        service = "labby",
                        action = "read_resource",
                        upstream,
                        resource_uri = redact_resource_uri_for_logging(&uri),
                        elapsed_ms,
                        kind = "route_scope_denied",
                        "upstream resource read outside the caller's route reported as not found"
                    );
                }
                self.trace_dispatch_outcome(
                    context,
                    "lab",
                    "read_resource",
                    elapsed_ms,
                    DispatchLogOutcome::Failure {
                        level: LoggingLevel::Warning,
                        kind: "not_found".into(),
                    },
                );
                Err(crate::mcp::resource_errors::unknown(&uri, false))
            }
        }
    }

    /// Upstream MCP Apps (mcp-ui) widget resource branch (`ui://<upstream>/…`).
    ///
    /// These are native `ui://` resources owned by an upstream peer (referenced
    /// by a tool result's `_meta.ui.resourceUri`). The caller invokes this only
    /// for non-local `ui://` URIs — `ui://lab/code-mode/*` stays on the local
    /// Code Mode app handler. Reverse-lookup + forwarding lives in the pool;
    /// this method stays envelope-only.
    /// The route's upstreams whose Team credential validates, or `None` when
    /// the route is not Team-bound and its allowlist applies unchanged.
    async fn route_upstreams_with_valid_team_credential(
        &self,
    ) -> Option<std::collections::BTreeSet<String>> {
        self.route_scope.team_credential_subject()?;
        let upstreams = self.route_scope.allowed_upstreams()?;
        let mut valid = std::collections::BTreeSet::new();
        for upstream in upstreams {
            if self.route_team_credential_valid(upstream).await {
                valid.insert(upstream.clone());
            }
        }
        Some(valid)
    }

    pub(crate) async fn read_upstream_ui_resource_impl(
        &self,
        pool: &Arc<UpstreamPool>,
        request: ReadResourceRequestParams,
        only: Option<&str>,
        subject: &str,
        start: Instant,
        context: &RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let uri = request.uri.clone();
        let on_route = |allowed: Option<&std::collections::BTreeSet<String>>| match only {
            Some(only) => Some(
                std::iter::once(only.to_owned())
                    .filter(|only| allowed.is_none_or(|allowed| allowed.contains(only)))
                    .collect(),
            ),
            None => allowed.cloned(),
        };
        let auth = auth_context_from_extensions(&context.extensions);
        let oauth_subject = self.route_oauth_subject(oauth_upstream_subject_for_request(
            auth,
            self.request_subject(context),
        ));
        if let Some(oauth_subject) = oauth_subject.as_ref() {
            let configs = self.route_scoped_oauth_upstream_configs().await;
            match pool
                .cached_subject_scoped_ui_resource_owner(
                    &configs,
                    oauth_subject.as_ref(),
                    &uri,
                    on_route(self.route_scope.allowed_upstreams()).as_ref(),
                )
                .await
            {
                Ok(Some(config)) => {
                    tracing::debug!(
                        surface = "mcp",
                        service = "labby",
                        action = "read_resource",
                        resource_uri = redact_resource_uri_for_logging(&uri),
                        upstream = %config.name,
                        route = "subject_scoped_ui",
                        oauth_subject = redacted_oauth_subject_label(),
                        "dispatch route selected"
                    );
                    return self
                        .read_subject_scoped_resource_impl(
                            pool,
                            &config,
                            oauth_subject.as_ref(),
                            request,
                            subject,
                            start,
                            context,
                        )
                        .await;
                }
                Err(message) => {
                    let elapsed_ms = start.elapsed().as_millis();
                    tracing::warn!(
                        surface = "mcp",
                        service = "labby",
                        action = "read_resource",
                        resource_uri = redact_resource_uri_for_logging(&uri),
                        elapsed_ms,
                        kind = "subject_scoped_ui_unavailable",
                        error = %message,
                        "OAuth UI resource cannot be routed safely"
                    );
                    self.trace_dispatch_outcome(
                        context,
                        "lab",
                        "read_resource",
                        elapsed_ms,
                        DispatchLogOutcome::Failure {
                            level: LoggingLevel::Warning,
                            kind: "subject_scoped_ui_unavailable".into(),
                        },
                    );
                    return Err(crate::mcp::resource_errors::unknown(&uri, true));
                }
                Ok(None) => {}
            }
        }

        tracing::debug!(
            surface = "mcp",
            service = "labby",
            action = "read_resource",
            resource_uri = redact_resource_uri_for_logging(&uri),
            route = "upstream_ui",
            "dispatch route selected"
        );
        // On a Team-bound route, an upstream whose Team credential cannot be
        // validated must not own the widget, matching the `lab://upstream/` read.
        let credentialed = self.route_upstreams_with_valid_team_credential().await;
        let allowed = on_route(
            credentialed
                .as_ref()
                .or_else(|| self.route_scope.allowed_upstreams()),
        );
        let result = tokio::select! {
            biased;
            () = context.ct.cancelled() => Some(Err(CapabilityCallError::Cancelled {
                message: "downstream resource read cancelled".into(),
            })),
            result = pool.read_upstream_ui_resource_allowed_typed(&uri, allowed.as_ref()) => result,
        };
        let elapsed_ms = start.elapsed().as_millis();
        let (outcome, response) = match result {
            Some(Ok(result)) => {
                tracing::info!(
                    surface = "mcp",
                    service = "labby",
                    action = "read_resource",
                    subject,
                    resource_uri = redact_resource_uri_for_logging(&uri),
                    elapsed_ms,
                    "ui resource proxy ok"
                );
                (DispatchLogOutcome::Success, Ok(result.into()))
            }
            Some(Err(message)) => {
                let (level, kind, summary, error) = classified_resource_fetch_error(&uri, &message);
                tracing::warn!(
                    surface = "mcp",
                    service = "labby",
                    action = "read_resource",
                    resource_uri = redact_resource_uri_for_logging(&uri),
                    elapsed_ms,
                    kind,
                    failure_summary = summary.as_ref(),
                    "ui resource proxy failed"
                );
                (
                    DispatchLogOutcome::Failure {
                        level,
                        kind: kind.into(),
                    },
                    Err(error),
                )
            }
            None => {
                tracing::warn!(
                    surface = "mcp",
                    service = "labby",
                    action = "read_resource",
                    resource_uri = redact_resource_uri_for_logging(&uri),
                    elapsed_ms,
                    kind = "not_found",
                    "no upstream owns ui resource"
                );
                (
                    DispatchLogOutcome::Failure {
                        level: LoggingLevel::Warning,
                        kind: "not_found".into(),
                    },
                    Err(crate::mcp::resource_errors::unknown(&uri, true)),
                )
            }
        };
        self.trace_dispatch_outcome(context, "lab", "read_resource", elapsed_ms, outcome);
        response
    }

    /// Subject-scoped resource proxy branch. The caller passes the
    /// already-resolved `pool`, `config`, and `oauth_subject` and invokes
    /// this only when all guards matched.
    pub(crate) async fn read_subject_scoped_resource_impl(
        &self,
        pool: &Arc<UpstreamPool>,
        config: &UpstreamConfig,
        oauth_subject: &str,
        request: ReadResourceRequestParams,
        subject: &str,
        start: Instant,
        context: &RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let uri = request.uri.clone();
        tracing::debug!(
            surface = "mcp",
            service = "labby",
            action = "read_resource",
            resource_uri = redact_resource_uri_for_logging(&uri),
            upstream = %config.name,
            route = "subject_scoped",
            oauth_subject = redacted_oauth_subject_label(),
            "dispatch route selected"
        );
        let capabilities = forwardable_client_capabilities(request.meta.as_ref());
        let upstream_outcome = if crate::mcp::context::upstream_uses_capability_relay(config) {
            match pool
                .read_resource_relayed_typed(
                    config,
                    Some(oauth_subject),
                    request,
                    context.peer.clone(),
                    context.id.clone(),
                    context.ct.clone(),
                    self.relay_session_id,
                    capabilities,
                    self.request_subject(context),
                )
                .await
            {
                Some(outcome) => outcome,
                None => Err(CapabilityCallError::Other {
                    message: format!("relayed upstream `{}` connect failed", config.name),
                }),
            }
        } else {
            tokio::select! {
                biased;
                () = context.ct.cancelled() => Err(CapabilityCallError::Cancelled {
                    message: "downstream resource read cancelled".into(),
                }),
                result = pool.subject_scoped_read_resource_request_typed(config, oauth_subject, request) => result.map(Into::into),
            }
        };
        match upstream_outcome {
            Ok(result) => {
                let elapsed_ms = start.elapsed().as_millis();
                tracing::info!(
                    surface = "mcp",
                    service = "labby",
                    action = "read_resource",
                    subject,
                    oauth_subject = redacted_oauth_subject_label(),
                    upstream = %config.name,
                    resource_uri = redact_resource_uri_for_logging(&uri),
                    elapsed_ms,
                    "subject-scoped resource proxy ok"
                );
                self.trace_dispatch_outcome(
                    context,
                    "lab",
                    "read_resource",
                    elapsed_ms,
                    DispatchLogOutcome::Success,
                );
                Ok(result)
            }
            Err(message) => {
                let elapsed_ms = start.elapsed().as_millis();
                let (level, kind, summary, error) = classified_resource_fetch_error(&uri, &message);
                tracing::warn!(
                    surface = "mcp",
                    service = "labby",
                    action = "read_resource",
                    upstream = %config.name,
                    resource_uri = redact_resource_uri_for_logging(&uri),
                    elapsed_ms,
                    kind,
                    failure_summary = summary.as_ref(),
                    "subject-scoped resource proxy failed"
                );
                self.trace_dispatch_outcome(
                    context,
                    "lab",
                    "read_resource",
                    elapsed_ms,
                    DispatchLogOutcome::Failure {
                        level,
                        kind: kind.into(),
                    },
                );
                Err(error)
            }
        }
    }
}

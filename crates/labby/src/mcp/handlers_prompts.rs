//! Prompt handler bodies (`list_prompts`, `get_prompt`).
//!
//! Extracted from `server.rs` (bead `lab-kvji.24.1.2`) as inherent
//! `impl LabMcpServer` methods. The `ServerHandler` trait impl in
//! `server.rs` keeps one-line delegators into these `*_impl` methods.
//!
//! Named `handlers_prompts` (not `prompts`) because `crate::mcp::prompts`
//! already owns the builtin prompt definitions this layer calls.
//!
//! No behavior change — relocation only.

use std::sync::Arc;
use std::time::Instant;
#[cfg(any(feature = "gateway", test))]
use std::time::SystemTime;

use rmcp::ErrorData;
use rmcp::RoleServer;
use rmcp::model::{
    GetPromptRequestParams, GetPromptResponse, ListPromptsResult, PaginatedRequestParams,
};
use rmcp::service::RequestContext;
use serde_json::Value;

use labby_runtime::agent_error::{AgentErrorContext, AgentErrorOrigin, AgentSideEffectRisk};

#[cfg(feature = "gateway")]
use crate::dispatch::upstream::pool::CapabilityCallError;
#[cfg(feature = "gateway")]
use labby_gateway::upstream::pool::linked_wire::{marked_via, pass_on};

use crate::mcp::agent_error::{
    internal as internal_agent_error, invalid_params as invalid_params_agent_error,
};

#[cfg(feature = "gateway")]
use crate::mcp::bound_access::{
    ProjectDiscoveryShadow, ProjectExecutionBinding, project_discovery_shadow,
    project_execution_binding,
};
use crate::mcp::context::auth_context_from_extensions;
#[cfg(feature = "gateway")]
use crate::mcp::context::{forwardable_client_capabilities, oauth_upstream_subject_for_request};
use crate::mcp::logging::{DispatchLogOutcome, LoggingLevel};
use crate::mcp::pagination::{
    CatalogSnapshotCollector, PageCollector, error_kind as pagination_error_kind, invalid_cursor,
    next_catalog_snapshot_revision,
};
#[cfg(any(feature = "gateway", test))]
use crate::mcp::runtime::PromptProvenance;
use crate::mcp::runtime::catalog_snapshot_audience;
use crate::mcp::server::LabMcpServer;

/// How long an answer to a linked Labby waits for upstreams to connect.
#[cfg(feature = "gateway")]
const RELAYED_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

#[cfg(feature = "gateway")]
fn classify_regular_upstream_prompts(
    shadow: &ProjectDiscoveryShadow<'_>,
    provenance: &[PromptProvenance],
    now: SystemTime,
) -> (usize, usize) {
    classify_regular_upstream_prompts_with(provenance, |upstream, native_name| {
        shadow.allows_upstream_prompt(upstream, native_name, now)
    })
}

#[cfg(any(feature = "gateway", test))]
fn classify_regular_upstream_prompts_with(
    provenance: &[PromptProvenance],
    mut allows: impl FnMut(&str, &str) -> Option<bool>,
) -> (usize, usize) {
    provenance.iter().fold((0, 0), |(checked, denied), row| {
        match allows(&row.upstream, &row.native_name) {
            Some(allowed) => (checked + 1, denied + usize::from(!allowed)),
            None => (checked, denied),
        }
    })
}

fn prompt_error_context(
    prompt: &str,
    upstream: Option<&str>,
    cause: Option<&str>,
) -> AgentErrorContext {
    let mut context = AgentErrorContext::for_service_action("labby", "get_prompt");
    context.prompt = Some(prompt.to_string());
    context.upstream = upstream.map(ToOwned::to_owned);
    context.cause = cause.map(|cause| labby_runtime::agent_error::sanitize_error_text(cause, 4096));
    if upstream.is_some() {
        context.origin = Some(AgentErrorOrigin::UpstreamTransport);
        context.side_effects = Some(AgentSideEffectRisk::NoneExpected);
    }
    context
}

#[cfg(feature = "gateway")]
fn classify_prompt_fetch_failure(
    error: &CapabilityCallError,
) -> (&'static str, std::borrow::Cow<'static, str>) {
    let (kind, summary) = match error {
        CapabilityCallError::ResponseTooLarge { .. } => {
            ("response_too_large", "response exceeded the gateway cap")
        }
        CapabilityCallError::QueueSaturated { .. } => (
            "queue_saturated",
            "could not be admitted to the gateway queue",
        ),
        // The gateway's own message: it names the wait.
        CapabilityCallError::RateLimited { message } => {
            return ("rate_limited", format!("was not fetched: {message}").into());
        }
        CapabilityCallError::SignInRequired { .. } => (
            "oauth_needs_reauth",
            "was not fetched: its server needs a new sign-in. Call one of that server's tools to get the sign-in link or the steps, then try this again",
        ),
        CapabilityCallError::Timeout { .. } => ("timeout", "fetch timed out"),
        CapabilityCallError::Cancelled { .. } => ("cancelled", "fetch was cancelled"),
        _ => ("upstream_error", "upstream fetch failed"),
    };
    (kind, summary.into())
}

impl LabMcpServer {
    #[cfg(feature = "gateway")]
    async fn ensure_prompt_upstreams_ready_until(
        &self,
        pool: &Arc<crate::dispatch::upstream::pool::UpstreamPool>,
        deadline: tokio::time::Instant,
    ) {
        if let Some(manager) = &self.gateway_manager {
            manager
                .ensure_prompt_upstreams_ready_until(
                    pool,
                    self.route_scope.allowed_upstreams(),
                    deadline,
                )
                .await;
        }
    }

    pub(crate) async fn list_prompts_impl(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let start = Instant::now();
        let subject = self.request_subject_log_tag(&context);
        tracing::debug!(
            surface = "mcp",
            service = "labby",
            action = "list_prompts",
            subject,
            "dispatch start"
        );
        if !self.route_scope.exposes_prompts() {
            let elapsed_ms = start.elapsed().as_millis();
            tracing::info!(
                surface = "mcp",
                service = "labby",
                action = "list_prompts",
                subject,
                route_scope = %self.route_scope.label(),
                elapsed_ms,
                "prompt catalog hidden by loadout"
            );
            self.trace_dispatch_outcome(
                &context,
                "lab",
                "list_prompts",
                elapsed_ms,
                DispatchLogOutcome::Success,
            );
            return Ok(ListPromptsResult::with_all_items(Vec::new())
                .with_ttl_ms(0)
                .with_cache_scope(rmcp::model::CacheScope::Private));
        }
        let auth = auth_context_from_extensions(&context.extensions);
        let snapshot_audience = catalog_snapshot_audience(auth);
        let mut page_collector = match PageCollector::new(request) {
            Ok(collector) => collector,
            Err(error) => {
                let elapsed_ms = start.elapsed().as_millis();
                let kind = pagination_error_kind(&error);
                tracing::warn!(
                    surface = "mcp",
                    service = "labby",
                    action = "list_prompts",
                    subject,
                    elapsed_ms,
                    kind,
                    "prompt list failed"
                );
                self.trace_dispatch_outcome(
                    &context,
                    "lab",
                    "list_prompts",
                    elapsed_ms,
                    DispatchLogOutcome::Failure {
                        level: LoggingLevel::Warning,
                        kind: kind.into(),
                    },
                );
                return Err(error);
            }
        };

        if let Some(revision) = page_collector.expected_revision().map(str::to_owned) {
            let snapshot = self
                .route_runtime
                .prompt_snapshot(&snapshot_audience, &revision)
                .await;
            let Some((snapshot, provenance, stored_key)) = snapshot else {
                return Err(invalid_cursor(
                    "prompt-list snapshot expired or is unavailable; restart from the first page",
                ));
            };
            page_collector.bind_revision(&revision)?;
            for prompt in snapshot.iter().cloned() {
                page_collector.accept(prompt);
                if page_collector.finished() {
                    break;
                }
            }
            let (prompts, next_cursor) = page_collector.finish()?;
            #[cfg(feature = "gateway")]
            let (project_shadow_state, project_shadow_checked, project_shadow_would_suppress) = {
                let now = SystemTime::now();
                let shadow = project_discovery_shadow(&context.extensions, now);
                let mut state = shadow.state_label_at(now);
                let key_matches = shadow.snapshot_key(now).as_ref() == stored_key.as_ref();
                if state == "bound" && !key_matches {
                    state = "unavailable";
                }
                let (checked, denied) = if state == "bound" {
                    classify_regular_upstream_prompts(&shadow, &provenance, now)
                } else {
                    (0, 0)
                };
                (state, checked, denied)
            };
            #[cfg(not(feature = "gateway"))]
            let _ = (&provenance, &stored_key);
            #[cfg(not(feature = "gateway"))]
            let (project_shadow_state, project_shadow_checked, project_shadow_would_suppress) =
                ("legacy", 0usize, 0usize);
            let elapsed_ms = start.elapsed().as_millis();
            tracing::info!(
                surface = "mcp",
                service = "labby",
                action = "list_prompts",
                subject,
                page_prompt_count = prompts.len(),
                catalog_prompt_count = snapshot.len(),
                catalog_source = "snapshot",
                has_next_cursor = next_cursor.is_some(),
                elapsed_ms,
                project_shadow_state,
                project_shadow_checked_prompt_count = project_shadow_checked,
                project_shadow_would_suppress_prompt_count = project_shadow_would_suppress,
                "prompt list ok"
            );
            self.trace_dispatch_outcome(
                &context,
                "lab",
                "list_prompts",
                elapsed_ms,
                DispatchLogOutcome::Success,
            );
            let ttl_ms = self
                .merged_list_ttl_ms(crate::mcp::cache_hints::UpstreamListing::Prompts, &context)
                .await;
            let mut result = ListPromptsResult::with_all_items(prompts)
                .with_ttl_ms(ttl_ms)
                .with_cache_scope(rmcp::model::CacheScope::Private);
            result.next_cursor = next_cursor;
            return Ok(result);
        }

        if page_collector.start_offset() > 0 {
            return Err(invalid_cursor(
                "prompt-list cursor must include the result-set revision; restart from the first page",
            ));
        }

        let mut prompts = CatalogSnapshotCollector::new(page_collector);
        #[cfg(feature = "gateway")]
        let project_shadow = project_discovery_shadow(&context.extensions, SystemTime::now());
        #[cfg(feature = "gateway")]
        let mut regular_prompt_provenance = Vec::new();
        // Labby's own entries can wait for a server too, so neither side waits
        // for the other.
        #[cfg(feature = "gateway")]
        let (builtin_prompts, upstream) =
            tokio::join!(Box::pin(self.labby_prompts(&context)), async {
                let pool = self.current_upstream_pool().await?;
                let catalog_deadline = tokio::time::Instant::now() + pool.request_timeout();
                // The Labbys that wait for this answer.
                let via = marked_via(Some(&context.meta));
                let ready_by = if via.is_empty() {
                    catalog_deadline
                } else {
                    catalog_deadline.min(tokio::time::Instant::now() + RELAYED_WAIT)
                };
                self.ensure_prompt_upstreams_ready_until(&pool, ready_by)
                    .await;
                Some((pool, catalog_deadline, via))
            });
        #[cfg(not(feature = "gateway"))]
        let builtin_prompts = Box::pin(self.labby_prompts(&context)).await;
        let builtin_names: Vec<String> = builtin_prompts
            .iter()
            .map(|prompt| prompt.name.to_string())
            .collect();
        for prompt in builtin_prompts {
            prompts.accept(prompt);
        }

        #[cfg(feature = "gateway")]
        if let Some((pool, catalog_deadline, via)) = upstream {
            let allowed = self.route_scope.allowed_upstreams();
            if !via.is_empty() {
                let (_, links) = pool.split_links(allowed, &via).await;
                pool.ensure_prompt_snapshots_allowed(Some(&links)).await;
            }
            let builtin_name_refs: Vec<&str> = builtin_names.iter().map(String::as_str).collect();
            let upstream_prompts = pool
                .list_upstream_prompts_with_provenance_allowed_until(
                    &builtin_name_refs,
                    allowed,
                    catalog_deadline,
                    &via,
                )
                .await;
            for mut listed in upstream_prompts {
                if !pass_on(&mut listed.prompt.meta, &via) {
                    continue;
                }
                regular_prompt_provenance.push(PromptProvenance {
                    upstream: listed.upstream_name,
                    native_name: listed.native_name,
                });
                prompts.accept(listed.prompt);
            }
            if let Some(oauth_subject) = self.route_oauth_subject(
                oauth_upstream_subject_for_request(auth, self.request_subject(&context)),
            ) {
                let configs = self.route_scoped_oauth_upstream_configs().await;
                let scoped_prompts = pool
                    .subject_scoped_prompts_until(
                        &configs,
                        oauth_subject.as_ref(),
                        &builtin_name_refs,
                        catalog_deadline,
                        &via,
                    )
                    .await;
                for mut prompt in scoped_prompts.into_iter().filter(|prompt| {
                    prompt
                        .name
                        .split_once('/')
                        .is_none_or(|(upstream, _)| self.route_scope.allows_upstream(upstream))
                }) {
                    if pass_on(&mut prompt.meta, &via) {
                        prompts.accept(prompt);
                    }
                }
            }
        }

        let revision = next_catalog_snapshot_revision();
        prompts.bind_revision(&revision)?;
        let (prompts, next_cursor, complete_catalog) = match prompts.finish() {
            Ok(page) => page,
            Err(error) => {
                let elapsed_ms = start.elapsed().as_millis();
                let kind = pagination_error_kind(&error);
                tracing::warn!(
                    surface = "mcp",
                    service = "labby",
                    action = "list_prompts",
                    subject,
                    elapsed_ms,
                    kind,
                    "prompt list failed"
                );
                self.trace_dispatch_outcome(
                    &context,
                    "lab",
                    "list_prompts",
                    elapsed_ms,
                    DispatchLogOutcome::Failure {
                        level: LoggingLevel::Warning,
                        kind: kind.into(),
                    },
                );
                return Err(error);
            }
        };
        let catalog_prompt_count = complete_catalog.len();
        #[cfg(feature = "gateway")]
        let now = SystemTime::now();
        #[cfg(feature = "gateway")]
        let project_shadow_state = project_shadow.state_label_at(now);
        #[cfg(feature = "gateway")]
        let (project_shadow_checked, project_shadow_would_suppress) =
            if project_shadow_state == "bound" {
                classify_regular_upstream_prompts(&project_shadow, &regular_prompt_provenance, now)
            } else {
                (0, 0)
            };
        #[cfg(feature = "gateway")]
        let project_shadow_snapshot_key = project_shadow.snapshot_key(now);
        #[cfg(not(feature = "gateway"))]
        let (project_shadow_state, project_shadow_checked, project_shadow_would_suppress) =
            ("legacy", 0usize, 0usize);
        if next_cursor.is_some() {
            #[cfg(feature = "gateway")]
            let stored_provenance = Arc::from(regular_prompt_provenance);
            #[cfg(not(feature = "gateway"))]
            let stored_provenance = Arc::from([]);
            #[cfg(feature = "gateway")]
            let stored_key = project_shadow_snapshot_key;
            #[cfg(not(feature = "gateway"))]
            let stored_key = None;
            self.route_runtime
                .store_prompt_snapshot(
                    snapshot_audience,
                    revision,
                    Arc::from(complete_catalog),
                    stored_provenance,
                    stored_key,
                )
                .await;
        }

        let elapsed_ms = start.elapsed().as_millis();
        tracing::info!(
            surface = "mcp",
            service = "labby",
            action = "list_prompts",
            subject,
            page_prompt_count = prompts.len(),
            catalog_prompt_count,
            catalog_source = "live_snapshot",
            has_next_cursor = next_cursor.is_some(),
            elapsed_ms,
            project_shadow_state,
            project_shadow_checked_prompt_count = project_shadow_checked,
            project_shadow_would_suppress_prompt_count = project_shadow_would_suppress,
            "prompt list ok"
        );
        self.trace_dispatch_outcome(
            &context,
            "lab",
            "list_prompts",
            elapsed_ms,
            DispatchLogOutcome::Success,
        );

        let ttl_ms = self
            .merged_list_ttl_ms(crate::mcp::cache_hints::UpstreamListing::Prompts, &context)
            .await;
        let mut result = ListPromptsResult::with_all_items(prompts)
            .with_ttl_ms(ttl_ms)
            .with_cache_scope(rmcp::model::CacheScope::Private);
        result.next_cursor = next_cursor;
        Ok(result)
    }

    pub(crate) async fn get_prompt_impl(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        let start = Instant::now();
        let subject = self.request_subject_log_tag(&context);
        tracing::debug!(
            surface = "mcp",
            service = "labby",
            action = "get_prompt",
            subject,
            prompt = %request.name,
            "dispatch start"
        );
        #[cfg(feature = "gateway")]
        match project_execution_binding(&context.extensions, SystemTime::now()) {
            ProjectExecutionBinding::Legacy => {}
            ProjectExecutionBinding::Unavailable => {
                let elapsed_ms = start.elapsed().as_millis();
                self.trace_dispatch_outcome(
                    &context,
                    "lab",
                    "get_prompt",
                    elapsed_ms,
                    DispatchLogOutcome::Failure {
                        level: LoggingLevel::Warning,
                        kind: "access_context_unavailable".into(),
                    },
                );
                let error_context = prompt_error_context(&request.name, None, None);
                return Err(invalid_params_agent_error(
                    "upstream_error",
                    format!("Prompt `{}` is unavailable.", request.name),
                    None,
                    &error_context,
                ));
            }
            ProjectExecutionBinding::Bound {
                transport,
                identity,
            } => {
                let prompt_name = request.name.clone();
                let result = match self.gateway_manager.as_deref() {
                    Some(manager) => {
                        crate::mcp::prompt_execution::execute_transport_bound_project_prompt(
                            self.access_runtime.as_ref(),
                            manager,
                            transport,
                            identity,
                            request,
                        )
                        .await
                    }
                    None => Err(
                        crate::mcp::prompt_execution::PromptExecutionResolutionError::Unavailable,
                    ),
                };
                let elapsed_ms = start.elapsed().as_millis();
                return match result {
                    Ok(response) => {
                        self.trace_dispatch_outcome(
                            &context,
                            "lab",
                            "get_prompt",
                            elapsed_ms,
                            DispatchLogOutcome::Success,
                        );
                        Ok(response.into())
                    }
                    Err(error) => {
                        use crate::mcp::prompt_execution::PromptExecutionResolutionError;
                        let unavailable =
                            matches!(&error, PromptExecutionResolutionError::Unavailable);
                        // Map each cause to its stable kind rather than folding
                        // them into `internal_error`. `cancelled` and `timeout`
                        // are documented kinds with different recovery advice
                        // (docs/dev/ERRORS.md) — `cancelled` is explicitly not
                        // automatically retryable, so an agent told only
                        // "could not be fetched" retries work the pool already
                        // classified as withdrawn. Cancellation is also
                        // caller-driven, so it must not log at ERROR and page an
                        // operator for a healthy upstream.
                        let (level, error_kind) = match &error {
                            PromptExecutionResolutionError::Unavailable => {
                                (LoggingLevel::Warning, "upstream_error")
                            }
                            PromptExecutionResolutionError::Cancelled => {
                                (LoggingLevel::Warning, "cancelled")
                            }
                            PromptExecutionResolutionError::Timeout => {
                                (LoggingLevel::Error, "timeout")
                            }
                            PromptExecutionResolutionError::QueueUnavailable
                            | PromptExecutionResolutionError::Upstream => {
                                (LoggingLevel::Error, "upstream_error")
                            }
                        };
                        self.trace_dispatch_outcome(
                            &context,
                            "lab",
                            "get_prompt",
                            elapsed_ms,
                            DispatchLogOutcome::Failure {
                                level,
                                kind: error_kind.into(),
                            },
                        );
                        let error_context = prompt_error_context(&prompt_name, None, None);
                        if unavailable {
                            Err(invalid_params_agent_error(
                                "upstream_error",
                                format!("Prompt `{prompt_name}` is unavailable."),
                                None,
                                &error_context,
                            ))
                        } else {
                            let message = match &error {
                                PromptExecutionResolutionError::Cancelled => {
                                    format!("Prompt `{prompt_name}` was cancelled.")
                                }
                                PromptExecutionResolutionError::Timeout => {
                                    format!("Prompt `{prompt_name}` timed out.")
                                }
                                _ => format!("Prompt `{prompt_name}` could not be fetched."),
                            };
                            Err(internal_agent_error(
                                error_kind,
                                message,
                                None,
                                &error_context,
                            ))
                        }
                    }
                };
            }
        }
        if !self.route_scope.exposes_prompts() {
            let elapsed_ms = start.elapsed().as_millis();
            let message = "MCP Prompts are disabled by this loadout; ask the operator to enable Prompts for this loadout";
            self.log_route_scope_denial(&context, "prompts", "get_prompt", message, elapsed_ms);
            return Err(ErrorData::new(
                rmcp::model::ErrorCode::INVALID_REQUEST,
                message.to_string(),
                None,
            ));
        }
        let raw_args = request.arguments.clone().unwrap_or_default();
        let args: crate::mcp::prompts::Arguments = raw_args
            .into_iter()
            .map(|(key, value)| {
                let string = match value {
                    Value::String(text) => text,
                    // An app can send null for a field that was left empty.
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                (key, string)
            })
            .collect();

        if let Some(service_name) = builtin_prompt_service_arg(&request.name, &args)
            && !self.route_scope.allows_service(service_name)
        {
            let elapsed_ms = start.elapsed().as_millis();
            tracing::warn!(
                surface = "mcp",
                service = "labby",
                action = "get_prompt",
                subject,
                prompt = %request.name,
                requested_service = %service_name,
                route_scope = %self.route_scope.label(),
                elapsed_ms,
                kind = "route_scope_denied",
                "built-in prompt denied by protected route scope"
            );
            self.trace_dispatch_outcome(
                &context,
                "lab",
                "get_prompt",
                elapsed_ms,
                DispatchLogOutcome::Failure {
                    level: LoggingLevel::Warning,
                    kind: "route_scope_denied".into(),
                },
            );
            let mut error_context = prompt_error_context(&request.name, None, None);
            error_context.origin = Some(AgentErrorOrigin::Policy);
            error_context.side_effects = Some(AgentSideEffectRisk::NoneExpected);
            // `denied_service`, not `service`: the error context's `service`
            // stays "labby"; this key names the service the prompt targeted.
            let extra = serde_json::json!({ "denied_service": service_name });
            return Err(invalid_params_agent_error(
                "route_scope_denied",
                format!("Service `{service_name}` is not exposed on this MCP route."),
                Some(&extra),
                &error_context,
            ));
        }

        match Box::pin(self.labby_prompt(&request.name, &args, &context)).await {
            Ok(None) => {}
            Ok(Some(prompt)) => {
                let elapsed_ms = start.elapsed().as_millis();
                tracing::info!(
                    surface = "mcp",
                    service = "labby",
                    action = "get_prompt",
                    subject,
                    elapsed_ms,
                    "prompt resolved"
                );
                self.trace_dispatch_outcome(
                    &context,
                    "lab",
                    "get_prompt",
                    elapsed_ms,
                    DispatchLogOutcome::Success,
                );
                return Ok(prompt.into());
            }
            Err(error) => {
                let elapsed_ms = start.elapsed().as_millis();
                tracing::warn!(
                    surface = "mcp", service = "labby", action = "get_prompt",
                    subject, prompt = %request.name, elapsed_ms, kind = error.kind(),
                    "Labby prompt not resolved"
                );
                self.trace_dispatch_outcome(
                    &context,
                    "lab",
                    "get_prompt",
                    elapsed_ms,
                    DispatchLogOutcome::Failure {
                        level: LoggingLevel::Warning,
                        kind: error.kind().to_owned().into(),
                    },
                );
                return Err(labby_prompt_error(&request.name, &error));
            }
        }

        #[cfg(feature = "gateway")]
        let prompt_pool = self.current_upstream_pool().await;
        #[cfg(feature = "gateway")]
        if let Some(pool) = &prompt_pool {
            self.ensure_prompt_upstreams_ready_until(
                pool,
                tokio::time::Instant::now() + pool.request_timeout(),
            )
            .await;
        }
        #[cfg(feature = "gateway")]
        if let Some(pool) = prompt_pool
            && let Some(upstream_name) = pool
                .find_prompt_owner_allowed(&request.name, self.route_scope.allowed_upstreams())
                .await
        {
            let prompt_name = request.name.clone();
            tracing::debug!(
                surface = "mcp",
                service = "labby",
                action = "get_prompt",
                prompt = %prompt_name,
                upstream = %upstream_name,
                route = "upstream",
                "dispatch route selected"
            );
            let capabilities = forwardable_client_capabilities(request.meta.as_ref());
            let relay_config = match &self.gateway_manager {
                Some(manager) => manager
                    .upstream_config(&upstream_name)
                    .await
                    .filter(crate::mcp::context::upstream_uses_capability_relay),
                None => None,
            };
            let upstream_outcome = match relay_config {
                Some(config) => {
                    pool.get_prompt_relayed_typed(
                        &config,
                        None,
                        request,
                        context.peer.clone(),
                        context.id.clone(),
                        context.ct.clone(),
                        self.relay_session_id,
                        capabilities,
                        self.request_subject(&context),
                    )
                    .await
                }
                _ => match pool.get_prompt_typed(&upstream_name, request).await {
                    Some(Ok(result)) => Some(Ok(result.into())),
                    Some(Err(error)) => Some(Err(error)),
                    None => None,
                },
            };
            let outcome = match upstream_outcome {
                Some(Ok(result)) => {
                    let elapsed_ms = start.elapsed().as_millis();
                    tracing::info!(
                        surface = "mcp",
                        service = "labby",
                        action = "get_prompt",
                        subject,
                        prompt = %prompt_name,
                        upstream = %upstream_name,
                        elapsed_ms,
                        "prompt proxy ok"
                    );
                    self.trace_dispatch_outcome(
                        &context,
                        "lab",
                        "get_prompt",
                        elapsed_ms,
                        DispatchLogOutcome::Success,
                    );
                    Ok(result)
                }
                Some(Err(message)) => {
                    let elapsed_ms = start.elapsed().as_millis();
                    let (kind, summary) = classify_prompt_fetch_failure(&message);
                    // The upstream's own JSON-RPC error goes back unchanged.
                    let passthrough = crate::mcp::upstream::upstream_rpc_error(&message);
                    let level = match kind {
                        _ if passthrough.is_some() => LoggingLevel::Warning,
                        "cancelled" | "response_too_large" => LoggingLevel::Warning,
                        _ => LoggingLevel::Error,
                    };
                    tracing::warn!(
                        surface = "mcp",
                        service = "labby",
                        action = "get_prompt",
                        prompt = %prompt_name,
                        upstream = %upstream_name,
                        elapsed_ms,
                        kind,
                        failure_summary = summary.as_ref(),
                        "prompt proxy failed"
                    );
                    self.trace_dispatch_outcome(
                        &context,
                        "lab",
                        "get_prompt",
                        elapsed_ms,
                        DispatchLogOutcome::Failure {
                            level,
                            kind: kind.into(),
                        },
                    );
                    if let Some(upstream) = passthrough {
                        Err(upstream)
                    } else {
                        let error_context = prompt_error_context(
                            &prompt_name,
                            Some(&upstream_name),
                            Some(summary.as_ref()),
                        );
                        Err(internal_agent_error(
                            kind,
                            format!(
                                "Upstream `{upstream_name}` failed while fetching prompt `{prompt_name}`."
                            ),
                            None,
                            &error_context,
                        ))
                    }
                }
                None => {
                    let elapsed_ms = start.elapsed().as_millis();
                    tracing::warn!(
                        surface = "mcp",
                        service = "labby",
                        action = "get_prompt",
                        prompt = %prompt_name,
                        upstream = %upstream_name,
                        elapsed_ms,
                        kind = "not_found",
                        "upstream not connected for prompt"
                    );
                    self.trace_dispatch_outcome(
                        &context,
                        "lab",
                        "get_prompt",
                        elapsed_ms,
                        DispatchLogOutcome::Failure {
                            level: LoggingLevel::Warning,
                            kind: "not_found".into(),
                        },
                    );
                    let error_context = prompt_error_context(
                        &prompt_name,
                        Some(&upstream_name),
                        Some("upstream is not connected"),
                    );
                    Err(invalid_params_agent_error(
                        "upstream_error",
                        format!(
                            "Upstream `{upstream_name}` is not connected, so prompt `{prompt_name}` could not be fetched."
                        ),
                        None,
                        &error_context,
                    ))
                }
            };
            return outcome;
        }

        #[cfg(feature = "gateway")]
        let auth = auth_context_from_extensions(&context.extensions);
        #[cfg(feature = "gateway")]
        if let Some(oauth_subject) = self.route_oauth_subject(oauth_upstream_subject_for_request(
            auth,
            self.request_subject(&context),
        )) && let Some(pool) = self.current_upstream_pool().await
        {
            let configs = self.route_scoped_oauth_upstream_configs().await;
            if let Some(upstream_name) = pool
                .subject_scoped_prompt_owner(&configs, oauth_subject.as_ref(), &request.name)
                .await
                && let Some(config) = configs
                    .into_iter()
                    .find(|config| config.name == upstream_name)
            {
                let prompt_name = request.name.clone();
                tracing::debug!(
                    surface = "mcp",
                    service = "labby",
                    action = "get_prompt",
                    prompt = %prompt_name,
                    upstream = %config.name,
                    route = "subject_scoped",
                    oauth_subject = %oauth_subject,
                    "dispatch route selected"
                );
                let capabilities = forwardable_client_capabilities(request.meta.as_ref());
                let upstream_outcome =
                    if crate::mcp::context::upstream_uses_capability_relay(&config) {
                        match pool
                            .get_prompt_relayed_typed(
                                &config,
                                Some(oauth_subject.as_ref()),
                                request,
                                context.peer.clone(),
                                context.id.clone(),
                                context.ct.clone(),
                                self.relay_session_id,
                                capabilities,
                                self.request_subject(&context),
                            )
                            .await
                        {
                            Some(outcome) => outcome,
                            None => Err(CapabilityCallError::Other {
                                message: format!(
                                    "relayed upstream `{}` connect failed",
                                    config.name
                                ),
                            }),
                        }
                    } else {
                        pool.subject_scoped_get_prompt_typed(
                            &config,
                            oauth_subject.as_ref(),
                            request,
                        )
                        .await
                        .map(Into::into)
                    };
                let outcome = match upstream_outcome {
                    Ok(result) => {
                        let elapsed_ms = start.elapsed().as_millis();
                        tracing::info!(
                            surface = "mcp",
                            service = "labby",
                            action = "get_prompt",
                            subject,
                            oauth_subject = %oauth_subject,
                            prompt = %prompt_name,
                            upstream = %config.name,
                            elapsed_ms,
                            "subject-scoped prompt proxy ok"
                        );
                        self.trace_dispatch_outcome(
                            &context,
                            "lab",
                            "get_prompt",
                            elapsed_ms,
                            DispatchLogOutcome::Success,
                        );
                        Ok(result)
                    }
                    Err(message) => {
                        let elapsed_ms = start.elapsed().as_millis();
                        let (kind, summary) = classify_prompt_fetch_failure(&message);
                        // The upstream's own JSON-RPC error goes back unchanged.
                        let passthrough = crate::mcp::upstream::upstream_rpc_error(&message);
                        let level = match kind {
                            _ if passthrough.is_some() => LoggingLevel::Warning,
                            "cancelled" | "response_too_large" => LoggingLevel::Warning,
                            _ => LoggingLevel::Error,
                        };
                        tracing::warn!(
                            surface = "mcp",
                            service = "labby",
                            action = "get_prompt",
                            prompt = %prompt_name,
                            upstream = %config.name,
                            elapsed_ms,
                            kind,
                            failure_summary = summary.as_ref(),
                            "subject-scoped prompt proxy failed"
                        );
                        self.trace_dispatch_outcome(
                            &context,
                            "lab",
                            "get_prompt",
                            elapsed_ms,
                            DispatchLogOutcome::Failure {
                                level,
                                kind: kind.into(),
                            },
                        );
                        if let Some(upstream) = passthrough {
                            return Err(upstream);
                        }
                        let error_context = prompt_error_context(
                            &prompt_name,
                            Some(&config.name),
                            Some(summary.as_ref()),
                        );
                        // A held fetch is no fault of the caller's parameters.
                        let agent_error = if kind == "rate_limited" {
                            internal_agent_error
                        } else {
                            invalid_params_agent_error
                        };
                        Err(agent_error(
                            kind,
                            format!(
                                "Upstream `{}` failed while fetching prompt `{prompt_name}`.",
                                config.name
                            ),
                            None,
                            &error_context,
                        ))
                    }
                };
                return outcome;
            }
        }

        let elapsed_ms = start.elapsed().as_millis();
        tracing::warn!(
            surface = "mcp",
            service = "labby",
            action = "get_prompt",
            subject,
            elapsed_ms,
            kind = "not_found",
            "unknown prompt"
        );
        self.trace_dispatch_outcome(
            &context,
            "lab",
            "get_prompt",
            elapsed_ms,
            DispatchLogOutcome::Failure {
                level: LoggingLevel::Warning,
                kind: "not_found".into(),
            },
        );
        let error_context = prompt_error_context(&request.name, None, None);
        Err(invalid_params_agent_error(
            "not_found",
            format!(
                "Unknown prompt `{}`. Call `prompts/list` and retry with an advertised prompt name.",
                request.name
            ),
            None,
            &error_context,
        ))
    }
}

/// A wrong argument is the person's to correct; anything else is a failure of
/// Labby or of a server behind it.
fn labby_prompt_error(prompt: &str, error: &crate::dispatch::error::ToolError) -> ErrorData {
    use crate::dispatch::error::ToolError;
    let mut context = prompt_error_context(prompt, None, None);
    context.side_effects = Some(AgentSideEffectRisk::NoneExpected);
    let data = error.to_agent_value_with_context(&context);
    let message = error.user_message().to_owned();
    match error {
        ToolError::MissingParam { .. }
        | ToolError::InvalidParam { .. }
        | ToolError::Forbidden { .. } => ErrorData::invalid_params(message, Some(data)),
        _ if error.kind() == "not_found" => ErrorData::invalid_params(message, Some(data)),
        _ => ErrorData::internal_error(message, Some(data)),
    }
}

fn builtin_prompt_service_arg<'a>(
    prompt_name: &str,
    args: &'a std::collections::HashMap<String, String>,
) -> Option<&'a str> {
    match prompt_name {
        "run-action" => args.get("service").map(String::as_str),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rmcp::model::{GetPromptRequestParams, NumberOrString, PaginatedRequestParams};
    use rmcp::service::RequestContext;

    use super::*;
    use crate::mcp::route_scope::McpRouteScope;
    use crate::registry::build_default_registry;

    fn complete_prompt(response: GetPromptResponse) -> rmcp::model::GetPromptResult {
        match response {
            GetPromptResponse::Complete(result) => result,
            GetPromptResponse::InputRequired(_) => {
                panic!("local prompt unexpectedly required input")
            }
            _ => panic!("unexpected prompt response variant"),
        }
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn prompt_fetch_failure_classification_uses_variants() {
        for message in ["cancelled", "timed out", "response too large"] {
            let error = CapabilityCallError::Mcp {
                data: Box::new(ErrorData::invalid_params(message, None)),
                message: format!("upstream prompt get failed: {message}"),
            };
            let (kind, summary) = classify_prompt_fetch_failure(&error);
            assert_eq!(kind, "upstream_error");
            assert!(!summary.contains(message));
        }
        for (error, expected_kind) in [
            (
                CapabilityCallError::ResponseTooLarge {
                    message: "opaque".into(),
                },
                "response_too_large",
            ),
            (
                CapabilityCallError::Timeout {
                    message: "opaque".into(),
                },
                "timeout",
            ),
            (
                CapabilityCallError::Cancelled {
                    message: "opaque".into(),
                },
                "cancelled",
            ),
            (
                CapabilityCallError::QueueSaturated {
                    message: "opaque".into(),
                },
                "queue_saturated",
            ),
            (
                CapabilityCallError::Other {
                    message: "cancelled timed out response too large".into(),
                },
                "upstream_error",
            ),
        ] {
            assert_eq!(classify_prompt_fetch_failure(&error).0, expected_kind);
        }
        let (kind, summary) = classify_prompt_fetch_failure(&CapabilityCallError::RateLimited {
            message:
                "alpha is rate limiting this gateway (HTTP 429 Too Many Requests); retry after 40 s"
                    .into(),
        });
        assert_eq!(kind, "rate_limited");
        assert!(summary.contains("retry after 40 s"), "{summary}");
    }

    fn prompt_test_server(route_scope: McpRouteScope) -> LabMcpServer {
        LabMcpServer {
            installation_id: None,
            registry: Arc::new(build_default_registry()),
            access_runtime: Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
            file_stash_runtime: Arc::new(crate::file_stash::FileStashRuntime::blocked()),
            #[cfg(feature = "gateway")]
            gateway_manager: None,
            peers: Default::default(),
            code_mode_app_state: Default::default(),
            last_listed_tool_contract: Default::default(),
            route_runtime: Default::default(),
            #[cfg(feature = "gateway")]
            client_registry: Default::default(),
            transport_label: "test",
            route_scope,
            relay_session_id: 0,
            noted_caller: Default::default(),
            code_mode_widget_callbacks_enabled_for_test: false,
        }
    }

    fn request_context(peer: rmcp::service::Peer<RoleServer>) -> RequestContext<RoleServer> {
        RequestContext::new(NumberOrString::Number(1), peer)
    }

    #[test]
    fn regular_prompt_shadow_uses_exact_upstream_and_native_name() {
        let rows = [
            PromptProvenance {
                upstream: "alpha".into(),
                native_name: "same".into(),
            },
            PromptProvenance {
                upstream: "bravo".into(),
                native_name: "same".into(),
            },
            PromptProvenance {
                upstream: "alpha".into(),
                native_name: "other".into(),
            },
        ];
        assert_eq!(
            classify_regular_upstream_prompts_with(&rows, |upstream, name| {
                Some(upstream == "alpha" && name == "same")
            }),
            (3, 2)
        );
    }

    #[tokio::test]
    async fn coco_builtin_prompts_reject_missing_required_arguments() {
        let server = prompt_test_server(McpRouteScope::Root);
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let error = running
            .service()
            .get_prompt_impl(
                GetPromptRequestParams::new("run-action"),
                request_context(running.peer().clone()),
            )
            .await
            .expect_err("the advertised required argument must be enforced");
        assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        let data = error.data.expect("structured validation error");
        assert_eq!(data["kind"], "missing_param");
        assert_eq!(data["param"], "service");
    }

    #[tokio::test]
    async fn coco_builtin_prompts_reject_invalid_required_arguments() {
        let server = prompt_test_server(McpRouteScope::Root);
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        for value in [
            Value::Null,
            serde_json::json!(42),
            serde_json::json!(false),
            serde_json::json!(""),
            serde_json::json!(" \t "),
        ] {
            let mut request = GetPromptRequestParams::new("run-action");
            request.arguments = Some(std::iter::once(("service".to_string(), value)).collect());
            let error = running
                .service()
                .get_prompt_impl(request, request_context(running.peer().clone()))
                .await
                .expect_err("required service must be a nonempty string");
            assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
            let data = error.data.expect("structured validation error");
            assert_eq!(data["kind"], "invalid_param");
            assert_eq!(data["param"], "service");
        }
    }

    #[cfg(feature = "gateway")]
    #[derive(Clone)]
    struct CocoPromptOnlyServer;

    #[cfg(feature = "gateway")]
    impl rmcp::ServerHandler for CocoPromptOnlyServer {
        fn get_info(&self) -> rmcp::model::ServerConfig {
            rmcp::model::ServerConfig::new(
                rmcp::model::ServerCapabilities::builder()
                    .enable_prompts()
                    .build(),
            )
        }

        async fn list_prompts(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> Result<ListPromptsResult, ErrorData> {
            Ok(ListPromptsResult::with_all_items(vec![
                rmcp::model::Prompt::new("greet", None::<String>, None),
            ]))
        }

        async fn get_prompt(
            &self,
            _: GetPromptRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<GetPromptResponse, ErrorData> {
            Ok(
                rmcp::model::GetPromptResult::new(vec![rmcp::model::PromptMessage::new_text(
                    rmcp::model::Role::User,
                    "Hello Ada",
                )])
                .into(),
            )
        }
    }

    #[cfg(feature = "gateway")]
    async fn coco_cold_prompt_fixture() -> (
        LabMcpServer,
        tokio::task::JoinHandle<()>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use crate::dispatch::upstream::pool::UpstreamPool;
        use rmcp::transport::streamable_http_server::{
            StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = Arc::clone(&requests);
        let service = StreamableHttpService::new(
            move || {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(CocoPromptOnlyServer)
            },
            Arc::new(NeverSessionManager::default()),
            StreamableHttpServerConfig::default()
                .with_allowed_hosts(vec![address.to_string()])
                .with_json_response(true),
        );
        let task = tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
                .await
                .unwrap();
        });
        let upstream = serde_json::from_value::<crate::config::UpstreamConfig>(serde_json::json!({
            "name": "audit-fixture", "url": format!("http://{address}/mcp"),
            "proxy_prompts": true, "proxy_resources": false
        }))
        .unwrap();
        let pool = Arc::new(UpstreamPool::new());
        pool.seed_lazy_upstreams(std::slice::from_ref(&upstream))
            .await;
        let runtime = crate::dispatch::gateway::manager::GatewayRuntimeHandle::default();
        runtime.swap(Some(pool)).await;
        let manager = Arc::new(
            crate::dispatch::gateway::config_store::test_gateway_manager(
                std::path::PathBuf::from("config.toml"),
                runtime,
            ),
        );
        let mut config = crate::config::LabConfig::default();
        config.gateway.mcp_list_warm_timeout_ms = Some(5000);
        config.upstream = vec![upstream];
        manager
            .seed_config_unchecked_for_tests(config.to_gateway_config())
            .await;
        let mut server = prompt_test_server(McpRouteScope::Root);
        server.gateway_manager = Some(manager);
        (server, task, requests)
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn coco_cold_prompt_list_needs_no_tool_or_resource_warmup() {
        let (server, task, _requests) = coco_cold_prompt_fixture().await;
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let result = running
            .service()
            .list_prompts_impl(None, request_context(running.peer().clone()))
            .await;
        task.abort();
        let prompts = result.expect("cold prompt listing").prompts;
        assert!(
            prompts.iter().any(|p| p.name == "audit-fixture/greet"),
            "{prompts:?}"
        );
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn coco_cold_prompt_get_needs_no_prior_listing() {
        let (server, task, _requests) = coco_cold_prompt_fixture().await;
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let result = running
            .service()
            .get_prompt_impl(
                GetPromptRequestParams::new("audit-fixture/greet"),
                request_context(running.peer().clone()),
            )
            .await;
        task.abort();
        let result = complete_prompt(result.expect("cold prompt get"));
        assert!(
            serde_json::to_string(&result)
                .unwrap()
                .contains("Hello Ada")
        );
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn coco_prompt_discovery_never_connects_disabled_or_out_of_route_providers() {
        for mode in ["disabled", "proxy_disabled", "route_excluded"] {
            let (mut server, task, requests) = coco_cold_prompt_fixture().await;
            let manager = server.gateway_manager.as_ref().unwrap();
            let mut config = manager.current_config().await;
            match mode {
                "disabled" => config.upstream[0].enabled = false,
                "proxy_disabled" => config.upstream[0].proxy_prompts = false,
                _ => {
                    server.route_scope = McpRouteScope::protected_subset(
                        "coco",
                        ["other-upstream"],
                        ["gateway"],
                        false,
                    )
                }
            }
            manager.seed_config_unchecked_for_tests(config).await;
            let (transport, _client_transport) = tokio::io::duplex(64);
            let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
                server, transport, None,
            );
            let result = running
                .service()
                .list_prompts_impl(None, request_context(running.peer().clone()))
                .await;
            task.abort();
            assert!(
                result
                    .unwrap()
                    .prompts
                    .iter()
                    .all(|p| p.name != "audit-fixture/greet")
            );
            assert_eq!(
                requests.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "{mode}"
            );
        }
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn coco_expired_prompt_discovery_budget_never_dispatches() {
        let (server, task, requests) = coco_cold_prompt_fixture().await;
        let pool = server.current_upstream_pool().await.unwrap();
        server
            .ensure_prompt_upstreams_ready_until(&pool, tokio::time::Instant::now())
            .await;
        task.abort();
        assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn protected_scope_denies_builtin_prompt_for_disallowed_service() {
        let server = prompt_test_server(McpRouteScope::protected_subset(
            "ops",
            ["gateway-alpha"],
            ["gateway"],
            false,
        ));
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let mut request = GetPromptRequestParams::new("run-action");
        request.arguments = Some(
            std::iter::once(("service".to_string(), Value::String("deploy".to_string()))).collect(),
        );

        let err = running
            .service()
            .get_prompt_impl(request, request_context(running.peer().clone()))
            .await
            .expect_err("disallowed built-in prompt service must be denied");

        assert_eq!(
            err.data.as_ref().expect("error data")["kind"],
            serde_json::json!("route_scope_denied")
        );
    }

    #[tokio::test]
    async fn list_prompts_rejects_invalid_cursor() {
        let server = prompt_test_server(McpRouteScope::Root);
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let request = PaginatedRequestParams::default().with_cursor(Some("bad".to_string()));

        let err = running
            .service()
            .list_prompts_impl(Some(request), request_context(running.peer().clone()))
            .await
            .expect_err("invalid cursor");

        assert_eq!(
            err.data.as_ref().expect("error data")["kind"],
            serde_json::json!("invalid_cursor")
        );
    }

    #[tokio::test]
    async fn list_prompts_includes_required_private_cache_metadata() {
        let server = prompt_test_server(McpRouteScope::Root);
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );

        let result = running
            .service()
            .list_prompts_impl(None, request_context(running.peer().clone()))
            .await
            .expect("prompt list");

        assert_eq!(result.ttl_ms, Some(0));
        assert_eq!(result.cache_scope, Some(rmcp::model::CacheScope::Private));
        let wire = serde_json::to_value(result).expect("serialize prompt list");
        assert_eq!(wire["resultType"], "complete");
        assert_eq!(wire["ttlMs"], 0);
        assert_eq!(wire["cacheScope"], "private");
    }

    #[tokio::test]
    async fn protected_scope_allows_builtin_prompt_for_allowed_service() {
        let server = prompt_test_server(McpRouteScope::protected_subset(
            "ops",
            ["gateway-alpha"],
            ["gateway"],
            false,
        ));
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let mut request = GetPromptRequestParams::new("run-action");
        request.arguments = Some(
            std::iter::once(("service".to_string(), Value::String("gateway".to_string())))
                .collect(),
        );

        let prompt = complete_prompt(
            running
                .service()
                .get_prompt_impl(request, request_context(running.peer().clone()))
                .await
                .expect("allowed built-in prompt service"),
        );

        assert!(
            prompt
                .description
                .as_deref()
                .is_some_and(|description| description.contains("gateway"))
        );
    }
}

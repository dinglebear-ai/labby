//! `impl CodeModeHost for GatewayManager`: the gateway's binding of the
//! extracted Code Mode kernel to its upstream MCP proxy pool.
//!
//! This is where gateway/upstream vocabulary is legitimately reintroduced: the
//! crate's neutral `CodeModeHost` methods are implemented in terms of the live
//! `UpstreamPool`, `UpstreamTool`, `UpstreamRuntimeOwner`, OAuth subjects, and
//! the snippet store. The crate never sees any of it.

use labby_codemode::labels::LabelSource;
use labby_codemode::snippet::store::{
    builtin_snippet_dir, code_for_snippet, merge_snippet_input, resolve_snippet_for_agent,
};
use labby_codemode::{
    CatalogDescriptor, CodeModeCallError, CodeModeCaller, CodeModeCatalogKind, CodeModeConfig,
    CodeModeErrorOrigin, CodeModeHost, CodeModeSideEffectRisk, CodeModeSurface,
    CodeModeToolSafetyHints, ResolvedSnippet, RunnerPool, ToolCallOutcome, ToolScope, ToolsRender,
    UiLink, destructive_permitted, discovery_entry_visible, discovery_render_params,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use crate::interceptors::{InterceptTarget, InterceptedCall, InterceptorRefusal};
use labby_primitives::trace::{LabbyTraceCorrelation, TraceContext};
use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult};
use serde_json::{Map, Value};

use crate::gateway::SHARED_GATEWAY_OAUTH_SUBJECT;
use crate::gateway::manager::GatewayManager;
use crate::gateway::manager::linked::{self, runs_linked_code};
use crate::gateway::palette::CapabilityContract;
use crate::labels::{CalledTool, LabelRules, Undo, undo_label};
use crate::trace_context::{inject_outbound_tool_trace, instrument_outbound_future};
use crate::upstream::pool::a2ui;
use crate::upstream::pool::linked::is_linked_tool;
use crate::upstream::pool::linked_wire::mark;
use crate::upstream::pool::{CapabilityCallError, CheckedToolCallError};
use crate::upstream::tool_error::mcp_error_data_kind;
use crate::upstream::types::{UpstreamRuntimeOwner, UpstreamTool};
use labby_runtime::caller_auth::{
    CALLER_AUTH_META_KEY, CALLER_UPSTREAM_SCOPE_META_KEY, PropagatedCallerAuth,
    PropagatedCallerUpstreamScope,
};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{CodeModeSearchConfig, CodeModeSearchKind};
use labby_runtime::lab_home;

use super::search;
use super::sign_in;
use super::tool_error::{completed_tool_error, upstream_tool_safety};
use super::validate_code_mode_params_against_schema;
use crate::gateway::sign_in::SignInRights;

#[cfg(not(test))]
const CODE_MODE_SKILL_CATALOG_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(test)]
const CODE_MODE_SKILL_CATALOG_TIMEOUT: Duration = Duration::from_millis(50);

pub(crate) struct CheckedToolCallOutcome {
    pub(crate) outcome: ToolCallOutcome,
    pub(crate) contract_hash: String,
    pub(crate) catalog_revision: String,
}

struct CheckedDispatch {
    safety: CodeModeToolSafetyHints,
    contract_hash: String,
}

struct CoreProviderCancelOnDrop {
    provider: crate::core_provider::CoreProviderClient,
    assertion: String,
    request_id: String,
    armed: bool,
}

impl CoreProviderCancelOnDrop {
    fn new(
        provider: crate::core_provider::CoreProviderClient,
        assertion: String,
        request_id: String,
    ) -> Self {
        Self {
            provider,
            assertion,
            request_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CoreProviderCancelOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let provider = self.provider.clone();
        let assertion = self.assertion.clone();
        let request_id = self.request_id.clone();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                surface = "dispatch",
                service = "code_mode",
                action = "core_provider.cancel",
                "could not schedule Core provider cancellation without a Tokio runtime"
            );
            return;
        };
        runtime.spawn(async move {
            match provider.cancel(&assertion, &request_id).await {
                Ok(_) => tracing::info!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "core_provider.cancel",
                    "cancelled an abandoned Core provider call"
                ),
                Err(error) => tracing::warn!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "core_provider.cancel",
                    error = %error,
                    "could not cancel an abandoned Core provider call"
                ),
            }
        });
    }
}

fn stable_request_tag(parent_request_id: &str) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(parent_request_id.as_bytes());
    hex::encode(&digest[..6])
}

fn semantic_candidate_ids<'a>(
    entries: &'a [CatalogDescriptor],
    scope: &ToolScope,
    kinds: &[CodeModeCatalogKind],
) -> std::collections::BTreeSet<&'a str> {
    entries
        .iter()
        .filter(|entry| {
            discovery_entry_visible(entry, scope)
                && (kinds.is_empty() || kinds.contains(&entry.kind))
        })
        .map(|entry| entry.id.as_str())
        .collect()
}

fn configured_catalog_kinds(config: &CodeModeSearchConfig) -> Vec<CodeModeCatalogKind> {
    config
        .kinds
        .iter()
        .map(|kind| match kind {
            CodeModeSearchKind::Tool => CodeModeCatalogKind::Tool,
            CodeModeSearchKind::Skill => CodeModeCatalogKind::Skill,
            CodeModeSearchKind::Command => CodeModeCatalogKind::Command,
            CodeModeSearchKind::Prompt => CodeModeCatalogKind::Prompt,
            CodeModeSearchKind::Subagent => CodeModeCatalogKind::Subagent,
            CodeModeSearchKind::Snippet => CodeModeCatalogKind::Snippet,
        })
        .collect()
}

impl GatewayManager {
    async fn read_resource_direct(
        &self,
        uri: String,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<Value, ToolError> {
        super::resources::validate_read_uri(&uri)?;
        if uri.starts_with("lab://gateway/") || uri == "lab://capabilities" {
            return super::resources::read_local_resource(self, &uri, caller, scope).await;
        }
        if uri.starts_with("stash://") {
            return super::resources::read_stash_resource(self, &uri, surface, scope).await;
        }
        if !scope.allows_resources() {
            return Err(ToolError::Sdk {
                sdk_kind: "forbidden".into(),
                message: "upstream resources are disabled by the Code Mode scope".into(),
            });
        }
        let allowed = self.scope_upstreams(scope).await;
        let allowed = allowed.as_ref();
        if let Some(upstream) = uri
            .strip_prefix("lab://upstream/")
            .and_then(|rest| rest.split_once('/').map(|(name, _)| name))
            && allowed.is_none_or(|allowed| allowed.contains(upstream))
            && let Some(config) = self.upstream_config(upstream).await
            && config.serves_resources()
            && config.oauth.is_none()
        {
            let owner = runtime_owner(caller, surface);
            self.ensure_upstream_call_ready(upstream, Some(&owner), None)
                .await?;
        }
        let Some(pool) = self.current_pool().await else {
            return Err(ToolError::Sdk {
                sdk_kind: "provider_unavailable".to_string(),
                message: "gateway upstream pool is unavailable".to_string(),
            });
        };

        let result = if uri.starts_with("lab://upstream/") {
            let upstream = uri
                .strip_prefix("lab://upstream/")
                .and_then(|rest| rest.split('/').next())
                .filter(|name| !name.is_empty())
                .ok_or_else(|| ToolError::Sdk {
                    sdk_kind: "invalid_param".to_string(),
                    message: "resource URI must include an upstream name".to_string(),
                })?;
            if allowed.is_some_and(|allowed| !allowed.contains(upstream)) {
                return Err(ToolError::Sdk {
                    sdk_kind: "forbidden".to_string(),
                    message: format!(
                        "resource upstream `{upstream}` is outside this Code Mode scope"
                    ),
                });
            }

            // OAuth upstreams require the caller's subject-scoped connection,
            // matching the native MCP resource path. Plain upstreams use the
            // shared pool path.
            if let Some(config) = self.upstream_config(upstream).await
                && config.oauth.is_some()
            {
                if !config.serves_resources() {
                    return Err(ToolError::Sdk {
                        sdk_kind: "forbidden".into(),
                        message: format!("resource proxying is disabled for upstream `{upstream}`"),
                    });
                }
                let subject = oauth_subject(caller)
                    .filter(|subject| !subject.is_empty())
                    .ok_or_else(|| ToolError::Sdk {
                        sdk_kind: "forbidden".to_string(),
                        message: format!(
                            "resource upstream `{upstream}` requires a caller OAuth subject"
                        ),
                    })?;
                Some(
                    pool.subject_scoped_read_resource_request_typed(
                        &config,
                        subject,
                        rmcp::model::ReadResourceRequestParams::new(&*uri),
                    )
                    .await,
                )
            } else {
                pool.read_upstream_resource_request_allowed_typed(
                    rmcp::model::ReadResourceRequestParams::new(&*uri),
                    allowed,
                )
                .await
            }
        } else if crate::upstream::pool::is_native_ui_uri(&uri) {
            pool.read_upstream_ui_resource_allowed_typed(&uri, allowed)
                .await
        } else {
            None
        };

        let result = result.ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("resource `{uri}` was not found or is not exposed"),
        })?;
        let result = result.map_err(|error| {
            let (kind, message) = code_mode_capability_error_info(&error);
            ToolError::Sdk {
                sdk_kind: kind.to_owned(),
                message,
            }
        })?;
        serde_json::to_value(result).map_err(|err| {
            ToolError::internal_message(format!("failed to serialize resource: {err}"))
        })
    }

    async fn get_prompt_direct(
        &self,
        prompt: String,
        arguments: Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<Value, ToolError> {
        let super::completion::PromptRoute {
            config,
            native_name,
            pool,
        } = super::completion::prompt_route(self, &prompt, caller, scope).await?;
        let upstream = config.name.as_str();

        let arguments = arguments
            .as_object()
            .cloned()
            .ok_or_else(|| ToolError::InvalidParam {
                message: "prompt arguments must be an object".to_string(),
                param: "arguments".to_string(),
            })?;
        let params = rmcp::model::GetPromptRequestParams::new(format!("{upstream}/{native_name}"))
            .with_arguments(arguments);

        let result = if config.oauth.is_some() {
            let subject = oauth_subject(caller)
                .filter(|subject| !subject.is_empty())
                .ok_or_else(|| ToolError::Sdk {
                    sdk_kind: "forbidden".to_string(),
                    message: format!(
                        "prompt upstream `{upstream}` requires a caller OAuth subject"
                    ),
                })?;
            pool.subject_scoped_get_prompt_typed(&config, subject, params)
                .await
                .map_err(prompt_fetch_error)?
        } else {
            let owner = runtime_owner(caller, surface);
            self.ensure_upstream_call_ready(upstream, Some(&owner), None)
                .await?;
            pool.get_prompt_typed(upstream, params)
                .await
                .ok_or_else(|| ToolError::Sdk {
                    sdk_kind: "not_found".to_string(),
                    message: format!("prompt `{prompt}` was not found"),
                })?
                .map_err(prompt_fetch_error)?
        };

        serde_json::to_value(result).map_err(|error| {
            ToolError::internal_message(format!("failed to serialize prompt result: {error}"))
        })
    }

    /// Put a call that the host serves without an MCP connection before its
    /// interceptors. Arguments that are no object go on to be refused. Who makes
    /// the call tells the recorders, once nothing can stop it any more.
    #[allow(clippy::result_large_err)] // The host contract's own error.
    async fn intercept_host_call(
        &self,
        target: InterceptTarget<'_>,
        id: &str,
        tool: &str,
        params: Value,
    ) -> Result<(Value, Option<InterceptedCall>), CodeModeCallError> {
        let Value::Object(arguments) = params else {
            return Ok((params, None));
        };
        let mut request = CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments);
        let call = self
            .intercept_tool_call(target, &mut request)
            .await
            .map_err(|refusal| interceptor_call_error(&refusal, id))?;
        Ok((Value::Object(request.arguments.unwrap_or_default()), call))
    }

    async fn code_mode_catalog_for_caller(
        &self,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        include_snippets: bool,
        use_cache: bool,
        allow_cold_connect: bool,
    ) -> Result<ToolsRender, ToolError> {
        let owner = runtime_owner(caller, surface);
        let oauth_subject = oauth_subject(caller);
        let allowed = self.scope_upstreams(scope).await;
        let render = search::build_tools_render(
            self,
            allow_cold_connect,
            &owner,
            oauth_subject,
            allowed.as_ref(),
            scope,
            include_snippets,
            use_cache,
            caller,
            surface,
        )
        .await?;

        let Some(provider) = self.core_provider_client.as_ref() else {
            return Ok(render);
        };
        let Some(assertion) = caller.host_provider_token() else {
            return Ok(render);
        };
        if scope
            .allowed_namespaces()
            .is_some_and(|allowed| !allowed.contains(crate::core_provider::CORE_PROVIDER_NAMESPACE))
        {
            return Ok(render);
        }

        match provider.code_mode_catalog(assertion).await {
            Ok(core_tools) => crate::core_provider::merge_tools_render(render, core_tools, scope)
                .map_err(|_| ToolError::Sdk {
                    sdk_kind: "provider_incompatible".to_string(),
                    message: "Unraid Core provider returned an incompatible catalog".to_string(),
                }),
            Err(error) => {
                tracing::warn!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "core_provider.catalog",
                    error = %error,
                    "Unraid Core provider catalog is unavailable"
                );
                Ok(render)
            }
        }
    }

    pub(crate) async fn code_mode_metadata_entries(
        &self,
        caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Vec<CatalogDescriptor> {
        let mut entries = BTreeMap::<String, CatalogDescriptor>::new();

        if (matches!(caller.without_authority(), CodeModeCaller::TrustedLocal)
            || caller
                .host_context()
                .is_some_and(|context| context.skill_context_token.is_some()))
            && let Some(provider) = self.code_mode_skill_provider.as_ref()
        {
            match tokio::time::timeout(
                CODE_MODE_SKILL_CATALOG_TIMEOUT,
                provider.bootstrap(caller, scope),
            )
            .await
            {
                Ok(Ok(skills)) => {
                    for skill in skills {
                        let namespace = skill
                            .uri
                            .strip_prefix("skill://")
                            .and_then(|rest| rest.split('/').next())
                            .filter(|value| !value.is_empty())
                            .unwrap_or("skills");
                        let tags = std::iter::once(format!("uri:{}", skill.uri))
                            .chain(skill.tags)
                            .collect();
                        let descriptor = CatalogDescriptor::metadata(
                            CodeModeCatalogKind::Skill,
                            namespace,
                            &format!("skill::{}", skill.uri),
                            &skill.name,
                            skill.description.as_deref().unwrap_or("Agent Skill"),
                            tags,
                        );
                        entries.insert(descriptor.id.clone(), descriptor);
                    }
                }
                Ok(Err(error)) => tracing::warn!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "catalog.skills",
                    error = %error,
                    "Code Mode Skill catalog projection failed open"
                ),
                Err(_elapsed) => tracing::warn!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "catalog.skills",
                    timeout_ms = CODE_MODE_SKILL_CATALOG_TIMEOUT.as_millis(),
                    "Code Mode Skill catalog projection timed out and failed open"
                ),
            }
        }

        let Some(pool) = self.current_pool().await else {
            return entries.into_values().collect();
        };
        let allowed = self.scope_upstreams(scope).await;
        let allowed = allowed.as_ref();

        // Same cache-only contract as the MCP resources/list handler: warm
        // never-listed peers, then read the snapshots instead of fanning out.
        // Prompts follow it too: a live `prompts/list` fan-out here would put
        // the slowest upstream's prompt listing on every run (and every
        // sandbox `search()`), and one upstream stalled on `prompts/list` would
        // time out proxy generation for every run whose scope includes it.
        // The two bounded cold waits are independent, so run them together.
        tokio::join!(
            pool.ensure_resource_snapshots_allowed(allowed),
            pool.ensure_prompt_snapshots_allowed(allowed),
        );
        for listed in pool
            .cached_upstream_resources_with_provenance_allowed(allowed)
            .await
        {
            let resource = listed.resource;
            let mut tags = vec![format!("uri:{}", resource.uri)];
            if let Some(mime) = resource.mime_type.as_deref() {
                tags.push(format!("mime:{mime}"));
            }
            let display_name = resource.title.as_deref().unwrap_or(&resource.name);
            let descriptor = CatalogDescriptor::metadata(
                CodeModeCatalogKind::Resource,
                &listed.upstream_name,
                &format!("resource::{}::{}", listed.upstream_name, listed.native_uri),
                display_name,
                resource.description.as_deref().unwrap_or("MCP Resource"),
                tags,
            );
            entries.insert(descriptor.id.clone(), descriptor);
        }

        // Degrades per upstream: one upstream whose listing was rejected is
        // skipped rather than hiding every other upstream's prompts.
        for route in pool.cached_prompt_routes_allowed(allowed).await {
            let upstream = route.upstream_name.as_ref();
            let native_name = route.native_name.as_ref();
            let prompt = &route.prompt;
            let mut tags = prompt
                .arguments
                .as_ref()
                .into_iter()
                .flatten()
                .map(|argument| format!("arg:{}", argument.name))
                .collect::<Vec<_>>();
            tags.push(format!("prompt:{upstream}/{native_name}"));
            let display_name = prompt.title.as_deref().unwrap_or(native_name);
            let descriptor = CatalogDescriptor::metadata(
                CodeModeCatalogKind::Prompt,
                upstream,
                &format!("prompt::{upstream}::{native_name}"),
                display_name,
                prompt.description.as_deref().unwrap_or("MCP Prompt"),
                tags,
            );
            entries.insert(descriptor.id.clone(), descriptor);
        }

        let config = self.current_config().await;
        let oauth_configs = config
            .upstream
            .into_iter()
            .filter(|config| {
                config.enabled
                    && config.oauth.is_some()
                    && allowed.is_none_or(|allowed| allowed.contains(&config.name))
            })
            .collect::<Vec<_>>();

        if !oauth_configs.is_empty()
            && let Some(subject) = oauth_subject(caller)
            && !subject.is_empty()
        {
            for resource in pool.subject_scoped_resources(&oauth_configs, subject).await {
                let Some(upstream) = resource
                    .uri
                    .strip_prefix("lab://upstream/")
                    .and_then(|rest| rest.split('/').next())
                    .filter(|value| !value.is_empty())
                else {
                    continue;
                };
                let mut tags = vec![format!("uri:{}", resource.uri)];
                if let Some(mime) = resource.mime_type.as_deref() {
                    tags.push(format!("mime:{mime}"));
                }
                let display_name = resource.title.as_deref().unwrap_or(&resource.name);
                let native_uri = resource
                    .uri
                    .strip_prefix(&format!("lab://upstream/{upstream}/"))
                    .unwrap_or(&resource.uri);
                let descriptor = CatalogDescriptor::metadata(
                    CodeModeCatalogKind::Resource,
                    upstream,
                    &format!("resource::{upstream}::{native_uri}"),
                    display_name,
                    resource.description.as_deref().unwrap_or("MCP Resource"),
                    tags,
                );
                entries.insert(descriptor.id.clone(), descriptor);
            }

            for prompt in pool
                .subject_scoped_prompts(&oauth_configs, subject, &[])
                .await
            {
                let Some((upstream, native_name)) = prompt.name.split_once('/') else {
                    continue;
                };
                let mut tags = prompt
                    .arguments
                    .as_ref()
                    .into_iter()
                    .flatten()
                    .map(|argument| format!("arg:{}", argument.name))
                    .collect::<Vec<_>>();
                tags.push(format!("prompt:{}", prompt.name));
                let display_name = prompt.title.as_deref().unwrap_or(native_name);
                let descriptor = CatalogDescriptor::metadata(
                    CodeModeCatalogKind::Prompt,
                    upstream,
                    &format!("prompt::{upstream}::{native_name}"),
                    display_name,
                    prompt.description.as_deref().unwrap_or("MCP Prompt"),
                    tags,
                );
                entries.insert(descriptor.id.clone(), descriptor);
            }
        }

        entries.into_values().collect()
    }
}

/// What a call tells the server, such as a linked Labby, about the run it comes
/// from.
#[derive(Debug, Clone, Copy, Default)]
struct LinkCall<'a> {
    /// Links the run itself already came through.
    hops: u64,
    read_only: bool,
    /// It runs code there, which can call on in turn.
    runs_code: bool,
    response_bytes: Option<u64>,
    /// The A2UI settings of the client behind the run.
    a2ui_client: Option<&'a Value>,
}

impl LinkCall<'_> {
    fn of(scope: &ToolScope) -> Self {
        Self {
            hops: scope.link_hops(),
            read_only: scope.is_read_only(),
            ..Self::default()
        }
    }
}

impl GatewayManager {
    /// One attempt at a script's tool call. CALLED receives the configured
    /// server it goes to, once that is known.
    #[allow(clippy::too_many_arguments, clippy::result_large_err)]
    async fn call_tool_once(
        &self,
        id: &str,
        params: Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: &labby_codemode::ExecCtx,
        called: &mut Option<String>,
        again: bool,
    ) -> Result<ToolCallOutcome, CodeModeCallError> {
        let (upstream, tool) =
            labby_codemode::split_namespaced_id(id).ok_or_else(|| ToolError::Sdk {
                sdk_kind: "invalid_code_mode_id".to_string(),
                message: format!("Code Mode ids must use <namespace>::<tool>: `{id}`"),
            })?;

        // The synthetic gateway peer has no access runtime or verified caller
        // identity. Personal OAuth uses the product host's request-bound
        // authority adapter, never generic in-process dispatch.
        if is_in_process_upstream(upstream) && tool == "gateway.gateway.oauth.authorize" {
            let intercept = self.intercept_host_call(InterceptTarget::Labby, id, tool, params);
            let (params, mut intercepted) = Box::pin(intercept).await?;
            let outcome = self
                .call_personal_oauth_from_code_mode(
                    id,
                    upstream,
                    tool,
                    params,
                    caller,
                    surface,
                    scope,
                    intercepted.as_mut(),
                )
                .await
                .map_err(|error| *error)?;
            return Box::pin(intercept_host_outcome(intercepted, id, outcome)).await;
        }

        if crate::gateway::code_mode::native::is_native_namespace(upstream)
            && let Some((token, provider)) = self.code_mode_native_token(scope, surface).await
        {
            return Box::pin(self.call_native_from_code_mode(
                token,
                provider.as_ref(),
                tool,
                params,
                caller,
                surface,
                scope,
                ctx,
            ))
            .await
            .map_err(|error| *error);
        }

        if upstream == crate::core_provider::CORE_PROVIDER_NAMESPACE {
            let intercept =
                self.intercept_host_call(InterceptTarget::Server(upstream), id, tool, params);
            let (params, mut intercepted) = Box::pin(intercept).await?;
            let outcome = Box::pin(self.call_core_provider(
                tool,
                params,
                caller,
                surface,
                scope,
                ctx.clone(),
                intercepted.as_mut(),
            ))
            .await
            .map_err(|error| *error)?;
            return Box::pin(intercept_host_outcome(intercepted, id, outcome)).await;
        }
        if let Some(link) = linked::snippet_call_link(upstream) {
            *called = Some(link.to_owned());
            return Box::pin(
                self.call_linked_snippet(link, tool, params, caller, surface, scope, ctx, again),
            )
            .await
            .map_err(Into::into);
        }
        let owner = runtime_owner(caller, surface);
        let oauth_subject = oauth_subject(caller);

        // A name that is no configured upstream's may be one behind a linked
        // Labby. The call then goes to the link, under the name it uses.
        let (upstream, upstream_tool, linked_id) =
            match self.canonical_code_mode_upstream(upstream, scope).await {
                Ok(upstream) => {
                    *called = Some(upstream.clone());
                    let resolved = Box::pin(self.resolve_code_mode_upstream_tool(
                        &upstream,
                        tool,
                        Some(&owner),
                        oauth_subject,
                    ))
                    .await
                    .map_err(sign_in::readiness_error)?;
                    (upstream, resolved, None)
                }
                Err(not_local) => {
                    let target = self
                        .resolve_linked_call(upstream, tool, caller, scope, not_local)
                        .await?;
                    (target.link, target.tool, Some(target.id))
                }
            };
        *called = Some(upstream.clone());
        let upstream = upstream.as_str();
        let tool_name = upstream_tool.tool.name.to_string();
        let tool = tool_name.as_str();
        let sent_id = format!("{upstream}::{tool}");
        let shown_id = linked_id.clone().unwrap_or_else(|| sent_id.clone());

        // These carry what a person did on an A2UI surface. The extension
        // forbids a model to call them.
        if a2ui::is_reserved_tool(tool) {
            return Err(ToolError::Sdk {
                sdk_kind: "forbidden".to_string(),
                message: format!("Tool `{shown_id}` is reserved for A2UI surfaces; only the client that draws a surface calls it."),
            }
            .into());
        }

        // Discovery is advisory; authorization is checked again against the
        // live descriptor immediately before invocation so an annotation
        // change or stale render cannot turn a read-only run into a write.
        if scope.is_read_only() && !tool_is_explicitly_read_only(&upstream_tool) {
            tracing::warn!(
                surface = "dispatch",
                service = "code_mode",
                action = "codemode.read",
                upstream,
                tool,
                kind = "forbidden",
                "blocked tool without an explicit read-only annotation"
            );
            return Err(ToolError::Sdk {
                sdk_kind: "forbidden".to_string(),
                message: format!(
                    "Tool `{shown_id}` is not available in a read-only Code Mode run (`codemode_read`): the upstream does not annotate it `readOnlyHint: true`. Use the `codemode` tool to call it (requires the `lab` or `lab:admin` scope); if this client only holds `lab:read`, reconnect it with the `lab` scope."
                ),
            }
            .into());
        }

        if !tool_is_explicitly_read_only(&upstream_tool) {
            Box::pin(labby_codemode::recorder::may_change(&shown_id)).await?;
        }

        // A destructive tool the caller is not otherwise permitted to run is
        // hard-`forbidden`. Code Mode execution is already scope-gated; there is
        // no pause/confirm dance on top of it — `destructive_permitted` is the
        // only gate.
        let requires_approval =
            upstream_tool.destructive && !destructive_permitted(surface, caller);
        if requires_approval {
            tracing::warn!(
                surface = "dispatch",
                service = "code_mode",
                action = "codemode",
                upstream = upstream,
                tool = tool,
                kind = "forbidden",
                "blocked destructive Code Mode tool call for non-execute caller"
            );
            return Err(ToolError::Sdk {
                sdk_kind: "forbidden".to_string(),
                message: format!("Tool `{shown_id}` requires Code Mode execute permission."),
            }
            .into());
        }
        // Files extension: artifact and Stash handles become FileInputs, which
        // the host uploads itself when the upstream asks for them, or the
        // file's contents as a string where the script asked for that.
        // A Stash file is opened as the caller, and only where the run could
        // call Labby's own `stash` service.
        let stash = super::files::RunStash {
            manager: self,
            surface,
            scope,
        };
        let (params, files) = super::files::prepare_file_arguments(
            params,
            upstream_tool.tool.input_schema.as_ref(),
            super::files::FileSources {
                artifacts: ctx.artifacts.as_ref(),
                stash: Some(&stash),
            },
        )
        .await?;
        validate_code_mode_params_against_schema(&params, upstream_tool.input_schema.as_deref())?;
        let tool_ui = upstream_tool.tool.meta.as_ref().and_then(widget_link);
        let drawing_tool = Box::new(upstream_tool.tool.clone());
        let checked_contract_hash =
            CapabilityContract::execution_hash_from_upstream_tool(&upstream_tool)?;
        let correlation = match (ctx.execution_id.as_deref(), ctx.call_ordinal) {
            (Some(execution_id), Some(call_ordinal)) => Some(
                LabbyTraceCorrelation::new(execution_id, call_ordinal).map_err(|error| {
                    CodeModeCallError::new(
                        "server_error",
                        format!("host trace correlation is invalid: {error}"),
                    )
                    .with_tool(id.to_string())
                    .with_origin(CodeModeErrorOrigin::CodeMode)
                    .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
                })?,
            ),
            _ => None,
        };
        // Input keys must stay unique for the whole run: the protocol seq is,
        // but for a call repeated after a sign-in.
        let input_prefix = question_prefix(ctx.seq, again);
        let input_handle = ctx
            .input
            .as_ref()
            .map(|input| (input, input_prefix.as_str()));
        let mut outcome = Box::pin(self.execute_upstream_tool_checked_traced(
            upstream,
            tool,
            params,
            &owner,
            oauth_subject,
            Some(propagated_caller_auth(caller)),
            // The scope names what is behind a link, not the link, and has
            // been applied to that name above.
            match linked_id {
                Some(_) => None,
                None => Some(PropagatedCallerUpstreamScope::new(
                    self.scope_upstreams(scope).await,
                )),
            },
            Some(upstream_tool),
            &checked_contract_hash,
            destructive_permitted(surface, caller),
            "forbidden",
            ctx.trace_context.as_deref(),
            correlation.as_ref(),
            input_handle,
            ctx.progress.as_ref(),
            files.as_ref(),
            LinkCall {
                a2ui_client: ctx.a2ui_client.as_ref(),
                ..LinkCall::of(scope)
            },
            Some((&ctx.labels, &shown_id)),
        ))
        .await
        .map_err(|error| linked::with_shown_id(error, &sent_id, &shown_id))?
        .outcome;
        let trusted = self.trusts_upstream_ui(upstream).await;
        link_ui(&mut outcome, upstream, &drawing_tool, tool_ui, trusted);
        if let Some(artifacts) = ctx.artifacts.as_ref() {
            self.keep_returned_files(&mut outcome, surface, scope, artifacts)
                .await;
        }
        Ok(outcome)
    }
}

impl CodeModeHost for GatewayManager {
    async fn list_tools(
        &self,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        include_snippets: bool,
        use_cache: bool,
    ) -> Result<ToolsRender, ToolError> {
        self.code_mode_catalog_for_caller(caller, surface, scope, include_snippets, use_cache, true)
            .await
    }

    async fn catalog_proxy_cache(
        &self,
        render: &ToolsRender,
    ) -> Option<Arc<labby_codemode::host::CatalogProxyCache>> {
        self.cached_catalog_render(&render.fingerprint)
            .await
            .filter(|cache| Arc::ptr_eq(&cache.entries, &render.entries))
            .map(|cache| cache.proxy_sources)
    }

    async fn call_tool(
        &self,
        id: &str,
        params: Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: labby_codemode::ExecCtx,
    ) -> Result<ToolCallOutcome, CodeModeCallError> {
        let started = std::time::Instant::now();
        let mut upstream = None;
        let error = match Box::pin(self.call_tool_once(
            id,
            params.clone(),
            caller,
            surface,
            scope,
            &ctx,
            &mut upstream,
            false,
        ))
        .await
        {
            Err(error) if sign_in::wants_sign_in(&error) => error,
            answered => return answered,
        };
        let (Some(upstream), Some(subject)) = (upstream, oauth_subject(caller)) else {
            return Err(error);
        };
        let rights = match caller {
            _ if caller.is_admin() => SignInRights::Admin,
            _ if caller.can_execute() => SignInRights::Write,
            _ => SignInRights::Read,
        };
        let help = self.sign_in_help(&upstream, subject, rights).await;
        if sign_in::lapsed_midway(&error) {
            return Err(sign_in::explained(
                error,
                &help,
                &upstream,
                sign_in::RunSignIn::Open,
            ));
        }
        let outcome = if self.signed_in_since(&upstream, subject, started) {
            sign_in::RunSignIn::Done
        } else {
            self.sign_in_during_run(&help, &ctx).await
        };
        tracing::info!(
            surface = surface.tag(),
            service = "code_mode",
            action = "upstream.sign_in",
            upstream = %upstream,
            outcome = ?outcome,
            "a Code Mode call needed a new upstream sign-in"
        );
        if outcome != sign_in::RunSignIn::Done {
            return Err(sign_in::explained(error, &help, &upstream, outcome));
        }
        match Box::pin(
            self.call_tool_once(id, params, caller, surface, scope, &ctx, &mut None, true),
        )
        .await
        {
            // Once is enough: a server that refuses a fresh sign-in would
            // send the person round in circles.
            Err(error) if sign_in::wants_sign_in(&error) => {
                self.sign_in_did_not_help(&upstream, subject, &ctx);
                let help = self.sign_in_help(&upstream, subject, rights).await;
                Err(sign_in::explained(
                    error,
                    &help,
                    &upstream,
                    sign_in::RunSignIn::Open,
                ))
            }
            answered => answered,
        }
    }

    async fn keep_artifact(
        &self,
        keep: labby_codemode::ArtifactToKeep,
        surface: CodeModeSurface,
        scope: &ToolScope,
        artifacts: labby_codemode::file_handles::RunArtifacts,
    ) -> Result<Option<Value>, ToolError> {
        // This save shows no question, so it may not stand in for one that does.
        if super::labels::own_service_asks("stash") {
            return if keep.choice == labby_codemode::StashChoice::Unsaid {
                Ok(None)
            } else {
                Err(ToolError::Sdk {
                    sdk_kind: "confirmation_required".to_string(),
                    message: "Labby's settings ask the user before every `labby::stash` call, and `writeArtifact` cannot ask. Call `labby::stash` with `stash.save_file` instead".to_string(),
                })
            };
        }
        match super::resources::stash_provider(self, surface, scope).await {
            Ok((token, provider)) => provider.keep_artifact(token, keep, artifacts).await,
            // Nobody asked, so a run that cannot use the Stash has lost nothing.
            Err(_) if keep.choice == labby_codemode::StashChoice::Unsaid => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn decide_local(
        &self,
        ctx: labby_codemode::ExecCtx,
        id: &str,
        params: &Value,
    ) -> labby_codemode::StepDecision {
        match super::labels::before_local_call(&ctx, id, params).await {
            Ok(()) => labby_codemode::StepDecision::Execute,
            Err(error) => labby_codemode::StepDecision::Refuse(error),
        }
    }

    async fn list_resources(
        &self,
        upstream: String,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<Value, ToolError> {
        super::resources::list_resources(self, &upstream, caller, surface, scope).await
    }

    async fn read_resource(
        &self,
        uri: String,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        seen: &(dyn Fn(&Value) + Sync),
    ) -> Result<Value, ToolError> {
        let refused =
            |refusal: InterceptorRefusal| interceptor_tool_error(&refusal, "readResource");
        let intercepted = self.intercept_resource(&uri, None).await.map_err(refused)?;
        let Some(mut call) = intercepted else {
            let result = self
                .read_resource_direct(uri, caller, surface, scope)
                .await?;
            seen(&result);
            return Ok(result);
        };
        call.commit();
        let result = self
            .read_resource_direct(uri, caller, surface, scope)
            .await?;
        seen(&result);
        call.respond(result).await.map_err(refused)
    }

    async fn prompt_server(
        &self,
        prompt: &str,
        caller: &CodeModeCaller,
        scope: &ToolScope,
    ) -> Option<String> {
        let (server, _) = prompt
            .strip_prefix("prompt::")
            .map_or_else(|| prompt.split_once('/'), |rest| rest.split_once("::"))?;
        if self.upstream_config(server).await.is_some() {
            return None;
        }
        let linked = self.linked_namespace(server, caller, scope).await;
        linked.ok().flatten().map(|(link, _)| link)
    }

    async fn resource_operation(
        &self,
        operation: &str,
        params: Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: labby_codemode::ExecCtx,
    ) -> Result<Value, ToolError> {
        super::resources::resource_operation(self, operation, params, caller, surface, scope, &ctx)
            .await
    }

    async fn list_resource_templates(
        &self,
        upstream: String,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<Value, ToolError> {
        Box::pin(super::completion::list_resource_templates(
            self, &upstream, caller, surface, scope,
        ))
        .await
    }

    async fn complete(
        &self,
        query: labby_codemode::CompletionQuery,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<Value, ToolError> {
        Box::pin(super::completion::complete(
            self, query, caller, surface, scope,
        ))
        .await
    }

    async fn list_events(
        &self,
        upstream: Option<String>,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<Value, ToolError> {
        Box::pin(super::events::list_events(
            self,
            upstream.as_deref(),
            caller,
            surface,
            scope,
        ))
        .await
    }

    async fn poll_events(
        &self,
        poll: labby_codemode::EventPoll,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<Value, ToolError> {
        Box::pin(super::events::poll_events(
            self, poll, caller, surface, scope,
        ))
        .await
    }

    async fn get_prompt(
        &self,
        prompt: String,
        arguments: Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        seen: &(dyn Fn(&Value) + Sync),
    ) -> Result<Value, ToolError> {
        let refused = |refusal: InterceptorRefusal| interceptor_tool_error(&refusal, "getPrompt");
        // Anything but an object is refused below, whatever an interceptor says.
        let mut object = arguments.as_object().cloned();
        let intercepted = self
            .intercept_prompt(&prompt, &mut object, None)
            .await
            .map_err(refused)?;
        let Some(mut call) = intercepted else {
            let result = self
                .get_prompt_direct(prompt, arguments, caller, surface, scope)
                .await?;
            seen(&result);
            return Ok(result);
        };
        let arguments = if arguments.is_object() {
            Value::Object(object.unwrap_or_default())
        } else {
            arguments
        };
        call.commit();
        let result = self
            .get_prompt_direct(prompt, arguments, caller, surface, scope)
            .await?;
        seen(&result);
        call.respond(result).await.map_err(refused)
    }

    async fn extension_request(
        &self,
        upstream: String,
        method: String,
        params: Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: labby_codemode::ExecCtx,
    ) -> Result<Value, ToolError> {
        super::extension_request::send(
            self, &upstream, &method, params, caller, surface, scope, &ctx,
        )
        .await
    }

    async fn list_skills(
        &self,
        caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<Value, ToolError> {
        let Some(provider) = self.code_mode_skill_provider.as_ref() else {
            return Ok(serde_json::json!({ "skills": [] }));
        };
        provider.list(caller, scope).await
    }

    async fn get_skill(
        &self,
        uri: String,
        caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<Value, ToolError> {
        let provider = self
            .code_mode_skill_provider
            .as_ref()
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Code Mode Skill provider is unavailable".to_string(),
            })?;
        provider.get(&uri, caller, scope).await
    }

    async fn read_skill(
        &self,
        uri: String,
        caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<Value, ToolError> {
        let provider = self
            .code_mode_skill_provider
            .as_ref()
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Code Mode Skill provider is unavailable".to_string(),
            })?;
        // The same file as `resources/read` of its URI.
        let refused = |refusal: InterceptorRefusal| interceptor_tool_error(&refusal, "readSkill");
        let Some(mut call) = self.intercept_resource(&uri, None).await.map_err(refused)? else {
            return provider.read(&uri, caller, scope).await;
        };
        call.commit();
        let mut file = provider.read(&uri, caller, scope).await?;
        let sent = skill_file_as_resource(&file);
        let answer = call.respond(sent.clone()).await.map_err(refused)?;
        if answer != sent {
            let changed = match answer["contents"].as_array().map(Vec::as_slice) {
                Some([one]) => one,
                _ => {
                    let reason = "a skill file must stay one resource".to_owned();
                    return Err(refused(call.withheld(reason)));
                }
            };
            file["text"] = changed["text"].clone();
            file["blob"] = changed["blob"].clone();
            // It was that of the file as its server holds it.
            file["digest"] = Value::Null;
        }
        Ok(file)
    }

    /// Buffer one `codemode.step` boundary for the run's `execution_id`.
    ///
    /// FAIL-OPEN + write-free on the runner drive loop: this only pushes a row
    /// into an in-memory per-execution buffer (nanoseconds, no SQLite I/O). The
    /// single bulk flush happens at the run boundary via `flush_step_journal`.
    /// A `None` `execution_id`/`step_ordinal` or unconfigured journal short-
    /// circuits to `Ok(())`. This method can never fail the run — the buffer
    /// push is infallible barring a poisoned mutex.
    async fn record_step(
        &self,
        ctx: labby_codemode::ExecCtx,
        name: &str,
        value: &Value,
    ) -> Result<(), ToolError> {
        let (Some(execution_id), Some(ordinal), Some(_store)) = (
            ctx.execution_id.as_ref(),
            ctx.step_ordinal,
            self.step_journal.as_ref(),
        ) else {
            return Ok(());
        };
        let row = crate::codemode_journal::StepJournalRow {
            execution_id: execution_id.to_string(),
            step_ordinal: ordinal,
            seq_base: ctx.seq,
            // Redact BOTH name (caller-authored JS) and value at rest. `name` is
            // a short label, so cap it on a char boundary BEFORE redacting so a
            // caller can't write a multi-MB step name into the durable DB (the
            // value path is bounded by `redact_journal_text`'s BoundedWriter).
            name: labby_runtime::agent_error::redact_secret_like_segments(cap_on_char_boundary(
                name,
                JOURNAL_NAME_CAP_BYTES,
            )),
            value: crate::codemode_journal::redact_journal_text(value, JOURNAL_VALUE_CAP_BYTES),
            ok: true,
            // Per-step elapsed isn't threaded in v1; owner identity is stamped
            // at flush from the run context.
            elapsed_ms: 0,
            recorded_at: unix_now(),
            actor_key: None,
            route_scope: String::new(),
            capability_filter_fingerprint: None,
            replayed_from: None,
        };
        self.step_buffers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(execution_id.to_string())
            .or_default()
            .push(row);
        // name/value are deliberately NOT logged: both are redacted at rest and
        // the identifiers below are sufficient to trace journaling.
        tracing::debug!(
            surface = "dispatch",
            service = labby_codemode::SERVICE,
            action = "step_journal.record",
            execution_id = %execution_id,
            step_ordinal = ordinal,
            "codemode.step journaled"
        );
        Ok(())
    }

    async fn resolve_snippet(
        &self,
        name: &str,
        input: Value,
    ) -> Result<ResolvedSnippet, ToolError> {
        let lab_home = lab_home();
        let builtin_dir = builtin_snippet_dir();
        let name = name.to_string();
        tokio::task::spawn_blocking(move || {
            let resolved = resolve_snippet_for_agent(&lab_home, &builtin_dir, &name)?;
            let input = merge_snippet_input(&resolved, input)?;
            let code = code_for_snippet(&resolved)?;
            Ok::<_, ToolError>(ResolvedSnippet {
                name: resolved.name,
                code,
                input,
            })
        })
        .await
        .map_err(|err| ToolError::internal_message(format!("snippet resolve task failed: {err}")))?
    }

    /// A snippet saved here, else one behind a linked Labby, which runs there.
    async fn resolve_snippet_for(
        &self,
        name: &str,
        input: Value,
        caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<ResolvedSnippet, ToolError> {
        let not_local = match self.resolve_snippet(name, input.clone()).await {
            // `<link>.<name>` is no name a snippet can be saved under here.
            Err(error) if error.kind() == "not_found" || name.contains('.') => error,
            settled => return settled,
        };
        match self.resolve_linked_snippet(name, caller, scope).await? {
            Some(target) => Ok(ResolvedSnippet {
                code: linked::snippet_code(&target),
                name: target.name,
                input,
            }),
            None => Err(not_local),
        }
    }

    fn record_snippet_call(&self, name: Option<&str>, outcome: &str, elapsed: Duration) {
        self.record_capability_use(crate::gateway::manager::CapabilityUse {
            capability: crate::usage::CAPABILITY_SNIPPETS,
            operation: "snippet.call",
            origin: crate::usage::LABBY_ORIGIN,
            name: name.unwrap_or(crate::usage::UNRESOLVED_NAME),
            outcome,
            elapsed,
            subject_scoped: false,
        });
    }

    async fn semantic_rank(
        &self,
        query: String,
        top_k: usize,
        kinds: &[CodeModeCatalogKind],
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<Vec<(String, f32)>, ToolError> {
        let config = self.code_mode_config().await.semantic_search;
        if !config.is_configured()
            || query.trim().is_empty()
            || !self.semantic_search_available().await
        {
            return Ok(Vec::new());
        }
        // Match discovery, including the caller's Core provider, using already connected upstreams.
        let (include_snippets, use_cache) = discovery_render_params(caller, surface, scope);
        let render = match self
            .code_mode_catalog_for_caller(
                caller,
                surface,
                scope,
                include_snippets,
                use_cache,
                false,
            )
            .await
        {
            Ok(render) => render,
            // Fail-open: a catalog build failure must not break search().
            Err(_) => return Ok(Vec::new()),
        };
        if !self.semantic_search_available().await {
            return Ok(Vec::new());
        }
        // Semantic ranking warms embeddings on demand over the FULL render
        // using the same fingerprint and entry set as catalog discovery;
        // ranking is then restricted to exactly the entry subset the
        // sandbox's own `__codemodeDiscovery` contains for this scope —
        // labby-codemode's `discovery_entry_visible`, the SAME function
        // `build_code_mode_proxy` filters with. This is the security
        // invariant: `rank_top_k_by_similarity_where` is only ever given scope-allowed
        // ids, so it is structurally impossible to return an id the sandbox
        // cannot see.
        let endpoint = config.tei_url.as_deref().expect("configured TEI endpoint");
        let vectors = self
            .ensure_embeddings_at(endpoint, &render.embedding_fingerprint, &render.entries)
            .await;
        if vectors.is_empty() {
            return Ok(Vec::new());
        }
        let allowed_ids = semantic_candidate_ids(&render.entries, scope, kinds);
        if !vectors
            .iter()
            .any(|(id, _)| allowed_ids.contains(id.as_str()))
        {
            return Ok(Vec::new());
        }
        let query_vec = match super::embeddings::embed_via_tei(endpoint, &[query]).await {
            Ok(mut v) if !v.is_empty() => v.remove(0),
            Ok(_) => return Ok(Vec::new()),
            Err(err) => {
                self.record_semantic_search_failure(&err.to_string()).await;
                return Ok(Vec::new());
            }
        };
        self.record_semantic_search_recovery().await;
        Ok(super::embeddings::rank_top_k_by_similarity_where(
            &query_vec,
            &vectors,
            top_k,
            |id| allowed_ids.contains(id),
        ))
    }

    async fn search_artifacts(
        &self,
        query: String,
        limit: usize,
        kinds: &[CodeModeCatalogKind],
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<labby_codemode::ArtifactSearchResult, ToolError> {
        let Some(provider) = self.code_mode_artifact_search_provider.as_ref() else {
            return Ok(labby_codemode::ArtifactSearchResult::default());
        };
        let search_config = self.code_mode_config().await.search;
        if search_config.sources.is_empty() || search_config.kinds.is_empty() {
            return Ok(labby_codemode::ArtifactSearchResult::default());
        }
        let configured_kinds = configured_catalog_kinds(&search_config);
        let effective_kinds = if kinds.is_empty() {
            configured_kinds
        } else {
            kinds
                .iter()
                .copied()
                .filter(|kind| configured_kinds.contains(kind))
                .collect()
        };
        if effective_kinds.is_empty() {
            return Ok(labby_codemode::ArtifactSearchResult::default());
        }
        provider
            .search(
                &query,
                limit.min(51),
                &effective_kinds,
                &search_config,
                caller,
                surface,
                scope,
            )
            .await
    }

    async fn config(&self) -> CodeModeConfig {
        self.code_mode_config().await
    }

    fn runner_pool(&self) -> &RunnerPool {
        self.code_mode_runner_pool()
    }

    fn openapi_registry(&self) -> labby_openapi::OpenApiRegistry {
        self.openapi_registry.clone()
    }

    fn openapi_http_client(&self) -> reqwest::Client {
        self.openapi_http_client.clone()
    }

    async fn resolve_openapi_credential(
        &self,
        label: &str,
        operation_id: &str,
        caller: &CodeModeCaller,
    ) -> Result<Option<labby_openapi::OpenApiCredential>, ToolError> {
        let operation = self
            .openapi_registry
            .operation(label, operation_id)
            .map_err(ToolError::from)?;
        let Some(upstream) = operation.oauth_upstream.as_deref() else {
            return Ok(None);
        };
        let subject = caller
            .subject()
            .filter(|subject| !subject.is_empty())
            .ok_or_else(|| ToolError::Forbidden {
                message: "subject-scoped OpenAPI requires an authenticated caller".into(),
                required_scopes: vec!["lab".into()],
            })?;
        let manager = self
            .upstream_oauth_manager_for_subject(upstream, subject)
            .await?
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "not_found".into(),
                message: format!("OAuth upstream '{upstream}' is not configured"),
            })?;
        let token = manager
            .access_token_for_subject(subject)
            .await
            .map_err(crate::gateway::oauth_lifecycle::tool_error_from_oauth)?;
        Ok(Some(labby_openapi::OpenApiCredential::PerRequest(
            Arc::new(move |request| {
                let token = token.clone();
                Box::pin(async move { labby_auth::upstream::dpop::send(request, &token).await })
            }),
        )))
    }
}

pub(crate) fn tool_is_explicitly_read_only(tool: &UpstreamTool) -> bool {
    rmcp_tool_is_explicitly_read_only(&tool.tool) && !tool.destructive
}

fn rmcp_tool_is_explicitly_read_only(tool: &rmcp::model::Tool) -> bool {
    tool.annotations.as_ref().is_some_and(|annotations| {
        // MCP's destructive hint is optional and only meaningful for tools that
        // are not read-only. Its absence must not disqualify an explicit
        // readOnlyHint=true tool, while an explicit contradiction still fails closed.
        annotations.read_only_hint == Some(true) && annotations.destructive_hint != Some(true)
    })
}

/// Per-run caller identity stamped onto journal rows at flush time (captured
/// once at the run boundary rather than per `record_step`). Persisted for the
/// v2 replay-auth path (epic lab-5dtw9); v1 never reads it back.
#[derive(Debug, Clone, Default)]
pub struct JournalOwner {
    pub actor_key: Option<String>,
    pub route_scope: String,
    pub capability_filter_fingerprint: Option<String>,
}

/// Byte cap for a journaled step value's serialized JSON (mirrors the history
/// byte-cap spirit). Oversize values become a small truncation sentinel.
const JOURNAL_VALUE_CAP_BYTES: usize = 64 * 1024;

/// Byte cap for a journaled step `name`. A step name is a short label, so this
/// bounds a hostile caller's per-row name growth at rest.
const JOURNAL_NAME_CAP_BYTES: usize = 4096;

/// Truncate `s` to at most `cap` bytes on a UTF-8 char boundary.
fn cap_on_char_boundary(s: &str, cap: usize) -> &str {
    if s.len() <= cap {
        return s;
    }
    let mut end = cap;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Current wall-clock time as unix seconds (0 on a pre-epoch clock).
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Gateway-side Code Mode dispatch helpers (not trait methods).
impl GatewayManager {
    async fn call_personal_oauth_from_code_mode(
        &self,
        id: &str,
        upstream: &str,
        tool: &str,
        params: Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        intercepted: Option<&mut InterceptedCall>,
    ) -> Result<ToolCallOutcome, Box<CodeModeCallError>> {
        let denied = || {
            CodeModeCallError::new(
                "forbidden",
                "Personal OAuth authorization requires verified caller authority and lab scope",
            )
            .with_tool(id.to_string())
            .with_origin(CodeModeErrorOrigin::Policy)
            .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
        };
        if surface != CodeModeSurface::Mcp
            || !caller.can_execute()
            || scope.is_read_only()
            || !scope.allows(upstream, tool)
        {
            return Err(Box::new(denied()));
        }
        let token = caller.authority_token().ok_or_else(denied)?;
        let provider = self
            .code_mode_personal_oauth_provider
            .as_ref()
            .ok_or_else(denied)?;
        let published = self
            .published_service_registry_snapshot()
            .map_err(|error| {
                CodeModeCallError::from(ToolError::Sdk {
                    sdk_kind: "service_unavailable".to_string(),
                    message: error.to_string(),
                })
            })?;
        if !published.services().iter().any(|service| {
            service.name() == "gateway"
                && service
                    .actions()
                    .iter()
                    .any(|action| action.name() == "gateway.oauth.authorize")
        }) {
            return Err(Box::new(
                CodeModeCallError::new("not_found", "Personal OAuth action is unavailable")
                    .with_tool(id.to_string()),
            ));
        }
        if let Some(call) = intercepted {
            call.commit();
        }
        let data = provider.authorize(self, token, params).await?;
        Ok(ToolCallOutcome {
            full_result: None,
            value: serde_json::json!({
                "ok": true,
                "service": "gateway",
                "action": "gateway.oauth.authorize",
                "data": data,
            }),
            ui: None,
        })
    }

    /// Keep the files a tool returned in the caller's Stash too, where the run
    /// has one, and say so beside each.
    async fn keep_returned_files(
        &self,
        outcome: &mut ToolCallOutcome,
        surface: CodeModeSurface,
        scope: &ToolScope,
        artifacts: &labby_codemode::file_handles::RunArtifacts,
    ) {
        /// Together, as the tool's own answer waits for them.
        const LONGEST: Duration = Duration::from_secs(3);
        let extension = crate::upstream::pool::extensions::FILES_EXTENSION_ID;
        let Some(saved) = outcome
            .full_result
            .as_mut()
            .and_then(|result| {
                result
                    .get_mut("_meta")?
                    .get_mut(extension)?
                    .get_mut("saved")?
                    .as_array_mut()
            })
            .filter(|saved| !saved.is_empty())
        else {
            return;
        };
        let deadline = tokio::time::Instant::now() + LONGEST;
        for (at, file) in saved.iter_mut().enumerate() {
            let text = |key: &str| file.get(key).and_then(Value::as_str).map(str::to_owned);
            let (Some(artifact_id), Some(name), Some(content_type)) =
                (text("artifactId"), text("name"), text("mimeType"))
            else {
                continue;
            };
            // Tools give unrelated files the same name, so each gets its own.
            let unique = artifact_id.get(artifact_id.len().saturating_sub(8)..);
            let path = format!("files/{}-{name}", unique.unwrap_or_default());
            let keep = labby_codemode::ArtifactToKeep {
                artifact_id,
                path,
                content_type,
                choice: labby_codemode::StashChoice::Unsaid,
                in_chat: None,
            };
            let kept = tokio::time::timeout_at(
                deadline,
                self.keep_artifact(keep, surface, scope, artifacts.clone()),
            )
            .await;
            let kept = match kept {
                Ok(Ok(Some(kept))) => kept,
                Ok(Ok(None)) => continue,
                // The file is an artifact all the same.
                Ok(Err(error)) => serde_json::json!({
                    "error": {"kind": error.kind(), "message": error.user_message()}
                }),
                Err(_) => break,
            };
            if let Some(shown) = outcome
                .value
                .pointer_mut(&format!("/files/{at}"))
                .and_then(Value::as_object_mut)
            {
                shown.insert("stash".to_owned(), kept.clone());
            }
            if let Some(file) = file.as_object_mut() {
                file.insert("stash".to_owned(), kept);
            }
        }
    }

    /// Dispatch one of Labby's own services through the host adapter, with the
    /// registered request's own authority. The adapter runs the same
    /// `tools/call` path a direct call would, so this applies only Code Mode's
    /// own run policy (namespace scope, read-only runs, the destructive gate)
    /// and forwards a destructive-action confirmation to the person through the
    /// run's input broker, exactly as for an upstream's `input_required`.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn call_native_from_code_mode(
        &self,
        token: &str,
        provider: &dyn crate::gateway::code_mode::native::CodeModeNativeProvider,
        tool: &str,
        params: Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: &labby_codemode::ExecCtx,
    ) -> Result<ToolCallOutcome, Box<CodeModeCallError>> {
        use crate::gateway::code_mode::native::{
            NATIVE_NAMESPACE, NativeInterception, nested_execution_refused, starts_nested_execution,
        };
        let id = format!("{NATIVE_NAMESPACE}::{tool}");
        let not_found = || {
            Box::new(
                CodeModeCallError::new(
                    "not_found",
                    format!("Labby service `{id}` was not found for this caller"),
                )
                .with_tool(id.clone())
                .with_origin(CodeModeErrorOrigin::Discovery)
                .with_side_effects(CodeModeSideEffectRisk::NoneExpected),
            )
        };
        if !scope.allows(NATIVE_NAMESPACE, tool) {
            return Err(not_found());
        }
        let listed = provider
            .tools(token)
            .await
            .map_err(|error| Box::new(CodeModeCallError::from(error).with_tool(id.clone())))?;
        let namespace: Arc<str> = Arc::from(NATIVE_NAMESPACE);
        let native_tool = listed
            .into_iter()
            .find(|candidate| candidate.name.as_ref() == tool)
            .map(|candidate| crate::upstream::pool::cached_upstream_tool(candidate, &namespace).1)
            .ok_or_else(not_found)?;
        if scope.is_read_only() && !tool_is_explicitly_read_only(&native_tool) {
            return Err(Box::new(
                CodeModeCallError::new(
                    "forbidden",
                    format!(
                        "Tool `{id}` is not available in a read-only Code Mode run (`codemode_read`): it is not annotated `readOnlyHint: true`. Use the `codemode` tool to call it (requires the `lab` or `lab:admin` scope)."
                    ),
                )
                .with_tool(id.clone())
                .with_origin(CodeModeErrorOrigin::Policy)
                .with_side_effects(CodeModeSideEffectRisk::NoneExpected),
            ));
        }
        if !tool_is_explicitly_read_only(&native_tool) {
            Box::pin(labby_codemode::recorder::may_change(&id)).await?;
        }
        if native_tool.destructive && !destructive_permitted(surface, caller) {
            return Err(Box::new(
                CodeModeCallError::new(
                    "forbidden",
                    format!("Tool `{id}` requires Code Mode execute permission."),
                )
                .with_tool(id.clone())
                .with_origin(CodeModeErrorOrigin::Policy)
                .with_side_effects(CodeModeSideEffectRisk::NoneExpected),
            ));
        }
        validate_code_mode_params_against_schema(&params, native_tool.input_schema.as_deref())?;
        let safety = upstream_tool_safety(&native_tool);
        let Value::Object(arguments) = params else {
            return Err(Box::new(
                CodeModeCallError::new(
                    "invalid_param",
                    "Labby service arguments must be an object",
                )
                .with_tool(id.clone())
                .with_side_effects(CodeModeSideEffectRisk::NoneExpected),
            ));
        };
        let mut request = CallToolRequestParams::new(tool.to_string());
        request.arguments = Some(arguments);
        // Refused before anyone is asked or told about it.
        if scope.is_scoped() && starts_nested_execution(&request) {
            return Err(Box::new(
                CodeModeCallError::from(nested_execution_refused(tool)).with_tool(id.clone()),
            ));
        }
        // Interceptors first: a person is asked about what is sent.
        let mut intercepted =
            Box::pin(self.intercept_tool_call(InterceptTarget::Labby, &mut request))
                .await
                .map_err(|refusal| Box::new(interceptor_call_error(&refusal, &id)))?;
        if let Some(call) = intercepted.as_ref()
            && scope.is_scoped()
            && starts_nested_execution(&request)
        {
            let refusal = call.refused(
                "that changed the call",
                "it turned the call into a nested Code Mode run, which this narrowed run may not start",
            );
            return Err(Box::new(interceptor_call_error(&refusal, &id)));
        }
        let input_prefix = format!("cm{}", ctx.seq);
        if let Some(rules) = LabelRules::current() {
            super::labels::note_claims(&ctx.labels, &id, &native_tool.tool, &LabelSource::Labby);
            let called = CalledTool::new(NATIVE_NAMESPACE, &id, tool);
            super::labels::before_call(
                &ctx.labels,
                &rules,
                &called,
                rules.undo(&called).as_ref(),
                &request.arguments.clone().unwrap_or_default(),
                ctx.input
                    .as_ref()
                    .map(|input| (input, input_prefix.as_str())),
            )
            .await?;
        }
        if let Some(call) = intercepted.as_mut() {
            call.commit();
        }
        let intercepted = intercepted.map(|call| {
            Arc::new(NativeInterception::new(
                call,
                ctx.labels.clone(),
                id.clone(),
            ))
        });
        let mut state_only_rounds = 0_usize;
        for round in 0..crate::upstream::pool::MAX_CODE_MODE_INPUT_ROUNDS {
            let response = provider
                .call(
                    token,
                    request.clone(),
                    scope.is_scoped(),
                    ctx.artifacts.clone(),
                    intercepted.clone(),
                )
                .await
                .map_err(|error| Box::new(CodeModeCallError::from(error).with_tool(id.clone())))?;
            let required = match response {
                CallToolResponse::Complete(result) => {
                    // With interceptors, the host noted it before they saw it.
                    if intercepted.is_none() {
                        super::labels::note_own_answer(&ctx.labels, &id, &result);
                    }
                    if result.is_error == Some(true) {
                        return Err(Box::new(native_call_error(&id, &result, safety)));
                    }
                    let full_result = serde_json::json!(&result);
                    let ui = UiLink {
                        ui_meta: result.meta.as_ref().and_then(widget_link),
                        a2ui: a2ui::captured_surface(None, &full_result, None).map(Box::new),
                    };
                    let ui = (ui != UiLink::default()).then_some(ui);
                    return Ok(ToolCallOutcome {
                        full_result: Some(full_result),
                        value: unwrap_code_mode_upstream_result(result),
                        ui,
                    });
                }
                CallToolResponse::InputRequired(required) => required,
                _ => {
                    return Err(Box::new(
                        CodeModeCallError::new(
                            "protocol_error",
                            format!("Labby service `{id}` returned an unexpected result type"),
                        )
                        .with_tool(id.clone()),
                    ));
                }
            };
            let Some(input) = ctx.input.as_ref() else {
                return Err(Box::new(map_checked_call_error(
                    CheckedToolCallError::InputUnsupported,
                    &id,
                )));
            };
            let requests = required.input_requests.unwrap_or_default();
            if requests.is_empty() && required.request_state.is_none() {
                return Err(Box::new(
                    CodeModeCallError::new(
                        "protocol_error",
                        format!(
                            "Labby service `{id}` asked for input without inputRequests or requestState"
                        ),
                    )
                    .with_tool(id.clone()),
                ));
            }
            let answers = if requests.is_empty() {
                let backoff = crate::upstream::pool::STATE_ONLY_BACKOFF
                    [state_only_rounds.min(crate::upstream::pool::STATE_ONLY_BACKOFF.len() - 1)];
                state_only_rounds += 1;
                tokio::time::sleep(backoff).await;
                rmcp::model::InputResponses::new()
            } else {
                state_only_rounds = 0;
                let (forwarded, keys) = crate::upstream::pool::namespaced_input_requests(
                    &input_prefix,
                    round,
                    &requests,
                )
                .map_err(|error| {
                    Box::new(map_checked_call_error(
                        CheckedToolCallError::Capability(error),
                        &id,
                    ))
                })?;
                let answers = input.request(forwarded).await.map_err(|error| {
                    Box::new(map_checked_call_error(
                        CheckedToolCallError::Input(error),
                        &id,
                    ))
                })?;
                crate::upstream::pool::restore_input_keys(&keys, answers)
            };
            request.input_responses = (!answers.is_empty()).then_some(answers);
            request.request_state = required.request_state;
        }
        Err(Box::new(
            CodeModeCallError::new(
                "confirmation_required",
                format!(
                    "Labby service `{id}` still required input after {} rounds",
                    crate::upstream::pool::MAX_CODE_MODE_INPUT_ROUNDS
                ),
            )
            .with_tool(id),
        ))
    }

    async fn call_core_provider(
        &self,
        tool: &str,
        params: Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: labby_codemode::ExecCtx,
        intercepted: Option<&mut InterceptedCall>,
    ) -> Result<ToolCallOutcome, Box<CodeModeCallError>> {
        let provider = self
            .core_provider_client
            .as_ref()
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Unraid Core provider is not configured".to_string(),
            })?;
        let assertion = caller.host_provider_token().ok_or_else(|| ToolError::Sdk {
            sdk_kind: "forbidden".to_string(),
            message: "Unraid Core provider requires delegated actor context".to_string(),
        })?;
        let parent_request_id =
            caller
                .host_provider_request_id()
                .ok_or_else(|| ToolError::Sdk {
                    sdk_kind: "forbidden".to_string(),
                    message: "Unraid Core provider requires request correlation".to_string(),
                })?;
        let tools = provider
            .code_mode_catalog(assertion)
            .await
            .map_err(|error| ToolError::Sdk {
                sdk_kind: "provider_unavailable".to_string(),
                message: error.to_string(),
            })?;
        let core_tool = tools
            .into_iter()
            .find(|candidate| candidate.descriptor.name == tool)
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: format!("Unraid Core operation `unraid::{tool}` was not found"),
            })?;

        if !discovery_entry_visible(&core_tool.descriptor, scope) {
            return Err(ToolError::Sdk {
                sdk_kind: "forbidden".to_string(),
                message: format!("Unraid Core operation `unraid::{tool}` is outside this scope"),
            }
            .into());
        }
        let safety = core_tool.descriptor.safety.unwrap_or_default();
        if scope.is_read_only() && safety.read_only != Some(true) {
            return Err(ToolError::Sdk {
                sdk_kind: "forbidden".to_string(),
                message: format!("Unraid Core operation `unraid::{tool}` is not read-only"),
            }
            .into());
        }
        if safety.destructive == Some(true) && !destructive_permitted(surface, caller) {
            return Err(ToolError::Sdk {
                sdk_kind: "forbidden".to_string(),
                message: format!("Unraid Core operation `unraid::{tool}` requires execute scope"),
            }
            .into());
        }
        let Some(arguments) = params.as_object() else {
            return Err(ToolError::Sdk {
                sdk_kind: "invalid_param".to_string(),
                message: format!("Unraid Core operation `unraid::{tool}` params must be an object"),
            }
            .into());
        };
        if let Some(rules) = LabelRules::current() {
            let namespace = crate::core_provider::CORE_PROVIDER_NAMESPACE;
            let id = format!("{namespace}::{tool}");
            let input_prefix = format!("cm{}", ctx.seq);
            let called = CalledTool::new(namespace, &id, tool);
            super::labels::before_call(
                &ctx.labels,
                &rules,
                &called,
                rules.undo(&called).as_ref(),
                arguments,
                ctx.input
                    .as_ref()
                    .map(|input| (input, input_prefix.as_str())),
            )
            .await?;
        }

        if let Some(call) = intercepted {
            call.commit();
        }

        let request_id = format!(
            "core-tool-{}-{}-{}",
            stable_request_tag(parent_request_id),
            ctx.seq,
            uuid::Uuid::new_v4()
        );
        let mut cancel_on_drop = CoreProviderCancelOnDrop::new(
            provider.clone(),
            assertion.to_string(),
            request_id.clone(),
        );
        let result = provider
            .execute(
                assertion,
                &request_id,
                &core_tool.operation_id,
                &params,
                &core_tool.schema_version,
            )
            .await;
        cancel_on_drop.disarm();
        let value = result.map_err(|error| ToolError::Sdk {
            sdk_kind: "provider_error".to_string(),
            message: error.to_string(),
        })?;
        Ok(ToolCallOutcome {
            full_result: None,
            value,
            ui: None,
        })
    }

    /// Drain the `execution_id` step buffer and persist it in ONE bulk insert
    /// at the run boundary.
    ///
    /// FAIL-OPEN: journaling is orthogonal to dispatch. A flush failure logs a
    /// warning and returns — a lost journal only costs future replay
    /// completeness, never the run's success. The buffer is drained
    /// unconditionally (even on flush error) so a failed run can't leak buffered
    /// rows across executions.
    pub async fn flush_step_journal(&self, execution_id: &str, owner: &JournalOwner) {
        let Some(store) = self.step_journal.as_ref() else {
            return;
        };
        let mut rows = {
            let mut buffers = self
                .step_buffers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            buffers.remove(execution_id).unwrap_or_default()
        };
        if rows.is_empty() {
            return;
        }
        for r in &mut rows {
            r.actor_key = owner.actor_key.clone();
            r.route_scope = owner.route_scope.clone();
            r.capability_filter_fingerprint = owner.capability_filter_fingerprint.clone();
        }
        let row_count = rows.len();
        if let Err(err) = store.flush(rows).await {
            // `err.kind()` is always the generic `journal_store_error`; log the
            // full `err` Display for the real cause (disk full / no such table /
            // locked). rusqlite's Display references SQL text and constraints,
            // never bound parameter values, so this leaks no journaled content.
            tracing::warn!(
                surface = "dispatch",
                service = labby_codemode::SERVICE,
                action = "step_journal.flush",
                execution_id,
                rows = row_count,
                error = %err,
                "step journal flush failed (fail-open)"
            );
        }
    }

    /// Drop-safe cancellation cleanup for a run that never reached its async
    /// journal flush boundary. This is synchronous by design so an execution
    /// future's `Drop` can remove buffered request state immediately.
    pub fn discard_step_buffer(&self, execution_id: &str) {
        self.step_buffers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(execution_id);
    }

    /// Read-only accessor to the step journal store (used by tests and future
    /// read surfaces). `None` when journaling is unconfigured.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn step_journal(&self) -> Option<&Arc<crate::codemode_journal::StepJournalStore>> {
        self.step_journal.as_ref()
    }

    /// True when no execution has any buffered (un-flushed) journal rows.
    #[cfg(test)]
    pub(crate) fn step_buffer_is_empty(&self) -> bool {
        self.step_buffers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .all(Vec::is_empty)
    }

    /// Dispatch a resolved Code Mode call to the upstream MCP pool and unwrap
    /// the result. Shared by the durable and write-free `call_tool` paths
    /// (mcp-ui capture, error classification, success/failure recording).
    #[cfg(test)]
    pub(crate) async fn execute_upstream_tool(
        &self,
        upstream: &str,
        tool: &str,
        params: Value,
    ) -> Result<ToolCallOutcome, ToolError> {
        let arguments = upstream_arguments(upstream, tool, params)?;
        let (config, pool) = self.published_config_and_pool().await;
        let pool = pool.ok_or_else(|| ToolError::Sdk {
            sdk_kind: "upstream_error".to_string(),
            message: "gateway upstream pool is unavailable".to_string(),
        })?;
        let oauth_config = config.upstream.into_iter().find(|candidate| {
            candidate.enabled && candidate.name == upstream && candidate.oauth.is_some()
        });
        self.dispatch_upstream_tool(
            pool,
            upstream,
            tool,
            arguments,
            CodeModeToolSafetyHints::default(),
            oauth_config,
            Some(SHARED_GATEWAY_OAUTH_SUBJECT),
            None,
            None,
        )
        .await
        .map_err(|error| CodeModeCallError::into_tool_error(*error))
    }

    pub(crate) async fn execute_upstream_tool_checked(
        &self,
        upstream: &str,
        tool: &str,
        params: Value,
        owner: &UpstreamRuntimeOwner,
        oauth_subject: Option<&str>,
        caller_auth: Option<PropagatedCallerAuth>,
        caller_scope: Option<PropagatedCallerUpstreamScope>,
        expected_contract_hash: &str,
        destructive_allowed: bool,
        destructive_denial_kind: &'static str,
    ) -> Result<CheckedToolCallOutcome, ToolError> {
        self.execute_upstream_tool_checked_traced(
            upstream,
            tool,
            params,
            owner,
            oauth_subject,
            caller_auth,
            caller_scope,
            None,
            expected_contract_hash,
            destructive_allowed,
            destructive_denial_kind,
            None,
            None,
            None,
            None,
            None,
            LinkCall::default(),
            None,
        )
        .await
    }

    /// Run CODE through the `codemode` tool of the linked Labby LINK, asking
    /// for RESPONSE_BYTES of answer when it takes such a request.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn run_code_on_link(
        &self,
        link: &str,
        code: String,
        response_bytes: Option<u64>,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: &labby_codemode::ExecCtx,
        again: bool,
    ) -> Result<ToolCallOutcome, ToolError> {
        let owner = runtime_owner(caller, surface);
        let oauth_subject = oauth_subject(caller);
        let tool = self
            .resolve_code_mode_upstream_tool(
                link,
                crate::upstream::pool::linked::CODE_MODE_TOOL,
                Some(&owner),
                oauth_subject,
            )
            .await
            .map_err(|error| sign_in::readiness_error(error).into_contract_tool_error())?;
        let contract_hash = CapabilityContract::execution_hash_from_upstream_tool(&tool)?;
        let input_prefix = question_prefix(ctx.seq, again);
        let outcome = self
            .execute_upstream_tool_checked_traced(
                link,
                crate::upstream::pool::linked::CODE_MODE_TOOL,
                serde_json::json!({ "code": code }),
                &owner,
                oauth_subject,
                Some(propagated_caller_auth(caller)),
                None,
                Some(tool),
                &contract_hash,
                destructive_permitted(surface, caller),
                "forbidden",
                ctx.trace_context.as_deref(),
                None,
                ctx.input
                    .as_ref()
                    .map(|input| (input, input_prefix.as_str())),
                ctx.progress.as_ref(),
                None,
                LinkCall {
                    runs_code: true,
                    response_bytes,
                    ..LinkCall::of(scope)
                },
                Some((
                    &ctx.labels,
                    &format!("{link}::{}", crate::upstream::pool::linked::CODE_MODE_TOOL),
                )),
            )
            .await?
            .outcome;
        Ok(outcome)
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_upstream_tool_checked_traced(
        &self,
        upstream: &str,
        tool: &str,
        params: Value,
        owner: &UpstreamRuntimeOwner,
        oauth_subject: Option<&str>,
        caller_auth: Option<PropagatedCallerAuth>,
        caller_scope: Option<PropagatedCallerUpstreamScope>,
        resolved_tool: Option<UpstreamTool>,
        expected_contract_hash: &str,
        destructive_allowed: bool,
        destructive_denial_kind: &'static str,
        trace_context: Option<&TraceContext>,
        correlation: Option<&LabbyTraceCorrelation>,
        input: Option<(&labby_codemode::RunInput, &str)>,
        progress: Option<&labby_codemode::CallProgress>,
        files: Option<&super::files::CodeModeFiles>,
        link: LinkCall<'_>,
        // `Some` for a call from a script, which is where labels are asked
        // about and collected, with the tool id the script used.
        labels: Option<(&labby_codemode::labels::RunLabels, &str)>,
    ) -> Result<CheckedToolCallOutcome, ToolError> {
        self.execute_upstream_tool_checked_inner(
            upstream,
            tool,
            params,
            owner,
            oauth_subject,
            caller_auth,
            caller_scope,
            resolved_tool,
            expected_contract_hash,
            destructive_allowed,
            destructive_denial_kind,
            trace_context,
            correlation,
            input,
            progress,
            files,
            link,
            labels,
        )
        .await
        .map_err(|error| CodeModeCallError::into_contract_tool_error(*error))
    }

    async fn execute_upstream_tool_checked_inner(
        &self,
        upstream: &str,
        tool: &str,
        params: Value,
        owner: &UpstreamRuntimeOwner,
        oauth_subject: Option<&str>,
        caller_auth: Option<PropagatedCallerAuth>,
        caller_scope: Option<PropagatedCallerUpstreamScope>,
        resolved_tool: Option<UpstreamTool>,
        expected_contract_hash: &str,
        destructive_allowed: bool,
        destructive_denial_kind: &'static str,
        trace_context: Option<&TraceContext>,
        correlation: Option<&LabbyTraceCorrelation>,
        input: Option<(&labby_codemode::RunInput, &str)>,
        progress: Option<&labby_codemode::CallProgress>,
        files: Option<&super::files::CodeModeFiles>,
        link: LinkCall<'_>,
        // `Some` for a call from a script, which is where labels are asked
        // about and collected, with the tool id the script used.
        labels: Option<(&labby_codemode::labels::RunLabels, &str)>,
    ) -> Result<CheckedToolCallOutcome, Box<CodeModeCallError>> {
        let id = format!("{upstream}::{tool}");
        let arguments =
            upstream_arguments(upstream, tool, params).map_err(CodeModeCallError::from)?;
        if caller_scope
            .as_ref()
            .and_then(|scope| scope.allowed_upstreams.as_ref())
            .is_some_and(|allowed| !allowed.contains(upstream))
        {
            return Err(CodeModeCallError::new(
                "forbidden",
                format!("upstream `{upstream}` is outside the caller scope"),
            )
            .with_tool(id)
            .with_origin(CodeModeErrorOrigin::Policy)
            .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
            .into());
        }
        let previewed_tool = match resolved_tool {
            Some(tool) => tool,
            None => self
                .resolve_code_mode_upstream_tool(upstream, tool, Some(owner), oauth_subject)
                .await
                .map_err(sign_in::readiness_error)?,
        };
        let previewed_contract_hash =
            CapabilityContract::execution_hash_from_upstream_tool(&previewed_tool)
                .map_err(CodeModeCallError::from)?;
        if previewed_contract_hash != expected_contract_hash {
            return Err(contract_changed_call_error(&id).into());
        }
        if previewed_tool.destructive && !destructive_allowed {
            return Err(CodeModeCallError::new(
                destructive_denial_kind,
                format!("Tool `{upstream}::{tool}` is destructive and not permitted."),
            )
            .with_tool(id.clone())
            .with_origin(CodeModeErrorOrigin::Policy)
            .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
            .into());
        }
        // Interceptors first: a person is asked about what is sent, not about what
        // an interceptor then changes.
        let mut upstream_params = CallToolRequestParams::new(tool.to_string());
        upstream_params.arguments = Some(arguments);
        if is_in_process_upstream(upstream)
            && let Some(auth) = caller_auth.as_ref()
        {
            upstream_params.meta = Some(caller_meta(auth, caller_scope.as_ref()));
        }
        let outbound_trace = match trace_context {
            Some(parent) => Some(
                inject_outbound_tool_trace(&mut upstream_params, parent, correlation).map_err(
                    |error| {
                        CodeModeCallError::new(
                            "server_error",
                            format!("failed to generate outbound trace context: {error}"),
                        )
                        .with_tool(id.clone())
                        .with_origin(CodeModeErrorOrigin::CodeMode)
                        .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
                    },
                )?,
            ),
            None => None,
        };
        let target = InterceptTarget::tool(upstream, is_linked_tool(&previewed_tool.tool));
        let mut intercepted = self
            .intercept_tool_call(target, &mut upstream_params)
            .await
            .map_err(|refusal| interceptor_call_error(&refusal, &id))?;
        let arguments = upstream_params.arguments.clone().unwrap_or_default();
        // Last before the send: what the person agrees to is what goes out. It
        // can take half an hour, so nothing about the connection is read before.
        let mut connected = true;
        let from_script = labels.is_some();
        let labels = match labels {
            Some((run, shown)) => match LabelRules::current() {
                Some(rules) => {
                    let mut called = CalledTool::new(upstream, shown, tool);
                    connected = self
                        .name_linked_copy(&rules, &mut called, &previewed_tool.tool, oauth_subject)
                        .await;
                    Some((run, called, rules))
                }
                None => None,
            },
            None => None,
        };
        let mut undo = None;
        if let Some((run, called, rules)) = &labels {
            undo = undo_label(rules, called, &previewed_tool.tool);
            // What the settings say about this call itself stands.
            if !undo.as_ref().is_some_and(|label| {
                label.undo == Undo::Impossible || label.source == LabelSource::Settings
            }) && let Some(reached) = self
                .code_reaches(
                    rules,
                    upstream,
                    &previewed_tool.tool,
                    &arguments,
                    oauth_subject,
                )
                .await
            {
                undo = Some(reached);
            }
            super::labels::note_claims(
                run,
                &called.shown,
                &previewed_tool.tool,
                &LabelSource::Server(upstream.to_owned()),
            );
            super::labels::before_call(run, rules, called, undo.as_ref(), &arguments, input)
                .await?;
        }
        self.ensure_upstream_tool_runtime_ready(upstream, Some(owner), oauth_subject)
            .await
            .map_err(sign_in::readiness_error)?;
        // A failed restart keeps the tools but no connection: connect again. If
        // that fails too, the call below says so (`not_connected` and this
        // error, or `rate_limited` during a hold). An OAuth upstream's own
        // connection is ready by now.
        let reconnect_error = if self
            .upstream_config(upstream)
            .await
            .is_some_and(|config| config.oauth.is_none())
            && let Err(error) = self
                .ensure_upstream_call_ready(upstream, Some(owner), None)
                .await
        {
            let reason = labby_runtime::agent_error::sanitize_error_text(
                error.user_message(),
                MAX_UPSTREAM_MCP_MESSAGE_CHARS,
            );
            tracing::warn!(
                surface = "dispatch",
                service = "code_mode",
                action = "upstream.reconnect",
                upstream,
                kind = error.kind(),
                error = %reason,
                "could not reconnect an upstream before a call"
            );
            Some(reason)
        } else {
            None
        };
        // Only now it shows whether the server is a linked Labby, and with that
        // what else a rule may call the tool, or what its code can reach.
        if let Some((run, called, rules)) = &labels
            && !connected
            && reconnect_error.is_none()
        {
            let settled = undo.as_ref().is_some_and(|label| {
                label.undo == Undo::Impossible || label.source == LabelSource::Settings
            });
            let known_sensitive = rules.sensitive(called);
            let mut called = called.clone();
            self.name_linked_copy(rules, &mut called, &previewed_tool.tool, oauth_subject)
                .await;
            if !settled
                && (rules
                    .undo(&called)
                    .is_some_and(|label| label.undo == Undo::Impossible)
                    || self
                        .code_reaches(
                            rules,
                            upstream,
                            &previewed_tool.tool,
                            &arguments,
                            oauth_subject,
                        )
                        .await
                        .is_some())
            {
                return Err(contract_changed_call_error(&id).into());
            }
            if !known_sensitive {
                super::labels::note_sensitive(run, rules, &called);
            }
        }
        let (enabled, upstream_config, pool) = self.published_code_mode_upstream(upstream).await;
        let Some(pool) = pool else {
            return Err(CodeModeCallError::new(
                "upstream_error",
                "gateway upstream pool is unavailable",
            )
            .with_tool(id)
            .with_origin(CodeModeErrorOrigin::UpstreamTransport)
            .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
            .into());
        };
        if !enabled {
            return Err(CodeModeCallError::new(
                "contract_changed",
                "the gateway Code Mode catalog changed before dispatch",
            )
            .with_tool(id)
            .with_origin(CodeModeErrorOrigin::Discovery)
            .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
            .into());
        }
        let upstream_config = upstream_config
            .filter(|candidate| candidate.priority > 0.0)
            .ok_or_else(|| {
                CodeModeCallError::new("not_found", format!("upstream tool `{id}` was not found"))
                    .with_tool(id.clone())
            })?;
        // Tells a linked Labby that the name is one it listed as behind it.
        let linked = is_linked_tool(&previewed_tool.tool).then_some(&previewed_tool);
        // That it came over a link also matters there: only its own user can be
        // asked on its approval page.
        let runs_code = link.runs_code
            || labels.is_some()
                && runs_linked_code(tool, Some(&arguments))
                && self.is_linked_labby(upstream, oauth_subject).await;
        if linked.is_some() || runs_code {
            mark(
                &mut upstream_params.meta,
                link.hops.saturating_add(1),
                link.read_only,
            );
        }
        if let Some(bytes) = link.response_bytes {
            upstream_params
                .meta
                .get_or_insert_with(rmcp::model::RequestMetaObject::default)
                .0
                .0
                .insert(
                    labby_runtime::code_mode_response_budget::RESPONSE_BUDGET_META_KEY.to_owned(),
                    serde_json::json!({
                        (labby_runtime::code_mode_response_budget::RESPONSE_BUDGET_BYTES_FIELD): bytes
                    }),
                );
        }
        if let Some(settings) = link.a2ui_client {
            a2ui::declare_client(&mut upstream_params, settings);
        }
        let caller_is_read_only = caller_auth.as_ref().is_some_and(|auth| {
            !auth.trusted_local
                && !auth
                    .scopes
                    .iter()
                    .any(|scope| matches!(scope.as_str(), "lab" | "lab:admin" | "mcp:write"))
        });
        let checked_call = pool.checked_call_tool_with_input(
            &upstream_config,
            oauth_subject,
            upstream_params,
            |current_tool| {
                let current_contract_hash =
                    CapabilityContract::execution_hash_from_upstream_tool(current_tool)
                        .map_err(CodeModeCallError::from)?;
                if current_contract_hash != expected_contract_hash {
                    return Err(contract_changed_call_error(&id).into());
                }
                if current_tool.destructive && !destructive_allowed {
                    return Err(CodeModeCallError::new(
                        destructive_denial_kind,
                        format!("Tool `{upstream}::{tool}` is destructive and not permitted."),
                    )
                    .with_tool(id.clone())
                    .with_origin(CodeModeErrorOrigin::Policy)
                    .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
                    .into());
                }
                // Labels were turned on after the check above would have run.
                // What else a linked Labby calls the tool is not known here.
                if from_script && labels.is_none() && LabelRules::current().is_some() {
                    return Err(contract_changed_call_error(&id).into());
                }
                // The server may have marked the tool since the person was, or
                // was not, asked.
                if let Some((_, called, _)) = &labels
                    && let Some(rules) = LabelRules::current()
                    && let Some(now) = undo_label(&rules, called, &current_tool.tool)
                    && now.undo == Undo::Impossible
                    && undo.as_ref() != Some(&now)
                {
                    return Err(contract_changed_call_error(&id).into());
                }
                if caller_is_read_only && !tool_is_explicitly_read_only(current_tool) {
                    return Err(CodeModeCallError::new(
                        "forbidden",
                        format!(
                            "Tool `{upstream}::{tool}` is not explicitly annotated as read-only."
                        ),
                    )
                    .with_tool(id.clone())
                    .with_origin(CodeModeErrorOrigin::Policy)
                    .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
                    .into());
                }
                validate_code_mode_params_against_schema(
                    &Value::Object(arguments.clone()),
                    current_tool.input_schema.as_deref(),
                )
                .map_err(CodeModeCallError::from)
                .map_err(Box::new)?;
                if let Some(call) = intercepted.as_mut() {
                    call.commit();
                }
                Ok(CheckedDispatch {
                    safety: upstream_tool_safety(current_tool),
                    contract_hash: current_contract_hash,
                })
            },
            input,
            files,
            linked,
            progress,
        );
        let checked =
            instrument_outbound_future(checked_call, outbound_trace.as_ref(), correlation)
                .await
                .map_err(|error| match (error, reconnect_error) {
                    (CheckedToolCallError::Unavailable, Some(reason)) => {
                        let mut error = upstream_not_connected_call_error(&id);
                        error.message = format!("{} Reconnecting failed: {reason}", error.message);
                        error
                    }
                    (error, _) => map_checked_call_error(error, &id),
                })?;
        // The server's own answer carries its labels, so note them before an
        // interceptor can change it.
        if let Some((run, shown, _)) = &labels {
            super::labels::note_answer(run, &shown.shown, &checked.result, upstream);
        }
        let result = match &intercepted {
            Some(call) => call
                .respond(checked.result)
                .await
                .map_err(|refusal| interceptor_call_error(&refusal, &id))?,
            None => checked.result,
        };
        let outcome = self
            .finish_dispatched_tool(
                Arc::clone(&pool),
                upstream,
                tool,
                checked.checked.safety,
                Some(Ok(result)),
            )
            .await?;
        Ok(CheckedToolCallOutcome {
            outcome,
            contract_hash: checked.checked.contract_hash,
            catalog_revision: checked.catalog_revision,
        })
    }

    #[allow(dead_code, clippy::too_many_arguments)]
    async fn dispatch_upstream_tool(
        &self,
        pool: Arc<crate::upstream::pool::UpstreamPool>,
        upstream: &str,
        tool: &str,
        arguments: Map<String, Value>,
        safety: CodeModeToolSafetyHints,
        oauth_config: Option<labby_runtime::gateway_config::UpstreamConfig>,
        oauth_subject: Option<&str>,
        caller_auth: Option<PropagatedCallerAuth>,
        caller_scope: Option<PropagatedCallerUpstreamScope>,
    ) -> Result<ToolCallOutcome, Box<CodeModeCallError>> {
        let id = format!("{upstream}::{tool}");
        let mut upstream_params = CallToolRequestParams::new(tool.to_string());
        upstream_params.arguments = Some(arguments);
        // Carry the caller's authorization across the in-process hop, and only
        // there. Local rmcp extensions (where `AuthContext` normally lives) do
        // not survive that pipe's serialization boundary, so without this the
        // mini server sees `None` for everyone — which previously meant it
        // trusted everyone, and now means it trusts no one. `_meta` does
        // serialize.
        //
        // Scoped to in-process upstreams deliberately: a real upstream is a
        // third party and has no business receiving Labby's caller identity.
        if is_in_process_upstream(upstream)
            && let Some(auth) = caller_auth.as_ref()
        {
            upstream_params.meta = Some(caller_meta(auth, caller_scope.as_ref()));
        }
        let call_result = if let Some(config) = oauth_config {
            let subject = oauth_subject.ok_or_else(|| {
                CodeModeCallError::new(
                    "auth_failed",
                    format!(
                        "upstream `{upstream}` requires an authenticated subject for tool execution"
                    ),
                )
                .with_tool(id.clone())
            })?;
            Some(
                pool.subject_scoped_call_tool_classified(&config, subject, upstream_params)
                    .await,
            )
        } else {
            pool.call_tool_classified(upstream, upstream_params).await
        };
        self.finish_dispatched_tool(pool, upstream, tool, safety, call_result)
            .await
    }

    async fn finish_dispatched_tool(
        &self,
        pool: Arc<crate::upstream::pool::UpstreamPool>,
        upstream: &str,
        tool: &str,
        safety: CodeModeToolSafetyHints,
        call_result: Option<Result<CallToolResult, CapabilityCallError>>,
    ) -> Result<ToolCallOutcome, Box<CodeModeCallError>> {
        let id = format!("{upstream}::{tool}");
        match call_result {
            Some(Ok(result)) => {
                // `is_error=true` is an MCP tool-level failure carried inside
                // a successful protocol response. Reaching this branch proves
                // the upstream connection is healthy regardless of the tool's
                // outcome or payload representation.
                pool.record_success(upstream).await;
                if result.is_error == Some(true) {
                    return Err(completed_tool_error(&id, &result, safety).into());
                }
                let ui = result
                    .meta
                    .as_ref()
                    .and_then(widget_link)
                    .map(UiLink::widget);
                if let Some(ui) = ui.as_ref() {
                    let resource_uri = ui.resource_uri().unwrap_or("<unknown>");
                    tracing::info!(
                        surface = "dispatch",
                        service = "code_mode",
                        action = "mcp_app.capture",
                        upstream,
                        tool,
                        resource_uri,
                        "captured upstream MCP App widget link"
                    );
                }
                Ok(ToolCallOutcome {
                    full_result: Some(serde_json::json!(&result)),
                    value: unwrap_code_mode_upstream_result(result),
                    ui,
                })
            }
            Some(Err(err)) => {
                // The pool owns transport-vs-MCP health accounting. A JSON-RPC
                // `ErrorData` is an application-level rejection carried over a
                // healthy connection — preserve its classified kind and
                // redacted payload so caller mistakes do not masquerade as
                // broken upstream infrastructure. Everything else is a real
                // transport-class failure, distinct from
                // `CallToolResult(isError=true)` above.
                let (kind, message) = code_mode_capability_error_info(&err);
                Err(match err {
                    CapabilityCallError::Mcp { .. } => CodeModeCallError::new(
                        kind,
                        labby_runtime::agent_error::sanitize_error_text(
                            &message,
                            MAX_UPSTREAM_MCP_MESSAGE_CHARS,
                        ),
                    )
                    .with_tool(id),
                    _ => {
                        CodeModeCallError::upstream_transport_classified(id, kind, message, safety)
                    }
                }
                .into())
            }
            None => {
                pool.record_failure(upstream, format!("upstream `{upstream}` is not connected"))
                    .await;
                Err(upstream_not_connected_call_error(&id).into())
            }
        }
    }
}

/// The tool exists in the catalog but its upstream has no live connection, so
/// nothing was sent. Reporting this as a missing tool (`not_found` +
/// `rediscover`) would send agents back to search, which lists the same tool
/// again.
fn upstream_not_connected_call_error(id: &str) -> CodeModeCallError {
    let upstream = id.split_once("::").map_or(id, |(upstream, _)| upstream);
    CodeModeCallError::new(
        "not_connected",
        format!(
            "Upstream `{upstream}` is not connected, so `{id}` was not called. The tool exists; \
retry shortly (the upstream may be reconnecting), or ask the operator to check the \
upstream's health in gateway status if it stays down."
        ),
    )
    .with_tool(id.to_string())
    .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
    .with_recovery(labby_codemode::CodeModeRecoveryAdvice {
        action: labby_codemode::CodeModeRecoveryAction::RetryLater,
        // Nothing was sent, so the identical call is safe once reconnected.
        same_arguments: labby_codemode::CodeModeSameArgumentsRetry::Safe,
        guidance: "Nothing was sent, so no effects need checking. Retry the same call after the \
upstream reconnects; if it stays down, ask the operator to check gateway status."
            .to_string(),
        retry_after_ms: None,
    })
}

/// A native failure already carries Labby's own agent-error contract in
/// `structuredContent.error`; keep its kind, origin, recovery and side effects
/// instead of re-deriving them with the analyzer for untrusted upstreams.
fn native_call_error(
    id: &str,
    result: &CallToolResult,
    safety: CodeModeToolSafetyHints,
) -> CodeModeCallError {
    result
        .structured_content
        .as_ref()
        .and_then(|content| content.get("error"))
        .and_then(|error| serde_json::from_value::<CodeModeCallError>(error.clone()).ok())
        .map_or_else(
            || completed_tool_error(id, result, safety),
            |error| error.with_tool(id.to_string()),
        )
}

/// The start of the keys of a call's questions. Each question of a run needs its
/// own, also when the call is repeated after a sign-in.
fn question_prefix(seq: u64, again: bool) -> String {
    format!(
        "cm{seq}{}",
        if again { super::labels::REPEATED } else { "" }
    )
}

fn interceptor_call_error(refusal: &InterceptorRefusal, id: &str) -> CodeModeCallError {
    let error = CodeModeCallError::new(refusal.kind(), refusal.message())
        .with_tool(id.to_owned())
        .with_origin(CodeModeErrorOrigin::Policy);
    let error = match refusal.recovery() {
        Some(recovery) => error.with_recovery(recovery),
        None => error,
    };
    error.with_side_effects(if refusal.may_have_run() {
        CodeModeSideEffectRisk::Possible
    } else {
        CodeModeSideEffectRisk::NoneExpected
    })
}

/// The answer side of [`GatewayManager::intercept_host_call`]: interceptors see
/// the value as a tool result's structured content.
#[allow(clippy::result_large_err)] // The host contract's own error.
async fn intercept_host_outcome(
    call: Option<InterceptedCall>,
    id: &str,
    mut outcome: ToolCallOutcome,
) -> Result<ToolCallOutcome, CodeModeCallError> {
    let Some(call) = call.filter(InterceptedCall::wants_response) else {
        return Ok(outcome);
    };
    outcome.value = call
        .respond_value(outcome.value)
        .await
        .map_err(|refusal| interceptor_call_error(&refusal, id))?;
    outcome.full_result = None;
    Ok(outcome)
}

/// A file from the Skill provider as the `resources/read` answer it stands for.
fn skill_file_as_resource(file: &Value) -> Value {
    let mut content = serde_json::json!({ "uri": file["uri"] });
    for (from, to) in [
        ("mime_type", "mimeType"),
        ("text", "text"),
        ("blob", "blob"),
    ] {
        if !file[from].is_null() {
            content[to] = file[from].clone();
        }
    }
    serde_json::json!({ "contents": [content] })
}

pub(super) fn interceptor_tool_error(refusal: &InterceptorRefusal, id: &str) -> ToolError {
    interceptor_call_error(refusal, id).into_contract_tool_error()
}

/// A failed prompt fetch. One held after a 429 was never sent, and its own
/// kind says so.
pub(super) fn prompt_fetch_error(error: CapabilityCallError) -> ToolError {
    let sdk_kind = if matches!(error, CapabilityCallError::RateLimited { .. }) {
        "rate_limited"
    } else {
        "upstream_error"
    };
    ToolError::Sdk {
        sdk_kind: sdk_kind.to_string(),
        message: error.to_string(),
    }
}

fn contract_changed_call_error(id: &str) -> CodeModeCallError {
    CodeModeCallError::new(
        "contract_changed",
        format!("Tool `{id}` changed before dispatch; rediscover it and retry."),
    )
    .with_tool(id.to_string())
    .with_origin(CodeModeErrorOrigin::Discovery)
    .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
}

fn map_checked_call_error(error: CheckedToolCallError, id: &str) -> CodeModeCallError {
    match error {
        CheckedToolCallError::Check(error) => *error,
        // Whatever the inner error says about calls that were refused, this one
        // was under way.
        CheckedToolCallError::AfterTask(error) => {
            let mut error = map_checked_call_error(*error, id);
            if error.side_effects == CodeModeSideEffectRisk::NoneExpected {
                error.side_effects = CodeModeSideEffectRisk::Possible;
                error.recovery = labby_codemode::CodeModeRecoveryAdvice {
                    action: labby_codemode::CodeModeRecoveryAction::InspectAndEscalate,
                    same_arguments: labby_codemode::CodeModeSameArgumentsRetry::Discouraged,
                    guidance: "The server had started a task for this call. Check what it did \
                               before you call the tool again."
                        .to_owned(),
                    retry_after_ms: None,
                };
            }
            error
        }
        CheckedToolCallError::InputUnsupported => CodeModeCallError::new(
            "input_required_unsupported",
            "The upstream asked for input (for example an approval form), and this Code Mode run cannot show it. Call the tool directly, or use a client that supports MCP 2026-07-28 elicitation or tasks.",
        )
        .with_tool(id.to_string())
        .with_origin(CodeModeErrorOrigin::CodeMode)
        .with_side_effects(CodeModeSideEffectRisk::NoneExpected),
        CheckedToolCallError::Input(error) => {
            let kind = match error {
                labby_codemode::CodeModeInputError::Cancelled => "cancelled",
                labby_codemode::CodeModeInputError::TimedOut => "input_timeout",
                labby_codemode::CodeModeInputError::Unavailable(_) => "input_required_unsupported",
            };
            CodeModeCallError::new(kind, error.to_string())
                .with_tool(id.to_string())
                .with_origin(CodeModeErrorOrigin::CodeMode)
                .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
        }
        CheckedToolCallError::SignInLapsed(error) => {
            let (kind, message) = code_mode_capability_error_info(&error);
            sign_in::midway(CodeModeCallError::new(kind, message).with_tool(id.to_string()))
        }
        CheckedToolCallError::MissingTool => contract_changed_call_error(id),
        CheckedToolCallError::Unavailable => upstream_not_connected_call_error(id),
        CheckedToolCallError::SubjectRequired => CodeModeCallError::new(
            "auth_required", "An authenticated subject is required to connect to this upstream.",
        ).with_tool(id.to_string()),
        CheckedToolCallError::Connect(error) => {
            let sign_in = crate::upstream::pool::sign_in_required::connect_needs_sign_in(&error);
            let auth = error.downcast_ref::<labby_auth::upstream::types::OauthError>();
            if auth.is_none() && !sign_in {
                return upstream_not_connected_call_error(id);
            }
            let (kind, text) = auth.map_or_else(
                || ("oauth_needs_reauth", error.to_string()),
                |auth| (auth.kind(), auth.to_string()),
            );
            let error = CodeModeCallError::new(
                kind,
                labby_runtime::agent_error::sanitize_error_text(
                    &text,
                    MAX_UPSTREAM_MCP_MESSAGE_CHARS,
                ),
            )
            .with_tool(id.to_string())
            .with_side_effects(CodeModeSideEffectRisk::NoneExpected);
            if sign_in {
                sign_in::mark(error)
            } else {
                error
            }
        }
        CheckedToolCallError::AuthorityChangedAfterDispatch => CodeModeCallError::new(
            "authority_changed", "Upstream credentials changed after dispatch. Verify whether the tool completed before retrying.",
        ).with_tool(id.to_string()),
        CheckedToolCallError::Catalog { kind, message } => CodeModeCallError::new(
            kind,
            labby_runtime::agent_error::sanitize_error_text(
                &message,
                MAX_UPSTREAM_MCP_MESSAGE_CHARS,
            ),
        )
        .with_tool(id.to_string())
        .with_origin(CodeModeErrorOrigin::Discovery)
        .with_side_effects(CodeModeSideEffectRisk::NoneExpected),
        CheckedToolCallError::Capability(error) => {
            let (kind, message) = code_mode_capability_error_info(&error);
            match error {
                CapabilityCallError::Mcp { data, .. } => {
                    let error = CodeModeCallError::new(
                        kind,
                        labby_runtime::agent_error::sanitize_error_text(
                            &message,
                            MAX_UPSTREAM_MCP_MESSAGE_CHARS,
                        ),
                    )
                    .with_tool(id.to_string());
                    if proves_the_tool_did_not_run(data.code) {
                        error
                    } else {
                        error.answered_by_server()
                    }
                }
                CapabilityCallError::SignInRequired { .. } => sign_in::mark(
                    CodeModeCallError::new(kind, message).with_tool(id.to_string()),
                ),
                _ => CodeModeCallError::upstream_transport_classified(
                    id.to_string(),
                    kind,
                    message,
                    CodeModeToolSafetyHints::default(),
                ),
            }
        }
    }
}

/// Whether a server answers with `code` only before it starts a tool.
fn proves_the_tool_did_not_run(code: rmcp::model::ErrorCode) -> bool {
    use rmcp::model::ErrorCode;
    [
        ErrorCode::METHOD_NOT_FOUND,
        ErrorCode::HEADER_MISMATCH,
        ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY,
        ErrorCode::UNSUPPORTED_PROTOCOL_VERSION,
    ]
    .contains(&code)
}

/// Map a Code Mode caller + surface onto an `UpstreamRuntimeOwner`. Lifted out
/// of the (now neutral) `CodeModeCaller` so the kernel carries no gateway type.
pub(crate) fn runtime_owner(
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
) -> UpstreamRuntimeOwner {
    let surface = surface.tag();
    let subject = caller.subject().map(ToOwned::to_owned);
    let raw = subject
        .as_ref()
        .map(|subject| format!("{surface}:{subject}"))
        .unwrap_or_else(|| format!("{surface}:trusted-local"));
    UpstreamRuntimeOwner {
        surface: surface.to_string(),
        subject,
        request_id: None,
        session_id: None,
        client_name: None,
        raw: Some(raw),
    }
}

/// The upstream OAuth subject for a Code Mode caller.
///
/// Admin/operator callers share the single gateway-owned upstream credential
/// (`SHARED_GATEWAY_OAUTH_SUBJECT`); non-admin callers keep their own `sub` so a
/// personal upstream grant is used. An agent of the static token's owner on a
/// Labby without OAuth has no grant of its own to use, so its host marks it to
/// use the gateway-owned one (`installation_sign_ins`). Missing or blank subjects fail closed for
/// every non-admin caller, including callers wrapped in host authority.
/// Trusted-local callers are explicitly administrative; an absent subject on
/// a scoped caller is never evidence of local trust.
pub(crate) fn oauth_subject(caller: &CodeModeCaller) -> Option<&str> {
    if caller.is_admin()
        || caller
            .host_context()
            .is_some_and(|host| host.installation_sign_ins)
    {
        return Some(SHARED_GATEWAY_OAUTH_SUBJECT);
    }
    caller
        .subject()
        .filter(|subject| !subject.trim().is_empty())
}

/// Put the UI that a call drew on its `outcome`, for the final result.
///
/// The result alone decides whether there is UI; the tool's own metadata names
/// the default widget (`tool_ui`) or layout.
fn link_ui(
    outcome: &mut ToolCallOutcome,
    upstream: &str,
    tool: &rmcp::model::Tool,
    tool_ui: Option<Value>,
    trusted: bool,
) {
    let mut ui = outcome.ui.take().unwrap_or_default();
    let from_result = ui != UiLink::default();
    if trusted {
        ui.a2ui = outcome
            .full_result
            .as_ref()
            .and_then(|result| a2ui::captured_surface(Some(upstream), result, Some(tool)))
            .map(Box::new);
    }
    // Kept beside a surface too, for a client that draws only widgets.
    if ui.ui_meta.is_none() {
        ui.ui_meta = tool_ui;
    }
    outcome.ui = (ui != UiLink::default()).then_some(ui);
    if !from_result && let Some(ui) = &outcome.ui {
        let resource_uri = ui.resource_uri().unwrap_or("<inline>");
        tracing::info!(
            surface = "dispatch",
            service = "code_mode",
            action = "mcp_app.capture",
            upstream,
            tool = %tool.name,
            resource_uri,
            "captured upstream MCP App widget link from tool metadata"
        );
    }
}

/// The `_meta.ui` object of a tool or a result that names a widget. Earlier A2UI
/// servers name a layout there, which is no widget.
fn widget_link(meta: &rmcp::model::MetaObject) -> Option<Value> {
    let ui = meta.0.get("ui")?;
    let uri = ui.get("resourceUri")?.as_str()?;
    (!a2ui::is_layout_uri(uri)).then(|| ui.clone())
}

/// Unwrap an upstream `CallToolResult` into the value Code Mode returns.
///
/// This is a locked contract (docs/contracts/mcp-tool-output.md
/// §C6), byte-identical since `977cb2166` (2026-05-31). Do not change the
/// behavior without updating that contract and the edge-case matrix tests
/// below. Precedence — first match wins; rule 0 (`is_error == Some(true)`)
/// is handled by the caller *before* this function and never reaches it:
///
/// | # | Condition | Result |
/// |---|---|---|
/// | 1 | `structured_content` is `Some(v)` | `v` as-is — including falsy JSON (`false`, `0`, `null`, `""`) |
/// | 2 | `content` non-empty, every block text | joined with `"\n"`, then ONE `serde_json` parse; on failure the joined string |
/// | 3 | `content` empty | `Value::Null` |
/// | 4 | otherwise (mixed / binary) | the entire `CallToolResult` as JSON, including upstream `_meta` |
///
/// Invariants: rule 1 precedes any inspection of `content` (when both are
/// present the structured value wins and content blocks are discarded;
/// mcp-ui links are unaffected because they are read from `_meta` via
/// `widget_link`, not `content`). `if let Some(..)` tests presence, not
/// truthiness. A structured value is never stringified. Divergences from
/// Cloudflare's `unwrapMcpResult`: no legacy `toolResult` field (rmcp has
/// none), and empty content yields `Null` rather than the raw result.
fn unwrap_code_mode_upstream_result(mut result: CallToolResult) -> Value {
    // Files a tool returned, saved as artifacts, come back beside the value.
    // Only the host puts `_meta[files]` on a Code Mode result (the upstream's
    // own entry is removed before this point), so it is never a spoof.
    let files = result.meta.as_mut().and_then(|meta| {
        meta.0
            .remove(crate::upstream::pool::extensions::FILES_EXTENSION_ID)
    });
    let value = unwrap_code_mode_upstream_value(result);
    let Some(mut files) = files else {
        return value;
    };
    let Some(saved) = files.get_mut("saved").map(Value::take) else {
        return value;
    };
    let mut wrapped = serde_json::json!({ "result": value, "files": saved });
    // A download that failed stays visible even beside structured content.
    if let Some(failed) = files.get_mut("failed").map(Value::take) {
        wrapped["failedFiles"] = failed;
    }
    wrapped
}

fn unwrap_code_mode_upstream_value(result: CallToolResult) -> Value {
    if let Some(value) = result.structured_content {
        return value;
    }
    let all_text = !result.content.is_empty()
        && result
            .content
            .iter()
            .all(|content| content.as_text().is_some());
    if all_text {
        let text = result
            .content
            .iter()
            .filter_map(|content| content.as_text())
            .map(|content| content.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        return serde_json::from_str(&text).unwrap_or_else(|_| Value::String(text));
    }
    if result.content.is_empty() {
        Value::Null
    } else {
        serde_json::json!(result)
    }
}

fn upstream_arguments(
    upstream: &str,
    tool: &str,
    params: Value,
) -> Result<Map<String, Value>, ToolError> {
    match params {
        Value::Object(arguments) => Ok(arguments),
        _ => Err(ToolError::Sdk {
            sdk_kind: "invalid_param".to_string(),
            message: format!("Code Mode tool `{upstream}::{tool}` params must be an object"),
        }),
    }
}

/// Byte cap for the redacted, serialized upstream `ErrorData.data` payload
/// appended to a Code Mode error message.
const UPSTREAM_ERROR_DATA_CAP_BYTES: usize = 2048;

/// Char cap for the upstream-authored JSON-RPC error message embedded in a
/// Code Mode rejection (the payload flows into the runner sandbox and the
/// outer MCP envelope).
const MAX_UPSTREAM_MCP_MESSAGE_CHARS: usize = 4096;

pub(super) fn code_mode_capability_error_info(
    error: &CapabilityCallError,
) -> (&'static str, String) {
    match error {
        CapabilityCallError::Mcp { data, .. } => {
            let kind = mcp_error_data_kind(data);
            let mut message = data.message.to_string();
            // Preserve the structured payload (param/valid/hint/retry_after_ms/
            // required_scopes/…) the old stringified Display used to carry.
            // Redacted (secret keys + secret-shaped strings) and bounded.
            if let Some(payload) = data.data.as_ref() {
                let redacted = labby_runtime::redact::redact_trace_value(
                    payload,
                    UPSTREAM_ERROR_DATA_CAP_BYTES,
                );
                if let Ok(serialized) = serde_json::to_string(&redacted) {
                    let serialized =
                        labby_runtime::agent_error::redact_secret_like_segments(&serialized);
                    message = format!("{message} (upstream error data: {serialized})");
                }
            }
            // When the kind collapses to the generic `upstream_error`, keep the
            // numeric JSON-RPC code visible so the original class survives.
            if kind == "upstream_error" {
                message = format!("{message} (JSON-RPC code {})", data.code.0);
            }
            (kind, message)
        }
        CapabilityCallError::Timeout { message } => ("timeout", message.clone()),
        // Local gateway concurrency gate, not an upstream rate limit — matches
        // the `queue_saturated` outcome the pool already logs/records.
        CapabilityCallError::QueueSaturated { message } => ("queue_saturated", message.clone()),
        CapabilityCallError::RateLimited { message } => ("rate_limited", message.clone()),
        CapabilityCallError::SignInRequired { message } => ("oauth_needs_reauth", message.clone()),
        CapabilityCallError::ResponseTooLarge { message } => {
            ("response_too_large", message.clone())
        }
        CapabilityCallError::Transport { message } => ("network_error", message.clone()),
        CapabilityCallError::Protocol { message } => ("decode_error", message.clone()),
        CapabilityCallError::Cancelled { message } => ("cancelled", message.clone()),
        CapabilityCallError::InputRequiredRoundsExceeded { message } => {
            ("confirmation_required", message.clone())
        }
        // Gateway configuration or exposure policy, not an upstream fault.
        CapabilityCallError::NotExposed { message } => ("not_found", message.clone()),
        CapabilityCallError::Other { message } => ("upstream_error", message.clone()),
    }
}

// The JSON-RPC `ErrorData` → stable-kind classification (allowlisted
// `data.kind`, else `ErrorCode`-derived) lives in
// `crate::upstream::tool_error::mcp_error_data_kind` — shared with the MCP
// upstream proxy so both surfaces emit the same model-facing kind.

/// True when `upstream` names one of Labby's own in-process service peers.
fn is_in_process_upstream(upstream: &str) -> bool {
    // Same constant the name is minted from, and the one `UpstreamConfig`
    // reserves — a literal here is how a third-party upstream ends up silently
    // treated as in-process and handed the caller's identity.
    upstream.starts_with(labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX)
}

/// A Code Mode caller's authorization facts, in propagatable form.
///
/// Scopes travel, not a decision: the receiving gate applies its own rules, so
/// an action whose requirements differ from Code Mode's is still evaluated
/// correctly rather than against a stale yes/no.
pub(crate) fn propagated_caller_auth(caller: &CodeModeCaller) -> PropagatedCallerAuth {
    let caller = caller.without_authority();
    if matches!(caller, CodeModeCaller::TrustedLocal) {
        return PropagatedCallerAuth::trusted_local();
    }
    let mut scopes = Vec::new();
    if caller.is_admin() {
        scopes.push("lab:admin".to_string());
    }
    if caller.can_execute() {
        scopes.push("lab".to_string());
    }
    if caller.can_read() {
        scopes.push("lab:read".to_string());
    }
    let auth = PropagatedCallerAuth::scoped(scopes, caller.subject().map(str::to_owned));
    if let Some(token) = caller
        .host_context()
        .and_then(|context| context.upstream_private_token.as_ref())
    {
        auth.with_private_context_token(token.clone())
    } else {
        auth
    }
}

fn caller_meta(
    auth: &PropagatedCallerAuth,
    scope: Option<&PropagatedCallerUpstreamScope>,
) -> rmcp::model::RequestMetaObject {
    let mut meta = rmcp::model::RequestMetaObject::default();
    if let Ok(value) = serde_json::to_value(auth) {
        meta.insert(CALLER_AUTH_META_KEY.to_string(), value);
    }
    if let Some(scope) = scope
        && let Ok(value) = serde_json::to_value(scope)
    {
        meta.insert(CALLER_UPSTREAM_SCOPE_META_KEY.to_string(), value);
    }
    meta
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // test fixtures construct upstream Tool values directly
mod tests {
    use std::future::Future;

    use super::*;
    use crate::gateway::runtime::GatewayRuntimeHandle;
    use labby_codemode::ExecCtx;
    use rmcp::model::{ContentBlock, ErrorCode, ErrorData, MetaObject};
    #[cfg(unix)]
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn checked_call_errors_preserve_dispatch_phase() {
        for (error, kind, risk) in [
            (
                CheckedToolCallError::AuthorityChangedAfterDispatch,
                "authority_changed",
                "possible",
            ),
            (
                CheckedToolCallError::Connect(anyhow::anyhow!("peer unavailable")),
                "not_connected",
                "none_expected",
            ),
            (
                CheckedToolCallError::SubjectRequired,
                "auth_required",
                "none_expected",
            ),
            (
                CheckedToolCallError::Catalog {
                    kind: "timeout",
                    message: "list timed out".into(),
                },
                "timeout",
                "none_expected",
            ),
            (
                CheckedToolCallError::InputUnsupported,
                "input_required_unsupported",
                "none_expected",
            ),
            (
                CheckedToolCallError::AfterTask(Box::new(CheckedToolCallError::InputUnsupported)),
                "input_required_unsupported",
                "possible",
            ),
        ] {
            let json = serde_json::to_value(map_checked_call_error(error, "demo::item")).unwrap();
            assert_eq!(json["kind"], kind);
            assert_eq!(json["side_effects"], risk);
        }
    }

    #[test]
    fn configured_catalog_kind_projection_is_exact() {
        let all = configured_catalog_kinds(&CodeModeSearchConfig::default());
        assert_eq!(all.len(), 6);
        assert!(all.contains(&CodeModeCatalogKind::Tool));
        assert!(all.contains(&CodeModeCatalogKind::Skill));
        assert!(all.contains(&CodeModeCatalogKind::Command));
        assert!(all.contains(&CodeModeCatalogKind::Prompt));
        assert!(all.contains(&CodeModeCatalogKind::Subagent));
        assert!(all.contains(&CodeModeCatalogKind::Snippet));
        assert!(!all.contains(&CodeModeCatalogKind::Resource));

        let skills_only = CodeModeSearchConfig {
            kinds: std::iter::once(CodeModeSearchKind::Skill).collect(),
            ..CodeModeSearchConfig::default()
        };
        assert_eq!(
            configured_catalog_kinds(&skills_only),
            vec![CodeModeCatalogKind::Skill]
        );
    }

    struct PersonalOauthRegistry;

    impl crate::registry::InProcessServiceRegistry for PersonalOauthRegistry {
        fn in_process_services(&self) -> Vec<Box<dyn crate::registry::InProcessService>> {
            Vec::new()
        }
    }

    impl crate::gateway::service_registry::GatewayServiceRegistry for PersonalOauthRegistry {
        fn service_names(&self) -> Vec<&'static str> {
            vec!["gateway"]
        }
        fn contains_service(&self, name: &str) -> bool {
            name == "gateway"
        }
        fn service_actions(
            &self,
            name: &str,
        ) -> Option<Vec<crate::gateway::service_registry::ServiceActionInfo>> {
            (name == "gateway").then_some(vec![
                crate::gateway::service_registry::ServiceActionInfo {
                    name: "gateway.oauth.authorize",
                    description: "Authorize personal upstream",
                    destructive: false,
                    requires_admin: false,
                },
            ])
        }
        fn service_meta(&self, _: &str) -> Option<&'static labby_primitives::plugin::PluginMeta> {
            None
        }
    }

    struct PersonalOauthProvider;

    impl crate::gateway::code_mode::oauth::CodeModePersonalOauthProvider for PersonalOauthProvider {
        fn authorize<'a>(
            &'a self,
            _: &'a GatewayManager,
            token: &'a str,
            params: Value,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + 'a>> {
            Box::pin(async move {
                assert_eq!(token, "verified-request-token");
                assert_eq!(params, serde_json::json!({"upstream": "personal"}));
                Ok(serde_json::json!({"authorization_url": "https://example.test/authorize"}))
            })
        }
    }

    #[tokio::test]
    async fn personal_oauth_atomic_tool_calls_product_authority_provider() {
        let cfg_dir = tempfile::tempdir().unwrap();
        let manager = GatewayManager::new(
            cfg_dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        )
        .with_builtin_service_registry(Arc::new(PersonalOauthRegistry))
        .with_code_mode_personal_oauth_provider(Arc::new(PersonalOauthProvider));
        let id = format!(
            "{}gateway::gateway.gateway.oauth.authorize",
            labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX
        );
        let caller = CodeModeCaller::WithAuthority {
            caller: Box::new(CodeModeCaller::Scoped {
                host_context: Default::default(),
                capabilities: labby_codemode::CodeModeCallerCapabilities {
                    can_read: true,
                    can_execute: true,
                    ..Default::default()
                },
                sub: Some("personal-user".to_owned()),
            }),
            authority_token: "verified-request-token".to_owned(),
        };
        let result = CodeModeHost::call_tool(
            &manager,
            &id,
            serde_json::json!({"upstream": "personal"}),
            &caller,
            CodeModeSurface::Mcp,
            &ToolScope::default(),
            ExecCtx::none(),
        )
        .await
        .unwrap();
        assert_eq!(
            result.value["data"]["authorization_url"],
            "https://example.test/authorize"
        );
        let error = CodeModeHost::call_tool(
            &manager,
            &id,
            serde_json::json!({"upstream": "personal"}),
            &caller,
            CodeModeSurface::Mcp,
            &ToolScope::default().read_only(),
            ExecCtx::none(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind, "forbidden");
    }

    #[tokio::test]
    async fn personal_oauth_atomic_tool_does_not_use_unauthenticated_in_process_peer() {
        let cfg_dir = tempfile::tempdir().unwrap();
        let manager = GatewayManager::new(
            cfg_dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        );
        let id = format!(
            "{}gateway::gateway.gateway.oauth.authorize",
            labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX
        );
        for caller in [
            CodeModeCaller::TrustedLocal,
            CodeModeCaller::Scoped {
                host_context: Default::default(),
                capabilities: labby_codemode::CodeModeCallerCapabilities {
                    can_read: true,
                    can_execute: true,
                    ..Default::default()
                },
                sub: Some("personal-user".to_string()),
            },
        ] {
            let error = CodeModeHost::call_tool(
                &manager,
                &id,
                serde_json::json!({"upstream": "personal"}),
                &caller,
                CodeModeSurface::Mcp,
                &ToolScope::default(),
                ExecCtx::none(),
            )
            .await
            .expect_err("synthetic gateway peer has no personal authority context");
            assert_eq!(error.kind, "forbidden");
        }
    }

    #[test]
    fn semantic_candidates_are_source_neutral_and_kind_filterable() {
        let tool = CatalogDescriptor::tool("alpha", "query", "Query data", None, None);
        let mut skill =
            CatalogDescriptor::tool("labby", "adversarial_review", "Review code", None, None);
        skill.kind = CodeModeCatalogKind::Skill;
        skill.id = "skill::labby::adversarial_review".to_string();

        let entries = vec![tool, skill];
        let scope = ToolScope::scoped_namespaces(vec!["alpha".to_string()], Vec::new());

        let all = semantic_candidate_ids(&entries, &scope, &[]);
        assert_eq!(all.len(), 2);
        assert!(all.contains("alpha::query"));
        assert!(all.contains("skill::labby::adversarial_review"));

        let skills = semantic_candidate_ids(&entries, &scope, &[CodeModeCatalogKind::Skill]);
        assert_eq!(
            skills,
            std::collections::BTreeSet::from(["skill::labby::adversarial_review"])
        );

        let tools = semantic_candidate_ids(&entries, &scope, &[CodeModeCatalogKind::Tool]);
        assert_eq!(tools, std::collections::BTreeSet::from(["alpha::query"]));
    }

    struct FixtureSkillProvider;

    impl crate::gateway::code_mode::skills::CodeModeSkillProvider for FixtureSkillProvider {
        // This fixture intentionally publishes cheap static bootstrap hints.
        fn bootstrap<'a>(
            &'a self,
            _caller: &'a CodeModeCaller,
            _scope: &'a ToolScope,
        ) -> std::pin::Pin<
            Box<
                dyn Future<
                        Output = Result<
                            Vec<crate::gateway::code_mode::skills::CodeModeSkillSummary>,
                            ToolError,
                        >,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async {
                Ok(vec![
                    crate::gateway::code_mode::skills::CodeModeSkillSummary {
                        uri: "skill://labby/adversarial-review".to_string(),
                        name: "adversarial-review".to_string(),
                        description: Some("Review code adversarially".to_string()),
                        tags: vec!["review".to_string(), "code".to_string()],
                    },
                ])
            })
        }

        fn list<'a>(
            &'a self,
            caller: &'a CodeModeCaller,
            scope: &'a ToolScope,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + 'a>> {
            Box::pin(async move {
                Ok(serde_json::json!({"skills": self.bootstrap(caller,scope).await?}))
            })
        }
        fn get<'a>(
            &'a self,
            _uri: &'a str,
            _caller: &'a CodeModeCaller,
            _scope: &'a ToolScope,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + 'a>> {
            Box::pin(async {
                Err(ToolError::Sdk {
                    sdk_kind: "not_found".to_string(),
                    message: "fixture does not implement get".to_string(),
                })
            })
        }

        fn read<'a>(
            &'a self,
            _uri: &'a str,
            _caller: &'a CodeModeCaller,
            _scope: &'a ToolScope,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + 'a>> {
            Box::pin(async {
                Err(ToolError::Sdk {
                    sdk_kind: "not_found".to_string(),
                    message: "fixture does not implement read".to_string(),
                })
            })
        }
    }

    #[tokio::test]
    #[allow(
        clippy::panic,
        reason = "fixture fails if bootstrap invokes live discovery"
    )]
    async fn bootstrap_does_not_invoke_live_skill_listing() {
        struct LiveOnly;
        impl crate::gateway::code_mode::skills::CodeModeSkillProvider for LiveOnly {
            fn list<'a>(
                &'a self,
                _: &'a CodeModeCaller,
                _: &'a ToolScope,
            ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + 'a>>
            {
                Box::pin(async { panic!("bootstrap must not invoke live Skill listing") })
            }
            fn get<'a>(
                &'a self,
                _: &'a str,
                _: &'a CodeModeCaller,
                _: &'a ToolScope,
            ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + 'a>>
            {
                Box::pin(std::future::pending())
            }
            fn read<'a>(
                &'a self,
                _: &'a str,
                _: &'a CodeModeCaller,
                _: &'a ToolScope,
            ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + 'a>>
            {
                Box::pin(std::future::pending())
            }
        }
        let root = tempfile::tempdir().unwrap();
        let manager = GatewayManager::new(
            root.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        )
        .with_code_mode_skill_provider(Arc::new(LiveOnly));
        let entries = manager
            .code_mode_metadata_entries(
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Mcp,
                &ToolScope::default(),
            )
            .await;
        assert_eq!(entries, Vec::<CatalogDescriptor>::new());
    }

    struct StallingSkillProvider;

    impl crate::gateway::code_mode::skills::CodeModeSkillProvider for StallingSkillProvider {
        fn list<'a>(
            &'a self,
            _caller: &'a CodeModeCaller,
            _scope: &'a ToolScope,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + 'a>> {
            Box::pin(std::future::pending())
        }

        fn get<'a>(
            &'a self,
            _uri: &'a str,
            _caller: &'a CodeModeCaller,
            _scope: &'a ToolScope,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + 'a>> {
            Box::pin(std::future::pending())
        }

        fn read<'a>(
            &'a self,
            _uri: &'a str,
            _caller: &'a CodeModeCaller,
            _scope: &'a ToolScope,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + 'a>> {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test]
    async fn slow_skill_metadata_projection_fails_open_before_code_mode_deadline() {
        let cfg_dir = tempfile::tempdir().unwrap();
        let manager = GatewayManager::new(
            cfg_dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        )
        .with_code_mode_skill_provider(Arc::new(StallingSkillProvider));

        let started = std::time::Instant::now();
        let entries = tokio::time::timeout(
            Duration::from_secs(1),
            manager.code_mode_metadata_entries(
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Mcp,
                &ToolScope::new(Vec::new(), Vec::new()),
            ),
        )
        .await
        .expect("Skill metadata timeout must not consume the Code Mode request deadline");

        assert_eq!(entries, Vec::<CatalogDescriptor>::new());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn canonical_skill_provider_projects_into_source_neutral_catalog() {
        let cfg_dir = tempfile::tempdir().unwrap();
        let manager = GatewayManager::new(
            cfg_dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        )
        .with_code_mode_skill_provider(Arc::new(FixtureSkillProvider));

        let entries = manager
            .code_mode_metadata_entries(
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Mcp,
                &ToolScope::new(Vec::new(), Vec::new()),
            )
            .await;

        assert_eq!(entries.len(), 1);
        let skill = &entries[0];
        assert_eq!(skill.kind, CodeModeCatalogKind::Skill);
        assert_eq!(skill.namespace, "labby");
        assert_eq!(skill.name, "adversarial-review");
        assert_eq!(skill.id, "skill::skill://labby/adversarial-review");
        assert!(skill.tags.contains(&"review".to_string()));
        assert!(
            skill
                .tags
                .contains(&"uri:skill://labby/adversarial-review".to_string())
        );
    }

    /// Build a `GatewayManager` wired to a fresh temp `StepJournalStore`. The
    /// tempdir is intentionally leaked so the DB file outlives the store's open
    /// connections for the test's duration.
    async fn manager_with_store(
        store: crate::codemode_journal::StepJournalStore,
    ) -> (GatewayManager, tempfile::TempDir) {
        let cfg_dir = tempfile::tempdir().unwrap();
        let manager = GatewayManager::new(
            cfg_dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        )
        .with_step_journal(Arc::new(store));
        (manager, cfg_dir)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn abandoned_core_provider_call_sends_correlated_cancel() {
        drop(rustls::crypto::ring::default_provider().install_default());
        let directory = tempfile::tempdir().unwrap();
        let socket_path = directory.path().join("provider.sock");
        let listener = tokio::net::UnixListener::bind(&socket_path).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 4096];
            let expected_length = loop {
                let read = stream.read(&mut buffer).await.unwrap();
                assert!(read > 0);
                request.extend_from_slice(&buffer[..read]);
                if let Some(header_end) =
                    request.windows(4).position(|window| window == b"\r\n\r\n")
                {
                    let headers = String::from_utf8_lossy(&request[..header_end]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            line.strip_prefix("content-length: ")
                                .and_then(|value| value.parse::<usize>().ok())
                        })
                        .unwrap();
                    break header_end + 4 + content_length;
                }
            };
            while request.len() < expected_length {
                let read = stream.read(&mut buffer).await.unwrap();
                assert!(read > 0);
                request.extend_from_slice(&buffer[..read]);
            }
            let body = br#"{"outcome":"cancelled_before_attempt","request_id":"provider-call-1"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
            String::from_utf8(request).unwrap()
        });

        let provider = crate::core_provider::CoreProviderClient::new(&socket_path).unwrap();
        let guard = CoreProviderCancelOnDrop::new(
            provider,
            "delegated-assertion".to_string(),
            "provider-call-1".to_string(),
        );
        drop(guard);

        let request = tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .expect("cancel request was sent")
            .unwrap();
        assert!(request.contains("authorization: Bearer delegated-assertion"));
        assert!(request.contains("\"op\":\"cancel\""));
        assert!(request.contains("\"request_id\":\"provider-call-1\""));
    }

    async fn test_manager_with_journal() -> (GatewayManager, tempfile::TempDir, tempfile::TempDir) {
        let db_dir = tempfile::tempdir().unwrap();
        let store =
            crate::codemode_journal::StepJournalStore::open(db_dir.path().join("journal.db"))
                .await
                .unwrap();
        let (manager, cfg_dir) = manager_with_store(store).await;
        (manager, cfg_dir, db_dir)
    }

    async fn test_manager_with_failing_journal()
    -> (GatewayManager, tempfile::TempDir, tempfile::TempDir) {
        let db_dir = tempfile::tempdir().unwrap();
        let db_path = db_dir.path().join("journal.db");
        let store = crate::codemode_journal::StepJournalStore::open(db_path.clone())
            .await
            .unwrap();
        // Drop the table out from under the store via a side connection so a
        // subsequent flush INSERT fails deterministically.
        {
            let side = rusqlite::Connection::open(&db_path).unwrap();
            side.execute_batch("DROP TABLE step_journal").unwrap();
        }
        let (manager, cfg_dir) = manager_with_store(store).await;
        (manager, cfg_dir, db_dir)
    }

    #[test]
    fn caller_meta_carries_auth_and_upstream_scope_together() {
        let auth =
            PropagatedCallerAuth::scoped(vec!["lab:read".to_string()], Some("alice".to_string()));
        let scope = PropagatedCallerUpstreamScope::new(Some(std::collections::BTreeSet::from([
            "github".to_string(),
            "docs".to_string(),
        ])));
        let meta = caller_meta(&auth, Some(&scope));

        let decoded_auth: PropagatedCallerAuth = serde_json::from_value(
            meta.get(CALLER_AUTH_META_KEY)
                .expect("caller auth metadata")
                .clone(),
        )
        .expect("auth decodes");
        let decoded_scope: PropagatedCallerUpstreamScope = serde_json::from_value(
            meta.get(CALLER_UPSTREAM_SCOPE_META_KEY)
                .expect("caller scope metadata")
                .clone(),
        )
        .expect("scope decodes");
        assert_eq!(decoded_auth, auth);
        assert_eq!(decoded_scope, scope);
    }

    #[test]
    fn trace_injection_preserves_in_process_auth_and_overwrites_forged_correlation() {
        let auth =
            PropagatedCallerAuth::scoped(vec!["lab:read".to_string()], Some("alice".to_string()));
        let scope = PropagatedCallerUpstreamScope::new(Some(std::collections::BTreeSet::from([
            "github".to_string(),
        ])));
        let mut meta = caller_meta(&auth, Some(&scope));
        meta.insert(
            labby_primitives::trace::MCP_LABBY_TRACE_META_KEY.to_string(),
            serde_json::json!({"execution_id": "forged", "call_ordinal": 999}),
        );
        let mut request = CallToolRequestParams::new("echo");
        request.meta = Some(meta);

        let parent = TraceContext::fresh(1).expect("parent trace");
        let correlation = LabbyTraceCorrelation::new("exec_real", 3).expect("correlation");
        let child =
            inject_outbound_tool_trace(&mut request, &parent, Some(&correlation)).expect("inject");
        let meta = request.meta.as_ref().expect("merged metadata");

        let decoded_auth: PropagatedCallerAuth = serde_json::from_value(
            meta.get(CALLER_AUTH_META_KEY)
                .expect("caller auth survives")
                .clone(),
        )
        .expect("auth decodes");
        let decoded_scope: PropagatedCallerUpstreamScope = serde_json::from_value(
            meta.get(CALLER_UPSTREAM_SCOPE_META_KEY)
                .expect("caller scope survives")
                .clone(),
        )
        .expect("scope decodes");

        assert_eq!(decoded_auth, auth);
        assert_eq!(decoded_scope, scope);
        assert_eq!(
            meta.get(labby_primitives::trace::MCP_LABBY_TRACE_META_KEY),
            Some(&serde_json::json!({
                "execution_id": "exec_real",
                "call_ordinal": 3
            }))
        );
        assert_eq!(
            meta.get_traceparent(),
            Some(child.traceparent().to_header_value().as_str())
        );
        assert_eq!(child.trace_id(), parent.trace_id());
        assert_ne!(child.span_id(), parent.span_id());
    }

    #[test]
    fn scoped_skills_token_is_never_propagated_to_upstream_auth() {
        let caller = CodeModeCaller::Scoped {
            host_context: labby_codemode::CodeModeHostContext {
                skill_context_token: Some("skillctx_super_secret".to_string()),
                ..Default::default()
            },

            capabilities: labby_codemode::CodeModeCallerCapabilities {
                can_read: true,
                can_execute: true,
                can_use_snippets: true,
                is_admin: false,
            },
            sub: Some("alice".to_string()),
        };

        let auth = propagated_caller_auth(&caller);

        assert_eq!(auth.sub.as_deref(), Some("alice"));
        assert_eq!(auth.scopes, vec!["lab".to_string(), "lab:read".to_string()]);
        assert_eq!(auth.private_context_token, None);
        let serialized = serde_json::to_string(&auth).expect("auth serializes");
        assert!(
            !serialized.contains("skillctx_super_secret"),
            "host-local Skill context token must never cross the upstream auth boundary"
        );
    }

    #[test]
    fn combined_host_provider_and_skills_preserves_provider_but_not_skill_token() {
        let caller = CodeModeCaller::Scoped {
            host_context: labby_codemode::CodeModeHostContext {
                skill_context_token: Some("skillctx_super_secret".to_string()),
                provider: Some(labby_codemode::CodeModeProviderContext {
                    token: "provider_super_secret".to_string(),
                    request_id: "req-123".to_string(),
                }),
                ..Default::default()
            },

            capabilities: labby_codemode::CodeModeCallerCapabilities {
                can_read: true,
                can_execute: true,
                can_use_snippets: true,
                is_admin: false,
            },
            sub: Some("alice".to_string()),
        };

        assert_eq!(caller.host_provider_token(), Some("provider_super_secret"));
        assert_eq!(caller.host_provider_request_id(), Some("req-123"));

        let auth = propagated_caller_auth(&caller);
        assert_eq!(auth.sub.as_deref(), Some("alice"));
        assert_eq!(auth.private_context_token, None);
        let serialized = serde_json::to_string(&auth).expect("auth serializes");
        assert!(!serialized.contains("skillctx_super_secret"));
        assert!(!serialized.contains("provider_super_secret"));

        let debug = format!("{caller:?}");
        assert!(!debug.contains("skillctx_super_secret"));
        assert!(!debug.contains("provider_super_secret"));
        assert!(debug.contains("req-123"));
    }

    #[test]
    fn only_the_explicit_upstream_token_is_forwarded_from_combined_caller_context() {
        let caller = CodeModeCaller::Scoped {
            capabilities: labby_codemode::CodeModeCallerCapabilities::default(),
            sub: Some("reader".into()),
            host_context: labby_codemode::CodeModeHostContext {
                upstream_private_token: Some("private-hop".into()),
                skill_context_token: Some("local-skills".into()),
                provider: Some(labby_codemode::CodeModeProviderContext {
                    token: "local-provider".into(),
                    request_id: "request".into(),
                }),
                shared_subject: false,
                installation_sign_ins: false,
                goes_first: false,
            },
        };
        let auth = propagated_caller_auth(&caller);
        assert_eq!(auth.private_context_token.as_deref(), Some("private-hop"));
        let auth = serde_json::to_string(&auth).unwrap();
        assert!(!auth.contains("local-skills"));
        assert!(!auth.contains("local-provider"));
        let debug = format!("{caller:?}");
        for token in ["private-hop", "local-skills", "local-provider"] {
            assert!(!debug.contains(token));
        }
    }

    #[test]
    fn caller_meta_without_scope_never_invents_one() {
        let auth = PropagatedCallerAuth::trusted_local();
        let meta = caller_meta(&auth, None);
        assert!(meta.get(CALLER_AUTH_META_KEY).is_some());
        assert!(meta.get(CALLER_UPSTREAM_SCOPE_META_KEY).is_none());
    }

    #[test]
    fn extract_tool_ui_link_preserves_tool_metadata_resource() {
        let mut tool = rmcp::model::Tool::new(
            "open_quick_shell".to_string(),
            "Open quick shell",
            Arc::new(Map::new()),
        );
        tool.meta = Some(MetaObject(Map::from_iter([(
            "ui".to_string(),
            serde_json::json!({
                "resourceUri": "ui://quick-shell/component.html",
                "preferredSize": { "height": 520 }
            }),
        )])));
        let upstream_tool = UpstreamTool {
            tool,
            input_schema: None,
            output_schema: None,
            upstream_name: Arc::from("quick-shell"),
            destructive: false,
        };

        let ui = widget_link(upstream_tool.tool.meta.as_ref().unwrap()).expect("tool UI metadata");

        assert_eq!(
            ui["resourceUri"],
            serde_json::json!("ui://quick-shell/component.html")
        );
        assert_eq!(ui["preferredSize"]["height"], serde_json::json!(520));
    }

    #[test]
    fn read_only_access_requires_an_explicit_read_only_hint() {
        fn upstream_with_annotations(
            annotations: Option<rmcp::model::ToolAnnotations>,
        ) -> UpstreamTool {
            let mut tool =
                rmcp::model::Tool::new("query".to_string(), "Query data", Arc::new(Map::new()));
            tool.annotations = annotations;
            UpstreamTool {
                tool,
                input_schema: None,
                output_schema: None,
                upstream_name: Arc::from("fixture"),
                destructive: false,
            }
        }

        assert!(!tool_is_explicitly_read_only(&upstream_with_annotations(
            None
        )));
        assert!(!tool_is_explicitly_read_only(&upstream_with_annotations(
            Some(rmcp::model::ToolAnnotations::new().destructive(false),)
        )));
        assert!(tool_is_explicitly_read_only(&upstream_with_annotations(
            Some(rmcp::model::ToolAnnotations::new().read_only(true),)
        )));
        assert!(tool_is_explicitly_read_only(&upstream_with_annotations(
            Some(
                rmcp::model::ToolAnnotations::new()
                    .read_only(true)
                    .destructive(false),
            )
        )));
        assert!(!tool_is_explicitly_read_only(&upstream_with_annotations(
            Some(
                rmcp::model::ToolAnnotations::new()
                    .read_only(true)
                    .destructive(true),
            )
        )));

        let hinted = upstream_with_annotations(Some(
            rmcp::model::ToolAnnotations::new()
                .read_only(true)
                .destructive(false),
        ));
        assert!(tool_is_explicitly_read_only(&hinted));
    }

    #[test]
    fn code_mode_contract_digest_detects_security_relevant_descriptor_drift() {
        let make = |description: &str, read_only: bool| {
            let mut tool = rmcp::model::Tool::new(
                "query".to_string(),
                description.to_string(),
                Arc::new(Map::from_iter([(
                    "type".to_string(),
                    serde_json::json!("object"),
                )])),
            );
            tool.annotations = Some(
                rmcp::model::ToolAnnotations::new()
                    .read_only(read_only)
                    .destructive(!read_only),
            );
            UpstreamTool {
                tool,
                input_schema: None,
                output_schema: None,
                upstream_name: Arc::from("fixture"),
                destructive: !read_only,
            }
        };

        let checked = make("Query data", true);
        let checked_hash = CapabilityContract::from_upstream_tool(&checked)
            .expect("checked contract")
            .contract_hash;
        assert_eq!(
            checked_hash,
            CapabilityContract::from_upstream_tool(&checked.clone())
                .expect("cloned contract")
                .contract_hash
        );
        assert_eq!(
            checked_hash,
            CapabilityContract::from_upstream_tool(&make("Changed contract", true))
                .expect("description-only change")
                .contract_hash
        );
        assert_ne!(
            checked_hash,
            CapabilityContract::from_upstream_tool(&make("Query data", false))
                .expect("safety change")
                .contract_hash
        );
        let mut oversized = checked.clone();
        oversized.input_schema = Some(
            serde_json::json!({
                "type": "object",
                "description": "x".repeat(70 * 1024)
            })
            .into(),
        );
        assert!(CapabilityContract::from_upstream_tool(&oversized).is_err());
        let oversized_hash = CapabilityContract::execution_hash_from_upstream_tool(&oversized)
            .expect("Code Mode execution hash must accept large schemas");
        assert_eq!(oversized_hash.len(), 64);
        assert_ne!(checked_hash, oversized_hash);
    }

    #[tokio::test]
    async fn record_step_buffers_then_flush_persists() {
        let (mgr, _cfg, _db) = test_manager_with_journal().await;
        let exec = Arc::<str>::from("exec_t1");
        let ctx = ExecCtx {
            seq: 3,
            execution_id: Some(exec.clone()),
            call_ordinal: None,
            trace_context: None,
            step_ordinal: Some(0),
            input: None,
            a2ui_client: None,
            artifacts: None,
            progress: None,
            labels: labby_codemode::labels::RunLabels::default(),
        };
        mgr.record_step(ctx, "fetch", &serde_json::json!({"id": 7}))
            .await
            .unwrap();
        // Buffered only — nothing on disk yet (proves no I/O on the record path).
        assert_eq!(
            mgr.step_journal().unwrap().load("exec_t1").await.unwrap(),
            Vec::<crate::codemode_journal::StepJournalRow>::new()
        );
        // Flush at the run boundary stamps owner identity and persists.
        mgr.flush_step_journal(
            "exec_t1",
            &JournalOwner {
                actor_key: Some("a".into()),
                route_scope: "default".into(),
                capability_filter_fingerprint: None,
            },
        )
        .await;
        let rows = mgr.step_journal().unwrap().load("exec_t1").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "fetch");
        assert_eq!(rows[0].step_ordinal, 0);
        assert_eq!(rows[0].seq_base, 3);
        assert_eq!(rows[0].actor_key.as_deref(), Some("a"));
        assert_eq!(rows[0].route_scope, "default");
        assert!(mgr.step_buffer_is_empty());
    }

    #[tokio::test]
    async fn record_step_none_execution_id_is_noop() {
        let (mgr, _cfg, _db) = test_manager_with_journal().await;
        let ctx = ExecCtx {
            seq: 1,
            execution_id: None,
            call_ordinal: None,
            trace_context: None,
            step_ordinal: Some(0),
            input: None,
            a2ui_client: None,
            artifacts: None,
            progress: None,
            labels: labby_codemode::labels::RunLabels::default(),
        };
        mgr.record_step(ctx, "x", &serde_json::json!(1))
            .await
            .unwrap();
        assert!(mgr.step_buffer_is_empty());
    }

    #[tokio::test]
    async fn record_step_redacts_secret_name_and_value() {
        let (mgr, _cfg, _db) = test_manager_with_journal().await;
        let ctx = ExecCtx {
            seq: 1,
            execution_id: Some(Arc::<str>::from("exec_secret")),
            call_ordinal: None,
            trace_context: None,
            step_ordinal: Some(0),
            input: None,
            a2ui_client: None,
            artifacts: None,
            progress: None,
            labels: labby_codemode::labels::RunLabels::default(),
        };
        mgr.record_step(
            ctx,
            "token sk-abcdefghij0123456789extra",
            &serde_json::json!({"authorization": "Bearer sk-abcdefghij0123456789extra"}),
        )
        .await
        .unwrap();
        mgr.flush_step_journal("exec_secret", &JournalOwner::default())
            .await;
        let rows = mgr
            .step_journal()
            .unwrap()
            .load("exec_secret")
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(
            !rows[0].name.contains("sk-abcdefghij0123456789extra"),
            "step name must be redacted at rest: {}",
            rows[0].name
        );
        assert!(
            !rows[0].value.contains("sk-abcdefghij0123456789extra"),
            "step value must be redacted at rest: {}",
            rows[0].value
        );
    }

    #[tokio::test]
    async fn record_step_caps_oversized_name() {
        let (mgr, _cfg, _db) = test_manager_with_journal().await;
        // An all-ASCII name that is not secret-shaped, so redaction leaves it
        // intact and only the byte cap can shorten it.
        let huge = "n".repeat(100_000);
        let ctx = ExecCtx {
            seq: 1,
            execution_id: Some(Arc::<str>::from("exec_cap")),
            call_ordinal: None,
            trace_context: None,
            step_ordinal: Some(0),
            input: None,
            a2ui_client: None,
            artifacts: None,
            progress: None,
            labels: labby_codemode::labels::RunLabels::default(),
        };
        mgr.record_step(ctx, &huge, &serde_json::json!(1))
            .await
            .unwrap();
        mgr.flush_step_journal("exec_cap", &JournalOwner::default())
            .await;
        let rows = mgr.step_journal().unwrap().load("exec_cap").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0].name.len() <= JOURNAL_NAME_CAP_BYTES,
            "step name must be capped at rest, got {} bytes",
            rows[0].name.len()
        );
    }

    #[tokio::test]
    async fn flush_without_journal_configured_is_noop() {
        let cfg_dir = tempfile::tempdir().unwrap();
        let mgr = GatewayManager::new(
            cfg_dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        );
        // No journal store configured: record_step + flush are pure no-ops.
        let ctx = ExecCtx {
            seq: 1,
            execution_id: Some(Arc::<str>::from("e")),
            call_ordinal: None,
            trace_context: None,
            step_ordinal: Some(0),
            input: None,
            a2ui_client: None,
            artifacts: None,
            progress: None,
            labels: labby_codemode::labels::RunLabels::default(),
        };
        mgr.record_step(ctx, "s", &serde_json::json!(1))
            .await
            .unwrap();
        assert!(mgr.step_journal().is_none());
        mgr.flush_step_journal("e", &JournalOwner::default()).await;
        assert!(mgr.step_buffer_is_empty());
    }

    #[tokio::test]
    async fn flush_failure_is_fail_open() {
        let (mgr, _cfg, _db) = test_manager_with_failing_journal().await;
        let ctx = ExecCtx {
            seq: 1,
            execution_id: Some(Arc::<str>::from("e")),
            call_ordinal: None,
            trace_context: None,
            step_ordinal: Some(0),
            input: None,
            a2ui_client: None,
            artifacts: None,
            progress: None,
            labels: labby_codemode::labels::RunLabels::default(),
        };
        mgr.record_step(ctx, "s", &serde_json::json!(1))
            .await
            .unwrap();
        // Must not panic/propagate, and must drain the buffer even on error.
        mgr.flush_step_journal("e", &JournalOwner::default()).await;
        assert!(mgr.step_buffer_is_empty());
    }

    #[tokio::test]
    async fn cancelled_execution_can_drop_buffer_without_async_cleanup() {
        let (mgr, _cfg, _db) = test_manager_with_journal().await;
        mgr.record_step(
            ExecCtx {
                seq: 1,
                execution_id: Some(Arc::<str>::from("exec_cancelled")),
                call_ordinal: None,
                trace_context: None,
                step_ordinal: Some(0),
                input: None,
                a2ui_client: None,
                artifacts: None,
                progress: None,
                labels: labby_codemode::labels::RunLabels::default(),
            },
            "first",
            &serde_json::json!({"value": 1}),
        )
        .await
        .unwrap();
        assert!(!mgr.step_buffer_is_empty());
        mgr.discard_step_buffer("exec_cancelled");
        assert!(mgr.step_buffer_is_empty());
    }

    #[test]
    fn maps_standard_mcp_error_codes_to_code_mode_kinds() {
        let cases = [
            (
                ErrorData::invalid_params("bad params", None),
                "invalid_param",
            ),
            (
                ErrorData::new(ErrorCode::METHOD_NOT_FOUND, "missing method", None),
                "unknown_tool",
            ),
            (
                ErrorData::internal_error("server failed", None),
                "server_error",
            ),
            (ErrorData::parse_error("invalid JSON", None), "decode_error"),
        ];

        for (error, expected) in cases {
            assert_eq!(mcp_error_data_kind(&error), expected);
        }
    }

    #[test]
    fn structured_mcp_error_kind_takes_precedence_over_generic_code() {
        let error = ErrorData::invalid_request(
            "scope denied",
            Some(serde_json::json!({"kind": "forbidden"})),
        );

        assert_eq!(mcp_error_data_kind(&error), "forbidden");
    }

    #[test]
    fn unknown_structured_data_kind_falls_back_to_code_derived_kind() {
        // A fabricated upstream `data.kind` outside the shared allowlist must
        // not pass verbatim — the ErrorCode-derived classification wins.
        let error = ErrorData::internal_error(
            "server exploded",
            Some(serde_json::json!({"kind": "totally_made_up"})),
        );

        assert_eq!(mcp_error_data_kind(&error), "server_error");
    }

    #[test]
    fn mcp_error_data_payload_is_preserved_and_redacted() {
        let err = CapabilityCallError::Mcp {
            data: Box::new(ErrorData::invalid_params(
                "invalid arguments",
                Some(serde_json::json!({
                    "param": "query",
                    "valid": ["movie.search", "movie.get"],
                    "token": "sk-abcdefghij0123456789extra"
                })),
            )),
            message: "upstream call failed: invalid arguments".to_string(),
        };

        let (kind, message) = code_mode_capability_error_info(&err);

        assert_eq!(kind, "invalid_param");
        assert!(
            message.contains("upstream error data"),
            "payload must be appended: {message}"
        );
        assert!(
            message.contains("query") && message.contains("movie.search"),
            "structured param info must survive: {message}"
        );
        assert!(
            !message.contains("sk-abcdefghij0123456789extra"),
            "secret-like values must be redacted: {message}"
        );
    }

    #[test]
    fn unmapped_mcp_error_kind_includes_numeric_json_rpc_code() {
        let err = CapabilityCallError::Mcp {
            data: Box::new(ErrorData::new(
                ErrorCode(-32000),
                "implementation defined failure",
                None,
            )),
            message: "upstream call failed".to_string(),
        };

        let (kind, message) = code_mode_capability_error_info(&err);

        assert_eq!(kind, "upstream_error");
        assert!(
            message.contains("-32000"),
            "numeric JSON-RPC code must survive for generic kinds: {message}"
        );
    }

    #[test]
    fn queue_saturated_maps_to_queue_saturated_not_rate_limited() {
        let err = CapabilityCallError::QueueSaturated {
            message: "upstream `alpha` concurrency queue timed out".to_string(),
        };

        let (kind, _message) = code_mode_capability_error_info(&err);

        assert_eq!(kind, "queue_saturated");
    }

    /// A held call was never sent, so it says neither that the tool may have
    /// started nor that side effects are possible.
    #[test]
    fn a_held_call_reports_rate_limited_without_side_effects() {
        let error = map_checked_call_error(
            CheckedToolCallError::Capability(CapabilityCallError::RateLimited {
                message: "alpha is rate limiting this gateway (HTTP 429 Too Many Requests); \
                          retry after 40 s"
                    .to_string(),
            }),
            "alpha::write",
        );

        assert_eq!(error.kind(), "rate_limited");
        assert_eq!(error.side_effects, CodeModeSideEffectRisk::NoneExpected);
        assert!(!error.message.contains("may have started"), "{error:?}");
        assert!(error.message.contains("retry after 40 s"), "{error:?}");
    }

    #[test]
    fn a_held_prompt_fetch_reports_rate_limited() {
        let error = prompt_fetch_error(CapabilityCallError::RateLimited {
            message: "alpha is rate limiting this gateway; retry after 40 s".to_string(),
        });
        assert_eq!(error.kind(), "rate_limited");
        assert!(error.to_string().contains("retry after 40 s"), "{error:?}");
        let error = prompt_fetch_error(CapabilityCallError::Other {
            message: "closed".to_string(),
        });
        assert_eq!(error.kind(), "upstream_error");
    }

    #[test]
    fn cancelled_and_input_required_rounds_map_to_explicit_kinds() {
        let (kind, _) = code_mode_capability_error_info(&CapabilityCallError::Cancelled {
            message: "task cancelled".to_string(),
        });
        assert_eq!(kind, "cancelled");

        let (kind, _) =
            code_mode_capability_error_info(&CapabilityCallError::InputRequiredRoundsExceeded {
                message: "input_required did not complete within 4 MRTR rounds".to_string(),
            });
        assert_eq!(kind, "confirmation_required");
    }

    #[test]
    fn non_object_upstream_params_reject_before_pool_lookup() {
        for value in [
            Value::Null,
            Value::Bool(true),
            Value::String("oops".to_string()),
            Value::Array(vec![]),
        ] {
            let err = upstream_arguments("demo", "tool", value).expect_err("must reject");

            assert_eq!(err.kind(), "invalid_param");
        }
    }

    #[tokio::test]
    async fn successful_mcp_envelope_is_preserved_before_convenience_unwrap() {
        let dir = tempfile::tempdir().unwrap();
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        );
        let pool = Arc::new(crate::upstream::pool::UpstreamPool::new());
        for value in [
            serde_json::json!({"rows":[1]}),
            serde_json::json!(false),
            serde_json::json!(0),
            Value::Null,
            serde_json::json!(""),
        ] {
            let mut result = CallToolResult::success(vec![
                ContentBlock::text(value.to_string()),
                ContentBlock::text("Independent advisory"),
            ]);
            result.structured_content = Some(value.clone());
            let expected = serde_json::to_value(&result).unwrap();
            let outcome = manager
                .finish_dispatched_tool(
                    pool.clone(),
                    "demo",
                    "lookup",
                    CodeModeToolSafetyHints::default(),
                    Some(Ok(result)),
                )
                .await
                .unwrap();
            assert_eq!(outcome.value, value);
            assert_eq!(outcome.full_result, Some(expected));
        }
        let error = manager
            .finish_dispatched_tool(
                pool,
                "demo",
                "lookup",
                CodeModeToolSafetyHints::default(),
                Some(Ok(CallToolResult::error(vec![ContentBlock::text(
                    "failure",
                )]))),
            )
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "tool_error");
    }

    // ── Issue #210 (lab-41e7m.2): the C6 unwrap precedence matrix ───────────
    //
    // `unwrap_code_mode_upstream_result` is a locked contract
    // (docs/contracts/mcp-tool-output.md §C6). These tests pin the
    // behavior; they do not define it. Rule 0 (`is_error`) is handled by the
    // caller before the unwrap — its conversion to `CodeModeCallError` is
    // pinned by `gateway/code_mode/tool_error.rs::adapter_preserves_shared_analysis`.

    /// C6 rule 1: a present-but-falsy structured value MUST NOT be treated as
    /// absent — `if let Some(..)` tests presence, not truthiness.
    #[test]
    fn unwrap_returns_falsy_structured_values_verbatim() {
        for falsy in [
            Value::Bool(false),
            serde_json::json!(0),
            Value::Null,
            Value::String(String::new()),
        ] {
            let mut result = CallToolResult::success(vec![ContentBlock::text("ignored")]);
            result.structured_content = Some(falsy.clone());
            assert_eq!(
                unwrap_code_mode_upstream_result(result),
                falsy,
                "falsy structured value must be returned as-is"
            );
        }
    }

    /// C6 rule 1 precedes content inspection: when both are present the
    /// structured value wins in the convenience value; the original envelope
    /// is preserved separately, and the mcp-ui
    /// link is unaffected because it reads `_meta`, not `content`.
    #[test]
    fn unwrap_prefers_structured_content_and_meta_ui_link_survives() {
        let mut result = CallToolResult::success(vec![
            ContentBlock::text("textual rendering"),
            ContentBlock::text("of the same data"),
        ]);
        result.structured_content = Some(serde_json::json!({"rows": [1, 2, 3]}));
        result.meta = Some(MetaObject(Map::from_iter([(
            "ui".to_string(),
            serde_json::json!({"resourceUri": "ui://demo/widget.html"}),
        )])));

        let ui = widget_link(result.meta.as_ref().unwrap()).expect("ui link from _meta");
        assert_eq!(
            ui["resourceUri"].as_str(),
            Some("ui://demo/widget.html"),
            "_meta ui link is captured independently of the unwrap"
        );
        assert_eq!(
            unwrap_code_mode_upstream_result(result),
            serde_json::json!({"rows": [1, 2, 3]}),
            "structured content wins over text blocks"
        );
    }

    /// C6 rule 2: all text blocks are joined with `\n` before a SINGLE parse
    /// attempt — valid-after-join parses, split-mid-token falls back to the
    /// joined string (never a per-block parse, never a stringified re-wrap).
    #[test]
    fn unwrap_joins_all_text_blocks_before_one_parse() {
        let valid_after_join = CallToolResult::success(vec![
            ContentBlock::text("{\"page\": 1,"),
            ContentBlock::text("\"total\": 2}"),
        ]);
        assert_eq!(
            unwrap_code_mode_upstream_result(valid_after_join),
            serde_json::json!({"page": 1, "total": 2}),
            "blocks that form valid JSON after the newline join must parse"
        );

        let split_mid_token = CallToolResult::success(vec![
            ContentBlock::text("{\"pa"),
            ContentBlock::text("ge\": 1}"),
        ]);
        assert_eq!(
            unwrap_code_mode_upstream_result(split_mid_token),
            Value::String("{\"pa\nge\": 1}".to_string()),
            "the newline join lands inside the token, so the parse fails and the joined string is returned"
        );
    }

    /// Files a tool returned, saved by the host as artifacts, come back
    /// beside the unwrapped value, and leave the result's `_meta`.
    #[test]
    fn unwrap_puts_saved_files_beside_the_value() {
        let mut result = CallToolResult::success(vec![ContentBlock::text("done")]);
        result.meta = Some(MetaObject(Map::from_iter([(
            crate::upstream::pool::extensions::FILES_EXTENSION_ID.to_string(),
            serde_json::json!({"saved": [{"artifactId": "A:B", "name": "x.bin"}]}),
        )])));
        assert_eq!(
            unwrap_code_mode_upstream_result(result),
            serde_json::json!({"result": "done", "files": [{"artifactId": "A:B", "name": "x.bin"}]})
        );
    }

    #[test]
    fn unwrap_keeps_failed_downloads_beside_structured_content() {
        let mut structured = CallToolResult::success(vec![ContentBlock::text("ignored")]);
        structured.structured_content = Some(serde_json::json!({"ok": true}));
        structured.meta = Some(MetaObject(Map::from_iter([(
            crate::upstream::pool::extensions::FILES_EXTENSION_ID.to_string(),
            serde_json::json!({"saved": [], "failed": [{"name": "x.bin", "reason": "r"}]}),
        )])));
        assert_eq!(
            unwrap_code_mode_upstream_result(structured),
            serde_json::json!({
                "result": {"ok": true},
                "files": [],
                "failedFiles": [{"name": "x.bin", "reason": "r"}]
            })
        );
    }

    /// C6 rule 3: empty content unwraps to `Null` (divergence from
    /// Cloudflare's `unwrapMcpResult`, which returns the raw result).
    #[test]
    fn unwrap_empty_content_yields_null() {
        let result = CallToolResult::success(vec![]);
        assert_eq!(unwrap_code_mode_upstream_result(result), Value::Null);
    }

    /// C6 rule 4: mixed content returns the whole `CallToolResult` as JSON.
    /// The upstream's `_meta` is deliberately exposed to sandbox code on this
    /// path — assert exactly that, so the exposure is a pinned decision
    /// rather than an accident.
    #[test]
    fn unwrap_mixed_content_returns_raw_result_including_meta() {
        let mut result = CallToolResult::success(vec![
            ContentBlock::text("caption"),
            ContentBlock::image("aGVsbG8=", "image/png"),
        ]);
        result.meta = Some(MetaObject(Map::from_iter([(
            "upstreamKey".to_string(),
            serde_json::json!("upstream-controlled"),
        )])));

        let value = unwrap_code_mode_upstream_result(result);
        assert!(
            value.get("content").is_some(),
            "mixed content must expose the raw result"
        );
        assert_eq!(
            value["_meta"]["upstreamKey"],
            serde_json::json!("upstream-controlled"),
            "rule 4 exposes upstream _meta to sandbox code (CONTRACT §C6)"
        );
        assert_eq!(
            value["isError"],
            serde_json::json!(false),
            "rule 4 serializes the whole result, including the explicit isError: false"
        );
    }
}

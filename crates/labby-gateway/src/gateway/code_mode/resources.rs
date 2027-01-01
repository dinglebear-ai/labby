//! Resource discovery reuses the native MCP listing and URI rewriting paths.

use std::collections::BTreeSet;
use std::sync::Arc;

use labby_codemode::{CodeModeCaller, CodeModeSurface, ToolScope};
use labby_runtime::error::ToolError;
use serde_json::{Value, json};

use crate::gateway::manager::GatewayManager;
use crate::gateway::manager::linked::resource_prefix;
use crate::gateway::operator_resources::{
    CAPABILITIES_URI, LIMITS_URI, Observed, SERVERS_URI, STATUS_URI, is_live_document, listed,
};
use crate::interceptors::InterceptorRefusal;
use crate::upstream::pool::linked_wire::pass_on;

use super::code_mode_host::{interceptor_tool_error, oauth_subject, runtime_owner};
use super::native::CodeModeNativeProvider;

impl GatewayManager {
    /// Read a Labby-owned operator resource through the same authorization as Code Mode.
    pub async fn read_code_mode_operator_resource(
        &self,
        uri: &str,
        caller: &CodeModeCaller,
        scope: &ToolScope,
    ) -> Result<Value, ToolError> {
        validate_read_uri(uri)?;
        read_local_resource(self, uri, caller, scope).await
    }

    /// What a live document says to this caller now, and since when.
    pub async fn observe_code_mode_operator_resource(
        &self,
        uri: &str,
        caller: &CodeModeCaller,
        scope: &ToolScope,
    ) -> Result<Observed, ToolError> {
        let document = local_document(self, uri, caller, scope).await?;
        Ok(self.observe_operator_document(uri, &operator_enrichment(caller), &document))
    }
}

pub(super) fn validate_read_uri(uri: &str) -> Result<(), ToolError> {
    if matches!(
        uri,
        "lab://gateway/servers"
            | "lab://gateway/status"
            | "lab://gateway/limits"
            | "lab://capabilities"
    ) || uri.strip_prefix("lab://gateway/").is_some_and(|s| {
        s.strip_suffix("/schema")
            .is_some_and(|name| !name.is_empty() && !name.contains('/'))
    }) || crate::upstream::pool::is_native_ui_uri(uri)
        || uri.starts_with("stash://me/files/")
        || uri.starts_with("stash://me/tree/")
        || uri.strip_prefix("lab://upstream/").is_some_and(|rest| {
            rest.split_once('/')
                .is_some_and(|(name, resource)| !name.is_empty() && !resource.is_empty())
        })
    {
        return Ok(());
    }
    Err(ToolError::Sdk {
        sdk_kind: "invalid_param".to_string(),
        message: "readResource requires a resource URI, not an upstream::tool identifier. \
            Use codemode.listResources(upstream) and pass a returned resources[].uri unchanged. \
            Proxied resource URIs use lab://upstream/<upstream>/<resource-uri>; native ui:// and a2ui:// URIs and stash://me/files/ URIs are also supported."
            .to_string(),
    })
}

/// The native token and provider for a run that may use Labby's `stash`
/// service. Stash files come from that service, so a run reaches one, by
/// resource URI or by file handle, only where it could call the service:
/// never in a read-only run, and never where `labby::stash` is out of scope.
pub(super) async fn stash_provider<'a>(
    manager: &GatewayManager,
    surface: CodeModeSurface,
    scope: &'a ToolScope,
) -> Result<(&'a str, Arc<dyn CodeModeNativeProvider>), ToolError> {
    use super::native::NATIVE_NAMESPACE;
    if scope.is_read_only() || !scope.allows(NATIVE_NAMESPACE, "stash") {
        return Err(ToolError::Sdk {
            sdk_kind: "forbidden".into(),
            message: "this Code Mode run cannot use Labby's `stash` service, so it cannot read stash:// files or pass `{stash: id}` file handles; use an unrestricted `codemode` run".into(),
        });
    }
    manager
        .code_mode_native_token(scope, surface)
        .await
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".into(),
            message: "Labby's `stash` service is not available to this Code Mode run; from the command line this needs a running Labby".into(),
        })
}

/// Read a File Stash file as the caller. It comes from Labby's own `stash`
/// service, so a run reads one only where it could call that service.
pub(super) async fn read_stash_resource(
    manager: &GatewayManager,
    uri: &str,
    surface: CodeModeSurface,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    let (token, provider) = stash_provider(manager, surface, scope).await?;
    let result = provider.read_resource(token, uri).await?;
    serde_json::to_value(result).map_err(|error| {
        ToolError::internal_message(format!("failed to serialize resource: {error}"))
    })
}

fn operator_enrichment(caller: &CodeModeCaller) -> crate::gateway::GatewayEnrichmentScope {
    crate::gateway::GatewayEnrichmentScope {
        route_visible_upstreams: None,
        oauth_subject: caller.subject().map(str::to_owned),
    }
}

/// One operation on a resource, as the caller. The host checks the request's
/// own rights; this checks what the run was narrowed to.
pub(super) async fn resource_operation(
    manager: &GatewayManager,
    operation: &str,
    mut params: Value,
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
    scope: &ToolScope,
    ctx: &labby_codemode::ExecCtx,
) -> Result<Value, ToolError> {
    let uri = params
        .get("uri")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let forbidden = |message: &str| ToolError::Sdk {
        sdk_kind: "forbidden".into(),
        message: message.into(),
    };
    let (token, provider) = if uri.starts_with("stash://") {
        let (token, provider) = stash_provider(manager, surface, scope).await?;
        if operation == "delete_resource" {
            // The `stash` call asks the person, here and in the run's own app.
            let (arguments, result) = provider.stash_delete(token, params).await?;
            manager
                .call_native_from_code_mode(
                    token,
                    provider.as_ref(),
                    "stash",
                    arguments,
                    caller,
                    surface,
                    scope,
                    ctx,
                )
                .await
                .map_err(|error| error.into_contract_tool_error())?;
            return Ok(result);
        }
        (token, provider)
    } else if let Some((upstream, _)) = upstream_address(&uri) {
        let in_scope = scope.allows_resources()
            && manager
                .scope_upstreams(scope)
                .await
                .is_none_or(|allowed| allowed.contains(upstream));
        if !in_scope {
            return Err(forbidden(
                "this server's resources are outside this Code Mode scope",
            ));
        }
        // A run held to some tools, or to reading, must not change through a
        // resource what it could not change through a tool.
        if labby_codemode::changes_resource(operation)
            && (scope.is_read_only() || scope.allowed_tools().is_some())
        {
            return Err(forbidden(
                "this Code Mode run may not change a server's resources",
            ));
        }
        manager
            .code_mode_native_token(scope, surface)
            .await
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "not_found".into(),
                message: "operations on resources are not available to this Code Mode run; from the command line this needs a running Labby".into(),
            })?
    } else {
        return Err(ToolError::Sdk {
            sdk_kind: "invalid_param".into(),
            message: "give a stash://me/ URI or a lab://upstream/<name>/<uri> URI".into(),
        });
    };
    let method = match operation {
        "write_resource" => "resources/write",
        "delete_resource" => "resources/delete",
        _ => {
            return provider.resource_operation(token, operation, params).await;
        }
    };
    // As for a tool call: interceptors first, since a person is asked about
    // what is sent.
    let refused = |refusal: InterceptorRefusal| interceptor_tool_error(&refusal, method);
    let mut intercepted = Box::pin(manager.intercept_resource_change(method, &mut params, None))
        .await
        .map_err(refused)?;
    let arguments = params.as_object().cloned().unwrap_or_default();
    if let Some((upstream, own)) = upstream_address(&uri) {
        // On a linked Labby, the server behind it that has the resource.
        let inner = upstream_address(own).map(|(inner, _)| inner);
        Box::pin(super::labels::before_method(
            ctx, upstream, inner, method, &arguments,
        ))
        .await?;
    } else {
        Box::pin(super::labels::before_stash_write(ctx, &arguments)).await?;
    }
    if let Some(call) = intercepted.as_mut() {
        call.commit();
    }
    let result = provider
        .resource_operation(token, operation, params)
        .await?;
    match intercepted {
        Some(call) => call.respond_value(result).await.map_err(refused),
        None => Ok(result),
    }
}

/// The server and its own URI in a `lab://upstream/<server>/<uri>` address.
fn upstream_address(uri: &str) -> Option<(&str, &str)> {
    uri.strip_prefix("lab://upstream/")?.split_once('/')
}

pub(super) fn reads_operator_resources(caller: &CodeModeCaller, scope: &ToolScope) -> bool {
    caller.is_admin()
        && caller.can_use_snippets()
        && scope.allowed_namespaces().is_none()
        && scope.allowed_tools().is_none()
}

pub(super) async fn read_local_resource(
    manager: &GatewayManager,
    uri: &str,
    caller: &CodeModeCaller,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    let data = local_document(manager, uri, caller, scope).await?;
    Ok(json!({"contents":[{"uri":uri,"mimeType":"application/json","text":data.to_string()}]}))
}

async fn local_document(
    manager: &GatewayManager,
    uri: &str,
    caller: &CodeModeCaller,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    // These are gateway operator views. A tool/route subset must not expose
    // aggregate metadata about capabilities outside that subset.
    if !reads_operator_resources(caller, scope) {
        return Err(ToolError::Forbidden {
            message: "Labby operator resources require an unscoped admin or trusted-local caller"
                .into(),
            required_scopes: vec!["lab:admin".into()],
        });
    }
    let enrichment = operator_enrichment(caller);
    let data = match uri {
        "lab://gateway/limits" => {
            let config = manager.code_mode_config().await;
            json!({"timeout_ms":config.timeout_ms,"max_source_bytes":config.max_source_bytes,
                "max_response_bytes":config.max_response_bytes,"max_response_tokens":config.max_response_tokens,
                "max_programmatic_response_bytes":config.max_programmatic_response_bytes,
                "token_estimate_divisor":config.token_estimate_divisor,
                "storage":labby_codemode::effective_storage_limits()})
        }
        "lab://gateway/status" => {
            serde_json::to_value(manager.status_scoped(None, &enrichment).await?).map_err(|_| {
                ToolError::Sdk {
                    sdk_kind: "internal_error".into(),
                    message: "cannot serialize gateway status".into(),
                }
            })?
        }
        "lab://gateway/servers" => manager.gateway_servers_doc_scoped(&enrichment).await?,
        "lab://capabilities" => {
            let servers = manager.gateway_servers_doc_scoped(&enrichment).await?;
            json!({"servers":servers,"discovery":{"tools":"codemode.search({query, kinds: ['tool']})",
                "skills":"codemode.listSkills()","artifacts":"codemode.listArtifacts()",
                "resources":"codemode.listResources(upstream)",
                "resource_templates":"codemode.listResourceTemplates(upstream)",
                "suggested_values":"codemode.complete(uriTemplateOrPromptId, {argument, value})",
                "events":"codemode.listEvents(upstream)","kinds":["tool","skill","command","prompt","subagent","snippet"]}})
        }
        _ => {
            let name = uri
                .strip_prefix("lab://gateway/")
                .and_then(|s| s.strip_suffix("/schema"))
                .ok_or_else(|| ToolError::Sdk {
                    sdk_kind: "not_found".into(),
                    message: "unknown Labby resource".into(),
                })?;
            manager
                .gateway_server_schema_scoped(name, &enrichment)
                .await?
        }
    };
    if is_live_document(uri) {
        manager.observe_operator_document(uri, &enrichment, &data);
    }
    Ok(data)
}

pub(super) async fn list_resources(
    manager: &GatewayManager,
    upstream: &str,
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    if upstream == "labby" {
        if !reads_operator_resources(caller, scope) {
            return Err(ToolError::Forbidden {
                message: "Labby operator resources require unscoped admin access".into(),
                required_scopes: vec!["lab:admin".into()],
            });
        }
        let mut resources = Vec::new();
        for uri in [SERVERS_URI, STATUS_URI, LIMITS_URI, CAPABILITIES_URI] {
            // A document that cannot be read now is listed without a date.
            let changed = manager
                .observe_code_mode_operator_resource(uri, caller, scope)
                .await
                .ok()
                .map(|observed| observed.since);
            resources.push(listed(uri, changed));
        }
        return Ok(json!({ "resources": resources }));
    }
    let ResourceUpstream {
        config,
        subject,
        behind,
        pool,
    } = resource_upstream(manager, upstream, caller, surface, scope).await?;
    let upstream = config.name.as_str();
    let resources = if let Some(subject) = subject.as_deref() {
        pool.subject_resource_listing(&config, subject)
            .await
            .map_err(|_| ToolError::Sdk {
                sdk_kind: "provider_unavailable".into(),
                message: "upstream resource listing failed".into(),
            })?
    } else {
        let allowed = BTreeSet::from([upstream.to_string()]);
        pool.ensure_resource_snapshots_allowed(Some(&allowed)).await;
        let observation = pool.cached_global_observation(upstream).await.resources;
        use crate::gateway::view_models::CapabilityObservationState;
        if matches!(
            observation.state,
            CapabilityObservationState::Failed | CapabilityObservationState::Unknown
        ) {
            return Err(ToolError::Sdk {
                sdk_kind: "provider_unavailable".into(),
                message: "upstream resource catalog is unavailable".into(),
            });
        }
        pool.cached_upstream_resources_with_provenance_allowed(Some(&allowed))
            .await
            .into_iter()
            .map(|listed| listed.resource)
            .collect()
    };
    let resources = resources
        .into_iter()
        .filter(|resource: &rmcp::model::Resource| {
            behind
                .as_ref()
                .is_none_or(|prefix| resource.uri.starts_with(prefix.as_str()))
        })
        .map(|mut resource| {
            pass_on(&mut resource.meta, &[]);
            resource
        })
        .collect::<Vec<_>>();
    Ok(json!({ "resources": resources }))
}

/// The upstream a run named, ready for a resource request.
pub(super) struct ResourceUpstream {
    pub(super) config: labby_runtime::gateway_config::UpstreamConfig,
    /// The caller's own sign-in, for an upstream that uses one.
    pub(super) subject: Option<String>,
    /// What the URIs of a namespace behind a linked Labby start with.
    pub(super) behind: Option<String>,
    pub(super) pool: Arc<crate::upstream::pool::UpstreamPool>,
}

/// Resolve UPSTREAM for a resource request of this run. Scope is checked before
/// anything is connected.
pub(super) async fn resource_upstream(
    manager: &GatewayManager,
    upstream: &str,
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
    scope: &ToolScope,
) -> Result<ResourceUpstream, ToolError> {
    // A linked Labby lists the resources behind it with their own Labby URIs.
    let linked = match manager.upstream_config(upstream).await {
        Some(_) => None,
        None => manager.linked_namespace(upstream, caller, scope).await?,
    };
    let behind = linked
        .as_ref()
        .map(|(link, address)| format!("lab://upstream/{link}/{}", resource_prefix(address)));
    let upstream = linked.as_ref().map_or(upstream, |(link, _)| link.as_str());
    // Check scope before inspecting configuration or establishing a connection.
    if !scope.allows_resources()
        || manager
            .scope_upstreams(scope)
            .await
            .is_some_and(|allowed| !allowed.contains(upstream))
    {
        return Err(ToolError::Sdk {
            sdk_kind: "forbidden".to_string(),
            message: "resource upstream is outside this Code Mode scope".to_string(),
        });
    }
    let config = manager
        .upstream_config(upstream)
        .await
        .filter(labby_runtime::gateway_config::UpstreamConfig::serves_resources)
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: "upstream is not available for resource discovery".to_string(),
        })?;
    let subject = if config.oauth.is_some() {
        Some(
            oauth_subject(caller)
                .filter(|subject| !subject.is_empty())
                .ok_or_else(|| ToolError::Sdk {
                    sdk_kind: "forbidden".to_string(),
                    message: "OAuth resource discovery requires a caller subject".to_string(),
                })?,
        )
    } else {
        None
    };
    let owner = runtime_owner(caller, surface);
    manager
        .ensure_upstream_call_ready(upstream, Some(&owner), subject)
        .await?;
    let pool = manager.current_pool().await.ok_or_else(|| ToolError::Sdk {
        sdk_kind: "provider_unavailable".to_string(),
        message: "gateway upstream pool is unavailable".to_string(),
    })?;
    Ok(ResourceUpstream {
        subject: subject.map(str::to_owned),
        config,
        behind,
        pool,
    })
}

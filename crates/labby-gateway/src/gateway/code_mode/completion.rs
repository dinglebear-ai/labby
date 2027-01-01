//! Resource templates and suggested values (`completion/complete`) for a run.
//!
//! Both follow the access rules of the capability they belong to: a template
//! those of its upstream's resources, a prompt argument those of fetching that
//! prompt. Labby's own templates are answered by the native provider, through
//! the same handler as a direct `completion/complete`.

use std::sync::Arc;

use labby_codemode::{CodeModeCaller, CodeModeSurface, CompletionQuery, ToolScope};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::UpstreamConfig;
use rmcp::model::{
    ArgumentInfo, CompleteRequestParams, CompleteResult, CompletionContext, CompletionInfo,
    Reference, ResourceTemplate,
};
use serde_json::{Value, json};

use crate::gateway::manager::GatewayManager;
use crate::gateway::manager::linked::prompt_prefix;
use crate::upstream::pool::linked_wire::pass_on;
use crate::upstream::pool::{CapabilityCallError, UpstreamPool, is_reserved_labby_ui_uri};

use super::code_mode_host::{code_mode_capability_error_info, oauth_subject, runtime_owner};
use super::native::NATIVE_NAMESPACE;
use super::resources::{
    ResourceUpstream, reads_operator_resources, resource_upstream, stash_provider,
};

const SCHEMA_TEMPLATE: &str = "lab://gateway/{name}/schema";
const STASH_SCHEME: &str = "stash://";

/// The prompt a run named, after every check that fetching it passes.
pub(super) struct PromptRoute {
    pub(super) config: UpstreamConfig,
    /// The prompt's name on the upstream.
    pub(super) native_name: String,
    pub(super) pool: Arc<UpstreamPool>,
}

/// Resolve PROMPT, as `getPrompt` takes it. Scope and exposure are checked
/// before anything is connected.
pub(super) async fn prompt_route(
    manager: &GatewayManager,
    prompt: &str,
    caller: &CodeModeCaller,
    scope: &ToolScope,
) -> Result<PromptRoute, ToolError> {
    let (upstream, native_name) = if let Some(rest) = prompt.strip_prefix("prompt::") {
        rest.split_once("::")
    } else {
        prompt.split_once('/')
    }
    .filter(|(upstream, name)| !upstream.is_empty() && !name.is_empty())
    .ok_or_else(|| ToolError::InvalidParam {
        message: "prompt must be `prompt::<upstream>::<name>` or `<upstream>/<name>`".to_string(),
        param: "prompt".to_string(),
    })?;

    // A linked Labby lists the prompts behind it as `<namespace>/<name>`.
    let linked = match manager.upstream_config(upstream).await {
        Some(_) => None,
        None => manager.linked_namespace(upstream, caller, scope).await?,
    };
    let linked = linked.map(|(link, address)| {
        let prefix = prompt_prefix(&address);
        (link, format!("{prefix}{native_name}"))
    });
    let (upstream, native_name) = linked
        .as_ref()
        .map_or((upstream, native_name), |(link, name)| {
            (link.as_str(), name.as_str())
        });

    if manager
        .scope_upstreams(scope)
        .await
        .is_some_and(|allowed| !allowed.contains(upstream))
    {
        return Err(ToolError::Sdk {
            sdk_kind: "forbidden".to_string(),
            message: format!("prompt upstream `{upstream}` is outside this Code Mode scope"),
        });
    }

    let config = manager
        .upstream_config(upstream)
        .await
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("prompt upstream `{upstream}` is not configured"),
        })?;
    if !config.enabled || config.priority <= 0.0 {
        return Err(ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("prompt upstream `{upstream}` is disabled"),
        });
    }

    if !config.proxy_prompts {
        return Err(ToolError::Sdk {
            sdk_kind: "forbidden".into(),
            message: format!("prompt proxying is disabled for upstream `{upstream}`"),
        });
    }

    let exposure = crate::upstream::pool::entries::resolve_request_prompt_exposure_policy(&config);
    if !crate::upstream::pool::entries::prompt_exposed(&exposure, upstream, native_name) {
        return Err(ToolError::Sdk {
            sdk_kind: "not_found".into(),
            message: "prompt is unavailable".into(),
        });
    }

    let Some(pool) = manager.current_pool().await else {
        return Err(ToolError::Sdk {
            sdk_kind: "provider_unavailable".to_string(),
            message: "gateway upstream pool is unavailable".to_string(),
        });
    };
    Ok(PromptRoute {
        native_name: native_name.to_owned(),
        config,
        pool,
    })
}

fn capability_error(error: &CapabilityCallError) -> ToolError {
    let (kind, message) = code_mode_capability_error_info(error);
    ToolError::Sdk {
        sdk_kind: kind.to_owned(),
        message,
    }
}

pub(super) async fn list_resource_templates(
    manager: &GatewayManager,
    upstream: &str,
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    if upstream == NATIVE_NAMESPACE {
        return own_templates(manager, caller, surface, scope).await;
    }
    let ResourceUpstream {
        config,
        subject,
        behind,
        pool,
    } = resource_upstream(manager, upstream, caller, surface, scope).await?;
    let templates: Vec<ResourceTemplate> = pool
        .upstream_resource_templates(&config, subject.as_deref())
        .await
        .map_err(|error| capability_error(&error))?
        .into_iter()
        .filter(|template| {
            !is_reserved_labby_ui_uri(&template.uri_template)
                && behind
                    .as_ref()
                    .is_none_or(|prefix| template.uri_template.starts_with(prefix.as_str()))
        })
        .map(|mut template| {
            pass_on(&mut template.meta, &[]);
            template
        })
        .collect();
    Ok(json!({ "resourceTemplates": templates }))
}

/// Labby's own templates that this run could read a resource of.
async fn own_templates(
    manager: &GatewayManager,
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    let mut templates = Vec::new();
    if let Ok((token, provider)) = stash_provider(manager, surface, scope).await {
        for template in provider.resource_templates(token).await? {
            templates.push(serde_json::to_value(template).map_err(|error| {
                ToolError::internal_message(format!("failed to serialize template: {error}"))
            })?);
        }
    }
    if reads_operator_resources(caller, scope) {
        templates.push(json!({
            "uriTemplate": SCHEMA_TEMPLATE,
            "name": "Gateway server schema",
            "description": "The tools of one connected server, with their schemas",
            "mimeType": "application/json",
        }));
    }
    Ok(json!({ "resourceTemplates": templates }))
}

pub(super) async fn complete(
    manager: &GatewayManager,
    query: CompletionQuery,
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    let target = query.target.clone();
    let result = if target.starts_with("prompt::") || !target.contains("://") {
        complete_prompt(manager, query, caller, surface, scope).await?
    } else if let Some(rest) = target.strip_prefix("lab://upstream/") {
        let upstream = rest
            .split_once('/')
            .filter(|(upstream, template)| !upstream.is_empty() && !template.is_empty())
            .map(|(upstream, _)| upstream)
            .ok_or_else(bad_target)?;
        let route = resource_upstream(manager, upstream, caller, surface, scope).await?;
        let params = request(Reference::for_resource(target.as_str()), query);
        ask_upstream(&route.pool, &route.config, route.subject.as_deref(), params).await?
    } else if target.starts_with(STASH_SCHEME) {
        let (token, provider) = stash_provider(manager, surface, scope).await?;
        let params = request(Reference::for_resource(target.as_str()), query);
        provider.complete(token, params).await?
    } else if target == SCHEMA_TEMPLATE {
        if !reads_operator_resources(caller, scope) {
            return Err(ToolError::Forbidden {
                message: "Labby operator resources require unscoped admin access".into(),
                required_scopes: vec!["lab:admin".into()],
            });
        }
        complete_server_name(manager, &query).await?
    } else {
        return Err(bad_target());
    };
    serde_json::to_value(result.completion).map_err(|error| {
        ToolError::internal_message(format!("failed to serialize suggested values: {error}"))
    })
}

fn bad_target() -> ToolError {
    ToolError::InvalidParam {
        message: "`target` must be a `uriTemplate` that codemode.listResourceTemplates returned \
            (`lab://upstream/<upstream>/...`), or a prompt as `prompt::<upstream>::<name>`. \
            `ui://` templates have no suggestions here."
            .to_owned(),
        param: "target".to_owned(),
    }
}

fn request(reference: Reference, query: CompletionQuery) -> CompleteRequestParams {
    let params =
        CompleteRequestParams::new(reference, ArgumentInfo::new(query.argument, query.value));
    if query.arguments.is_empty() {
        params
    } else {
        params.with_context(CompletionContext::with_arguments(query.arguments))
    }
}

async fn complete_prompt(
    manager: &GatewayManager,
    query: CompletionQuery,
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
    scope: &ToolScope,
) -> Result<CompleteResult, ToolError> {
    let PromptRoute {
        config,
        native_name,
        pool,
    } = prompt_route(manager, &query.target, caller, scope).await?;
    let upstream = config.name.as_str();
    let subject = if config.oauth.is_some() {
        Some(
            oauth_subject(caller)
                .filter(|subject| !subject.is_empty())
                .ok_or_else(|| ToolError::Sdk {
                    sdk_kind: "forbidden".to_string(),
                    message: format!(
                        "prompt upstream `{upstream}` requires a caller OAuth subject"
                    ),
                })?,
        )
    } else {
        None
    };
    let owner = runtime_owner(caller, surface);
    manager
        .ensure_upstream_call_ready(upstream, Some(&owner), subject)
        .await?;
    let params = request(
        Reference::for_prompt(format!("{upstream}/{native_name}")),
        query,
    );
    ask_upstream(&pool, &config, subject, params).await
}

async fn ask_upstream(
    pool: &UpstreamPool,
    config: &UpstreamConfig,
    subject: Option<&str>,
    params: CompleteRequestParams,
) -> Result<CompleteResult, ToolError> {
    let upstream = config.name.as_str();
    let answer = match subject {
        Some(subject) => {
            pool.subject_scoped_complete_reference(config, subject, params)
                .await
        }
        None => pool
            .complete_reference(upstream, params)
            .await
            .unwrap_or_else(|| {
                Err(CapabilityCallError::Transport {
                    message: format!("upstream `{upstream}` is not connected"),
                })
            }),
    };
    answer.map_err(|error| match &error {
        CapabilityCallError::Mcp { data, .. }
            if data.code == rmcp::model::ErrorCode::METHOD_NOT_FOUND =>
        {
            ToolError::Sdk {
                sdk_kind: "not_found".to_owned(),
                message: format!("upstream `{upstream}` does not suggest values"),
            }
        }
        _ => capability_error(&error),
    })
}

/// Names of the enabled upstreams, for Labby's own schema template.
async fn complete_server_name(
    manager: &GatewayManager,
    query: &CompletionQuery,
) -> Result<CompleteResult, ToolError> {
    let mut names: Vec<String> = Vec::new();
    if query.argument == "name" {
        names.extend(
            manager
                .upstream_configs()
                .await
                .into_iter()
                .filter(|config| config.enabled && config.name.starts_with(&query.value))
                .map(|config| config.name),
        );
        names.sort_unstable();
    }
    let total = u32::try_from(names.len()).ok();
    let has_more = names.len() > CompletionInfo::MAX_VALUES;
    names.truncate(CompletionInfo::MAX_VALUES);
    CompletionInfo::with_pagination(names, total, has_more)
        .map(CompleteResult::new)
        .map_err(ToolError::internal_message)
}

#[cfg(test)]
#[path = "completion_tests.rs"]
mod tests;

//! `codemode.request`: a method of an MCP extension Labby doesn't implement,
//! sent to one connected server.
//!
//! A script speaks for itself, so the server is told only that the extension
//! the method belongs to is supported, never what the person's app can do. It
//! also can't be asked questions or hear the extension's notices here.

use labby_codemode::labels::LabelSource;
use labby_codemode::{CodeModeCaller, CodeModeSurface, ExecCtx, ToolScope};
use labby_runtime::error::ToolError;
use rmcp::model::{CustomRequest, GetMeta as _, JsonObject};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::code_mode_host::{code_mode_capability_error_info, oauth_subject, runtime_owner};
use crate::gateway::manager::GatewayManager;
use crate::labels::LabelRules;
use crate::upstream::pool::extensions::{UPSTREAM_META_KEY, is_reserved_method};

fn sdk(kind: &str, message: String) -> ToolError {
    ToolError::Sdk {
        sdk_kind: kind.to_string(),
        message,
    }
}

/// Entries of a script's `params._meta` that the request may carry. What the
/// protocol reserves is Labby's to set.
fn script_meta(params: &mut JsonObject) -> JsonObject {
    let Some(Value::Object(mut meta)) = params.remove("_meta") else {
        return JsonObject::new();
    };
    meta.retain(|key, _| key != "progressToken" && !key.starts_with("io.modelcontextprotocol/"));
    meta
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn send(
    manager: &GatewayManager,
    name: &str,
    method: &str,
    params: Value,
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
    scope: &ToolScope,
    ctx: &ExecCtx,
) -> Result<Value, ToolError> {
    // As for a direct request: nothing says what such a method does, so it
    // needs the rights of a tool without a read-only label.
    if !labby_codemode::destructive_permitted(surface, caller)
        || scope.is_read_only()
        || scope.allowed_tools().is_some()
    {
        return Err(sdk(
            "forbidden",
            "codemode.request needs execution rights and a run that is not limited to certain tools or to reading".to_string(),
        ));
    }
    if is_reserved_method(method) {
        return Err(ToolError::InvalidParam {
            message: format!(
                "`{method}` is a method of MCP itself or of an extension that Labby implements; use the matching codemode helper"
            ),
            param: "method".to_string(),
        });
    }

    // A server behind a linked Labby is asked through that Labby.
    let behind = match manager.upstream_config(name).await {
        Some(_) => None,
        None => manager.linked_namespace(name, caller, scope).await?,
    };
    let upstream = behind.as_ref().map_or(name, |(link, _)| link.as_str());
    if manager
        .scope_upstreams(scope)
        .await
        .is_some_and(|allowed| !allowed.contains(upstream))
    {
        return Err(sdk(
            "forbidden",
            format!("upstream `{name}` is outside this Code Mode scope"),
        ));
    }
    let config = manager
        .upstream_config(upstream)
        .await
        .filter(|config| config.enabled && config.priority > 0.0)
        .ok_or_else(|| {
            sdk(
                "not_found",
                format!("upstream `{name}` is not configured or is disabled"),
            )
        })?;
    let pool = manager.current_pool().await.ok_or_else(|| {
        sdk(
            "provider_unavailable",
            "gateway upstream pool is unavailable".to_string(),
        )
    })?;

    let subject = if config.oauth.is_some() {
        let subject = oauth_subject(caller).filter(|subject| !subject.is_empty());
        Some(subject.ok_or_else(|| {
            sdk(
                "forbidden",
                format!("upstream `{name}` requires a caller OAuth subject"),
            )
        })?)
    } else {
        let owner = runtime_owner(caller, surface);
        manager
            .ensure_upstream_call_ready(upstream, Some(&owner), None)
            .await?;
        None
    };
    let declared = pool
        .passed_on_extensions_of(&config, subject)
        .await
        .filter(|declared| declared.owns_method(method))
        .ok_or_else(|| {
            sdk(
                "unknown_method",
                format!(
                    "upstream `{name}` is not connected or declares no extension with the method `{method}`, or Labby implements that extension itself"
                ),
            )
        })?;

    let Value::Object(mut params) = params else {
        return Err(ToolError::InvalidParam {
            message: "params must be an object".to_string(),
            param: "params".to_string(),
        });
    };
    let mut meta = script_meta(&mut params);
    // Nothing describes the method, but the settings may name its server.
    let inner = behind
        .as_ref()
        .and_then(|(_, address)| address.last())
        .map(String::as_str);
    Box::pin(super::labels::before_method(
        ctx, upstream, inner, method, &params,
    ))
    .await?;
    if let Some((_, address)) = &behind {
        let [there] = address.as_slice() else {
            return Err(sdk(
                "not_found",
                format!(
                    "`{name}` is behind more than one linked Labby, which codemode.request can't reach"
                ),
            ));
        };
        meta.insert(UPSTREAM_META_KEY.to_owned(), Value::String(there.clone()));
    }
    let mut request = CustomRequest::new(method, Some(Value::Object(params)));
    request.get_meta_mut().0.0.extend(meta);

    tracing::debug!(
        surface = "mcp",
        service = "code_mode",
        action = "extension.route",
        upstream,
        method,
        subject_scoped = subject.is_some(),
        "sending a script's extension request to its upstream"
    );
    let capabilities = declared.client_capabilities_for(method);
    // The run's own deadline drops this future, which tells the server to stop.
    let cancel = CancellationToken::new();
    let result = match subject {
        Some(subject) => {
            pool.subject_scoped_custom_request(&config, subject, request, capabilities, &cancel)
                .await
        }
        None => pool
            .custom_request_pooled(upstream, request, capabilities, &cancel)
            .await
            .ok_or_else(|| {
                sdk(
                    "provider_unavailable",
                    format!("upstream `{name}` is not connected"),
                )
            })?,
    }
    .map_err(|error| {
        let (kind, message) = code_mode_capability_error_info(&error);
        sdk(kind, message)
    })?
    .0;
    if result.get("resultType").and_then(Value::as_str) == Some("input_required") {
        return Err(sdk(
            "input_required_unsupported",
            format!(
                "`{method}` asked for input, and codemode.request can't show a question; send the request from an app instead"
            ),
        ));
    }
    if LabelRules::current().is_some() {
        ctx.labels.note_result(
            &format!("{name}::{method}"),
            &result,
            &LabelSource::Server(upstream.to_owned()),
        );
    }
    Ok(result)
}

#[cfg(test)]
#[path = "extension_request_tests.rs"]
mod tests;

//! Resource operations on a connected server, by its
//! `lab://upstream/<name>/<uri>` addresses.
//!
//! The server must have declared the extension itself. Labby adds no search of
//! its own here: it would have to read every resource to answer. A server that
//! people sign in to one by one is left out, because requests of extensions go
//! over connections that carry no one's sign-in.

use labby_gateway::upstream::pool::entries::{
    resolve_request_resource_exposure_policy, resource_exposed,
};
use rmcp::model::{CustomRequest, GetMeta as _};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde_json::Value;

use super::{Method, needs_write_scope, operation_error};
use crate::dispatch::file_stash::ResourceOpError;
use crate::mcp::bound_access::{ProjectExecutionBinding, project_execution_binding};
use crate::mcp::context::{
    auth_context_from_extensions, code_mode_read_scope_allowed, tool_execute_scope_allowed,
};
use crate::mcp::handlers_resources::is_ui_resource_uri;
use crate::mcp::server::LabMcpServer;

/// Labby's own keys in `_meta`. A server that sets one would speak for Labby, for
/// example by naming a file of the person's Stash.
const OWN_META_PREFIX: &str = "ai.dinglebear.labby/";

fn drop_own_meta(value: &mut Value) {
    if let Some(Value::Object(meta)) = value.get_mut("_meta") {
        meta.retain(|key, _| !key.starts_with(OWN_META_PREFIX));
    }
}

/// Whether the server's tools are limited to some. A write or delete through a
/// resource must not get around that.
fn limits_tools(expose_tools: Option<&[String]>) -> bool {
    expose_tools.is_some_and(|tools| !tools.iter().any(|tool| tool == "*"))
}

/// Put the server's name back on the addresses it answered with.
fn qualify(value: &mut Value, prefix: &str) {
    if let Some(Value::String(uri)) = value.get_mut("uri") {
        uri.insert_str(0, prefix);
    }
}

fn qualify_result(result: &mut Value, prefix: &str) {
    drop_own_meta(result);
    if let Some(resource) = result.get_mut("resource") {
        drop_own_meta(resource);
        qualify(resource, prefix);
    }
    for list in ["changes", "resources"] {
        if let Some(Value::Array(items)) = result.get_mut(list) {
            for item in items {
                drop_own_meta(item);
                qualify(item, prefix);
            }
        }
    }
    if let Some(scope) = result.get_mut("cacheScope") {
        // What one caller's route shows is not for others.
        *scope = "private".into();
    }
}

impl LabMcpServer {
    pub(super) async fn upstream_resource_operation(
        &self,
        method: Method,
        uri: &str,
        mut params: Value,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ErrorData> {
        let refuse = |error| Err(operation_error(method, uri, error));
        let not_supported = |message: &str| ResourceOpError::NotSupported(message.to_owned());
        let Some((name, native)) = uri
            .strip_prefix("lab://upstream/")
            .and_then(|rest| rest.split_once('/'))
            .filter(|(name, native)| !name.is_empty() && !native.is_empty())
        else {
            return refuse(ResourceOpError::InvalidUri);
        };
        let auth = auth_context_from_extensions(&context.extensions);
        let bound = !matches!(
            project_execution_binding(&context.extensions, std::time::SystemTime::now()),
            ProjectExecutionBinding::Legacy
        );
        // What the route, the exposure rules or the scopes keep from the caller
        // reads as missing.
        if bound
            || !code_mode_read_scope_allowed(auth)
            || !self.route_scope.exposes_resources()
            || (method.changes() && !self.route_scope.exposes_tools())
            || !self.route_scope.allows_upstream(name)
            || !self.route_team_credential_valid(name).await
            || is_ui_resource_uri(native)
        {
            return refuse(ResourceOpError::NotFound);
        }
        let Some(manager) = &self.gateway_manager else {
            return refuse(ResourceOpError::NotFound);
        };
        let Some(config) = manager
            .upstream_config(name)
            .await
            .filter(labby_runtime::gateway_config::UpstreamConfig::serves_resources)
        else {
            return refuse(ResourceOpError::NotFound);
        };
        let policy =
            resolve_request_resource_exposure_policy(name, config.expose_resources.clone());
        if !resource_exposed(&policy, native) {
            return refuse(ResourceOpError::NotFound);
        }
        if method.changes() && !tool_execute_scope_allowed(auth) {
            return Err(needs_write_scope(method, uri));
        }
        if method.changes() && limits_tools(config.expose_tools.as_deref()) {
            return refuse(not_supported(
                "this server's tools are limited by expose_tools, so its resources can only be read",
            ));
        }
        if method == Method::Search {
            return refuse(not_supported(
                "a connected server's resources cannot be searched; list its directories instead",
            ));
        }
        if config.oauth.is_some() {
            return refuse(not_supported(
                "this server needs each person's sign-in, which these operations do not carry",
            ));
        }
        let Some(pool) = manager.current_pool().await else {
            return refuse(ResourceOpError::NotFound);
        };
        let call_error = |error| {
            let mut error =
                crate::mcp::extension_proxy::extension_call_error(name, method.name(), &error);
            if let Some(Value::Object(data)) = &mut error.data {
                // The server knows its own address only, and must not name others.
                if data.contains_key("uri") {
                    data.insert("uri".into(), uri.into());
                }
                // Without a reason from the server, a change may have happened.
                if method.changes() && !data.contains_key("reason") {
                    data.entry("side_effects").or_insert("unknown".into());
                }
            }
            error
        };
        let directory_read = match pool.resource_operations_of(name).await {
            Ok(Some(directory_read)) => directory_read,
            Ok(None) => {
                return refuse(not_supported(
                    "this server does not offer operations on its resources",
                ));
            }
            Err(error) => return Err(call_error(error)),
        };
        if method == Method::List && !directory_read {
            return refuse(not_supported("this server does not list directories"));
        }

        params["uri"] = native.into();
        if let Some(params) = params.as_object_mut() {
            params.remove("_meta");
        }
        let mut meta = context.meta.clone();
        meta.0
            .0
            .remove(labby_gateway::upstream::pool::extensions::UPSTREAM_META_KEY);
        crate::mcp::legacy_input::advertise_declared_capabilities(&mut meta, context);
        let capabilities = crate::mcp::context::forwardable_client_capabilities(Some(&meta));
        let mut request = CustomRequest::new(method.name(), Some(params));
        *request.get_meta_mut() = meta;
        let result = self
            .send_extension_request(&pool, name, request, capabilities, context)
            .await;
        let mut result = result
            .ok_or_else(|| {
                ErrorData::internal_error(
                    format!("upstream {name} is not connected"),
                    Some(serde_json::json!({ "upstream": name, "method": method.name() })),
                )
            })?
            .map_err(call_error)?
            .0;
        for list in ["changes", "resources"] {
            if let Some(Value::Array(children)) = result.get_mut(list) {
                // An answer must not show what a read would refuse.
                children.retain(|child| {
                    child.get("uri").and_then(Value::as_str).is_some_and(|uri| {
                        resource_exposed(&policy, uri) && !is_ui_resource_uri(uri)
                    })
                });
            }
        }
        qualify_result(&mut result, &format!("lab://upstream/{name}/"));
        Ok(result)
    }
}

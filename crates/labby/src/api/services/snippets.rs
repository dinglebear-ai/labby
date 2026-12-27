use std::net::SocketAddr;

use axum::{
    Extension,
    extract::{ConnectInfo, State},
    http::HeaderMap,
    routing::post,
};
use serde_json::Value;

use crate::api::error::ApiError;
use crate::api::extract::Json;
use crate::api::oauth::AuthContext;
use crate::api::services::helpers::{
    dispatch_meta_from_headers, handle_action_with_meta, has_admin_scope, require_action_admin,
};
use crate::api::{ActionRequest, state::AppState};

pub fn routes(_state: AppState) -> crate::api::route_registry::RouteGroup {
    use crate::api::route_registry::RouteGroup;
    RouteGroup::empty().route(descriptors().remove(0), post(handle))
}

pub(crate) fn descriptors() -> Vec<crate::api::route_registry::RouteDescriptor> {
    use crate::api::route_registry::{RouteAuth, RouteDescriptor};
    vec![
        RouteDescriptor::new("POST", "/", "handle", "snippets", RouteAuth::V1)
            .feature("gateway")
            .when("mounted only when API authentication is configured"),
    ]
}

pub(super) async fn handle(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    access_token_id: Option<Extension<labby_auth::auth_context::AccessTokenId>>,
    Json(req): Json<ActionRequest>,
) -> Result<Json<Value>, ApiError> {
    let request_id = headers.get("x-request-id").and_then(|v| v.to_str().ok());
    require_action_admin(
        "snippets",
        crate::dispatch::snippets::ACTIONS,
        &req.action,
        request_id,
        auth.as_ref(),
    )?;
    let manager = state.gateway_manager.clone();
    let execution_caller = auth.as_ref().map_or(
        crate::dispatch::gateway::code_mode::CodeModeCaller::TrustedLocal,
        |value| crate::dispatch::gateway::code_mode::CodeModeCaller::Scoped {
            host_context: Default::default(),
            // Snippets are open to non-admin callers, so the run must carry
            // the caller's real capabilities, never an admin ceiling.
            capabilities: crate::mcp::call_tool_codemode::code_mode_capabilities_for_scopes(
                &value.0.scopes,
            ),
            sub: Some(value.0.sub.clone()),
        },
    );
    let dispatch_context = crate::dispatch::snippets::dispatch::SnippetDispatchContext {
        authenticated_principal: auth.as_ref().map(|value| value.0.sub.clone()),
        actor_key: auth
            .as_ref()
            .and_then(|value| value.0.actor_key.as_deref())
            .map(ToOwned::to_owned),
        is_admin: has_admin_scope(auth.as_ref()),
        route_scope: "root".to_string(),
        capability_filter_fingerprint: crate::dispatch::gateway::code_mode::ToolScope::default()
            .fingerprint(),
        execution_scope: if crate::mcp::context::admin_only_upstreams_allowed(
            auth.as_ref().map(|value| &value.0),
            access_token_id.as_ref().map(|Extension(id)| id.0.as_ref()),
        ) {
            crate::dispatch::gateway::code_mode::ToolScope::default()
        } else {
            crate::dispatch::gateway::code_mode::ToolScope::default().omit_admin_namespaces()
        },
        execution_caller,
        execution_surface: crate::dispatch::gateway::code_mode::CodeModeSurface::Api,
    };

    handle_action_with_meta(
        "snippets",
        "api",
        dispatch_meta_from_headers(
            &headers,
            auth.as_ref().map(|value| &value.0),
            peer.map(|Extension(ConnectInfo(addr))| addr),
        ),
        req,
        crate::dispatch::snippets::ACTIONS,
        move |action, params| async move {
            if crate::dispatch::snippets::dispatch::requires_execution_context(&action) {
                return crate::dispatch::snippets::dispatch::dispatch_inner(
                    manager.as_deref(),
                    &action,
                    params,
                    Some(dispatch_context.clone()),
                    None,
                )
                .await;
            }
            crate::dispatch::snippets::dispatch(&action, params).await
        },
    )
    .await
}

#[cfg(test)]
mod tests;

//! HTTP route group for Discover.
//!
//! A thin adapter over the shared `discover` dispatch. Every action except
//! `help` and `schema` requires `lab:admin`, checked here before dispatch.

use axum::{Extension, http::HeaderMap, routing::post};
use serde_json::Value;

use crate::api::error::ApiError;
use crate::api::extract::Json;
use crate::api::oauth::AuthContext;
use crate::api::services::helpers::{
    dispatch_meta_from_headers, handle_action_with_meta, require_action_admin,
};
use crate::api::{ActionRequest, state::AppState};
use crate::dispatch::discover::ACTIONS;

pub fn routes(_state: AppState) -> crate::api::route_registry::RouteGroup {
    use crate::api::route_registry::RouteGroup;
    RouteGroup::empty().route(descriptors().remove(0), post(handle))
}

pub(crate) fn descriptors() -> Vec<crate::api::route_registry::RouteDescriptor> {
    use crate::api::route_registry::{RouteAuth, RouteDescriptor};
    vec![
        RouteDescriptor::new("POST", "/", "handle", "discover", RouteAuth::V1)
            .feature("gateway")
            .when("mounted only when API authentication is configured"),
    ]
}

async fn handle(
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Json(req): Json<ActionRequest>,
) -> Result<Json<Value>, ApiError> {
    let request_id = headers.get("x-request-id").and_then(|v| v.to_str().ok());
    require_action_admin("discover", ACTIONS, &req.action, request_id, auth.as_ref())?;
    handle_action_with_meta(
        "discover",
        "api",
        dispatch_meta_from_headers(&headers, auth.as_ref().map(|value| &value.0), None),
        req,
        ACTIONS,
        |action, params| async move { crate::dispatch::discover::dispatch(&action, params).await },
    )
    .await
}

#[cfg(test)]
#[path = "discover_tests.rs"]
mod tests;

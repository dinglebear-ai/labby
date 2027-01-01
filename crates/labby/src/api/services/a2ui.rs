//! HTTP route group for A2UI.
//!
//! A thin adapter over the shared `a2ui` dispatch. It changes nothing and reads
//! only catalogs, so any signed-in caller may use it. An answer to `a2ui.show`
//! keeps its messages: a caller here draws them itself.

use axum::{Extension, http::HeaderMap, routing::post};
use serde_json::Value;

use crate::api::error::ApiError;
use crate::api::extract::Json;
use crate::api::oauth::AuthContext;
use crate::api::services::helpers::{dispatch_meta_from_headers, handle_action_with_meta};
use crate::api::{ActionRequest, state::AppState};
use crate::dispatch::a2ui::ACTIONS;

pub fn routes(_state: AppState) -> crate::api::route_registry::RouteGroup {
    use crate::api::route_registry::RouteGroup;
    RouteGroup::empty().route(descriptors().remove(0), post(handle))
}

pub(crate) fn descriptors() -> Vec<crate::api::route_registry::RouteDescriptor> {
    use crate::api::route_registry::{RouteAuth, RouteDescriptor};
    vec![
        RouteDescriptor::new("POST", "/", "handle", "a2ui", RouteAuth::V1)
            .feature("gateway")
            .when("mounted only when API authentication is configured"),
    ]
}

async fn handle(
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Json(req): Json<ActionRequest>,
) -> Result<Json<Value>, ApiError> {
    handle_action_with_meta(
        "a2ui",
        "api",
        dispatch_meta_from_headers(&headers, auth.as_ref().map(|value| &value.0), None),
        req,
        ACTIONS,
        |action, params| async move { crate::dispatch::a2ui::dispatch(&action, params).await },
    )
    .await
}

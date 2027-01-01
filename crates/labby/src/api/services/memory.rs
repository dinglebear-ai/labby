//! HTTP route group for Memory.
//!
//! A thin adapter over the shared `memory` dispatch. It names the signed-in
//! person, whose own facts are all that a request can reach.

use axum::{
    Extension,
    extract::State,
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
    routing::post,
};
use labby_auth::VerifiedIdentity;

use crate::api::error::ApiError;
use crate::api::extract::Json;
use crate::api::oauth::AuthContext;
use crate::api::services::helpers::{dispatch_meta_from_headers, handle_action_with_meta};
use crate::api::{ActionRequest, state::AppState};
use crate::dispatch::error::ToolError;
use crate::dispatch::memory::{ACTIONS, Caller};

pub fn routes(_state: AppState) -> crate::api::route_registry::RouteGroup {
    use crate::api::route_registry::RouteGroup;
    RouteGroup::empty().route(descriptors().remove(0), post(handle))
}

pub(crate) fn descriptors() -> Vec<crate::api::route_registry::RouteDescriptor> {
    use crate::api::route_registry::{RouteAuth, RouteDescriptor};
    vec![
        RouteDescriptor::new("POST", "/", "handle", "memory", RouteAuth::V1)
            .when("mounted only when API authentication is configured"),
    ]
}

async fn handle(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    identity: Option<Extension<VerifiedIdentity>>,
    Json(request): Json<ActionRequest>,
) -> Result<Response, ApiError> {
    let auth = auth.map(|Extension(auth)| auth);
    let answer = handle_action_with_meta(
        "memory",
        "api",
        dispatch_meta_from_headers(&headers, auth.as_ref(), None),
        request,
        ACTIONS,
        |action, params| {
            let (headers, auth) = (headers.clone(), auth.clone());
            async move {
                if matches!(action.as_str(), "help" | "schema") {
                    return crate::dispatch::memory::dispatch(&action, params).await;
                }
                crate::api::services::require_session_csrf(&action, &headers, auth.as_ref())?;
                let Some(Extension(identity)) = identity else {
                    return Err(ToolError::Forbidden {
                        message: "memory needs a verified person".to_owned(),
                        required_scopes: Vec::new(),
                    });
                };
                let ceiling = auth.as_ref().map_or_else(
                    crate::access::AuthorityCeiling::trusted_local,
                    crate::access::AuthorityCeiling::from_auth_context,
                );
                let owner = crate::dispatch::memory::authorize(
                    &state.access_runtime,
                    identity,
                    ceiling,
                    &action,
                    &params,
                )
                .await?;
                crate::dispatch::memory::dispatch_for_owner(
                    &crate::memory::Memory::of_installation()?,
                    owner.as_str(),
                    Caller::Person,
                    &action,
                    params,
                )
                .await
            }
        },
    )
    .await?;
    let mut response = answer.into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(response)
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;

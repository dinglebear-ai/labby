//! HTTP route group for git skill sources.
//!
//! A thin adapter over the shared `skill_sources` dispatch. Every action except
//! `help` and `schema` requires `lab:admin`, checked here before dispatch.

use axum::{Extension, Json, http::HeaderMap, routing::post};
use serde_json::Value;

use crate::api::error::ApiError;
use crate::api::oauth::AuthContext;
use crate::api::services::helpers::{dispatch_meta_from_headers, handle_action_with_meta};
use crate::api::{ActionRequest, state::AppState};
use crate::dispatch::error::ToolError;
use crate::dispatch::skill_sources::ACTIONS;

pub fn routes(_state: AppState) -> crate::api::route_registry::RouteGroup {
    use crate::api::route_registry::RouteGroup;
    RouteGroup::empty().route(descriptors().remove(0), post(handle))
}

pub(crate) fn descriptors() -> Vec<crate::api::route_registry::RouteDescriptor> {
    use crate::api::route_registry::{RouteAuth, RouteDescriptor};
    vec![
        RouteDescriptor::new("POST", "/", "handle", "skill_sources", RouteAuth::V1)
            .feature("skills")
            .when("mounted only when API authentication is configured"),
    ]
}

async fn handle(
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Json(req): Json<ActionRequest>,
) -> Result<Json<Value>, ApiError> {
    let request_id = headers.get("x-request-id").and_then(|v| v.to_str().ok());
    require_admin(&req.action, request_id, auth.as_ref())?;
    handle_action_with_meta(
        "skill_sources",
        "api",
        dispatch_meta_from_headers(&headers, auth.as_ref().map(|value| &value.0), None),
        req,
        ACTIONS,
        |action, params| async move {
            crate::dispatch::skill_sources::dispatch(&action, params).await
        },
    )
    .await
}

fn action_requires_admin(action: &str) -> bool {
    let bare = action.strip_prefix("skill_sources.").unwrap_or(action);
    if bare == "help" || bare == "schema" {
        return false;
    }
    ACTIONS
        .iter()
        .find(|spec| spec.name == action)
        .is_none_or(|spec| spec.requires_admin)
}

fn require_admin(
    action: &str,
    request_id: Option<&str>,
    auth: Option<&Extension<AuthContext>>,
) -> Result<(), ToolError> {
    let admin = auth.is_some_and(|ctx| ctx.0.scopes.iter().any(|scope| scope == "lab:admin"));
    if !action_requires_admin(action) || admin {
        return Ok(());
    }
    tracing::warn!(
        surface = "api",
        service = "skill_sources",
        action,
        request_id,
        kind = "forbidden",
        "skill_sources action rejected: lab:admin scope required"
    );
    Err(ToolError::Sdk {
        sdk_kind: "forbidden".to_string(),
        message: format!("action `{action}` requires `lab:admin` scope"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_source_action_requires_admin() {
        assert!(!action_requires_admin("help"));
        assert!(!action_requires_admin("schema"));
        for action in [
            "skill_sources.list",
            "skill_sources.sync",
            "skill_sources.read",
            "skill_sources.add",
            "skill_sources.remove",
            "skill_sources.unknown",
        ] {
            assert!(action_requires_admin(action), "{action}");
        }
        let user = Extension(AuthContext {
            sub: "u".into(),
            actor_key: None,
            scopes: vec!["lab".into()],
            issuer: "test".into(),
            via_session: false,
            csrf_token: None,
            email: None,
        });
        assert!(require_admin("skill_sources.list", None, Some(&user)).is_err());
        assert!(require_admin("skill_sources.list", None, None).is_err());
        let admin = Extension(AuthContext {
            scopes: vec!["lab:admin".into()],
            ..user.0.clone()
        });
        assert!(require_admin("skill_sources.add", None, Some(&admin)).is_ok());
    }
}

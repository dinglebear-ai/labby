//! Attaches gateway-observed client sessions to authenticated MCP requests.

use crate::api::state::AppState;
use crate::dispatch::setup::client_evidence::{HEADER, failure, validate_observation};

pub async fn middleware(
    axum::extract::State(state): axum::extract::State<AppState>,
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    let Some(token) = request.headers().get(HEADER) else {
        return next.run(request).await;
    };
    let Some(identity) = request
        .extensions()
        .get::<labby_auth::VerifiedIdentity>()
        .cloned()
    else {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    };
    if request.uri().path().trim_end_matches('/') != "/mcp" {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    let Ok(token) = token.to_str().map(str::to_owned) else {
        return next.run(request).await;
    };
    let result = async {
        let store = state.access_runtime.store().await.map_err(|_| failure())?;
        let principal = crate::access::resolve_personal_owner(&store, identity)
            .await
            .map_err(|_| failure())?
            .id()
            .to_owned();
        tokio::task::spawn_blocking(move || validate_observation(&store, &principal, &token))
            .await
            .map_err(|_| failure())?
    }
    .await;
    match result {
        Ok(binding) => {
            if let Some(binding) = binding {
                request.extensions_mut().insert(binding);
            }
            next.run(request).await
        }
        // Observation is supplemental: primary authentication has already run.
        // Rotation, revocation, config changes and unavailable journals cannot
        // revoke that authority. Invalid proofs simply produce no evidence.
        Err(_) => next.run(request).await,
    }
}

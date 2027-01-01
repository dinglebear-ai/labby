//! `/v1/stash/approvals/{id}`: what an agent wants to do, for the person it asks.
//! Only a browser that is signed in answers. An agent holds tokens, so a token
//! gets the same answer as an unknown question.

use super::*;

pub(super) const PATH: &str = "/approvals/{id}";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Answer {
    approve: bool,
}

async fn person(
    state: &AppState,
    auth: Option<&axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
) -> Result<crate::access::AccessPrincipalId, ApiError> {
    let in_browser = auth.is_some_and(|auth| auth.0.via_session);
    let Some(axum::Extension(identity)) = identity.filter(|_| in_browser) else {
        return Err(stable("not_found"));
    };
    state
        .access_runtime
        .resolve_file_stash_principal(identity)
        .await
        .map_err(map_principal_error)
}

pub(super) async fn show(
    State(state): State<AppState>,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    observe_api("stash.approvals.get", None, None, false, async move {
        let person = person(&state, auth.as_ref(), identity).await?;
        state
            .file_stash_runtime
            .approvals()
            .view(person.as_str(), &id)
            .map(result)
            .ok_or_else(|| stable("not_found"))
    })
    .await
}

pub(super) async fn answer(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    Path(id): Path<String>,
    body: Result<Json<Answer>, JsonRejection>,
) -> Result<Response, ApiError> {
    observe_api("stash.approvals.answer", None, None, false, async move {
        mutation_csrf(&headers, auth.as_ref(), "stash.approvals.answer")?;
        let person = person(&state, auth.as_ref(), identity).await?;
        let Json(Answer { approve }) = body.map_err(|_| stable("invalid_param"))?;
        state
            .file_stash_runtime
            .approvals()
            .answer(person.as_str(), &id, approve)
            .map(result)
            .ok_or_else(|| stable("not_found"))
    })
    .await
}

#[cfg(test)]
#[path = "approvals_tests.rs"]
mod tests;

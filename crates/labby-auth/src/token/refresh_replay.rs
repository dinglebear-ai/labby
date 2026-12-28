//! Refresh replay policy and current-authorization revalidation.

use crate::error::AuthError;
use crate::state::AuthState;
use crate::types::TokenResponse;
use std::time::Duration;

pub(super) async fn cached_refresh_response(
    state: &AuthState,
    client_id: &str,
    predecessor: &str,
    requested_resource: Option<&str>,
) -> Result<Option<TokenResponse>, AuthError> {
    let response = state
        .store
        .find_refresh_token_replay(predecessor, client_id, requested_resource)
        .await?;
    let Some(mut response) = response else {
        return Ok(None);
    };
    let replacement = match response.refresh_token.as_deref() {
        Some(token) => state.store.find_bound_refresh_token(token).await?,
        None => None,
    };
    let Some(replacement) = replacement else {
        state
            .store
            .revoke_refresh_token_replay(predecessor, client_id)
            .await?;
        return Err(AuthError::InvalidGrant(
            "refresh token subject is no longer authorized".into(),
        ));
    };
    if replacement.binding != state.inbound_provider_binding() {
        return Err(AuthError::InvalidGrant(
            "refresh token provider binding is stale".into(),
        ));
    }
    let binding = replacement.binding;
    let replacement = replacement.value;
    let authorized = match state.inbound_provider.kind() {
        crate::config::InboundProviderKind::Google => match state
            .store
            .find_google_provider_credential(&replacement.subject)
            .await?
        {
            Some(credential) => match credential.email.as_deref() {
                Some(email) => state.is_email_explicitly_allowed(email).await?,
                None => false,
            },
            None => false,
        },
        crate::config::InboundProviderKind::Authelia
        | crate::config::InboundProviderKind::Oidc
        | crate::config::InboundProviderKind::McpStaff
        | crate::config::InboundProviderKind::Linear => match state
            .store
            .current_verified_inbound_email(&binding.identity_issuer, &replacement.subject)
            .await?
        {
            Some(email) => {
                crate::authorize::may_renew(state, &replacement.subject, &email, &replacement.scope)
                    .await?
            }
            None => false,
        },
    };
    if !authorized {
        state
            .store
            .revoke_inbound_identity(&binding.identity_issuer, &replacement.subject)
            .await?;
        return Err(AuthError::InvalidGrant(
            "refresh token subject is no longer authorized".to_string(),
        ));
    }
    if !crate::authorize::may_still_hold_scope(state, &replacement.subject, &replacement.scope)
        .await?
    {
        state
            .store
            .revoke_refresh_token_replay(predecessor, client_id)
            .await?;
        return Err(AuthError::InvalidGrant(
            "administrative scope is no longer permitted; sign in again without it".to_string(),
        ));
    }
    // The access token was issued with its replacement, so part of its life is over.
    let age = crate::util::now_unix().saturating_sub(replacement.created_at);
    response.expires_in = response
        .expires_in
        .saturating_sub(u64::try_from(age).unwrap_or(0));
    Ok(Some(response))
}

/// How long a refresh waits for the request that holds its token's claim: a
/// little longer than the holder may wait for the provider.
const CLAIMED_REFRESH_WAIT: Duration = Duration::from_secs(12);

/// Wait for the request that holds the claim on `refresh_token` to finish.
/// `None` once the token is gone without a replay. While the token still
/// exists it is good, so giving up is a retryable error, never a refusal:
/// clients discard their sign-in on `invalid_grant`. That includes the claim
/// of a gateway that stopped before it finished, until its lease ends.
pub(super) async fn join_claimed_refresh(
    state: &AuthState,
    client_id: &str,
    refresh_token: &str,
    requested_resource: Option<&str>,
) -> Result<Option<TokenResponse>, AuthError> {
    let deadline = tokio::time::Instant::now() + CLAIMED_REFRESH_WAIT;
    loop {
        // Read before the token: a token still there afterwards was not spent
        // by the claim that is missing here.
        let claimed = state
            .store
            .refresh_claim_state(refresh_token)
            .await?
            .is_some_and(|(_, expires_at)| expires_at > crate::util::now_unix());
        let spent = state
            .store
            .find_bound_refresh_token(refresh_token)
            .await?
            .is_none();
        if spent {
            return await_cached_refresh_response(
                state,
                client_id,
                refresh_token,
                requested_resource,
            )
            .await;
        }
        if !claimed || tokio::time::Instant::now() >= deadline {
            return Err(AuthError::RateLimited {
                message: "another refresh of this token did not finish; try again".into(),
                retry_after_ms: 1_000,
            });
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Join an in-flight rotation across the short visibility windows before the
/// durable predecessor-to-successor replay record is published.
pub(super) async fn await_cached_refresh_response(
    state: &AuthState,
    client_id: &str,
    predecessor: &str,
    requested_resource: Option<&str>,
) -> Result<Option<TokenResponse>, AuthError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(response) =
            cached_refresh_response(state, client_id, predecessor, requested_resource).await?
        {
            return Ok(Some(response));
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

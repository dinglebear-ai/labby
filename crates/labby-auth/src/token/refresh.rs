use super::*;

/// Claim local tokens before waiting for provider coordination, and renew the
/// lease while waiting. Keep headroom beyond Google's 30-second HTTP timeout
/// for verification, persistence, JWT issuance, and atomic local-token rotation.
const REFRESH_CLAIM_LEASE_SECONDS: i64 = 90;

#[cfg(test)]
static REFRESH_CLAIM_ATTEMPTS: std::sync::OnceLock<
    dashmap::DashMap<String, std::sync::Arc<std::sync::atomic::AtomicUsize>>,
> = std::sync::OnceLock::new();

#[cfg(test)]
pub(super) fn refresh_claim_attempt_counter(
    refresh_token: &str,
) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    REFRESH_CLAIM_ATTEMPTS
        .get_or_init(dashmap::DashMap::new)
        .entry(refresh_token.to_string())
        .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)))
        .clone()
}
const REFRESH_CLAIM_RENEW_INTERVAL: Duration = Duration::from_secs(20);
const REFRESH_REPLAY_GRACE_SECONDS: i64 = 5 * 60;

pub(super) struct RefreshClaimLease {
    store: crate::sqlite::SqliteStore,
    refresh_token: String,
    claim_id: String,
    heartbeat: Option<tokio::task::JoinHandle<()>>,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    active: bool,
    #[cfg(test)]
    observer: Option<std::sync::Arc<RefreshClaimLeaseObserver>>,
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct RefreshClaimLeaseObserver {
    pub(super) cancellation_released: tokio::sync::Notify,
    pub(super) renewal_finished: tokio::sync::Notify,
    pub(super) explicit_release_started: tokio::sync::Notify,
    pub(super) explicit_release_continue: tokio::sync::Notify,
}

impl RefreshClaimLease {
    fn start(
        store: crate::sqlite::SqliteStore,
        refresh_token: String,
        claim_id: String,
        refresh_token_id: String,
    ) -> (Self, tokio::sync::oneshot::Receiver<AuthError>) {
        Self::start_with_timing(
            store,
            refresh_token,
            claim_id,
            refresh_token_id,
            REFRESH_CLAIM_LEASE_SECONDS,
            REFRESH_CLAIM_RENEW_INTERVAL,
        )
    }

    fn start_with_timing(
        store: crate::sqlite::SqliteStore,
        refresh_token: String,
        claim_id: String,
        refresh_token_id: String,
        lease_seconds: i64,
        renew_interval: Duration,
    ) -> (Self, tokio::sync::oneshot::Receiver<AuthError>) {
        Self::start_inner(
            store,
            refresh_token,
            claim_id,
            refresh_token_id,
            lease_seconds,
            renew_interval,
            None,
        )
    }

    #[cfg(test)]
    pub(super) fn start_with_timing_observed(
        store: crate::sqlite::SqliteStore,
        refresh_token: String,
        claim_id: String,
        refresh_token_id: String,
        lease_seconds: i64,
        renew_interval: Duration,
        observer: std::sync::Arc<RefreshClaimLeaseObserver>,
    ) -> (Self, tokio::sync::oneshot::Receiver<AuthError>) {
        Self::start_inner(
            store,
            refresh_token,
            claim_id,
            refresh_token_id,
            lease_seconds,
            renew_interval,
            Some(observer),
        )
    }

    fn start_inner(
        store: crate::sqlite::SqliteStore,
        refresh_token: String,
        claim_id: String,
        refresh_token_id: String,
        lease_seconds: i64,
        renew_interval: Duration,
        #[cfg(test)] observer: Option<std::sync::Arc<RefreshClaimLeaseObserver>>,
        #[cfg(not(test))] _observer: Option<()>,
    ) -> (Self, tokio::sync::oneshot::Receiver<AuthError>) {
        let heartbeat_store = store.clone();
        let heartbeat_token = refresh_token.clone();
        let heartbeat_claim_id = claim_id.clone();
        let heartbeat_token_id = refresh_token_id.clone();
        let (lost_tx, lost_rx) = tokio::sync::oneshot::channel();
        let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel();
        #[cfg(test)]
        let heartbeat_observer = observer.clone();
        let heartbeat = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut cancel_rx => {
                        let release = heartbeat_store
                            .release_refresh_claim(&heartbeat_token, &heartbeat_claim_id)
                            .await;
                        match release {
                            Ok(()) => debug!(
                                refresh_token_id = %heartbeat_token_id,
                                "oauth refresh_token claim released after request cancellation"
                            ),
                            Err(error) => warn!(
                                refresh_token_id = %heartbeat_token_id,
                                kind = error.kind(),
                                error = %error,
                                "oauth refresh_token claim release after cancellation failed"
                            ),
                        }
                        #[cfg(test)]
                        if let Some(observer) = heartbeat_observer.as_ref() {
                            observer.cancellation_released.notify_one();
                        }
                        return;
                    }
                    renewal = async {
                        tokio::time::sleep(renew_interval).await;
                        let expires_at = now_unix().saturating_add(lease_seconds);
                        heartbeat_store
                            .renew_refresh_claim(&heartbeat_token, &heartbeat_claim_id, expires_at)
                            .await
                    } => {
                        #[cfg(test)]
                        if let Some(observer) = heartbeat_observer.as_ref() {
                            observer.renewal_finished.notify_one();
                        }
                        match renewal {
                            Ok(true) => {
                                debug!(
                                    refresh_token_id = %heartbeat_token_id,
                                    claim_lease_seconds = lease_seconds,
                                    "oauth refresh_token claim lease renewed"
                                );
                            }
                            Ok(false) => {
                                let error = AuthError::InvalidGrant(
                                    "refresh token claim ownership was lost".to_string(),
                                );
                                warn!(
                                    refresh_token_id = %heartbeat_token_id,
                                    kind = error.kind(),
                                    "oauth refresh_token claim lease could not be renewed"
                                );
                                drop(lost_tx.send(error));
                                return;
                            }
                            Err(error) => {
                                warn!(
                                    refresh_token_id = %heartbeat_token_id,
                                    kind = error.kind(),
                                    error = %error,
                                    "oauth refresh_token claim lease renewal failed"
                                );
                                drop(lost_tx.send(error));
                                return;
                            }
                        }
                    }
                }
            }
        });
        (
            Self {
                store,
                refresh_token,
                claim_id,
                heartbeat: Some(heartbeat),
                cancel: Some(cancel_tx),
                active: true,
                #[cfg(test)]
                observer,
            },
            lost_rx,
        )
    }

    pub(super) fn disarm(&mut self) {
        self.active = false;
        self.cancel.take();
        if let Some(heartbeat) = self.heartbeat.take() {
            heartbeat.abort();
        }
    }

    pub(super) async fn release(mut self) -> Result<(), AuthError> {
        self.cancel.take();
        if let Some(heartbeat) = self.heartbeat.take() {
            heartbeat.abort();
        }
        let store = self.store.clone();
        let refresh_token = self.refresh_token.clone();
        let refresh_token_id = secret_diagnostic_id("oauth.refresh_token.v1", &refresh_token);
        let claim_id = self.claim_id.clone();
        #[cfg(test)]
        let observer = self.observer.clone();
        let cleanup = tokio::spawn(async move {
            #[cfg(test)]
            if let Some(observer) = observer.as_ref() {
                observer.explicit_release_started.notify_one();
                observer.explicit_release_continue.notified().await;
            }
            let result = store.release_refresh_claim(&refresh_token, &claim_id).await;
            match result.as_ref() {
                Ok(()) => debug!(
                    refresh_token_id = %refresh_token_id,
                    "oauth refresh_token claim released after completed request"
                ),
                Err(error) => warn!(
                    refresh_token_id = %refresh_token_id,
                    kind = error.kind(),
                    error = %error,
                    "oauth refresh_token claim release after completed request failed"
                ),
            }
            result
        });
        // From this point onward the owned task, rather than Drop, is solely
        // responsible for cleanup. Dropping this request future detaches the
        // task but cannot cancel the durable release.
        self.active = false;
        cleanup.await.map_err(|error| {
            AuthError::Storage(format!("refresh claim release task failed: {error}"))
        })?
    }
}

impl Drop for RefreshClaimLease {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
            // The heartbeat task owns the cancellation cleanup and must remain
            // detached long enough to release the durable claim.
            self.heartbeat.take();
        } else if let Some(heartbeat) = self.heartbeat.take() {
            heartbeat.abort();
        }
    }
}

pub(super) async fn refresh_token_grant(
    state: AuthState,
    request: TokenRequest,
    proof: &TokenRequestProof,
) -> Result<TokenResponse, AuthError> {
    let requested_resource = request
        .resource
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| crate::authorize::validate_resource(&state, Some(value)))
        .transpose()?;
    let client_id = require_field(request.client_id, "client_id")?;
    let refresh_token = require_field(request.refresh_token, "refresh_token")?;
    let client = authenticate_oauth_client(
        &state,
        &client_id,
        request.client_secret.as_deref(),
        request.client_assertion_type.as_deref(),
        request.client_assertion.as_deref(),
    )
    .await?;
    if let Some(response) = cached_refresh_response(
        &state,
        &client_id,
        &refresh_token,
        requested_resource.as_deref(),
    )
    .await?
    {
        info!(
            grant_type = "refresh_token",
            client_id = %fingerprint(&client_id),
            refresh_token_id = %secret_diagnostic_id("oauth.refresh_token.v1", &refresh_token),
            "oauth refresh_token retry reused the prior rotated response"
        );
        require_replayed_key(&response, proof)?;
        return Ok(response);
    }
    let refresh_token_id = secret_diagnostic_id("oauth.refresh_token.v1", &refresh_token);
    debug!(
        grant_type = "refresh_token",
        client_id = %fingerprint(&client_id),
        refresh_token_id = %refresh_token_id,
        requested_resource = requested_resource.as_deref().unwrap_or("<refresh-token-resource>"),
        "oauth refresh_token grant received"
    );
    let refresh_subject = state
        .store
        .find_bound_refresh_token(&refresh_token)
        .await?
        .filter(|stored| stored.binding == state.inbound_provider_binding())
        .map(|stored| stored.value.subject);
    let refresh_subject = match refresh_subject {
        Some(subject) => subject,
        None => {
            // Rotation deletes the predecessor and publishes its replay record
            // atomically. A request can observe the deletion while the winner's
            // commit is not yet visible, so join the same bounded replay window
            // used by durable-claim contenders.
            if let Some(response) = await_cached_refresh_response(
                &state,
                &client_id,
                &refresh_token,
                requested_resource.as_deref(),
            )
            .await?
            {
                require_replayed_key(&response, proof)?;
                return Ok(response);
            }
            debug!(
                refresh_token_id = %refresh_token_id,
                client_id = %fingerprint(&client_id),
                "oauth token rejected: unknown or expired refresh token"
            );
            return Err(AuthError::InvalidGrant("unknown refresh_token".to_string()));
        }
    };
    let subject_id = fingerprint(&refresh_subject);
    let claim_id = random_token(18)?;
    let claim_expires_at = now_unix().saturating_add(REFRESH_CLAIM_LEASE_SECONDS);
    let (stored, claim_elapsed_ms) =
        claim_refresh_token(&state.store, &refresh_token, &claim_id, claim_expires_at).await?;
    debug!(
        grant_type = "refresh_token",
        client_id = %fingerprint(&client_id),
        refresh_token_id = %refresh_token_id,
        subject_id = %subject_id,
        claim_elapsed_ms,
        claim_lease_seconds = REFRESH_CLAIM_LEASE_SECONDS,
        "oauth refresh_token grant claimed local token"
    );
    let Some(stored) = stored else {
        // Another request may own the durable claim while its provider refresh
        // is still in flight. Join through the replay record it publishes
        // instead of immediately turning ordinary concurrency into
        // `invalid_grant`. This wait holds no mutex and therefore cannot form a
        // provider-I/O convoy.
        if let Some(response) = join_claimed_refresh(
            &state,
            &client_id,
            &refresh_token,
            requested_resource.as_deref(),
        )
        .await?
        {
            info!(
                grant_type = "refresh_token",
                client_id = %fingerprint(&client_id),
                refresh_token_id = %refresh_token_id,
                claim_elapsed_ms,
                "oauth concurrent refresh reused the prior rotated response"
            );
            require_replayed_key(&response, proof)?;
            return Ok(response);
        }
        debug!(
            refresh_token_id = %refresh_token_id,
            client_id = %fingerprint(&client_id),
            "oauth token rejected: unknown or expired refresh token"
        );
        return Err(AuthError::InvalidGrant("unknown refresh_token".to_string()));
    };
    let (mut claim_lease, claim_lost) = RefreshClaimLease::start(
        state.store.clone(),
        refresh_token.clone(),
        claim_id.clone(),
        refresh_token_id.clone(),
    );
    let operation = complete_claimed_refresh(
        &state,
        &client_id,
        &refresh_token,
        &claim_id,
        &refresh_token_id,
        requested_resource,
        stored,
        &client,
        proof,
    );
    tokio::pin!(operation);
    tokio::pin!(claim_lost);
    let result = tokio::select! {
        biased;
        result = &mut operation => result,
        lost = &mut claim_lost => Err(lost.unwrap_or_else(|_| {
            AuthError::Storage("refresh token claim heartbeat stopped unexpectedly".to_string())
        })),
    };
    if result.is_ok() {
        claim_lease.disarm();
    } else {
        if matches!(&result, Err(AuthError::OauthNeedsReauth(_))) {
            state.store.revoke_refresh_token(&refresh_token).await?;
        }
        claim_lease.release().await?;
    }
    result
}

/// A rotated response that is tied to a key goes only to the holder of that key.
fn require_replayed_key(
    response: &TokenResponse,
    proof: &TokenRequestProof,
) -> Result<(), AuthError> {
    let claims = jsonwebtoken::dangerous::insecure_decode::<AccessClaims>(&response.access_token)
        .map_err(|_| AuthError::Storage("stored refresh response is unreadable".into()))?
        .claims;
    if let Some(bound) = claims.cnf {
        proof.key(Some(&bound.jkt), true)?;
    }
    Ok(())
}

pub(super) async fn claim_refresh_token(
    store: &crate::sqlite::SqliteStore,
    refresh_token: &str,
    claim_id: &str,
    claim_expires_at: i64,
) -> Result<(Option<crate::types::ProviderBound<RefreshTokenRow>>, u128), AuthError> {
    let claim_started = Instant::now();
    #[cfg(test)]
    refresh_claim_attempt_counter(refresh_token).fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let stored = store
        .claim_bound_refresh_token(refresh_token, claim_id, claim_expires_at)
        .await?;
    Ok((stored, claim_started.elapsed().as_millis()))
}

async fn refresh_google_provider_credential(
    state: &AuthState,
    subject: &str,
    refresh_token_id: &str,
) -> Result<GoogleExchange, AuthError> {
    let subject_id = fingerprint(subject);
    // Read authority before the row/exchange. A fresh grant can reuse generation 1
    // after revoke, so every mutation must also retain this durable epoch.
    let observed_revocation_epoch = state.store.google_provider_fence_epoch().await?;
    let mut credential = state
        .store
        .find_google_provider_credential(subject)
        .await?
        .ok_or_else(|| {
            warn!(
                refresh_token_id = %refresh_token_id,
                subject_id = %subject_id,
                kind = "oauth_needs_reauth",
                "oauth token rejected: no google provider credential exists for subject"
            );
            AuthError::OauthNeedsReauth(
                "google provider credential is unavailable; reauthorization required".to_string(),
            )
        })?;

    let authorized = match credential.email.as_deref() {
        Some(email) => state.is_email_explicitly_allowed(email).await?,
        None => false,
    };
    if !authorized {
        let invalidation = state
            .store
            .invalidate_google_provider_credential(
                subject,
                credential.generation,
                observed_revocation_epoch,
            )
            .await?;
        warn!(
            refresh_token_id = %refresh_token_id,
            subject_id = %subject_id,
            provider_credential_invalidated = invalidation.invalidated,
            revoked_refresh_tokens = invalidation.revoked_refresh_tokens,
            revoked_authorization_codes = invalidation.revoked_authorization_codes,
            kind = "oauth_needs_reauth",
            "oauth token rejected: provider subject is no longer authorized"
        );
        return Err(AuthError::OauthNeedsReauth(
            "provider subject is no longer authorized".to_string(),
        ));
    }

    let now = now_unix();
    if credential
        .access_token_expires_at
        .is_some_and(|expiry| expiry > now + 30)
        && let Some(access_token) = credential.access_token.clone()
    {
        return Ok(GoogleExchange {
            subject: credential.subject,
            email: credential.email,
            email_verified: Some(true),
            hosted_domain: None,
            access_token,
            refresh_token: None,
            expires_in: credential
                .access_token_expires_at
                .map(|expiry| expiry.saturating_sub(now) as u64),
            granted_scopes: credential.granted_scopes,
            id_token: None,
        });
    }

    if let Some(error) = crate::google_refresh::recent_transient_failure(state, subject) {
        return Err(error);
    }

    for attempt in 0..2 {
        match state
            .inbound_provider
            .google_provider()
            .ok_or_else(|| {
                AuthError::Config("Google refresh invoked for a non-Google provider".into())
            })?
            .refresh(
                &credential.refresh_token,
                &credential.subject,
                credential.email.as_deref(),
            )
            .await
        {
            Ok(google) => {
                crate::google_refresh::clear_transient_failure(state, subject);
                if google.subject != subject {
                    let invalidation = state
                        .store
                        .invalidate_google_provider_credential(
                            subject,
                            credential.generation,
                            observed_revocation_epoch,
                        )
                        .await?;
                    warn!(
                        refresh_token_id = %refresh_token_id,
                        expected_subject_id = %subject_id,
                        returned_subject_id = %fingerprint(&google.subject),
                        provider_credential_invalidated = invalidation.invalidated,
                        kind = "auth_failed",
                        "oauth token rejected: google refresh returned a different subject"
                    );
                    return Err(AuthError::AuthFailed(
                        "google refresh returned a different account subject".to_string(),
                    ));
                }
                let next_provider_refresh_token = google
                    .refresh_token
                    .as_deref()
                    .unwrap_or(&credential.refresh_token);
                let granted_scopes =
                    merge_google_scopes(&credential.granted_scopes, &google.granted_scopes);
                let token_received_at = now_unix();
                let persisted = state
                    .store
                    .replace_google_provider_token_bundle_if_generation(
                        crate::types::GoogleProviderCredentialUpdate {
                            subject: google.subject.clone(),
                            email: google.email.clone(),
                            client_id: state.inbound_provider.client_id().to_string(),
                            granted_scopes: granted_scopes.clone(),
                            access_token: google.access_token.clone(),
                            refresh_token: next_provider_refresh_token.to_string(),
                            token_received_at,
                            access_token_expires_at: token_received_at.saturating_add(
                                i64::try_from(google.expires_in.unwrap_or(3600))
                                    .unwrap_or(i64::MAX),
                            ),
                            issuer: Some("https://accounts.google.com".to_string()),
                            refreshed: true,
                            scope_upgraded: false,
                        },
                        credential.generation,
                        observed_revocation_epoch,
                    )
                    .await?;
                if !persisted {
                    let replacement_present = state
                        .store
                        .has_google_provider_credential_for_subject(subject)
                        .await?;
                    warn!(
                        refresh_token_id = %refresh_token_id,
                        subject_id = %subject_id,
                        stale_provider_generation = credential.generation,
                        replacement_provider_credential_present = replacement_present,
                        kind = "oauth_needs_reauth",
                        "oauth provider refresh result discarded after generation or revocation epoch changed"
                    );
                    return Err(AuthError::OauthNeedsReauth(
                        "google provider credential changed during refresh; reauthorization required"
                            .to_string(),
                    ));
                }
                return Ok(google);
            }
            Err(AuthError::OauthNeedsReauth(message)) => {
                let invalidation = state
                    .store
                    .invalidate_google_provider_credential(
                        subject,
                        credential.generation,
                        observed_revocation_epoch,
                    )
                    .await?;
                if invalidation.invalidated {
                    warn!(
                        refresh_token_id = %refresh_token_id,
                        subject_id = %subject_id,
                        provider_generation = credential.generation,
                        revoked_refresh_tokens = invalidation.revoked_refresh_tokens,
                        revoked_authorization_codes = invalidation.revoked_authorization_codes,
                        kind = "oauth_needs_reauth",
                        "oauth provider credential invalidated after google rejected refresh"
                    );
                    return Err(AuthError::OauthNeedsReauth(message));
                }
                if attempt == 1 {
                    return Err(AuthError::OauthNeedsReauth(message));
                }
                if state.store.google_provider_fence_epoch().await? != observed_revocation_epoch {
                    return Err(AuthError::OauthNeedsReauth(
                        "google provider authority changed during refresh; reauthorization required".into(),
                    ));
                }
                let replacement = state
                    .store
                    .find_google_provider_credential(subject)
                    .await?
                    .ok_or_else(|| AuthError::OauthNeedsReauth(message.clone()))?;
                warn!(
                    refresh_token_id = %refresh_token_id,
                    subject_id = %subject_id,
                    stale_provider_generation = credential.generation,
                    replacement_provider_generation = replacement.generation,
                    "oauth provider credential changed during failed refresh; retrying newest generation"
                );
                credential = replacement;
            }
            Err(error) => {
                crate::google_refresh::record_transient_failure(state, subject, &error);
                return Err(error);
            }
        }
    }

    Err(AuthError::OauthNeedsReauth(
        "google provider credential could not be refreshed; reauthorization required".to_string(),
    ))
}

async fn complete_claimed_refresh(
    state: &AuthState,
    client_id: &str,
    refresh_token: &str,
    claim_id: &str,
    refresh_token_id: &str,
    requested_resource: Option<String>,
    stored: crate::types::ProviderBound<RefreshTokenRow>,
    client: &AuthenticatedClient,
    proof: &TokenRequestProof,
) -> Result<TokenResponse, AuthError> {
    if stored.binding != state.inbound_provider_binding() {
        return Err(AuthError::InvalidGrant(
            "refresh token provider binding is stale".into(),
        ));
    }
    let provider_binding = stored.binding;
    let stored = stored.value;
    if stored.client_id != client_id {
        warn!(
            refresh_token_id = %refresh_token_id,
            requested_client_id = %fingerprint(client_id),
            stored_client_id = %fingerprint(&stored.client_id),
            "oauth token rejected: client_id does not match refresh token"
        );
        return Err(AuthError::InvalidGrant(
            "client_id does not match the refresh token".to_string(),
        ));
    }
    let bound = state.store.refresh_token_dpop_key(refresh_token).await?;
    let key = proof.key(bound.as_deref(), client.requires_dpop)?;
    let stored_resource = if stored.resource.trim().is_empty() {
        crate::metadata::canonical_resource_url(state)
    } else {
        stored.resource.clone()
    };
    if let Some(requested_resource) = requested_resource
        && requested_resource != stored_resource
    {
        warn!(
            refresh_token_id = %refresh_token_id,
            requested_resource_id = %fingerprint(&requested_resource),
            stored_resource_id = %fingerprint(&stored_resource),
            "oauth token rejected: resource does not match refresh token"
        );
        return Err(AuthError::InvalidGrant(
            "resource does not match the refresh token".to_string(),
        ));
    }

    // Rotation hands the key on. A client that starts to send proofs gets its
    // refresh token tied to its key from here on, but not by a refresh that the
    // provider or the policy refused.
    let newly_bound = key.clone().filter(|_| client.public && bound.is_none());

    if state.inbound_provider.kind().keeps_verified_identity() {
        return complete_local_policy_refresh(
            state,
            refresh_token,
            claim_id,
            refresh_token_id,
            stored,
            stored_resource,
            provider_binding,
            key,
            newly_bound,
        )
        .await;
    }

    // Refresh the subject-scoped Google credential before consuming the local
    // token. An invalid_grant compare-and-deletes the exact provider
    // generation that failed and atomically revokes every dependent local
    // grant, so the next authorization is forced through fresh consent.
    let (_, google) = crate::google_refresh::run_shared(state, &stored.subject, || async {
        // Match rmcp's credential identity and lock order: operation first,
        // persistence second. Single-flight joins concurrent inbound callers.
        let _operation_guard =
            crate::google_refresh::refresh_operation_lock(&format!("google:{}", stored.subject))
                .lock_owned()
                .await;
        let _provider_guard = crate::google_refresh::lock(&stored.subject)
            .lock_owned()
            .await;
        refresh_google_provider_credential(state, &stored.subject, refresh_token_id).await
    })
    .await;
    let google = google?;
    // Ends this token alone: the person and their Google credential are fine.
    if !crate::authorize::may_still_hold_scope(state, &google.subject, &stored.scope).await? {
        warn!(
            refresh_token_id = %refresh_token_id,
            subject_id = %fingerprint(&google.subject),
            kind = "oauth_needs_reauth",
            "oauth token rejected: the subject may no longer hold its administrative scope"
        );
        return Err(AuthError::OauthNeedsReauth(
            "administrative scope is no longer permitted; sign in again without it".to_string(),
        ));
    }

    let now = now_unix();
    let refreshed_expires_at = expires_at(
        now,
        state.config.refresh_token_ttl,
        &format!("{}_AUTH_REFRESH_TOKEN_TTL_SECS", state.config.env_prefix),
    )?;
    // A refresh grant may preserve, but never expand, the authorization that
    // was bound to the original grant. Policy changes require a new consent
    // flow rather than silently elevating a legacy token.
    let refreshed_scope = stored.scope.clone();

    let replacement_refresh_token = random_token(24)?;
    let replacement = RefreshTokenRow {
        refresh_token: replacement_refresh_token.clone(),
        client_id: stored.client_id.clone(),
        subject: google.subject.clone(),
        resource: stored_resource.clone(),
        scope: refreshed_scope.clone(),
        provider_refresh_token: None,
        created_at: now,
        expires_at: refreshed_expires_at,
    };
    let response = build_token_response(
        state,
        stored.client_id.clone(),
        google.subject.clone(),
        stored_resource.clone(),
        refreshed_scope.clone(),
        Some(replacement_refresh_token),
        state.store.refresh_grant_family(refresh_token).await?,
        TokenIdentity::ExternalIssuer(state.inbound_provider.issuer().to_string()),
        key,
    )?;
    let response_ttl = i64::try_from(response.expires_in).unwrap_or(i64::MAX);
    let replay_expires_at = now.saturating_add(REFRESH_REPLAY_GRACE_SECONDS.min(response_ttl));
    if let Some(key) = &newly_bound {
        state
            .store
            .bind_refresh_token_dpop_key(refresh_token, key)
            .await?;
    }
    state
        .store
        .rotate_claimed_refresh_token(
            refresh_token,
            claim_id,
            replacement,
            &response,
            replay_expires_at,
            provider_binding,
        )
        .await?
        .ok_or_else(|| AuthError::InvalidGrant("refresh token was already used".to_string()))?;

    info!(
        grant_type = "refresh_token",
        client_id = %fingerprint(&stored.client_id),
        refresh_token_id = %refresh_token_id,
        subject_id = %fingerprint(&google.subject),
        resource_id = %fingerprint(&stored_resource),
        scope_id = %fingerprint(&refreshed_scope),
        "oauth refresh_token grant rotated local token and issued new access token"
    );

    Ok(response)
}

/// The stored identity behind a local-policy refresh, still allowed `scope` by
/// today's policy. Anything else ends every grant the subject has.
async fn admitted_identity(
    state: &AuthState,
    binding: &crate::types::ProviderBinding,
    subject: &str,
    scope: &str,
) -> Result<(String, i64), AuthError> {
    let identity = state
        .store
        .current_verified_inbound_identity(&binding.identity_issuer, subject)
        .await?;
    let refusal = match identity {
        None => "verified provider identity is unavailable; reauthorization required",
        Some((email, verified_at)) => {
            if crate::authorize::may_renew(state, subject, &email, scope).await? {
                return Ok((email, verified_at));
            }
            "provider subject is no longer authorized"
        }
    };
    state
        .store
        .revoke_inbound_identity(&binding.identity_issuer, subject)
        .await?;
    Err(AuthError::OauthNeedsReauth(refusal.into()))
}

/// Ask the provider about the user again, without them, and record a yes.
/// `false`: it did not answer, so nothing is known either way. `overdue`: the
/// last yes is too old to issue anything on.
async fn reverify_with_provider(
    state: &AuthState,
    binding: &crate::types::ProviderBinding,
    subject: &str,
    overdue: bool,
) -> Result<bool, AuthError> {
    #[cfg(feature = "upstream-oauth-rmcp")]
    if let crate::oauth_provider::InboundProviderRuntime::McpTeam(staff) = &*state.inbound_provider
    {
        use crate::linear_mcp::Recheck;
        let managers = state.upstream_oauth_managers().ok_or_else(|| {
            AuthError::Server("Verified team MCP credential recheck is unavailable".into())
        })?;
        match staff.recheck_user(managers, None, subject, overdue).await {
            Recheck::SameUser { email, asked_at } => {
                state
                    .store
                    .reverify_inbound_identity(subject, &email, asked_at, binding)
                    .await?;
                return Ok(true);
            }
            Recheck::NoGrant => {
                state
                    .store
                    .revoke_inbound_identity(&binding.identity_issuer, subject)
                    .await?;
                return Err(AuthError::OauthNeedsReauth(
                    "Verified team MCP grant is no longer verified; sign in again".into(),
                ));
            }
            Recheck::NoAnswer => {
                return Err(AuthError::RateLimited {
                    message: "Verified team MCP identity provider did not answer; try again".into(),
                    retry_after_ms: 15_000,
                });
            }
        }
    }
    #[cfg(feature = "upstream-oauth-rmcp")]
    if let crate::oauth_provider::InboundProviderRuntime::Linear(linear) = &*state.inbound_provider
    {
        use crate::linear_mcp::Recheck;
        match linear.recheck_user(state, subject, overdue).await {
            Recheck::SameUser { email, asked_at } => {
                state
                    .store
                    .reverify_inbound_identity(subject, &email, asked_at, binding)
                    .await?;
                info!(subject_id = %fingerprint(subject), "Linear vouched for a signed-in user again");
            }
            Recheck::NoGrant => {}
            Recheck::NoAnswer => return Ok(false),
        }
    }
    #[cfg(not(feature = "upstream-oauth-rmcp"))]
    let _ = (state, binding, subject, overdue);
    Ok(true)
}

/// Whether the provider can be asked about a signed-in user without them.
fn can_reverify(state: &AuthState) -> bool {
    match &*state.inbound_provider {
        #[cfg(feature = "upstream-oauth-rmcp")]
        crate::oauth_provider::InboundProviderRuntime::Linear(linear) => linear.can_recheck(state),
        #[cfg(feature = "upstream-oauth-rmcp")]
        crate::oauth_provider::InboundProviderRuntime::McpTeam(_) => {
            state.upstream_oauth_managers().is_some()
        }
        _ => false,
    }
}

async fn complete_local_policy_refresh(
    state: &AuthState,
    refresh_token: &str,
    claim_id: &str,
    refresh_token_id: &str,
    stored: RefreshTokenRow,
    stored_resource: String,
    provider_binding: crate::types::ProviderBinding,
    key: Option<String>,
    newly_bound: Option<String>,
) -> Result<TokenResponse, AuthError> {
    let identity_ttl = state
        .config
        .inbound_identity_ttl(state.inbound_provider.kind());
    let identity_deadline = |verified_at| {
        expires_at(
            verified_at,
            identity_ttl,
            &format!("{}_AUTH_REFRESH_TOKEN_TTL_SECS", state.config.env_prefix),
        )
    };
    let (_, mut verified_at) =
        admitted_identity(state, &provider_binding, &stored.subject, &stored.scope).await?;
    // Ask from halfway on, so an outage has half the window to pass before it
    // costs anyone a refresh.
    let half = i64::try_from(identity_ttl.as_secs() / 2).unwrap_or(i64::MAX);
    if state.inbound_provider.kind() == crate::config::InboundProviderKind::McpTeam
        || now_unix().saturating_sub(verified_at) >= half
    {
        let overdue = identity_deadline(verified_at)? <= now_unix();
        let answered =
            reverify_with_provider(state, &provider_binding, &stored.subject, overdue).await?;
        // Read back whatever the answer: meanwhile the email can have changed,
        // the user can have signed in again, or an admin can have revoked them.
        (_, verified_at) =
            admitted_identity(state, &provider_binding, &stored.subject, &stored.scope).await?;
        if !answered && identity_deadline(verified_at)? <= now_unix() {
            return Err(AuthError::RateLimited {
                message: "the identity provider did not answer; try again".into(),
                retry_after_ms: 15_000,
            });
        }
    }
    let now = now_unix();
    let provider_auth_expires_at = identity_deadline(verified_at)?;
    if provider_auth_expires_at <= now {
        state
            .store
            .revoke_inbound_identity(&provider_binding.identity_issuer, &stored.subject)
            .await?;
        return Err(AuthError::OauthNeedsReauth(
            "provider authentication is too old; reauthorization required".into(),
        ));
    }
    let refresh_expires_at = expires_at(
        now,
        state.config.refresh_token_ttl,
        &format!("{}_AUTH_REFRESH_TOKEN_TTL_SECS", state.config.env_prefix),
    )?;
    let replacement_refresh_token = random_token(24)?;
    let replacement = RefreshTokenRow {
        refresh_token: replacement_refresh_token.clone(),
        client_id: stored.client_id.clone(),
        subject: stored.subject.clone(),
        resource: stored_resource.clone(),
        scope: stored.scope.clone(),
        provider_refresh_token: None,
        created_at: now,
        // Every refresh checks the identity's own deadline above. A token that
        // outlives it is useful only where the provider can be asked again.
        expires_at: if can_reverify(state) {
            refresh_expires_at
        } else {
            refresh_expires_at.min(provider_auth_expires_at)
        },
    };
    let response = build_token_response(
        state,
        stored.client_id,
        stored.subject,
        stored_resource,
        stored.scope,
        Some(replacement_refresh_token),
        state.store.refresh_grant_family(refresh_token).await?,
        TokenIdentity::ExternalIssuer(provider_binding.identity_issuer.clone()),
        key,
    )?;
    let replay_expires_at = now.saturating_add(
        REFRESH_REPLAY_GRACE_SECONDS.min(i64::try_from(response.expires_in).unwrap_or(i64::MAX)),
    );
    if let Some(key) = &newly_bound {
        state
            .store
            .bind_refresh_token_dpop_key(refresh_token, key)
            .await?;
    }
    state
        .store
        .rotate_claimed_refresh_token(
            refresh_token,
            claim_id,
            replacement,
            &response,
            replay_expires_at,
            provider_binding,
        )
        .await?
        .ok_or_else(|| AuthError::InvalidGrant("refresh token was already used".into()))?;
    info!(refresh_token_id = %refresh_token_id, provider = ?state.inbound_provider.kind(), "local-policy refresh completed");
    Ok(response)
}

#[cfg(all(test, feature = "upstream-oauth-rmcp"))]
#[path = "mcp_team_refresh_tests.rs"]
mod mcp_team_refresh_tests;

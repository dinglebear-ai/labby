use std::sync::Arc;

use crate::gateway::manager::{GatewayManager, OauthStatusDiscoverySnapshot};
use crate::gateway::oauth::{UpstreamOauthConnectionState, UpstreamOauthStatusView};
use labby_auth::upstream::encryption::EncryptionKey;
use labby_auth::upstream::manager::UpstreamOauthManager;
use labby_auth::upstream::types::{BeginAuthorization, OauthError};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::UpstreamConfig;

use crate::upstream::pool::OAuthSessionInvalidation;

const OAUTH_STATUS_DISCOVERY_FRESHNESS: std::time::Duration = std::time::Duration::from_secs(30);
const OAUTH_STATUS_DISCOVERY_FAILURE_COOLDOWN: std::time::Duration =
    std::time::Duration::from_mins(5);
const OAUTH_STATUS_DISCOVERY_CACHE_MAX: usize = 256;

fn oauth_status_discovery_is_fresh(snapshot: &OauthStatusDiscoverySnapshot) -> bool {
    snapshot.completed_at.elapsed()
        < if snapshot.tool_error.is_some() || snapshot.error.is_some() {
            OAUTH_STATUS_DISCOVERY_FAILURE_COOLDOWN
        } else {
            OAUTH_STATUS_DISCOVERY_FRESHNESS
        }
}

pub(crate) mod probe;
#[cfg(test)]
mod tests;

pub(super) fn tool_error_from_oauth(error: OauthError) -> ToolError {
    ToolError::Sdk {
        sdk_kind: error.kind().to_string(),
        message: error.to_string(),
    }
}

/// Decide whether to use RFC 7591 dynamic registration for an upstream.
///
/// The `prefer_client_metadata_document` field on `UpstreamOauthConfig` is the
/// authoritative control:
/// - `Some(true)`  → always use CIMD (Client ID Metadata Document), never dynamic
/// - `Some(false)` → always use dynamic registration when `supports_dynamic` is true
/// - `None` → legacy default: upstreams named `"swag"` use CIMD; all others
///   use dynamic registration when available.
///
/// The `"swag"` name check is intentionally kept as a **documented legacy default**
/// so existing deployments that omit the field continue to work. New upstreams
/// should set `prefer_client_metadata_document` explicitly.
pub(super) fn should_use_dynamic_registration(
    upstream: &str,
    supports_dynamic: bool,
    prefer_cimd: Option<bool>,
) -> bool {
    if !supports_dynamic {
        return false;
    }
    match prefer_cimd {
        Some(true) => false,        // operator explicitly prefers CIMD
        Some(false) => true,        // operator explicitly prefers dynamic registration
        None => upstream != "swag", // legacy: "swag" uses CIMD by default
    }
}

fn validate_google_credential_source(manager: &UpstreamOauthManager) -> Result<(), ToolError> {
    if manager
        .upstream_config()
        .oauth
        .as_ref()
        .is_some_and(|oauth| oauth.credential.is_google_provider())
    {
        Ok(())
    } else {
        Err(tool_error_from_oauth(
            OauthError::SharedCredentialProtected(
                "upstream does not use the central Google provider credential".into(),
            ),
        ))
    }
}

impl GatewayManager {
    /// Supply provider metadata while exercising the real transient registration path.
    #[cfg(feature = "testkit")]
    pub fn inject_probe_metadata_for_test(
        &self,
        url: &str,
        metadata: rmcp::transport::auth::AuthorizationMetadata,
    ) -> impl Drop {
        probe::fixture_metadata::install(url, metadata)
    }

    /// Hold the real cleanup boundary for deterministic downstream race tests.
    #[cfg(feature = "testkit")]
    pub async fn hold_oauth_status_invalidation_for_test(&self) -> impl Drop + '_ {
        self.oauth_status_discovery_cache.lock().await
    }

    async fn invalidate_oauth_status_discovery(&self, upstream: &str, subject: Option<&str>) {
        self.oauth_status_discovery_cache.lock().await.retain(
            |(cached_upstream, cached_subject), _| {
                cached_upstream != upstream
                    || subject.is_some_and(|subject| cached_subject != subject)
            },
        );
    }

    async fn oauth_status_snapshot_current(
        &self,
        upstream: &str,
        snapshot: &OauthStatusDiscoverySnapshot,
    ) -> bool {
        if snapshot
            .lifecycle_epoch
            .as_ref()
            .is_some_and(|epoch| !epoch.is_current())
        {
            return false;
        }
        let (cfg, pool) = self.published_config_and_pool().await;
        if let Some(config) = cfg.upstream.iter().find(|config| config.name == upstream) {
            return super::code_mode::catalog_cache::fingerprint(config)
                == snapshot.config_fingerprint
                && pool.as_ref().map(|pool| Arc::as_ptr(pool) as usize) == snapshot.pool_identity;
        }
        snapshot.pool_identity.is_none()
            && self
                .upstream_oauth_managers
                .as_ref()
                .and_then(|managers| managers.get(upstream))
                .is_some_and(|manager| {
                    super::code_mode::catalog_cache::fingerprint(manager.upstream_config())
                        == snapshot.config_fingerprint
                })
    }

    pub(super) async fn oauth_status_discovery(
        &self,
        upstream: &str,
        subject: &str,
        config: UpstreamConfig,
    ) -> OauthStatusDiscoverySnapshot {
        let key = (upstream.to_string(), subject.to_string());
        let fingerprint = super::code_mode::catalog_cache::fingerprint(&config);
        let (published_config, runtime_pool) = self.published_config_and_pool().await;
        let configured = published_config.upstream.iter().any(|current| {
            current.name == upstream
                && super::code_mode::catalog_cache::fingerprint(current) == fingerprint
        });
        let runtime_pool = runtime_pool.filter(|_| configured);
        let pool_identity = runtime_pool.as_ref().map(|pool| Arc::as_ptr(pool) as usize);
        let usable = |snapshot: &OauthStatusDiscoverySnapshot| {
            oauth_status_discovery_is_fresh(snapshot)
                && snapshot.config_fingerprint == fingerprint
                && snapshot.pool_identity == pool_identity
                && snapshot
                    .lifecycle_epoch
                    .as_ref()
                    .is_none_or(|epoch| epoch.is_current())
        };
        let lock = self
            .oauth_status_discovery_locks
            .entry(key.clone())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone();
        let _guard = lock.lock().await;
        let cached = {
            self.oauth_status_discovery_cache
                .lock()
                .await
                .get(&key)
                .filter(|snapshot| usable(snapshot))
                .cloned()
        };
        if let Some(mut snapshot) = cached {
            let publication = match &self.oauth_client_cache {
                Some(cache) => Some(cache.invalidation_barrier().read_owned().await),
                None => None,
            };
            if !self
                .oauth_status_snapshot_current(upstream, &snapshot)
                .await
            {
                snapshot.summary = None;
                snapshot.observation = super::view_models::CapabilityObservation {
                    scope: super::view_models::CapabilityObservationScope::Credential,
                    ..Default::default()
                };
                snapshot.tool_error = Some(
                    "Configuration or credentials changed during discovery; retry status."
                        .to_owned(),
                );
                return snapshot;
            }
            // The status cache controls probe frequency, never catalog authority.
            if let Some(pool) = &runtime_pool {
                let scoped = pool.cached_subject_summary(&config, Some(subject)).await;
                snapshot.summary = Some(scoped.summary);
                snapshot.observation = scoped.observation();
                snapshot.tool_error = scoped.last_error.clone();
                snapshot.error = snapshot
                    .observation
                    .resources
                    .error
                    .clone()
                    .or_else(|| snapshot.observation.prompts.error.clone());
                // An explicit successful refresh ends a cached failure's longer
                // cooldown; subsequent probes use the normal freshness window.
                self.oauth_status_discovery_cache
                    .lock()
                    .await
                    .insert(key.clone(), snapshot.clone());
            }
            drop(publication);
            if Arc::strong_count(&lock) <= 2 {
                self.oauth_status_discovery_locks.remove(&key);
            }
            return snapshot;
        }
        let lifecycle_epoch = self
            .oauth_client_cache
            .as_ref()
            .map(|cache| cache.lifecycle_epoch_for(upstream, subject));
        let started = std::time::Instant::now();
        let snapshot = if let Some(pool) = &runtime_pool {
            let warm = pool
                .cached_subject_summary(&config, Some(subject))
                .await
                .tools_known;
            let request_timeout = self.config.read().await.upstream_request_timeout();
            let discovery_timeout =
                crate::upstream::pool::upstream_discovery_timeout(&config, request_timeout);
            let fence = pool.subject_tool_observation_fence(upstream, subject).await;
            let result = tokio::time::timeout(discovery_timeout, async {
                if warm {
                    pool.reprobe_tools_for_upstream_as(&config, Some(subject), None)
                        .await
                } else {
                    pool.ensure_tools_for_upstream(&config, Some(subject), None)
                        .await
                }
            })
            .await;
            let result = match result {
                Ok(result) => result,
                Err(_) => {
                    let error = "subject tool discovery timed out";
                    // The timeout drops the RPC future before its normal error
                    // bookkeeping can run. Publish its failure canonically so
                    // passive views and cached status preserve the same result.
                    let current = OauthStatusDiscoverySnapshot {
                        config_fingerprint: fingerprint.clone(),
                        lifecycle_epoch: lifecycle_epoch.clone(),
                        pool_identity,
                        completed_at: tokio::time::Instant::now(),
                        summary: None,
                        observation: Default::default(),
                        tool_error: None,
                        error: None,
                    };
                    let recorded = self.oauth_status_snapshot_current(upstream, &current).await
                        && pool
                            .record_subject_tool_probe_failure(
                                &config,
                                subject,
                                &fence,
                                lifecycle_epoch.as_ref(),
                                error,
                            )
                            .await;
                    if recorded {
                        Err(anyhow::anyhow!(error))
                    } else {
                        Ok(false)
                    }
                }
            };
            if result.is_ok() {
                let configs = std::slice::from_ref(&config);
                let resources = async {
                    if config.proxy_resources {
                        pool.subject_scoped_resources(configs, subject).await;
                    }
                };
                let prompts = async {
                    if config.proxy_prompts {
                        pool.subject_scoped_prompts(configs, subject, &[]).await;
                    }
                };
                tokio::join!(resources, prompts);
            }
            let scoped = pool.cached_subject_summary(&config, Some(subject)).await;
            let mut observation = scoped.observation();
            let tool_error = result
                .err()
                .map(|error| labby_runtime::redact::sanitize_error_text(&error.to_string(), 512))
                .or(scoped.last_error.clone());
            if let Some(error) = &tool_error {
                observation.tools.state = super::view_models::CapabilityObservationState::Failed;
                observation.tools.error = Some(error.clone());
            }
            let error = (observation.resources.state
                == super::view_models::CapabilityObservationState::Failed
                || observation.prompts.state
                    == super::view_models::CapabilityObservationState::Failed)
                .then(|| {
                    "Optional capability discovery failed; working tools remain available."
                        .to_owned()
                });
            OauthStatusDiscoverySnapshot {
                config_fingerprint: fingerprint.clone(),
                lifecycle_epoch: lifecycle_epoch.clone(),
                pool_identity,
                completed_at: tokio::time::Instant::now(),
                summary: Some(scoped.summary),
                observation,
                tool_error,
                error,
            }
        } else {
            let (request_timeout, relay_timeout) = {
                let cfg = self.config.read().await;
                (cfg.upstream_request_timeout(), cfg.upstream_relay_timeout())
            };
            let pool = self.new_base_pool(request_timeout, relay_timeout, false);
            pool.discover_all_for_subject_ephemeral(std::slice::from_ref(&config), subject)
                .await;
            let mut observation = pool.cached_global_observation(upstream).await;
            observation.scope = super::view_models::CapabilityObservationScope::Credential;
            OauthStatusDiscoverySnapshot {
                config_fingerprint: fingerprint.clone(),
                lifecycle_epoch: lifecycle_epoch.clone(),
                pool_identity,
                completed_at: tokio::time::Instant::now(),
                summary: pool.cached_upstream_summary(upstream).await,
                observation,
                tool_error: pool.upstream_tool_last_error(upstream).await,
                error: pool.upstream_last_error(upstream).await,
            }
        };
        // Hold the credential publication barrier through cache insertion. A
        // config replacement also makes this result ineligible for reuse.
        let _publication = match &self.oauth_client_cache {
            Some(cache) => Some(cache.invalidation_barrier().read_owned().await),
            None => None,
        };
        if !self
            .oauth_status_snapshot_current(upstream, &snapshot)
            .await
        {
            return OauthStatusDiscoverySnapshot {
                summary: None,
                observation: super::view_models::CapabilityObservation {
                    scope: super::view_models::CapabilityObservationScope::Credential,
                    ..Default::default()
                },
                tool_error: Some(
                    "Configuration or credentials changed during discovery; retry status."
                        .to_owned(),
                ),
                error: None,
                ..snapshot
            };
        }
        let mut cache = self.oauth_status_discovery_cache.lock().await;
        if cache.len() >= OAUTH_STATUS_DISCOVERY_CACHE_MAX && !cache.contains_key(&key) {
            if let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, value)| value.completed_at)
                .map(|(key, _)| key.clone())
            {
                cache.remove(&oldest);
            }
        }
        cache.insert(key.clone(), snapshot.clone());
        drop(cache);
        if Arc::strong_count(&lock) <= 2 {
            self.oauth_status_discovery_locks.remove(&key);
        }
        tracing::debug!(
            service = "upstream_oauth",
            action = "status.discovery",
            upstream,
            cache_hit = false,
            elapsed_ms = started.elapsed().as_millis(),
            failed = snapshot.tool_error.is_some() || snapshot.error.is_some(),
            "upstream oauth status discovery completed"
        );
        snapshot
    }

    fn is_routable_oauth_upstream(upstream: &UpstreamConfig) -> bool {
        upstream.enabled && upstream.priority > 0.0 && upstream.oauth.is_some()
    }

    fn google_provider_upstream_names(
        config: &labby_runtime::gateway_config::GatewayConfig,
    ) -> Vec<String> {
        config
            .upstream
            .iter()
            .filter(|upstream| {
                upstream
                    .oauth
                    .as_ref()
                    .is_some_and(|oauth| oauth.credential.is_google_provider())
            })
            .map(|upstream| upstream.name.clone())
            .collect()
    }

    pub async fn oauth_upstream_configs(&self) -> Vec<UpstreamConfig> {
        self.config
            .read()
            .await
            .upstream
            .iter()
            .filter(|upstream| Self::is_routable_oauth_upstream(upstream))
            .cloned()
            .collect()
    }

    pub async fn oauth_upstream_config(&self, upstream_name: &str) -> Option<UpstreamConfig> {
        self.config
            .read()
            .await
            .upstream
            .iter()
            .find(|upstream| {
                upstream.name == upstream_name && Self::is_routable_oauth_upstream(upstream)
            })
            .cloned()
    }

    pub async fn probe_upstream_oauth(
        &self,
        url: &str,
    ) -> Result<crate::gateway::oauth::ProbeResult, ToolError> {
        self.probe_upstream_oauth_for_upstream(url, None).await
    }

    pub async fn probe_upstream_oauth_for_upstream(
        &self,
        url: &str,
        upstream_name: Option<&str>,
    ) -> Result<crate::gateway::oauth::ProbeResult, ToolError> {
        probe::run(self, url, upstream_name).await
    }

    pub fn oauth_sqlite(&self) -> Option<labby_auth::sqlite::SqliteStore> {
        self.oauth_sqlite.clone()
    }

    pub fn oauth_redirect_uri(&self) -> Option<String> {
        self.oauth_redirect_uri.as_deref().map(|s| s.to_string())
    }

    async fn invalidate_subject_oauth_runtime(
        &self,
        upstream: &str,
        subject: &str,
        reason: &'static str,
        writer_held: bool,
    ) -> OAuthSessionInvalidation {
        let oauth_barrier = self
            .oauth_client_cache
            .as_ref()
            .map(|cache| cache.invalidation_barrier());
        let _guard = match (writer_held, oauth_barrier) {
            (true, _) => None,
            (false, Some(barrier)) => Some(barrier.write_owned().await),
            (false, None) => None,
        };
        let invalidated = match self.current_pool_sync() {
            Some(pool) => {
                pool.invalidate_oauth_subject_sessions_guarded(upstream, subject, reason)
                    .await
            }
            None => {
                if let Some(cache) = &self.oauth_client_cache {
                    cache.advance_subject_epoch(upstream, subject);
                    cache.evict_subject(upstream, subject);
                }
                OAuthSessionInvalidation::default()
            }
        };
        tracing::info!(
            service = "upstream_oauth",
            action = "session.invalidate",
            upstream,
            reason,
            generic_connections = invalidated.generic_connections,
            subject_connections = invalidated.subject_connections,
            relay_connections = invalidated.relay_connections,
            task_routes = invalidated.task_routes,
            invalidated_total = invalidated.total(),
            "upstream OAuth subject runtime invalidated"
        );
        invalidated
    }

    async fn invalidate_shared_oauth_runtime(
        &self,
        upstream: &str,
        reason: &'static str,
        writer_held: bool,
    ) -> OAuthSessionInvalidation {
        let config = self.config.read().await;
        let shared_upstreams = Self::google_provider_upstream_names(&config);
        drop(config);
        let oauth_barrier = self
            .oauth_client_cache
            .as_ref()
            .map(|cache| cache.invalidation_barrier());
        let _guard = match (writer_held, oauth_barrier) {
            (true, _) => None,
            (false, Some(barrier)) => Some(barrier.write_owned().await),
            (false, None) => None,
        };
        let invalidated = match self.current_pool_sync() {
            Some(pool) => {
                pool.invalidate_oauth_upstream_sessions_guarded(&shared_upstreams, reason)
                    .await
            }
            None => {
                if let Some(cache) = &self.oauth_client_cache {
                    for name in &shared_upstreams {
                        cache.advance_upstream_epoch(name);
                        cache.evict_upstream(name);
                    }
                }
                OAuthSessionInvalidation::default()
            }
        };
        tracing::info!(
            service = "upstream_oauth",
            action = "session.invalidate",
            upstream,
            reason,
            affected_upstreams = shared_upstreams.len(),
            generic_connections = invalidated.generic_connections,
            subject_connections = invalidated.subject_connections,
            relay_connections = invalidated.relay_connections,
            task_routes = invalidated.task_routes,
            invalidated_total = invalidated.total(),
            "shared upstream OAuth runtime invalidated"
        );
        invalidated
    }

    /// Fence every shared-Google upstream runtime for one revoked subject.
    ///
    /// The caller must durably revoke the provider credential first. This
    /// method then holds the shared lifecycle barrier while evicting the OAuth
    /// client cache and closing subject, generic, relay, and task-retained
    /// peers, so a successful administrative revocation cannot republish a
    /// client built from the old credential.
    pub async fn google_provider_lifecycle_write_guard(
        &self,
    ) -> Option<tokio::sync::OwnedRwLockWriteGuard<()>> {
        let shared_upstreams = Self::google_provider_upstream_names(&*self.config.read().await);
        match &self.oauth_client_cache {
            Some(cache) => {
                let guard = cache.invalidation_barrier().write_owned().await;
                for upstream in shared_upstreams {
                    cache.advance_upstream_epoch(&upstream);
                }
                Some(guard)
            }
            None => None,
        }
    }

    /// Drain one subject while the caller holds the lifecycle write barrier.
    pub async fn invalidate_google_provider_subject_runtime_guarded(
        &self,
        subject: &str,
        reason: &'static str,
    ) -> OAuthSessionInvalidation {
        let shared_upstreams = {
            let config = self.config.read().await;
            Self::google_provider_upstream_names(&config)
        };
        let mut total = OAuthSessionInvalidation::default();
        if let Some(pool) = self.current_pool_sync() {
            for upstream in &shared_upstreams {
                let invalidated = pool
                    .invalidate_oauth_subject_sessions_guarded(upstream, subject, reason)
                    .await;
                total.generic_connections += invalidated.generic_connections;
                total.subject_connections += invalidated.subject_connections;
                total.relay_connections += invalidated.relay_connections;
                total.task_routes += invalidated.task_routes;
                total.task_route_storage_failed |= invalidated.task_route_storage_failed;
            }
        } else if let Some(cache) = &self.oauth_client_cache {
            for upstream in &shared_upstreams {
                cache.advance_subject_epoch(upstream, subject);
                cache.evict_subject(upstream, subject);
            }
        }
        tracing::info!(
            service = "upstream_oauth",
            action = "allowlist_subject.invalidate",
            reason,
            affected_upstreams = shared_upstreams.len(),
            generic_connections = total.generic_connections,
            subject_connections = total.subject_connections,
            relay_connections = total.relay_connections,
            task_routes = total.task_routes,
            invalidated_total = total.total(),
            "allowlist subject OAuth runtime invalidated"
        );
        total
    }

    /// Look up the `UpstreamOauthManager` for `upstream` and return it, or
    /// emit a structured warning and return a `not_found` error.
    ///
    /// This is the single shared preamble used by `begin_upstream_authorization`,
    /// `complete_upstream_authorization_callback`, `upstream_oauth_status`, and
    /// `clear_upstream_credentials`. Extracted to avoid repeating the same 12-line
    /// pattern four times (Q-M5).
    fn require_oauth_manager(
        &self,
        upstream: &str,
        action: &'static str,
    ) -> Result<UpstreamOauthManager, ToolError> {
        self.upstream_oauth_manager(upstream).ok_or_else(|| {
            tracing::warn!(
                service = "upstream_oauth",
                action,
                upstream,
                kind = "not_found",
                "upstream oauth {action}: upstream not found or has no oauth config"
            );
            ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: format!("upstream '{upstream}' not found or has no oauth config"),
            }
        })
    }

    pub async fn begin_upstream_authorization(
        &self,
        upstream: &str,
        subject: &str,
    ) -> Result<BeginAuthorization, ToolError> {
        let started = std::time::Instant::now();
        let manager = self.require_oauth_manager(upstream, "start")?;
        if subject != crate::gateway::SHARED_GATEWAY_OAUTH_SUBJECT
            && manager.credential_source_label() == "google_provider"
        {
            return Err(ToolError::Forbidden {
                message: "Central provider credentials require shared operator authorization"
                    .into(),
                required_scopes: vec!["lab:admin".into()],
            });
        }

        let result = manager.begin_authorization(subject).await.map_err(|e| {
            tracing::warn!(
                service = "upstream_oauth",
                action = "start",
                upstream,
                kind = e.kind(),
                elapsed_ms = started.elapsed().as_millis(),
                "upstream oauth start: begin authorization failed"
            );
            tool_error_from_oauth(e)
        })?;

        tracing::info!(
            service = "upstream_oauth",
            action = "start",
            upstream,
            elapsed_ms = started.elapsed().as_millis(),
            "upstream oauth start: authorization URL generated"
        );
        Ok(result)
    }

    pub async fn complete_upstream_authorization_callback(
        &self,
        upstream: &str,
        subject: &str,
        code: &str,
        state: &str,
    ) -> Result<(), ToolError> {
        self.complete_upstream_authorization_callback_with_issuer(
            upstream, subject, code, state, None,
        )
        .await
    }

    pub async fn complete_upstream_authorization_callback_with_issuer(
        &self,
        upstream: &str,
        subject: &str,
        code: &str,
        state: &str,
        issuer: Option<&str>,
    ) -> Result<(), ToolError> {
        let started = std::time::Instant::now();
        let manager = self.require_oauth_manager(upstream, "callback")?;
        if subject != crate::gateway::SHARED_GATEWAY_OAUTH_SUBJECT
            && manager.credential_source_label() == "google_provider"
        {
            return Err(ToolError::Forbidden {
                message: "Central provider credentials require shared operator authorization"
                    .into(),
                required_scopes: vec!["lab:admin".into()],
            });
        }

        let lifecycle = self.clone();
        let target = upstream.to_owned();
        let owner = subject.to_owned();
        let shared = manager.credential_source_label() == "google_provider";
        let callback_manager = manager.clone();
        let callback_state = state.to_owned();
        // A sign-out while the code is exchanged must not be undone by the save.
        let started_epoch = self
            .oauth_client_cache
            .as_ref()
            .map(|cache| cache.lifecycle_epoch_for(upstream, subject));
        let fence: labby_auth::upstream::manager::CredentialSaveFence = Arc::new(move |validate| {
            let lifecycle = lifecycle.clone();
            let target = target.clone();
            let owner = owner.clone();
            let callback_manager = callback_manager.clone();
            let callback_state = callback_state.clone();
            let started_epoch = started_epoch.clone();
            Box::pin(async move {
                let guard = match &lifecycle.oauth_client_cache {
                    Some(cache) => Some(cache.invalidation_barrier().write_owned().await),
                    None => None,
                };
                if started_epoch.is_some_and(|epoch| !epoch.is_current()) {
                    return Err(rmcp::transport::auth::AuthError::InternalError(
                        "this sign-in was ended or replaced before it completed: start it again"
                            .into(),
                    ));
                }
                // Identity is already validated. Recheck credential epoch and
                // generation under the lifecycle writer before retiring routes,
                // retaining its provider lock through credential publication.
                let credential_guard = validate.await?;
                let remaining =
                    callback_manager.scope_challenge_transfer_for_callback(&owner, &callback_state);
                let sessions = if shared {
                    lifecycle
                        .invalidate_shared_oauth_runtime(
                            &target,
                            "oauth.google_provider.replace",
                            true,
                        )
                        .await
                } else {
                    lifecycle
                        .invalidate_subject_oauth_runtime(
                            &target,
                            &owner,
                            "oauth.credentials.replace",
                            true,
                        )
                        .await
                };
                sessions.ensure_task_routes_durable().map_err(|_| {
                    rmcp::transport::auth::AuthError::InternalError(
                        "task route revocation persistence failed".into(),
                    )
                })?;
                if let (Some(remaining), Some(cache)) = (remaining, &lifecycle.oauth_client_cache) {
                    callback_manager.rebind_scope_challenge_after_callback(
                        remaining,
                        cache.lifecycle_epoch_for(&target, &owner),
                    );
                }
                let held: Box<dyn Send> = Box::new((guard, credential_guard));
                Ok(held)
            })
        });
        manager
            .complete_authorization_callback_with_fence(subject, code, state, issuer, Some(fence))
            .await
            .map_err(|e| {
                tracing::warn!(
                    service = "upstream_oauth",
                    action = "callback",
                    upstream,
                    kind = e.kind(),
                    elapsed_ms = started.elapsed().as_millis(),
                    "upstream oauth callback: token exchange failed"
                );
                tool_error_from_oauth(e)
            })?;
        self.invalidate_oauth_status_discovery(
            upstream,
            (manager.credential_source_label() != "google_provider").then_some(subject),
        )
        .await;

        tracing::info!(
            service = "upstream_oauth",
            action = "callback",
            upstream,
            elapsed_ms = started.elapsed().as_millis(),
            "upstream oauth callback: tokens stored"
        );

        if let Some(oauth_config) = manager.upstream_config().oauth.clone() {
            let _mutation_guard = self.acquire_config_mutation().await?;
            let mut cfg = self.load_config_for_mutation().await?;
            let Some(existing) = cfg.upstream.iter_mut().find(|u| u.name == upstream) else {
                tracing::debug!(
                    service = "upstream_oauth",
                    action = "callback",
                    upstream = %upstream,
                    "upstream oauth callback: no matching gateway in config; skipping oauth persistence"
                );
                return Ok(());
            };
            if existing.oauth.is_none() {
                tracing::info!(
                    service = "upstream_oauth",
                    action = "callback",
                    upstream = %upstream,
                    "upstream oauth callback: persisting oauth config for probe-created manager"
                );
                existing.oauth = Some(oauth_config);
                self.persist_config_owned(_mutation_guard, cfg).await?;
            }
        }

        Ok(())
    }

    pub async fn upstream_oauth_status(
        &self,
        upstream: &str,
        subject: &str,
    ) -> Result<UpstreamOauthStatusView, ToolError> {
        // Snapshot authority before manager lookup or any asynchronous status
        // work. A later configuration reload cannot lend its epoch to an old
        // manager that was already retained by this request.
        let refresh_policy = self.oauth_client_cache.as_ref().map(|cache| {
            (
                cache.clone(),
                cache.invalidation_barrier(),
                cache.lifecycle_epoch_for(upstream, subject),
            )
        });
        let started = std::time::Instant::now();
        let manager = self.require_oauth_manager(upstream, "status")?;
        let credential_source = manager.credential_source_label().to_string();
        let google_credential_broker =
            manager
                .google_credential_broker_status()
                .await
                .map_err(|error| {
                    tracing::warn!(
                        service = "upstream_oauth",
                        action = "status",
                        upstream,
                        kind = error.kind(),
                        elapsed_ms = started.elapsed().as_millis(),
                        "upstream oauth status: Google credential broker lookup failed"
                    );
                    tool_error_from_oauth(error)
                })?;
        let scope_upgrade_required = !manager.required_scope_upgrade(subject).is_empty()
            || google_credential_broker
                .as_ref()
                .is_some_and(|status| !status.missing_scopes.is_empty());

        let mut row = manager.credential_row(subject).await.map_err(|e| {
            tracing::warn!(
                service = "upstream_oauth",
                action = "status",
                upstream,
                kind = e.kind(),
                elapsed_ms = started.elapsed().as_millis(),
                "upstream oauth status: credential lookup failed"
            );
            tool_error_from_oauth(e)
        })?;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let mut refresh_attempted = false;
        let mut refreshed = false;
        let mut refresh_error_kind =
            scope_upgrade_required.then(|| "oauth_scope_upgrade_required".to_string());
        let mut refresh_error = scope_upgrade_required.then(|| {
            "the upstream requires additional permissions; start authorization to review and approve them"
                .to_string()
        });

        if !scope_upgrade_required
            && row
                .as_ref()
                .is_some_and(|row| row.access_token_expires_at - now <= 300)
        {
            refresh_attempted = true;
            let refresh_manager = match &refresh_policy {
                Some((cache, barrier, epoch)) => manager
                    .clone()
                    .with_grant_publication_policy(Arc::clone(barrier), epoch.clone())
                    .with_refresh_rejection_handler(
                        cache
                            .refresh_rejection_handler(manager.upstream_config(), subject)
                            .await
                            .map_err(tool_error_from_oauth)?,
                    ),
                None => manager.clone(),
            };
            match refresh_manager.refresh_auth_client_if_due(subject).await {
                Ok(did_refresh) => {
                    refreshed = did_refresh;
                    if did_refresh {
                        self.invalidate_oauth_status_discovery(upstream, Some(subject))
                            .await;
                        self.invalidate_subject_oauth_runtime(
                            upstream,
                            subject,
                            "oauth.credentials.refresh",
                            false,
                        )
                        .await;
                        // Fire-and-forget: rediscovery is a full reload that can
                        // outlive this request future's deadline; the detached
                        // task applies (and logs) on its own.
                        if let Err(error) = self
                            .reload_with_origin_detached(
                                Some("upstream-oauth.status.refresh"),
                                None,
                                std::time::Duration::ZERO,
                            )
                            .await
                        {
                            tracing::warn!(
                                service = "upstream_oauth",
                                action = "status",
                                upstream,
                                subject,
                                kind = error.kind(),
                                elapsed_ms = started.elapsed().as_millis(),
                                "upstream oauth status: refreshed token but gateway rediscovery failed"
                            );
                        }
                    }
                    row = manager.credential_row(subject).await.map_err(|e| {
                        tracing::warn!(
                            service = "upstream_oauth",
                            action = "status",
                            upstream,
                            kind = e.kind(),
                            elapsed_ms = started.elapsed().as_millis(),
                            "upstream oauth status: credential lookup after refresh failed"
                        );
                        tool_error_from_oauth(e)
                    })?;
                }
                Err(error) => {
                    refresh_error_kind = Some(error.kind().to_string());
                    refresh_error = Some(error.to_string());
                    tracing::warn!(
                        service = "upstream_oauth",
                        action = "status",
                        upstream,
                        subject,
                        kind = error.kind(),
                        elapsed_ms = started.elapsed().as_millis(),
                        "upstream oauth status: proactive refresh failed"
                    );
                    row = manager.credential_row(subject).await.map_err(|error| {
                        tracing::warn!(
                            service = "upstream_oauth",
                            action = "status",
                            upstream,
                            kind = error.kind(),
                            elapsed_ms = started.elapsed().as_millis(),
                            "upstream oauth status: credential lookup after refresh rejection failed"
                        );
                        tool_error_from_oauth(error)
                    })?;
                }
            }
        }

        // The refresh callback only queues successful credential invalidations.
        // Drain outside all publication readers before returning status.
        if let Some(pool) = self.current_pool_sync() {
            pool.drain_oauth_client_capacity_evictions().await;
        }

        let (access_token_expires_at, seconds_until_expiry, refresh_token_present) = row
            .as_ref()
            .map(|row| {
                (
                    Some(row.access_token_expires_at),
                    Some(row.access_token_expires_at - now),
                    row.refresh_token_present,
                )
            })
            .unwrap_or((None, None, false));
        let expires_within_5m = seconds_until_expiry.is_some_and(|seconds| seconds <= 300);
        let mut state = if scope_upgrade_required {
            UpstreamOauthConnectionState::ScopeUpgradeRequired
        } else {
            match (
                row.is_some(),
                refresh_error_kind.is_some(),
                seconds_until_expiry,
            ) {
                (false, _, _) => UpstreamOauthConnectionState::Disconnected,
                (true, true, _) => UpstreamOauthConnectionState::RefreshFailed,
                (true, false, Some(seconds)) if seconds <= 0 => {
                    UpstreamOauthConnectionState::Expired
                }
                (true, false, Some(seconds)) if seconds <= 300 => {
                    UpstreamOauthConnectionState::Expiring
                }
                (true, false, _) => UpstreamOauthConnectionState::Connected,
            }
        };
        let mut authenticated = matches!(
            state,
            UpstreamOauthConnectionState::Connected | UpstreamOauthConnectionState::Expiring
        );
        let mut discovery_checked = false;
        let mut discovered_tool_count = 0;
        let mut exposed_tool_count = 0;
        let mut discovery_error = None;
        let mut capability_observation = super::view_models::CapabilityObservation {
            scope: super::view_models::CapabilityObservationScope::Credential,
            ..Default::default()
        };

        if authenticated {
            discovery_checked = true;
            let upstream_config = manager.upstream_config().clone();
            let discovery = self
                .oauth_status_discovery(upstream, subject, upstream_config)
                .await;
            capability_observation = discovery.observation;
            if let Some(summary) = discovery.summary {
                discovered_tool_count = summary.discovered_tool_count;
                exposed_tool_count = summary.exposed_tool_count;
            }
            // Only a TOOL discovery failure marks the upstream as failed —
            // tool routing is gated solely on tool health (see
            // `UpstreamPool::healthy_tools`). A resources/prompts capability
            // probe that errors (e.g. an upstream whose endpoint returns HTTP
            // 400 for `resources/list` instead of a clean "unsupported" reply)
            // must NOT hide tools that discovered fine; surface it as a
            // non-fatal diagnostic and keep the connection authenticated.
            if let Some(error) = discovery.tool_error {
                discovery_error = Some(error);
                state = UpstreamOauthConnectionState::DiscoveryFailed;
            } else if let Some(error) = discovery.error {
                discovery_error = Some(error);
            }
        }
        // Authentication comes from credential validity; a failed catalog walk
        // does not invalidate those credentials or close the live transport.

        tracing::debug!(
            service = "upstream_oauth",
            action = "status",
            upstream,
            authenticated,
            expires_within_5m,
            refresh_attempted,
            refreshed,
            discovery_checked,
            discovered_tool_count,
            exposed_tool_count,
            state = ?state,
            elapsed_ms = started.elapsed().as_millis(),
            "upstream oauth status: checked"
        );
        let mut required_scopes = manager.required_scope_upgrade(subject);
        if let Some(broker) = &google_credential_broker {
            required_scopes.extend(broker.missing_scopes.iter().cloned());
        }
        required_scopes.sort();
        required_scopes.dedup();
        if !required_scopes.is_empty() {
            state = UpstreamOauthConnectionState::ScopeUpgradeRequired;
            authenticated = false;
            refresh_error_kind = Some("oauth_scope_upgrade_required".to_string());
            refresh_error = Some("The upstream requires additional permissions. Start authorization to review and approve them; the original request was not replayed.".to_string());
        }
        Ok(UpstreamOauthStatusView {
            capability_observation: Some(capability_observation),
            authenticated,
            upstream: upstream.to_string(),
            credential_source,
            authorization_mode: manager.authorization_mode_label().to_string(),
            required_scopes,
            google_credential_broker,
            expires_within_5m,
            state,
            access_token_expires_at,
            seconds_until_expiry,
            refresh_token_present,
            refresh_attempted,
            refreshed,
            refresh_error_kind,
            refresh_error,
            discovery_checked,
            discovered_tool_count,
            exposed_tool_count,
            discovery_error,
        })
    }

    pub async fn revoke_google_provider_credential(
        &self,
        upstream: &str,
    ) -> Result<labby_auth::types::GoogleProviderInvalidation, ToolError> {
        let admitted_manager = self.require_oauth_manager(upstream, "google_revoke")?;
        validate_google_credential_source(&admitted_manager)?;
        let manager = self.clone();
        let upstream = upstream.to_string();
        // Authorized deletion and mandatory cleanup outlive the caller future.
        tokio::spawn(async move {
            manager
                .revoke_google_provider_credential_owned(&upstream)
                .await
        })
        .await
        .map_err(|error| {
            ToolError::internal_message(format!(
                "Google provider credential revoke task failed: {error}"
            ))
        })?
    }

    async fn revoke_google_provider_credential_owned(
        &self,
        upstream: &str,
    ) -> Result<labby_auth::types::GoogleProviderInvalidation, ToolError> {
        let started = std::time::Instant::now();
        let manager = self.require_oauth_manager(upstream, "google_revoke")?;
        // Reconciliation can replace the manager after outer admission. Check
        // this immutable manager config again before crossing the writer.
        validate_google_credential_source(&manager)?;
        let shared_upstreams = Self::google_provider_upstream_names(&*self.config.read().await);
        let lifecycle_guard = match &self.oauth_client_cache {
            Some(cache) => {
                let guard = cache.invalidation_barrier().write_owned().await;
                for name in &shared_upstreams {
                    cache.advance_upstream_epoch(name);
                }
                Some(guard)
            }
            None => None,
        };
        let sessions = self
            .invalidate_shared_oauth_runtime(upstream, "oauth.google_provider.revoke", true)
            .await;
        sessions
            .ensure_task_routes_durable()
            .map_err(ToolError::internal_message)?;
        let revoke_result = manager
            .revoke_shared_google_credential()
            .await
            .map_err(|error| {
                tracing::warn!(
                    service = "upstream_oauth",
                    action = "google_revoke",
                    upstream,
                    kind = error.kind(),
                    elapsed_ms = started.elapsed().as_millis(),
                    "Google provider credential revoke failed"
                );
                tool_error_from_oauth(error)
            });
        // SQLite revocation is atomic, but the caller cannot safely infer the
        // durable outcome of an error after entering the lifecycle barrier.
        // Match clear's conservative cleanup boundary even on a failed attempt.
        self.invalidate_oauth_status_discovery(upstream, None).await;
        for shared_upstream in &shared_upstreams {
            if shared_upstream != upstream {
                self.invalidate_oauth_status_discovery(shared_upstream, None)
                    .await;
            }
        }
        drop(lifecycle_guard);
        sessions
            .ensure_task_routes_durable()
            .map_err(ToolError::internal_message)?;
        let invalidation = revoke_result?;
        tracing::info!(
            service = "upstream_oauth",
            action = "google_revoke",
            upstream,
            invalidated = invalidation.invalidated,
            revoked_refresh_tokens = invalidation.revoked_refresh_tokens,
            revoked_authorization_codes = invalidation.revoked_authorization_codes,
            subject_connections = sessions.subject_connections,
            generic_connections = sessions.generic_connections,
            relay_connections = sessions.relay_connections,
            task_routes = sessions.task_routes,
            invalidated_sessions = sessions.total(),
            elapsed_ms = started.elapsed().as_millis(),
            "Google provider credential revoked and OAuth client cache evicted"
        );
        Ok(invalidation)
    }

    pub async fn clear_upstream_credentials(
        &self,
        upstream: &str,
        subject: &str,
    ) -> Result<(), ToolError> {
        // Once the authorized operation starts, caller cancellation must not
        // strand a committed database delete ahead of mandatory live cleanup.
        self.require_oauth_manager(upstream, "clear")?;
        let manager = self.clone();
        let upstream = upstream.to_string();
        let subject = subject.to_string();
        tokio::spawn(async move {
            manager
                .clear_upstream_credentials_owned(&upstream, &subject)
                .await
        })
        .await
        .map_err(|error| {
            ToolError::internal_message(format!("upstream OAuth clear task failed: {error}"))
        })?
    }

    async fn clear_upstream_credentials_owned(
        &self,
        upstream: &str,
        subject: &str,
    ) -> Result<(), ToolError> {
        let started = std::time::Instant::now();
        let manager = self.require_oauth_manager(upstream, "clear")?;
        let lifecycle_guard = match &self.oauth_client_cache {
            Some(cache) => {
                let guard = cache.invalidation_barrier().write_owned().await;
                cache.advance_subject_epoch(upstream, subject);
                Some(guard)
            }
            None => None,
        };

        let sessions = self
            .invalidate_subject_oauth_runtime(upstream, subject, "oauth.credentials.clear", true)
            .await;
        sessions
            .ensure_task_routes_durable()
            .map_err(ToolError::internal_message)?;
        let clear_result = manager.clear_credentials(subject).await;
        // Invalidation is deliberately unconditional once a clear attempt has
        // crossed the lifecycle barrier. Even if persistence reports a partial
        // or uncertain failure, no already-built client/session may continue
        // using authority that might have been deleted.
        self.invalidate_oauth_status_discovery(upstream, Some(subject))
            .await;

        drop(lifecycle_guard);
        sessions
            .ensure_task_routes_durable()
            .map_err(ToolError::internal_message)?;
        if let Err(error) = clear_result {
            tracing::warn!(
                service = "upstream_oauth",
                action = "clear",
                upstream,
                kind = error.kind(),
                invalidated_sessions = sessions.total(),
                elapsed_ms = started.elapsed().as_millis(),
                "upstream oauth clear: persistence failed; live clients were invalidated defensively"
            );
            return Err(tool_error_from_oauth(error));
        }
        tracing::info!(
            service = "upstream_oauth",
            action = "clear",
            upstream,
            subject_connections = sessions.subject_connections,
            generic_connections = sessions.generic_connections,
            relay_connections = sessions.relay_connections,
            task_routes = sessions.task_routes,
            invalidated_sessions = sessions.total(),
            elapsed_ms = started.elapsed().as_millis(),
            "upstream oauth clear: credentials cleared and client cache evicted"
        );
        Ok(())
    }
}

/// Unwrapped OAuth runtime resources, borrowed from `GatewayManager`.
///
/// Extracted by `require_oauth_runtime` and passed to probe helpers so they
/// don't have to repeat the 4-tuple `Option` destructuring themselves.
pub(super) struct OauthRuntime<'a> {
    pub managers: &'a dashmap::DashMap<String, UpstreamOauthManager>,
    pub sqlite: &'a labby_auth::sqlite::SqliteStore,
    pub key: &'a EncryptionKey,
    pub redirect_uri: &'a Arc<String>,
}

impl GatewayManager {
    /// Return the OAuth runtime resources, or a structured `not_configured` error.
    ///
    /// Centralises the 4-tuple match used inside `probe_upstream_oauth_for_upstream`
    /// so callers don't need to handle the wildcard arm inline.
    pub(super) fn require_oauth_runtime(&self) -> Result<OauthRuntime<'_>, ToolError> {
        match (
            self.upstream_oauth_managers.as_deref(),
            self.oauth_sqlite.as_ref(),
            self.oauth_key.as_ref(),
            self.oauth_redirect_uri.as_ref(),
        ) {
            (Some(managers), Some(sqlite), Some(key), Some(redirect_uri)) => Ok(OauthRuntime {
                managers,
                sqlite,
                key,
                redirect_uri,
            }),
            _ => {
                tracing::warn!(
                    service = "upstream_oauth",
                    action = "probe",
                    kind = "not_configured",
                    "upstream oauth probe: oauth resources not configured (LABBY_PUBLIC_URL + LABBY_OAUTH_ENCRYPTION_KEY required)"
                );
                Err(ToolError::Sdk {
                    sdk_kind: "not_configured".to_string(),
                    message: "upstream OAuth requires LABBY_PUBLIC_URL (https) and LABBY_OAUTH_ENCRYPTION_KEY to be set".to_string(),
                })
            }
        }
    }
}

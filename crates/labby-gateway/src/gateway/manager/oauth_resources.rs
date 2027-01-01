//! Upstream OAuth resource/token management: manager-map reconciliation on
//! reload, client-cache eviction, and authorization polling.

use std::collections::{BTreeMap, HashSet};

use labby_auth::upstream::cache::OauthClientCache;
use labby_auth::upstream::manager::UpstreamOauthManager;
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};

use super::GatewayManager;

/// Refuse a duration that cannot be represented by the existing monotonic clock.
fn checked_authorization_deadline(
    now: tokio::time::Instant,
    timeout: std::time::Duration,
) -> Result<tokio::time::Instant, ToolError> {
    now.checked_add(timeout).ok_or_else(|| ToolError::Sdk {
        sdk_kind: "invalid_param".to_string(),
        message: "authorization timeout is too large".to_string(),
    })
}

#[cfg(test)]
#[path = "oauth_resources/deadline_tests.rs"]
mod deadline_tests;

impl GatewayManager {
    /// Poll `gateway.oauth.status` until the given upstream is authenticated
    /// for `subject`, or until `timeout` elapses (Q-H3).
    ///
    /// Returns `true` when authenticated within the deadline, `false` on
    /// timeout.  Any status-check error is propagated.
    ///
    /// Moving this poll loop from `cli/gateway.rs` into shared dispatch means
    /// every surface (CLI, API, MCP) shares the same orchestration logic.
    pub async fn await_upstream_authorization(
        &self,
        upstream: &str,
        subject: &str,
        timeout: std::time::Duration,
    ) -> Result<bool, ToolError> {
        use tokio::time::{Instant, sleep};
        let deadline = checked_authorization_deadline(Instant::now(), timeout)?;
        loop {
            let status = crate::gateway::oauth::status(self, upstream, subject).await?;
            if status.authenticated {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            sleep(std::time::Duration::from_secs(1)).await;
        }
    }

    /// Make the sign-in managers fit `cfg`, which replaces `before`.
    pub(super) fn reconcile_upstream_oauth_managers(
        &self,
        before: &GatewayConfig,
        cfg: &GatewayConfig,
    ) {
        // A first sign-in is under way for an upstream that declares no `oauth`
        // until its callback writes it. Another change to the configuration must
        // not end it; taking `oauth` out of the configuration must.
        let signing_in = |name: &str, manager: &UpstreamOauthManager| {
            let was_declared = before
                .upstream
                .iter()
                .any(|upstream| upstream.name == name && upstream.oauth.is_some());
            !was_declared
                && cfg.upstream.iter().any(|upstream| {
                    upstream.name == name && upstream.url == manager.upstream_config().url
                })
        };
        let oauth_upstreams: BTreeMap<&str, &UpstreamConfig> = cfg
            .upstream
            .iter()
            .filter(|upstream| upstream.oauth.is_some())
            .map(|upstream| (upstream.name.as_str(), upstream))
            .collect();

        // Unconditionally evict cache entries for OAuth upstreams that are no
        // longer in config.  This must run even when upstream_oauth_managers is
        // not initialised — the cache is independent of the manager map.
        if let Some(cache) = &self.oauth_client_cache {
            let known: HashSet<&str> = oauth_upstreams.keys().copied().collect();
            cache.evict_upstreams_not_in(&known);
        }

        let Some(managers) = self.upstream_oauth_managers.as_ref() else {
            return;
        };

        let removed: Vec<String> = managers
            .iter()
            .filter_map(|entry| {
                let name = entry.key().as_str();
                let gone = !oauth_upstreams.contains_key(name) && !signing_in(name, entry.value());
                gone.then(|| entry.key().clone())
            })
            .collect();
        for name in removed {
            managers.remove(&name);
            self.evict_upstream_clients(&name);
            tracing::info!(
                upstream = %name,
                "removed upstream oauth manager during gateway reload"
            );
        }

        if oauth_upstreams.is_empty() {
            return;
        }

        let (Some(sqlite), Some(key), Some(redirect_uri)) = (
            self.oauth_sqlite.as_ref(),
            self.oauth_key.as_ref(),
            self.oauth_redirect_uri.as_ref(),
        ) else {
            for name in oauth_upstreams.keys() {
                if !managers.contains_key(*name) {
                    tracing::warn!(
                        upstream = name,
                        "new oauth upstream added via reload but oauth runtime resources are not configured"
                    );
                }
            }
            return;
        };

        for (name, upstream) in oauth_upstreams {
            // Same predicate as connect-time scope binding, so a retained
            // manager is always one the connection path accepts.
            let should_replace = managers
                .get(name)
                .is_none_or(|existing| !existing.serves_oauth_authority(upstream));
            if !should_replace {
                continue;
            }

            if managers.remove(name).is_some() {
                self.evict_upstream_clients(name);
                tracing::info!(
                    upstream = name,
                    "replaced stale upstream oauth manager during gateway reload"
                );
            } else {
                tracing::info!(
                    upstream = name,
                    "registered new upstream oauth manager during gateway reload"
                );
            }

            managers.insert(
                name.to_string(),
                UpstreamOauthManager::new(
                    sqlite.clone(),
                    key.clone(),
                    upstream.clone(),
                    redirect_uri.as_ref().clone(),
                ),
            );
        }
    }

    // Called only from `#[cfg(test)]` blocks in `cli/gateway.rs`.  Kept on the
    // public surface for API symmetry with the other OAuth resource getters;
    // the allow is intentional — removing it would require adding cfg(test) to
    // a method that conceptually belongs on the production type.
    #[allow(dead_code)]
    #[must_use]
    pub fn oauth_client_cache(&self) -> Option<OauthClientCache> {
        self.oauth_client_cache.clone()
    }

    /// Probe `url` for OAuth support via RFC 8414 AS metadata discovery.
    ///
    /// On success, registers a transient `UpstreamOauthManager` (Dynamic strategy)
    /// keyed by the URL hostname so subsequent `begin_upstream_authorization` calls
    /// work without requiring a static config entry.
    /// Returns the upstream OAuth SQLite store, if configured.
    /// Returns the upstream OAuth callback redirect URI, if configured.
    ///
    /// Used by the `/.well-known/oauth-client` endpoint to build the client
    /// metadata document served to CIMD-supporting authorization servers.
    pub fn upstream_oauth_manager(&self, upstream: &str) -> Option<UpstreamOauthManager> {
        self.upstream_oauth_managers
            .as_ref()
            .and_then(|managers| managers.get(upstream).map(|entry| entry.clone()))
    }

    /// Select a caller's OAuth manager with the same publication and rejection
    /// policy used by pooled MCP connections. Capture authority before lookup.
    pub async fn upstream_oauth_manager_for_subject(
        &self,
        upstream: &str,
        subject: &str,
    ) -> Result<Option<UpstreamOauthManager>, ToolError> {
        let publication = self.oauth_client_cache.as_ref().map(|cache| {
            (
                cache.invalidation_barrier(),
                cache.lifecycle_epoch_for(upstream, subject),
            )
        });
        let Some(mut manager) = self.upstream_oauth_manager(upstream) else {
            return Ok(None);
        };
        if let Some(cache) = &self.oauth_client_cache {
            let rejection = cache
                .refresh_rejection_handler(manager.upstream_config(), subject)
                .await
                .map_err(crate::gateway::oauth_lifecycle::tool_error_from_oauth)?;
            manager = manager.with_refresh_rejection_handler(rejection);
        }
        if let Some((barrier, epoch)) = publication {
            manager = manager.with_grant_publication_policy(barrier, epoch);
        }
        Ok(Some(manager))
    }

    pub fn evict_upstream_clients(&self, upstream: &str) {
        if let Some(cache) = &self.oauth_client_cache {
            cache.evict_upstream(upstream);
        }
    }
}

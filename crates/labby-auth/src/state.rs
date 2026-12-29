use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use tokio::sync::Mutex;
#[cfg(feature = "http-axum")]
use tokio::sync::Semaphore;
use tracing::{debug, info, warn};
use url::Url;

#[cfg(feature = "http-axum")]
use crate::authelia::AutheliaProvider;
use crate::config::{AuthConfig, AuthMode};
use crate::error::AuthError;
use crate::google::GoogleProvider;
use crate::jwt::SigningKeys;
use crate::oauth_provider::{InboundProvider, InboundProviderRuntime};
use crate::resource_registry::ResourceRegistry;
use crate::sqlite::SqliteStore;
#[cfg(feature = "http-axum")]
use crate::types::RegisteredClient;

const RATE_LIMIT_RETRY_AFTER_MS: u64 = 60_000;
const RATE_LIMIT_MAX_IP_BUCKETS: usize = 4_096;
const RATE_LIMIT_IDLE_TTL_SECS: u64 = 10 * 60;
/// Bound concurrent untrusted metadata fetches while per-document locks
/// coalesce duplicate requests without serializing independent documents.
#[cfg(feature = "http-axum")]
const REMOTE_FETCH_MAX_CONCURRENT: usize = 16;
const EXPIRED_RECORD_CLEANUP_INTERVAL: Duration = Duration::from_mins(5);
const EXPIRED_RECORD_CLEANUP_BATCH: u32 = 256;
const EXPIRED_RECORD_CLEANUP_MAX_BATCHES: u32 = 16;

#[cfg(feature = "upstream-oauth-rmcp")]
type CleanupSource = Arc<dyn labby_runtime::RuntimeDrainSource>;
#[cfg(not(feature = "upstream-oauth-rmcp"))]
type CleanupSource = Arc<()>;
#[cfg(feature = "upstream-oauth-rmcp")]
type CleanupLease = Arc<dyn labby_runtime::RuntimeDrainLease>;
#[cfg(not(feature = "upstream-oauth-rmcp"))]
type CleanupLease = Arc<()>;

enum CleanupJoin {
    Running(tokio::task::JoinHandle<()>),
    Settled(bool),
}

struct CleanupTask {
    stop: tokio::sync::watch::Sender<bool>,
    join: Arc<tokio::sync::Mutex<CleanupJoin>>,
}

impl Drop for CleanupTask {
    fn drop(&mut self) {
        // Never abort an admitted SQLite batch. The explicit hosted owner
        // joins through actual exit; ordinary Drop still signals idle stop.
        let _sent = self.stop.send(true);
    }
}

struct CleanupOwner {
    task: Option<CleanupTask>,
    stopped: bool,
    drain: Option<CleanupSource>,
}

impl CleanupOwner {
    fn new(store: SqliteStore, deferred: bool, drain: Option<CleanupSource>) -> Self {
        let task = (!deferred).then(|| {
            spawn_expired_record_cleanup_mode(
                store,
                EXPIRED_RECORD_CLEANUP_INTERVAL,
                EXPIRED_RECORD_CLEANUP_BATCH,
                false,
                drain.clone(),
            )
        });
        Self {
            task,
            stopped: false,
            drain,
        }
    }
}

/// A bounded cleanup pass owns its admission until the actual transaction
/// closure returns. The blocking worker receives a clone as a second owner.
struct CleanupWork {
    #[cfg(feature = "upstream-oauth-rmcp")]
    source: Option<CleanupSource>,
    lease: Option<CleanupLease>,
    #[cfg(feature = "upstream-oauth-rmcp")]
    complete: bool,
}

impl CleanupWork {
    #[cfg_attr(
        not(feature = "upstream-oauth-rmcp"),
        allow(
            clippy::unnecessary_wraps,
            reason = "the hosted feature may refuse admission"
        )
    )]
    fn enter(source: &Option<CleanupSource>) -> Option<Self> {
        #[cfg(feature = "upstream-oauth-rmcp")]
        let lease = match source {
            Some(source) => Some(source.enter()?),
            None => None,
        };
        #[cfg(not(feature = "upstream-oauth-rmcp"))]
        let lease = {
            let _ = source;
            None
        };
        Some(Self {
            #[cfg(feature = "upstream-oauth-rmcp")]
            source: source.clone(),
            lease,
            #[cfg(feature = "upstream-oauth-rmcp")]
            complete: false,
        })
    }

    fn finish(&mut self, settled: bool) {
        #[cfg(feature = "upstream-oauth-rmcp")]
        {
            self.complete = settled;
        }
        #[cfg(not(feature = "upstream-oauth-rmcp"))]
        {
            let _ = settled;
        }
    }
}

#[cfg(feature = "upstream-oauth-rmcp")]
impl Drop for CleanupWork {
    fn drop(&mut self) {
        if !self.complete
            && let Some(source) = &self.source
        {
            source.mark_unknown();
        }
    }
}

#[cfg(test)]
fn spawn_expired_record_cleanup(
    store: SqliteStore,
    interval: Duration,
    batch_limit: u32,
) -> CleanupTask {
    spawn_expired_record_cleanup_mode(store, interval, batch_limit, false, None)
}

fn spawn_expired_record_cleanup_mode(
    store: SqliteStore,
    interval: Duration,
    batch_limit: u32,
    initial_cleanup: bool,
    drain: Option<CleanupSource>,
) -> CleanupTask {
    let (stop, mut stopping) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move {
        if initial_cleanup
            && !*stopping.borrow()
            && let Some(mut work) = CleanupWork::enter(&drain)
        {
            match store
                .cleanup_expired_bounded_retaining(batch_limit, work.lease.clone())
                .await
            {
                Ok(_) => work.finish(true),
                Err(error) => warn!(kind = error.kind(), "deferred auth record cleanup failed"),
            }
        }
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                changed = stopping.changed() => {
                    if changed.is_err() || *stopping.borrow() { break; }
                    continue;
                }
                _ = ticker.tick() => {}
            }
            let Some(mut work) = CleanupWork::enter(&drain) else {
                continue;
            };
            let started = Instant::now();
            let mut deleted_rows = 0_u64;
            let mut batches = 0_u32;
            let mut hit_batch_cap = false;
            let cleanup_result = loop {
                if *stopping.borrow() {
                    break Ok(());
                }
                match store
                    .cleanup_expired_bounded_retaining(batch_limit, work.lease.clone())
                    .await
                {
                    Ok(0) => break Ok(()),
                    Ok(deleted) => {
                        deleted_rows = deleted_rows.saturating_add(deleted);
                        batches += 1;
                        if batches >= EXPIRED_RECORD_CLEANUP_MAX_BATCHES {
                            hit_batch_cap = true;
                            break Ok(());
                        }
                    }
                    Err(error) => break Err(error),
                }
            };
            work.finish(cleanup_result.is_ok());
            match cleanup_result {
                Ok(()) if deleted_rows == 0 => debug!(
                    crate_name = "labby-auth",
                    phase = "auth.cleanup_expired.finish",
                    deleted_rows,
                    batches,
                    batch_limit,
                    elapsed_ms = started.elapsed().as_millis(),
                    "bounded expired auth record cleanup completed"
                ),
                Ok(()) if hit_batch_cap => warn!(
                    crate_name = "labby-auth",
                    phase = "auth.cleanup_expired.saturated",
                    deleted_rows,
                    batches,
                    batch_limit,
                    elapsed_ms = started.elapsed().as_millis(),
                    "expired auth record cleanup reached its batch cap; cleanup will resume"
                ),
                Ok(()) => info!(
                    crate_name = "labby-auth",
                    phase = "auth.cleanup_expired.finish",
                    deleted_rows,
                    batches,
                    batch_limit,
                    elapsed_ms = started.elapsed().as_millis(),
                    "bounded expired auth record cleanup completed"
                ),
                Err(error) => warn!(
                    crate_name = "labby-auth",
                    phase = "auth.cleanup_expired.error",
                    kind = error.kind(),
                    error = %error,
                    batch_limit,
                    elapsed_ms = started.elapsed().as_millis(),
                    "bounded expired auth record cleanup failed"
                ),
            }
        }
    });
    CleanupTask {
        stop,
        join: Arc::new(tokio::sync::Mutex::new(CleanupJoin::Running(task))),
    }
}

/// Per-request parameters for rate-limiting. Each bucket is independent.
struct RateLimiterInner {
    /// Tokens available in the bucket.
    tokens: f64,
    /// Maximum tokens, equal to the full per-minute burst allowance.
    max_tokens: f64,
    /// Refill rate in tokens per second.
    refill_rate: f64,
    /// Last refill time.
    last_refill: Instant,
}

impl RateLimiterInner {
    fn new(requests_per_minute: u32) -> Self {
        let rate = requests_per_minute as f64 / 60.0;
        let max_tokens = requests_per_minute.max(1) as f64;
        Self {
            tokens: max_tokens,
            max_tokens,
            refill_rate: rate,
            last_refill: Instant::now(),
        }
    }

    fn try_acquire(&mut self) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.refill_rate).min(self.max_tokens);
        self.last_refill = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Per-IP token-bucket rate limiter.
///
/// Uses a `DashMap` of `tokio::sync::Mutex<RateLimiterInner>` so:
/// - different IPs can be checked concurrently without serializing on a global lock
///   (lab-77y5.10 — one IP cannot exhaust the global bucket),
/// - the per-bucket lock is a `tokio::sync::Mutex` so contention does not park a
///   Tokio worker thread (lab-77y5.9).
///
/// Cheap to clone (all state is behind `Arc`).
#[derive(Clone)]
struct PerIpRateLimiter {
    requests_per_minute: u32,
    max_buckets: usize,
    idle_ttl_secs: u64,
    started_at: Instant,
    buckets: Arc<DashMap<IpAddr, Arc<RateLimitBucket>>>,
    maintenance_lock: Arc<std::sync::Mutex<()>>,
}

struct RateLimitBucket {
    limiter: Mutex<RateLimiterInner>,
    last_seen_secs: AtomicU64,
}

impl PerIpRateLimiter {
    fn new(requests_per_minute: u32) -> Self {
        Self::new_with_limits(
            requests_per_minute,
            RATE_LIMIT_MAX_IP_BUCKETS,
            RATE_LIMIT_IDLE_TTL_SECS,
        )
    }

    fn new_with_limits(requests_per_minute: u32, max_buckets: usize, idle_ttl_secs: u64) -> Self {
        Self {
            requests_per_minute,
            max_buckets: max_buckets.max(1),
            idle_ttl_secs: idle_ttl_secs.max(1),
            started_at: Instant::now(),
            buckets: Arc::new(DashMap::new()),
            maintenance_lock: Arc::new(std::sync::Mutex::new(())),
        }
    }

    /// Try to consume one token for `ip`. Returns `true` if allowed.
    async fn try_acquire(&self, ip: IpAddr) -> bool {
        self.try_acquire_at(ip, self.started_at.elapsed().as_secs())
            .await
    }

    async fn try_acquire_at(&self, ip: IpAddr, now_secs: u64) -> bool {
        // Fast path: bucket already exists.
        if let Some(bucket_ref) = self.buckets.get(&ip) {
            let bucket = Arc::clone(bucket_ref.value());
            drop(bucket_ref);
            bucket.last_seen_secs.store(now_secs, Ordering::Relaxed);
            return bucket.limiter.lock().await.try_acquire();
        }

        // Serialize the slow path so concurrent new addresses cannot exceed
        // the configured cap. Values are Arc-backed so no DashMap shard guard
        // is held while awaiting the per-bucket Tokio mutex.
        let bucket = {
            let _maintenance = self
                .maintenance_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(bucket) = self.buckets.get(&ip) {
                Arc::clone(bucket.value())
            } else {
                self.evict_stale_and_lru(now_secs);
                let bucket = Arc::new(RateLimitBucket {
                    limiter: Mutex::new(RateLimiterInner::new(self.requests_per_minute)),
                    last_seen_secs: AtomicU64::new(now_secs),
                });
                self.buckets.insert(ip, Arc::clone(&bucket));
                bucket
            }
        };
        bucket.last_seen_secs.store(now_secs, Ordering::Relaxed);
        bucket.limiter.lock().await.try_acquire()
    }

    fn evict_stale_and_lru(&self, now_secs: u64) {
        let stale_before = now_secs.saturating_sub(self.idle_ttl_secs);
        const EVICTION_SCAN_LIMIT: usize = 64;
        let stale = self
            .buckets
            .iter()
            .take(EVICTION_SCAN_LIMIT)
            .filter(|entry| entry.last_seen_secs.load(Ordering::Relaxed) < stale_before)
            .map(|entry| *entry.key())
            .collect::<Vec<_>>();
        for key in stale {
            self.buckets.remove(&key);
        }
        while self.buckets.len() >= self.max_buckets {
            let oldest = self
                .buckets
                .iter()
                .take(EVICTION_SCAN_LIMIT)
                .min_by_key(|entry| entry.last_seen_secs.load(Ordering::Relaxed))
                .map(|entry| *entry.key());
            let Some(oldest) = oldest else { break };
            self.buckets.remove(&oldest);
        }
    }

    #[cfg(test)]
    fn bucket_count(&self) -> usize {
        self.buckets.len()
    }

    #[cfg(test)]
    fn has_bucket(&self, ip: IpAddr) -> bool {
        self.buckets.contains_key(&ip)
    }
}

/// Decides whether a validly signed access token is still live. Lets a product
/// revoke tokens it minted itself (`SigningKeys::issue_access_token`) before
/// they expire.
pub trait AccessTokenCheck: Send + Sync {
    /// `false` refuses the token as if it were not signed.
    fn admits(&self, claims: &crate::jwt::AccessClaims) -> bool;
}

/// Asked about every admitted sign-in whose address the provider verified,
/// before the gateway keeps anything about it or issues a session or code. At a
/// login that anyone can use it is asked again at every renewal.
#[cfg(feature = "http-axum")]
pub trait SignInGate: Send + Sync {
    /// An error refuses the sign-in. [`AuthError::AuthFailed`] is final and also
    /// ends what the person has at renewal; any other error means "not now" and
    /// changes nothing.
    fn admit<'a>(
        &'a self,
        identity: &'a crate::VerifiedIdentity,
        email: &'a str,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), AuthError>> + Send + 'a>>;

    /// Whether the product made this person an administrator itself, on top of
    /// the configured administrator addresses. Asked at Google and Authelia
    /// logins when somebody else wants to be given, or to renew, an `:admin`
    /// scope. An error means "cannot tell now": nothing is issued and nothing
    /// they have ends.
    fn is_administrator<'a>(
        &'a self,
        _identity: &'a crate::VerifiedIdentity,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<bool, AuthError>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }
}

/// Finds the gateway's live OAuth manager for an upstream and the subject whose
/// credential it will use. `None`: the gateway has no such OAuth upstream.
#[cfg(feature = "upstream-oauth-rmcp")]
pub type UpstreamOauthManagerLookup = Arc<
    dyn Fn(
            String,
            String,
        ) -> std::pin::Pin<
            Box<
                dyn Future<
                        Output = Result<
                            Option<crate::upstream::manager::UpstreamOauthManager>,
                            AuthError,
                        >,
                    > + Send,
            >,
        > + Send
        + Sync,
>;

#[derive(Clone)]
pub struct AuthState {
    pub config: Arc<AuthConfig>,
    pub store: SqliteStore,
    pub signing_keys: Arc<SigningKeys>,
    pub inbound_provider: Arc<InboundProviderRuntime>,
    pub inbound_provider_generation: i64,
    cleanup_task: Arc<std::sync::Mutex<CleanupOwner>>,
    resource_registry: ResourceRegistry,
    authorize_limiter: PerIpRateLimiter,
    callback_limiter: PerIpRateLimiter,
    native_poll_limiter: PerIpRateLimiter,
    register_limiter: PerIpRateLimiter,
    token_limiter: PerIpRateLimiter,
    #[cfg(feature = "http-axum")]
    pub(crate) cimd_cache: Arc<DashMap<String, (RegisteredClient, i64)>>,
    /// Short-lived failures for untrusted CIMD URLs. This prevents a caller
    /// from repeatedly turning the same invalid document into outbound I/O.
    #[cfg(feature = "http-axum")]
    pub(crate) cimd_negative_cache: Arc<DashMap<String, i64>>,
    #[cfg(feature = "http-axum")]
    pub(crate) cimd_cache_maintenance: Arc<std::sync::Mutex<()>>,
    #[cfg(feature = "http-axum")]
    pub(crate) jwks_cache: Arc<DashMap<String, (jsonwebtoken::jwk::JwkSet, i64)>>,
    /// Short-lived failures and unknown-key results, keyed by JWKS document
    /// rather than attacker-controlled `kid` values.
    #[cfg(feature = "http-axum")]
    pub(crate) jwks_negative_cache: Arc<DashMap<String, i64>>,
    #[cfg(feature = "http-axum")]
    pub(crate) jwks_cache_maintenance: Arc<std::sync::Mutex<()>>,
    #[cfg(feature = "http-axum")]
    pub(crate) google_refresh_failures: Arc<DashMap<String, (bool, String, Instant)>>,
    #[cfg(feature = "http-axum")]
    pub(crate) google_refresh_flights:
        Arc<DashMap<String, Arc<crate::google_refresh::GoogleRefreshFlight>>>,
    /// Per-document single-flight locks. Never hold one global lock across
    /// remote I/O: an unrelated slow metadata endpoint must not block OAuth.
    #[cfg(feature = "http-axum")]
    pub(crate) remote_fetch_locks: Arc<DashMap<String, Arc<Mutex<()>>>>,
    /// Serializes bounded maintenance of the attacker-keyed single-flight map.
    #[cfg(feature = "http-axum")]
    pub(crate) remote_fetch_lock_maintenance: Arc<std::sync::Mutex<()>>,
    /// Global concurrency cap for untrusted remote metadata fetches. This is a
    /// semaphore, not a mutex: unrelated documents may still fetch in parallel.
    #[cfg(feature = "http-axum")]
    pub(crate) remote_fetch_permits: Arc<Semaphore>,
    /// Shared by every clone, so a check set after the auth layers were
    /// built still applies to them.
    access_token_check: Arc<std::sync::OnceLock<Arc<dyn AccessTokenCheck>>>,
    #[cfg(feature = "http-axum")]
    sign_in_gate: Arc<std::sync::OnceLock<Arc<dyn SignInGate>>>,
    #[cfg(feature = "upstream-oauth-rmcp")]
    upstream_oauth_managers: Arc<std::sync::OnceLock<UpstreamOauthManagerLookup>>,
}

impl AuthState {
    /// Check every access token with `check` after its signature, expiry,
    /// audience and issuer pass. Set once; `false` when one was set already.
    pub fn set_access_token_check(&self, check: Arc<dyn AccessTokenCheck>) -> bool {
        self.access_token_check.set(check).is_ok()
    }

    /// Ask `gate` about every admitted sign-in. Set once; `false` when one was
    /// set already.
    #[cfg(feature = "http-axum")]
    pub fn set_sign_in_gate(&self, gate: Arc<dyn SignInGate>) -> bool {
        self.sign_in_gate.set(gate).is_ok()
    }

    #[cfg(feature = "http-axum")]
    pub(crate) fn sign_in_gate(&self) -> Option<&Arc<dyn SignInGate>> {
        self.sign_in_gate.get()
    }

    /// Let a refresh reach the grants the gateway keeps for its upstreams. The
    /// gateway's own managers must be used: they coordinate the rotation of
    /// each grant's refresh token. Set once; `false` when one was set already.
    #[cfg(feature = "upstream-oauth-rmcp")]
    pub fn set_upstream_oauth_managers(&self, lookup: UpstreamOauthManagerLookup) -> bool {
        self.upstream_oauth_managers.set(lookup).is_ok()
    }

    #[cfg(all(feature = "upstream-oauth-rmcp", feature = "http-axum"))]
    pub(crate) fn upstream_oauth_managers(&self) -> Option<&UpstreamOauthManagerLookup> {
        self.upstream_oauth_managers.get()
    }

    /// Whether a verified access token is still live.
    #[cfg(feature = "http-axum")]
    pub fn admits_access_token(&self, claims: &crate::jwt::AccessClaims) -> bool {
        self.access_token_check
            .get()
            .is_none_or(|check| check.admits(claims))
    }

    #[must_use]
    pub fn inbound_provider_binding(&self) -> crate::types::ProviderBinding {
        crate::types::ProviderBinding {
            identity_issuer: self.inbound_provider.issuer().to_string(),
            provider_generation: self.inbound_provider_generation,
        }
    }
    #[must_use]
    #[cfg(test)]
    #[allow(clippy::panic)]
    pub fn google(&self) -> &GoogleProvider {
        self.inbound_provider.google()
    }

    pub async fn new(config: AuthConfig) -> Result<Self, AuthError> {
        Self::new_with_resource_registry(config, ResourceRegistry::new()).await
    }

    pub async fn new_with_resource_registry(
        config: AuthConfig,
        resource_registry: ResourceRegistry,
    ) -> Result<Self, AuthError> {
        Self::new_with_resource_registry_mode(config, resource_registry, false, None).await
    }

    /// Initialize from the candidate caller's verified local recovery
    /// inventory without provider adoption, activation or revocation.
    /// The caller must keep all application ingress quarantined until release.
    pub async fn new_candidate_with_resource_registry(
        config: AuthConfig,
        resource_registry: ResourceRegistry,
    ) -> Result<Self, AuthError> {
        Self::new_with_resource_registry_mode(config, resource_registry, true, None).await
    }

    /// Hosted startup binds the cleanup worker to its process work source
    /// before the eager periodic task can start.
    #[cfg(feature = "upstream-oauth-rmcp")]
    pub async fn new_with_resource_registry_and_cleanup_drain(
        config: AuthConfig,
        resource_registry: ResourceRegistry,
        drain: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    ) -> Result<Self, AuthError> {
        Self::new_with_resource_registry_mode(config, resource_registry, false, drain).await
    }

    /// Candidate startup retains the same source for release-time cleanup.
    #[cfg(feature = "upstream-oauth-rmcp")]
    pub async fn new_candidate_with_resource_registry_and_cleanup_drain(
        config: AuthConfig,
        resource_registry: ResourceRegistry,
        drain: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    ) -> Result<Self, AuthError> {
        Self::new_with_resource_registry_mode(config, resource_registry, true, drain).await
    }

    async fn new_with_resource_registry_mode(
        config: AuthConfig,
        resource_registry: ResourceRegistry,
        candidate: bool,
        cleanup_drain: Option<CleanupSource>,
    ) -> Result<Self, AuthError> {
        if !matches!(config.mode, AuthMode::OAuth) {
            return Err(AuthError::Config(format!(
                "AuthState requires {prefix}_AUTH_MODE=oauth",
                prefix = config.env_prefix
            )));
        }
        config.validate_oauth_public_url()?;
        let selected_provider = config.selected_inbound_provider()?;
        if candidate && matches!(&selected_provider, InboundProvider::Authelia(_)) {
            return Err(AuthError::Config(
                "candidate cannot perform remote provider discovery".into(),
            ));
        }
        if config.token_encryption_key.is_none() {
            return Err(AuthError::Config(format!(
                "{prefix}_TOKEN_ENCRYPTION_KEY is required when {prefix}_AUTH_MODE=oauth; \
                 provider credentials and local refresh replay responses must be encrypted at rest",
                prefix = config.env_prefix
            )));
        }

        let public_url = config.public_url.clone().ok_or_else(|| {
            AuthError::Config(format!(
                "{prefix}_PUBLIC_URL is required when {prefix}_AUTH_MODE=oauth",
                prefix = config.env_prefix
            ))
        })?;
        let inbound_provider = match selected_provider {
            InboundProvider::Google(google_config) => {
                let redirect_uri = google_config.callback_url.clone().unwrap_or_else(|| {
                    build_google_redirect_uri(&public_url, &google_config.callback_path)
                });
                let mut google = GoogleProvider::new(
                    google_config.client_id.clone(),
                    google_config.client_secret.clone(),
                    redirect_uri,
                )?;
                #[cfg(feature = "testkit")]
                {
                    google = crate::google::apply_test_endpoint_overrides(
                        google,
                        std::env::var("LABBY_TEST_GOOGLE_TOKEN_ENDPOINT").ok(),
                        std::env::var("LABBY_TEST_GOOGLE_JWKS_ENDPOINT").ok(),
                    )?;
                }
                google.scopes.clone_from(&google_config.scopes);
                InboundProviderRuntime::Google(Box::new(google))
            }
            InboundProvider::Linear(linear_config) => {
                #[cfg(feature = "http-axum")]
                {
                    let redirect_uri =
                        build_google_redirect_uri(&public_url, crate::config::LINEAR_CALLBACK_PATH);
                    #[cfg(feature = "upstream-oauth-rmcp")]
                    let mcp_key = match &linear_config.mcp {
                        Some(_) => std::env::var("LABBY_OAUTH_ENCRYPTION_KEY")
                            .ok()
                            .map(|raw| crate::upstream::encryption::load_key(&raw))
                            .transpose()
                            .map_err(|error| {
                                AuthError::Config(format!(
                                    "invalid LABBY_OAUTH_ENCRYPTION_KEY: {error}"
                                ))
                            })?,
                        None => None,
                    };
                    InboundProviderRuntime::Linear(Box::new(crate::linear::LinearProvider::new(
                        linear_config,
                        redirect_uri,
                        #[cfg(feature = "upstream-oauth-rmcp")]
                        mcp_key,
                    )?))
                }
                #[cfg(not(feature = "http-axum"))]
                {
                    drop(linear_config);
                    return Err(AuthError::Config(
                        "Linear inbound authentication requires the http-axum feature".into(),
                    ));
                }
            }
            InboundProvider::McpTeam(mcp_team) => {
                #[cfg(all(feature = "http-axum", feature = "upstream-oauth-rmcp"))]
                {
                    let redirect_uri = build_google_redirect_uri(
                        &public_url,
                        crate::config::MCP_TEAM_CALLBACK_PATH,
                    );
                    let raw = std::env::var("LABBY_OAUTH_ENCRYPTION_KEY").map_err(|_| {
                        AuthError::Config(
                            "LABBY_OAUTH_ENCRYPTION_KEY is required for Verified team MCP sign-in"
                                .into(),
                        )
                    })?;
                    let key = crate::upstream::encryption::load_key(&raw).map_err(|_| {
                        AuthError::Config("invalid LABBY_OAUTH_ENCRYPTION_KEY".into())
                    })?;
                    InboundProviderRuntime::McpTeam(Box::new(
                        crate::linear_mcp::McpLogin::new_mcp_team(mcp_team, redirect_uri, key)?,
                    ))
                }
                #[cfg(not(all(feature = "http-axum", feature = "upstream-oauth-rmcp")))]
                {
                    drop(mcp_team);
                    return Err(AuthError::Config("Verified team MCP inbound authentication requires HTTP and upstream OAuth support".into()));
                }
            }
            InboundProvider::Oidc(oidc_config) => {
                #[cfg(feature = "http-axum")]
                {
                    let redirect_uri =
                        build_google_redirect_uri(&public_url, crate::config::OIDC_CALLBACK_PATH);
                    InboundProviderRuntime::Oidc(Box::new(crate::oidc_login::OidcProvider::new(
                        oidc_config,
                        redirect_uri,
                    )))
                }
                #[cfg(not(feature = "http-axum"))]
                {
                    drop(oidc_config);
                    return Err(AuthError::Config(
                        "OIDC inbound authentication requires the http-axum feature".into(),
                    ));
                }
            }
            InboundProvider::Authelia(authelia_config) => {
                #[cfg(feature = "http-axum")]
                {
                    let redirect_uri = build_google_redirect_uri(
                        &public_url,
                        crate::config::AUTHELIA_CALLBACK_PATH,
                    );
                    InboundProviderRuntime::Authelia(Box::new(
                        AutheliaProvider::discover(authelia_config, redirect_uri).await?,
                    ))
                }
                #[cfg(not(feature = "http-axum"))]
                {
                    drop(authelia_config);
                    return Err(AuthError::Config(
                        "Authelia inbound authentication requires the `http-axum` feature"
                            .to_string(),
                    ));
                }
            }
        };
        // Complete provider discovery before opening (and possibly migrating)
        // the durable auth store. A failed Authelia preflight must leave the
        // database compatible with the currently deployed binary. `oidc` has no
        // preflight: it is first asked at the first sign-in.
        let (store, signing_keys, inbound_provider_generation) = if candidate {
            let signing_keys = SigningKeys::load_existing(&config.key_path)?;
            let store = SqliteStore::open_candidate_existing(
                config.sqlite_path.clone(),
                config.token_encryption_key.clone(),
            )
            .await?;
            let persisted = store.inbound_provider_state().await?;
            let fingerprint = config.inbound_provider_fingerprint()?;
            if persisted.provider != inbound_provider.kind().as_str()
                || persisted.issuer != inbound_provider.issuer()
                || persisted.config_fingerprint != fingerprint
                || persisted.generation <= 0
            {
                return Err(AuthError::Config(
                    "candidate requires an unchanged persisted inbound provider".into(),
                ));
            }
            (store, signing_keys, persisted.generation)
        } else {
            let store = SqliteStore::open_with_key(
                config.sqlite_path.clone(),
                config.token_encryption_key.clone(),
            )
            .await?;
            let signing_keys = SigningKeys::load_or_create(&config.key_path)?;
            let config_fingerprint = config.inbound_provider_fingerprint()?;
            let previous_provider = store.inbound_provider_state().await?;
            let activation = store
                .activate_inbound_provider_checked(
                    inbound_provider.kind().as_str(),
                    inbound_provider.issuer(),
                    &config_fingerprint,
                    Some(inbound_provider.client_id()),
                    crate::util::now_unix(),
                )
                .await?;
            let activation_mode = if activation.generation != previous_provider.generation {
                "switched"
            } else if previous_provider.config_fingerprint != config_fingerprint {
                "adopted"
            } else {
                "unchanged"
            };
            info!(
                crate_name = "labby-auth",
                phase = "auth.provider.activate",
                inbound_provider = ?inbound_provider.kind(),
                provider_generation = activation.generation,
                activation_mode,
                revoked_authorization_requests = activation.revoked_authorization_requests,
                revoked_authorization_codes = activation.revoked_authorization_codes,
                revoked_refresh_tokens = activation.revoked_refresh_tokens,
                revoked_browser_sessions = activation.revoked_browser_sessions,
                revoked_browser_login_states = activation.revoked_browser_login_states,
                revoked_native_authorization_results = activation.revoked_native_authorization_results,
                "inbound provider activation completed"
            );
            (store, signing_keys, activation.generation)
        };
        let sqlite_path_id = crate::util::fingerprint(&config.sqlite_path.to_string_lossy());
        let key_path_id = crate::util::fingerprint(&config.key_path.to_string_lossy());
        info!(
            crate_name = "labby-auth",
            env_prefix = %config.env_prefix,
            auth_mode = "oauth",
            public_url_id = %crate::util::fingerprint(public_url.as_str()),
            inbound_provider = ?inbound_provider.kind(),
            sqlite_path_id = %sqlite_path_id,
            key_path_id = %key_path_id,
            "auth state initialized"
        );

        let authorize_limiter = PerIpRateLimiter::new(config.authorize_requests_per_minute);
        let callback_limiter = PerIpRateLimiter::new(config.authorize_requests_per_minute);
        let native_poll_limiter = PerIpRateLimiter::new(config.authorize_requests_per_minute);
        let register_limiter = PerIpRateLimiter::new(config.register_requests_per_minute);
        let token_limiter = PerIpRateLimiter::new(config.token_requests_per_minute);
        let cleanup_task = Arc::new(std::sync::Mutex::new(CleanupOwner::new(
            store.clone(),
            candidate,
            cleanup_drain,
        )));
        Ok(Self {
            config: Arc::new(config),
            store,
            signing_keys: Arc::new(signing_keys),
            inbound_provider: Arc::new(inbound_provider),
            inbound_provider_generation,
            cleanup_task,
            access_token_check: Arc::default(),
            #[cfg(feature = "http-axum")]
            sign_in_gate: Arc::default(),
            #[cfg(feature = "upstream-oauth-rmcp")]
            upstream_oauth_managers: Arc::default(),
            resource_registry,
            authorize_limiter,
            callback_limiter,
            native_poll_limiter,
            register_limiter,
            token_limiter,
            #[cfg(feature = "http-axum")]
            cimd_cache: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            google_refresh_failures: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            google_refresh_flights: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            cimd_negative_cache: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            cimd_cache_maintenance: Arc::new(std::sync::Mutex::new(())),
            #[cfg(feature = "http-axum")]
            jwks_cache: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            jwks_negative_cache: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            jwks_cache_maintenance: Arc::new(std::sync::Mutex::new(())),
            #[cfg(feature = "http-axum")]
            remote_fetch_locks: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            remote_fetch_lock_maintenance: Arc::new(std::sync::Mutex::new(())),
            #[cfg(feature = "http-axum")]
            remote_fetch_permits: Arc::new(Semaphore::new(REMOTE_FETCH_MAX_CONCURRENT)),
        })
    }

    /// Start deferred ordinary cleanup once the candidate has been released.
    /// Existing eager states already own the task; calling this is a no-op.
    pub fn start_deferred_cleanup(&self) {
        let mut owner = self
            .cleanup_task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !owner.stopped && owner.task.is_none() {
            owner.task = Some(spawn_expired_record_cleanup_mode(
                self.store.clone(),
                EXPIRED_RECORD_CLEANUP_INTERVAL,
                EXPIRED_RECORD_CLEANUP_BATCH,
                true,
                owner.drain.clone(),
            ));
        }
    }

    /// Permanently stop this state's cleanup worker and join its actual task.
    /// Cancellation of a waiter never consumes the join handle; a later
    /// caller can finish the same join. False means settlement is unproven.
    pub async fn shutdown_cleanup(&self) -> bool {
        self.shutdown_cleanup_with_timeout(Duration::from_secs(5))
            .await
    }

    async fn shutdown_cleanup_with_timeout(&self, timeout: Duration) -> bool {
        let join = {
            let mut owner = self
                .cleanup_task
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            owner.stopped = true;
            owner.task.as_ref().map(|task| {
                let _sent = task.stop.send(true);
                Arc::clone(&task.join)
            })
        };
        let Some(join) = join else { return true };
        let settled = tokio::time::timeout(timeout, async {
            let mut state = join.lock().await;
            let settled = match &mut *state {
                CleanupJoin::Running(task) => task.await.is_ok(),
                CleanupJoin::Settled(settled) => *settled,
            };
            *state = CleanupJoin::Settled(settled);
            settled
        })
        .await
        .unwrap_or(false);
        if !settled {
            #[cfg(feature = "upstream-oauth-rmcp")]
            if let Some(source) = self
                .cleanup_task
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .drain
                .as_ref()
            {
                source.mark_unknown();
            }
        }
        settled
    }

    /// Replace the extra OAuth resource audiences accepted by `/authorize` and `/token`.
    ///
    /// The canonical `{LAB_PUBLIC_URL}/mcp` resource is always accepted; callers use this
    /// to publish Gateway-managed protected MCP resources such as
    /// `https://mcp.example.com/syslog` or `https://syslog.example.com/mcp`.
    pub fn set_allowed_resource_urls(&self, resources: impl IntoIterator<Item = String>) {
        self.set_allowed_resource_scopes(
            resources
                .into_iter()
                .map(|resource| (resource, self.config.scopes_supported.to_vec())),
        );
    }

    /// Replace the extra OAuth resource audiences and the scopes each resource accepts.
    pub fn set_allowed_resource_scopes(
        &self,
        resources: impl IntoIterator<Item = (String, Vec<String>)>,
    ) {
        if let Err(error) = self.replace_configured_resource_scopes(resources) {
            debug!(%error, "ignored invalid configured OAuth protected resource scopes");
        }
    }

    pub fn replace_configured_resource_scopes(
        &self,
        resources: impl IntoIterator<Item = (String, Vec<String>)>,
    ) -> Result<(), crate::resource_registry::ResourceRegistryError> {
        self.resource_registry
            .replace_configured_resource_scopes(resources)
    }

    #[must_use]
    pub fn resource_registry(&self) -> ResourceRegistry {
        self.resource_registry.clone()
    }

    pub fn is_allowed_resource_url(&self, resource: &str) -> bool {
        self.resource_registry
            .effective_resource_scopes(resource)
            .is_some()
    }

    pub fn allowed_canonical_resource(&self, resource: &str) -> Option<String> {
        self.resource_registry.allowed_canonical_resource(resource)
    }

    pub fn allowed_resource_scopes(&self, resource: &str) -> Option<Vec<String>> {
        self.resource_registry.effective_resource_scopes(resource)
    }

    /// Rate-limit guard for `/authorize` and `/browser_login` endpoints.
    ///
    /// Keyed per remote IP so one client cannot exhaust the global bucket
    /// (lab-77y5.10). Uses `tokio::sync::Mutex` internally so contention does
    /// not park a Tokio worker thread (lab-77y5.9).
    pub async fn check_authorize_rate_limit(&self, ip: IpAddr) -> Result<(), AuthError> {
        if self.authorize_limiter.try_acquire(ip).await {
            Ok(())
        } else {
            Err(AuthError::RateLimited {
                message: "authorize rate limit exceeded".to_string(),
                retry_after_ms: RATE_LIMIT_RETRY_AFTER_MS,
            })
        }
    }

    pub async fn check_callback_rate_limit(&self, ip: IpAddr) -> Result<(), AuthError> {
        if self.callback_limiter.try_acquire(ip).await {
            Ok(())
        } else {
            Err(AuthError::RateLimited {
                message: "OAuth callback rate limit exceeded".to_string(),
                retry_after_ms: RATE_LIMIT_RETRY_AFTER_MS,
            })
        }
    }

    pub async fn check_native_poll_rate_limit(&self, ip: IpAddr) -> Result<(), AuthError> {
        if self.native_poll_limiter.try_acquire(ip).await {
            Ok(())
        } else {
            Err(AuthError::RateLimited {
                message: "native OAuth poll rate limit exceeded".to_string(),
                retry_after_ms: RATE_LIMIT_RETRY_AFTER_MS,
            })
        }
    }

    /// Rate-limit guard for `/register` endpoint.
    ///
    /// Keyed per remote IP — see `check_authorize_rate_limit` for the rationale.
    pub async fn check_register_rate_limit(&self, ip: IpAddr) -> Result<(), AuthError> {
        if self.register_limiter.try_acquire(ip).await {
            Ok(())
        } else {
            Err(AuthError::RateLimited {
                message: "register rate limit exceeded".to_string(),
                retry_after_ms: RATE_LIMIT_RETRY_AFTER_MS,
            })
        }
    }

    /// Rate-limit guard for the credential-bearing `/token` endpoint.
    pub async fn check_token_rate_limit(&self, ip: IpAddr) -> Result<(), AuthError> {
        if self.token_limiter.try_acquire(ip).await {
            Ok(())
        } else {
            Err(AuthError::RateLimited {
                message: "token rate limit exceeded".to_string(),
                retry_after_ms: RATE_LIMIT_RETRY_AFTER_MS,
            })
        }
    }

    /// Returns the merged email allowlist: configured admins first, then all
    /// `allowed_users` rows, deduplicating case-insensitively so no admin is
    /// counted twice.
    ///
    /// This is the single source of truth used in both OAuth callback branches. A DB
    /// error is surfaced as [`AuthError::Storage`] (fail-closed — server fault, not
    /// user fault).
    ///
    /// Never log the returned emails directly — pass them only to
    /// `check_email_allowlist`, which uses `fingerprint()` for safe diagnostics.
    pub async fn resolve_allowed_emails(&self) -> Result<Vec<String>, AuthError> {
        let mut emails = self.config.admin_emails.clone();
        for row in self.store.list_allowed_users().await? {
            if !self.config.is_admin_email(&row.email) {
                emails.push(row.email);
            }
        }
        Ok(emails)
    }

    /// Evaluate the current access policy without materializing the allowlist.
    pub async fn is_email_authorized(&self, email: &str) -> Result<bool, AuthError> {
        if self.is_email_explicitly_allowed(email).await? {
            return Ok(true);
        }
        let domain = email.rsplit_once('@').map(|(_, domain)| domain);
        Ok(domain.is_some_and(|domain| {
            self.config
                .allowed_email_domains
                .iter()
                .any(|allowed| domain.eq_ignore_ascii_case(allowed))
        }))
    }

    /// Recheck a provider-bound external identity against the current admission policy.
    pub async fn is_current_identity_authorized(
        &self,
        identity: &crate::VerifiedIdentity,
    ) -> Result<bool, AuthError> {
        let crate::PrincipalLink::External { issuer, subject } = identity.principal_link() else {
            return Ok(false);
        };
        let Some(email) = self
            .store
            .current_verified_inbound_email(issuer, subject)
            .await?
        else {
            return Ok(false);
        };
        self.is_email_authorized(&email).await
    }

    pub async fn is_email_explicitly_allowed(&self, email: &str) -> Result<bool, AuthError> {
        Ok(self.config.is_admin_email(email) || self.store.is_allowed_user_email(email).await?)
    }

    /// Viewer evidence comes only from the provider-verified durable row, never
    /// a request email or the display email on an unverified session alone.
    #[cfg(feature = "http-axum")]
    pub(crate) async fn verified_viewer_domain_for_session(
        &self,
        session: &crate::types::ProviderBound<crate::types::BrowserSessionRow>,
    ) -> Result<Option<String>, AuthError> {
        if self.config.viewer_email_domains.is_empty()
            || session.binding != self.inbound_provider_binding()
            || session.value.project_binding.is_some()
        {
            return Ok(None);
        }
        let Some(email) = self
            .store
            .current_verified_inbound_email(
                &session.binding.identity_issuer,
                &session.value.subject,
            )
            .await?
        else {
            return Ok(None);
        };
        if !session.value.email.as_deref().is_some_and(|display| {
            crate::util::normalize_email(display) == crate::util::normalize_email(&email)
        }) {
            return Ok(None);
        }
        Ok(self
            .config
            .viewer_domain_for_verified_email(Some(&email), Some(true)))
    }

    /// Asks for one more pending sign-in on behalf of the caller at `from`.
    #[cfg(feature = "http-axum")]
    pub(crate) fn pending_admission(&self, from: IpAddr) -> crate::sqlite::PendingAdmission {
        crate::sqlite::PendingAdmission::new(from, self.config.max_pending_oauth_states)
    }

    /// Consume a signed assertion identifier once in the durable auth store.
    pub async fn consume_assertion_jti(
        &self,
        issuer: &str,
        jti: &str,
        issued_at: i64,
        expires_at: i64,
    ) -> Result<bool, AuthError> {
        self.store
            .consume_assertion_jti(issuer, jti, issued_at, expires_at, crate::util::now_unix())
            .await
    }

    #[cfg(test)]
    pub fn for_tests(
        config: AuthConfig,
        store: SqliteStore,
        signing_keys: SigningKeys,
        google: GoogleProvider,
    ) -> Self {
        Self::for_tests_with_provider(
            config,
            store,
            signing_keys,
            InboundProviderRuntime::Google(Box::new(google)),
            1,
        )
    }

    #[cfg(test)]
    pub fn for_tests_with_provider(
        config: AuthConfig,
        store: SqliteStore,
        signing_keys: SigningKeys,
        inbound_provider: InboundProviderRuntime,
        inbound_provider_generation: i64,
    ) -> Self {
        let authorize_limiter = PerIpRateLimiter::new(config.authorize_requests_per_minute);
        let callback_limiter = PerIpRateLimiter::new(config.authorize_requests_per_minute);
        let native_poll_limiter = PerIpRateLimiter::new(config.authorize_requests_per_minute);
        let register_limiter = PerIpRateLimiter::new(config.register_requests_per_minute);
        let token_limiter = PerIpRateLimiter::new(config.token_requests_per_minute);
        let cleanup_task = Arc::new(std::sync::Mutex::new(CleanupOwner::new(
            store.clone(),
            false,
            None,
        )));
        Self {
            config: Arc::new(config),
            store,
            signing_keys: Arc::new(signing_keys),
            inbound_provider: Arc::new(inbound_provider),
            inbound_provider_generation,
            cleanup_task,
            access_token_check: Arc::default(),
            #[cfg(feature = "http-axum")]
            sign_in_gate: Arc::default(),
            #[cfg(feature = "upstream-oauth-rmcp")]
            upstream_oauth_managers: Arc::default(),
            resource_registry: ResourceRegistry::new(),
            authorize_limiter,
            callback_limiter,
            native_poll_limiter,
            register_limiter,
            token_limiter,
            #[cfg(feature = "http-axum")]
            cimd_cache: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            google_refresh_failures: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            google_refresh_flights: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            cimd_negative_cache: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            cimd_cache_maintenance: Arc::new(std::sync::Mutex::new(())),
            #[cfg(feature = "http-axum")]
            jwks_cache: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            jwks_negative_cache: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            jwks_cache_maintenance: Arc::new(std::sync::Mutex::new(())),
            #[cfg(feature = "http-axum")]
            remote_fetch_locks: Arc::new(DashMap::new()),
            #[cfg(feature = "http-axum")]
            remote_fetch_lock_maintenance: Arc::new(std::sync::Mutex::new(())),
            #[cfg(feature = "http-axum")]
            remote_fetch_permits: Arc::new(Semaphore::new(REMOTE_FETCH_MAX_CONCURRENT)),
        }
    }
}

fn build_google_redirect_uri(public_url: &Url, callback_path: &str) -> Url {
    let mut redirect_uri = public_url.clone();
    let base_path = redirect_uri.path().trim_end_matches('/');
    let callback_path = callback_path.trim_start_matches('/');
    let next_path = if base_path.is_empty() {
        format!("/{callback_path}")
    } else {
        format!("{base_path}/{callback_path}")
    };

    redirect_uri.set_path(&next_path);
    redirect_uri.set_query(None);
    redirect_uri.set_fragment(None);
    redirect_uri
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tempfile::tempdir;

    use super::*;
    use crate::config::GoogleConfig;
    use crate::util::now_unix;

    #[tokio::test]
    async fn cloned_auth_states_share_resource_registry() {
        let state = resolve_state("admin@example.com").await;
        let clone = state.clone();
        state
            .resource_registry()
            .create_resource_lease(
                "https://proxy.example:53147/mcp",
                ["mcp:read"],
                Duration::from_mins(1),
                "clone-test",
            )
            .unwrap();

        assert_eq!(clone.resource_registry().lease_count(), 1);
    }

    #[tokio::test]
    async fn per_ip_rate_limiter_evicts_idle_and_lru_buckets_under_address_churn() {
        let limiter = PerIpRateLimiter::new_with_limits(60, 3, 10);
        for octet in 1..=3 {
            assert!(
                limiter
                    .try_acquire_at(IpAddr::from([192, 0, 2, octet]), u64::from(octet))
                    .await
            );
        }
        // Refresh .1 so .2 is the least-recently-used live entry.
        assert!(
            limiter
                .try_acquire_at(IpAddr::from([192, 0, 2, 1]), 4)
                .await
        );
        assert!(
            limiter
                .try_acquire_at(IpAddr::from([192, 0, 2, 4]), 5)
                .await
        );
        assert_eq!(limiter.bucket_count(), 3);
        assert!(limiter.has_bucket(IpAddr::from([192, 0, 2, 1])));
        assert!(!limiter.has_bucket(IpAddr::from([192, 0, 2, 2])));

        // At t=20 all prior entries exceed the 10-second idle TTL. A new
        // address must prune them rather than letting the map grow forever.
        assert!(
            limiter
                .try_acquire_at(IpAddr::from([198, 51, 100, 1]), 20)
                .await
        );
        assert_eq!(limiter.bucket_count(), 1);
    }

    #[tokio::test]
    #[allow(clippy::panic)]
    async fn per_ip_rate_limiter_recovers_poisoned_maintenance_lock() {
        let limiter = PerIpRateLimiter::new_with_limits(60, 3, 10);
        let lock = Arc::clone(&limiter.maintenance_lock);
        drop(std::panic::catch_unwind(move || {
            let _guard = lock.lock().expect("initial maintenance lock");
            panic!("poison maintenance lock");
        }));

        assert!(
            limiter
                .try_acquire_at(IpAddr::from([192, 0, 2, 9]), 1)
                .await
        );
    }

    #[tokio::test(start_paused = true)]
    async fn periodic_cleanup_removes_expired_records_after_interval() {
        let directory = tempdir().unwrap();
        let store = SqliteStore::open_with_key(
            directory.path().join("auth.db"),
            Some(crate::at_rest::TokenEncryptionKey::from_passphrase(
                "periodic-cleanup-test-key",
            )),
        )
        .await
        .unwrap();
        let now = now_unix();
        store
            .save_upstream_oauth_state(crate::types::UpstreamOauthStateRow {
                upstream_name: "expired-upstream".to_string(),
                subject: "expired-subject".to_string(),
                csrf_token: "expired-csrf".to_string(),
                pkce_verifier: "expired-verifier".to_string(),
                expected_issuer: None,
                require_issuer: false,
                requested_scopes: Vec::new(),
                created_at: now - 20,
                expires_at: now - 1,
            })
            .await
            .unwrap();

        let task = spawn_expired_record_cleanup(store.clone(), Duration::from_secs(30), 1);
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::task::yield_now().await;

        assert!(
            store
                .find_upstream_oauth_state_owner("expired-csrf", now)
                .await
                .unwrap()
                .is_none()
        );
        drop(task);
    }

    /// Builds a minimal `AuthState` for unit-testing `resolve_allowed_emails`.
    async fn resolve_state(admin_email: &str) -> AuthState {
        let dir = tempdir().expect("tempdir");
        AuthState::new(AuthConfig {
            mode: AuthMode::OAuth,
            public_url: Some(Url::parse("https://lab.example.com").expect("url")),
            sqlite_path: dir.path().join("auth.db"),
            key_path: dir.path().join("auth.pem"),
            bootstrap_secret: None,
            allowed_client_redirect_uris: Vec::new(),
            admin_emails: vec![admin_email.to_string()],
            google: GoogleConfig {
                client_id: "client-id".to_string(),
                client_secret: "client-secret".to_string(),
                callback_url: None,
                callback_path: "/auth/google/callback".to_string(),
                scopes: vec![
                    "openid".to_string(),
                    "email".to_string(),
                    "profile".to_string(),
                ],
            },
            token_encryption_key: Some(crate::at_rest::TokenEncryptionKey::from_passphrase(
                "state-test-google-provider-key",
            )),
            access_token_ttl: Duration::from_hours(1),
            refresh_token_ttl: Duration::from_hours(1),
            auth_code_ttl: Duration::from_mins(5),
            register_requests_per_minute: 10,
            authorize_requests_per_minute: 20,
            max_pending_oauth_states: 1024,
            ..AuthConfig::default()
        })
        .await
        .expect("auth state")
    }

    #[cfg(feature = "http-axum")]
    #[tokio::test]
    async fn auth_state_refuses_oauth_without_provider_credential_encryption() {
        let mut config = crate::authorize::tests::test_auth_config();
        config.token_encryption_key = None;
        let error = AuthState::new(config)
            .await
            .err()
            .expect("OAuth without provider encryption must fail closed");
        assert!(error.to_string().contains("TOKEN_ENCRYPTION_KEY"));
        assert!(error.to_string().contains("encrypted at rest"));
    }

    #[tokio::test]
    async fn resolve_allowed_emails_returns_admin_when_table_is_empty() {
        let state = resolve_state("admin@example.com").await;
        let emails = state.resolve_allowed_emails().await.unwrap();
        assert_eq!(emails, vec!["admin@example.com"]);
    }

    #[tokio::test]
    async fn current_identity_admission_rejects_wrong_domain_and_accepts_allowed_email() {
        let state = resolve_state("employee@example.com").await;
        state
            .store
            .upsert_verified_inbound_identity(
                crate::google::GOOGLE_ISSUER,
                "employee-subject",
                "outsider@evil.example",
                10,
            )
            .await
            .unwrap();
        let identity = crate::VerifiedIdentity::external(
            crate::Authenticator::OauthBearer,
            crate::google::GOOGLE_ISSUER,
            "employee-subject",
        )
        .unwrap();
        let missing = crate::VerifiedIdentity::external(
            crate::Authenticator::OauthBearer,
            crate::google::GOOGLE_ISSUER,
            "missing-subject",
        )
        .unwrap();
        assert!(
            !state
                .is_current_identity_authorized(&missing)
                .await
                .unwrap()
        );
        assert!(
            !state
                .is_current_identity_authorized(&identity)
                .await
                .unwrap()
        );

        state
            .store
            .upsert_verified_inbound_identity(
                crate::google::GOOGLE_ISSUER,
                "employee-subject",
                "employee@example.com",
                11,
            )
            .await
            .unwrap();
        assert!(
            state
                .is_current_identity_authorized(&identity)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn resolve_allowed_emails_includes_db_rows_after_admin() {
        let state = resolve_state("admin@example.com").await;
        state
            .store
            .add_allowed_user("alice@example.com", "admin", "member", now_unix())
            .await
            .unwrap();
        state
            .store
            .add_allowed_user("bob@example.com", "admin", "member", now_unix() + 1)
            .await
            .unwrap();
        let emails = state.resolve_allowed_emails().await.unwrap();
        // Admin is always first; DB rows follow in created_at ASC order.
        assert_eq!(
            emails,
            vec!["admin@example.com", "alice@example.com", "bob@example.com"]
        );
    }

    #[tokio::test]
    async fn resolve_allowed_emails_deduplicates_admin_present_in_db() {
        let state = resolve_state("admin@example.com").await;
        // add_allowed_user lowercases; admin_email may differ in case → still deduped.
        state
            .store
            .add_allowed_user("Admin@Example.COM", "self", "member", now_unix())
            .await
            .unwrap();
        state
            .store
            .add_allowed_user("other@example.com", "admin", "member", now_unix() + 1)
            .await
            .unwrap();
        let emails = state.resolve_allowed_emails().await.unwrap();
        // "admin@example.com" from DB is deduped; "other@example.com" remains.
        assert_eq!(emails, vec!["admin@example.com", "other@example.com"]);
    }

    #[tokio::test]
    async fn auth_state_preserves_public_url_path_prefix_in_google_redirect_uri() {
        let temp = tempdir().expect("tempdir");
        let state = AuthState::new(AuthConfig {
            mode: AuthMode::OAuth,
            public_url: Some(Url::parse("https://lab.example.com/gateway").expect("public url")),
            sqlite_path: temp.path().join("auth.db"),
            key_path: temp.path().join("auth.pem"),
            bootstrap_secret: None,
            allowed_client_redirect_uris: Vec::new(),
            admin_emails: vec!["admin@example.com".to_string()],
            google: GoogleConfig {
                client_id: "client-id".to_string(),
                client_secret: "client-secret".to_string(),
                callback_url: None,
                callback_path: "/auth/google/callback".to_string(),
                scopes: vec![
                    "openid".to_string(),
                    "email".to_string(),
                    "profile".to_string(),
                ],
            },
            token_encryption_key: Some(crate::at_rest::TokenEncryptionKey::from_passphrase(
                "state-test-google-provider-key",
            )),
            access_token_ttl: Duration::from_hours(1),
            refresh_token_ttl: Duration::from_hours(1),
            auth_code_ttl: Duration::from_mins(5),
            register_requests_per_minute: 10,
            authorize_requests_per_minute: 20,
            max_pending_oauth_states: 1024,
            ..AuthConfig::default()
        })
        .await
        .expect("auth state");

        assert_eq!(
            state.google().redirect_uri.as_str(),
            "https://lab.example.com/gateway/auth/google/callback"
        );
    }

    #[tokio::test]
    async fn auth_state_uses_explicit_google_callback_url_without_changing_public_url() {
        let temp = tempdir().expect("tempdir");
        let config = AuthConfig::from_sources(
            [
                ("LAB_AUTH_MODE", "oauth"),
                ("LAB_PUBLIC_URL", "https://issuer.example.com"),
                (
                    "LAB_GOOGLE_CALLBACK_URL",
                    "https://app.example.com/auth/google/callback",
                ),
                ("LAB_GOOGLE_CLIENT_ID", "client-id"),
                ("LAB_GOOGLE_CLIENT_SECRET", "client-secret"),
                ("LAB_AUTH_ADMIN_EMAIL", "admin@example.com"),
                (
                    "LAB_TOKEN_ENCRYPTION_KEY",
                    "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
                ),
                (
                    "LAB_AUTH_SQLITE_PATH",
                    temp.path().join("auth.db").to_str().expect("sqlite path"),
                ),
                (
                    "LAB_AUTH_KEY_PATH",
                    temp.path().join("auth.pem").to_str().expect("key path"),
                ),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_string(), value.to_string())),
        )
        .expect("auth config");
        let state = AuthState::new(config).await.expect("auth state");

        assert_eq!(
            state.config.public_url.as_ref().map(Url::as_str),
            Some("https://issuer.example.com/")
        );
        assert_eq!(
            state.google().redirect_uri.as_str(),
            "https://app.example.com/auth/google/callback"
        );
    }
}

#[cfg(test)]
#[path = "state_candidate_tests.rs"]
mod candidate_tests;

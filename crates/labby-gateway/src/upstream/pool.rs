//! `UpstreamPool` — manages connections to upstream MCP servers.
//!
//! Connects to configured upstreams via HTTP (`StreamableHttpClientTransport`)
//! or stdio (child process), discovers their tools, and caches schemas.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use dashmap::DashMap;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use futures::future::BoxFuture;
use rmcp::RoleClient;
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use labby_auth::upstream::cache::OauthClientCache;
use labby_runtime::gateway_config::UpstreamConfig;

use crate::registry::InProcessService;

use super::types::{UpstreamRuntimeMetadata, UpstreamRuntimeOwner};

#[cfg(test)]
// `panic!` is how tests assert; `panic = "warn"` targets production paths.
#[allow(clippy::panic)]
mod annotation_passthrough_tests;
#[cfg(test)]
#[allow(clippy::panic)] // Explicit negative-path assertions in security regressions.
mod bearer_required_tests;
mod bounded_connect;
mod cache_repair;
mod capability;
mod capability_call;
mod catalog_pagination;
mod catalog_publication;
mod checked_call;
mod checked_call_input;
mod code_mode_files;
mod completion;
mod connect;
pub(crate) use connect::configured_custom_headers;
#[cfg(test)]
pub(crate) use connect::configured_custom_headers_with_env;
mod connect_stdio;
pub(crate) use connect_stdio::STDIO_ENV_ALLOWLIST;
#[cfg(all(test, unix))]
mod connect_stdio_tests;
#[cfg(test)]
mod connect_tests;
#[cfg(all(test, unix))]
mod connect_unix_tests;
mod connection;
mod discover;
mod ensure;
pub mod entries;
pub mod extensions;
mod health;
mod helpers;
mod http_cancellation;
#[cfg(test)]
mod http_timeout_tests;
mod incarnation;
mod legacy_client;
mod lifecycle;
mod lifecycle_compat;
#[cfg(all(test, unix))]
mod lifecycle_fallback_tests;
mod list_changed_refresh;
#[cfg(test)]
// `panic!` is how tests assert; `panic = "warn"` targets production paths.
#[allow(clippy::panic)]
mod list_changed_refresh_tests;
#[cfg(test)]
mod listing_timeout_tests;
mod logging;
#[cfg(any(test, feature = "testkit"))]
pub mod notification_testkit;
mod notifications;
#[cfg(test)]
mod notifications_tests;
mod oauth_invalidation;
#[cfg(test)]
mod pooled_cancellation_tests;
mod probe;
mod rate_limit;
pub(crate) use rate_limit::connect_failure_kind;
#[cfg(test)]
mod probe_active_calls_tests;
mod prompts_exposure;
#[cfg(test)]
mod prompts_exposure_tests;
mod prompts_get;
mod prompts_list;
mod prompts_snapshot;
mod recovery;
mod stdio_secret_env;
#[cfg(all(test, unix))]
mod stdio_secret_env_tests;
pub use recovery::UpstreamRestart;
mod events;
#[cfg(test)]
#[allow(clippy::panic)]
mod legacy_pooled_events_tests;
mod legacy_subscriptions;
mod registration;
mod relay;
mod rolling_transport;
pub use events::{EVENTS_EXTENSION_KEY, UpstreamEventError, UpstreamEvents};
mod relay_cache;
mod relay_input;
#[cfg(test)]
#[allow(clippy::panic)]
mod relay_input_testkit;
#[cfg(test)]
mod relay_input_tests;
#[cfg(test)]
mod rolling_tests;
pub use relay::pooled_client_capabilities;
pub use relay_cache::relay_client_capabilities;
mod relay_cancellation;
#[cfg(test)]
mod relay_cancellation_tests;
#[cfg(test)]
mod resources_exposure_tests;
mod resources_list;
mod resources_read;
mod skills;
mod skills_exposure;
mod skills_read;
#[cfg(all(test, feature = "skills"))]
pub(crate) use skills::OperatorSkill;
#[cfg(all(test, feature = "skills"))]
pub(crate) use skills::OperatorSkillRejection;
#[cfg(feature = "skills")]
pub(crate) use skills::OperatorSkills;
#[cfg(all(test, feature = "skills"))]
pub(crate) use skills_exposure::{SkillExposureDecision, SkillExposureReason};
mod capability_observation;
mod scoped_inventory;
mod scoped_summary;
mod skills_cache;
#[cfg(feature = "skills")]
mod skills_discovery;
mod skills_list;
#[cfg(feature = "skills")]
mod skills_provider;
#[cfg(feature = "skills")]
mod skills_targeted;
mod skills_wire;
mod subject_tool_observation;
mod task_authority;
#[cfg(feature = "skills")]
pub use skills_provider::{SepSkillProvider, SkillSearchResult};
mod skills_tests;
mod spawn_lock;
mod stdio_stderr;
mod stdio_transport;
mod subscription_schedule;
mod subscription_workers;
mod task_route;
mod task_route_error;
pub use task_route_error::{TaskRouteError, task_route_protocol_error};
mod task_route_record;
mod task_route_schema;
mod task_route_store;
mod tasks;
pub use tasks::task_protocol_error;
#[cfg(any(test, feature = "testkit"))]
pub(crate) mod testsupport;
mod tool_call_cancel;
pub use tool_call_cancel::CancelUpstreamOnDrop;
mod tools;
mod tools_call;
mod tools_call_exact;
#[cfg(test)]
// `panic!` is how tests assert; `panic = "warn"` targets production paths.
#[allow(clippy::panic)]
mod tools_exposure_tests;
mod transport_config;
mod usage_record;
mod validate;

pub use capability_call::CapabilityCallError;
pub use catalog_publication::{
    PromptCatalogGeneration, ResourceCatalogGeneration, ResourceTemplateCatalogGeneration,
    ToolCatalogGeneration, WithheldSnapshot,
};
pub(crate) use catalog_publication::{
    PromptCatalogPublicationError, PublishedPromptCatalogSnapshot, PublishedPromptRoute,
    PublishedResourceCatalogSnapshot, PublishedResourceRoute,
    PublishedResourceTemplateCatalogSnapshot, PublishedResourceTemplateRoute,
    PublishedToolCatalogSnapshot, PublishedToolRoute, ResourceCatalogPublicationError,
    ResourceTemplateCatalogPublicationError, ToolCatalogPublicationError,
};
pub(crate) use checked_call::CheckedToolCallError;
pub(crate) use checked_call_input::{
    MAX_CODE_MODE_INPUT_ROUNDS, STATE_ONLY_BACKOFF,
    namespaced_requests as namespaced_input_requests, restore_keys as restore_input_keys,
};
pub use completion::CompletionCatalogGeneration;
pub(crate) use connect_stdio::connect_direct_stdio;
pub(crate) use health::CatalogKnowledge;
use helpers::DEFAULT_RELAY_TIMEOUT;
pub(super) use helpers::DEFAULT_REQUEST_TIMEOUT;
pub use helpers::{
    UPSTREAM_PROMPT_LISTING_ERROR_PREFIX, UPSTREAM_RESOURCE_LISTING_ERROR_PREFIX,
    UpstreamCachedSummary, in_process_upstream_name, redact_resource_uri_for_logging,
    upstream_destructive_from_annotations, upstream_discovery_concurrency,
};
pub(crate) use helpers::{
    cached_upstream_tool, classify_upstream_error, install_max_response_bytes_default,
    install_upstream_discovery_concurrency_default, published_max_response_bytes_default,
    published_upstream_discovery_concurrency_default, upstream_discovery_timeout,
};
pub use list_changed_refresh::{
    LIST_CHANGED_COALESCE_WINDOW, ListChangedKinds, ListChangedRefresher,
};
pub use notifications::UpstreamNotificationEvent;
pub use oauth_invalidation::OAuthSessionInvalidation;
pub(crate) use prompts_get::ExactPromptCallError;
pub use prompts_list::ListedUpstreamPrompt;
pub use relay_input::drop_approval_mark;
pub use resources_list::{ListedUpstreamResource, ListedUpstreamResourceTemplate};
pub(crate) use resources_read::ExactResourceReadError;
pub(crate) use stdio_stderr::{
    install_upstream_stderr_level_default, published_upstream_stderr_level_default,
};
pub use task_route::{TaskCallContext, TaskRouteAuthorization};
pub use task_route_store::TaskRouteStore;
#[cfg(test)]
pub(crate) use tools::MAX_UPSTREAM_RESOURCES;
pub use tools::{
    MAX_UPSTREAM_TOOLS, is_reserved_labby_ui_uri, tool_is_mcp_app_host_visible_for_config,
    upstream_has_mcp_app_ui_owner_for_config,
};
pub(crate) use tools_call_exact::ExactToolCallError;
// Catalog size caps are used by pool child modules directly via `super::tools::*`.
// No external consumer references them through this path, so no `pub use` needed.

/// A cached subject-scoped connection entry.  Holds the live peer plus the
/// tool list that was discovered when the connection was opened.  Protected
/// by the `subject_connect_locks` single-flight gate so only one connect
/// runs per `(upstream, subject)` key at a time.
///
/// See `connection.rs:acquire_or_connect_subject` for the full cache logic
/// (P-C1 fix).
pub(super) struct SubjectScopedConnection {
    pub(super) optional_catalogs: scoped_summary::SubjectOptionalCatalogs,
    /// The full upstream connection (keeps the running service + server task alive).
    pub(super) _connection: UpstreamConnection,
    /// Cloned peer handle — pre-cloned so `acquire_or_connect_subject` can
    /// return it on the cache-hit fast path without re-cloning under write lock.
    pub(super) peer: rmcp::service::Peer<RoleClient>,
    /// Tool list discovered at connect time (avoids a round-trip on
    /// every owner-lookup call).
    pub(super) tools: Arc<[rmcp::model::Tool]>,
    /// Wall-clock instant when this entry was last used.
    pub(super) last_used: Instant,
}

#[derive(Clone)]
pub(super) struct SubjectConnectErrorEntry {
    pub(super) message: String,
    pub(super) recorded_at: Instant,
}

/// Cumulative SEP-2243 recovery counters for one upstream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct HeaderRecoveryMetrics {
    pub(crate) mismatch_detected: u64,
    pub(crate) schema_refreshes: u64,
    pub(crate) retry_successes: u64,
    pub(crate) retry_failures: u64,
}

#[derive(Debug, Default)]
struct HeaderRecoveryCounters {
    mismatch_detected: AtomicU64,
    schema_refreshes: AtomicU64,
    retry_successes: AtomicU64,
    retry_failures: AtomicU64,
}

impl HeaderRecoveryCounters {
    fn snapshot(&self) -> HeaderRecoveryMetrics {
        HeaderRecoveryMetrics {
            mismatch_detected: self.mismatch_detected.load(Ordering::Relaxed),
            schema_refreshes: self.schema_refreshes.load(Ordering::Relaxed),
            retry_successes: self.retry_successes.load(Ordering::Relaxed),
            retry_failures: self.retry_failures.load(Ordering::Relaxed),
        }
    }
}

/// Shared process-lifetime store for per-upstream SEP-2243 recovery counters.
///
/// `GatewayManager` owns one clone and injects it into every replacement pool so
/// gateway reloads cannot erase recovery history. Standalone/test pools get an
/// independent store by default.
#[derive(Debug, Clone, Default)]
pub(crate) struct HeaderRecoveryMetricsStore {
    counters: Arc<DashMap<String, Arc<HeaderRecoveryCounters>>>,
}

impl HeaderRecoveryMetricsStore {
    fn increment_saturating(counter: &AtomicU64) -> u64 {
        match counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            Some(value.saturating_add(1))
        }) {
            Ok(previous) | Err(previous) => previous.saturating_add(1),
        }
    }

    fn counters_for(&self, upstream_name: &str) -> Arc<HeaderRecoveryCounters> {
        Arc::clone(
            self.counters
                .entry(upstream_name.to_string())
                .or_insert_with(|| Arc::new(HeaderRecoveryCounters::default()))
                .value(),
        )
    }

    fn record_mismatch(&self, upstream_name: &str) -> u64 {
        Self::increment_saturating(&self.counters_for(upstream_name).mismatch_detected)
    }

    fn record_refresh(&self, upstream_name: &str) -> u64 {
        Self::increment_saturating(&self.counters_for(upstream_name).schema_refreshes)
    }

    fn record_retry_success(&self, upstream_name: &str) -> u64 {
        Self::increment_saturating(&self.counters_for(upstream_name).retry_successes)
    }

    fn record_retry_failure(&self, upstream_name: &str) -> u64 {
        Self::increment_saturating(&self.counters_for(upstream_name).retry_failures)
    }

    #[must_use]
    fn snapshot(&self, upstream_name: &str) -> HeaderRecoveryMetrics {
        self.counters
            .get(upstream_name)
            .map_or_else(HeaderRecoveryMetrics::default, |entry| entry.snapshot())
    }

    #[cfg(test)]
    pub(crate) fn record_mismatch_for_test(&self, upstream_name: &str) -> u64 {
        self.record_mismatch(upstream_name)
    }
}

/// A warm-up accepted before spawn owns its local publication, including
/// queued work after the caller stops waiting. An abnormal task exit cannot
/// establish clean publication or clear uncertainty.
struct SnapshotWarmupReceipt {
    source: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    lease: Option<Arc<dyn labby_runtime::RuntimeDrainLease>>,
    complete: bool,
}

impl SnapshotWarmupReceipt {
    fn settled(mut self) {
        self.complete = true;
    }
}

impl Drop for SnapshotWarmupReceipt {
    fn drop(&mut self) {
        if !self.complete
            && let Some(source) = &self.source
        {
            source.mark_unknown();
        }
    }
}

/// One call's slot at an upstream. It also retains rolling admission through
/// queued work and any parked relay that takes ownership of this permit.
pub(super) struct UpstreamCallPermit {
    _slot: tokio::sync::OwnedSemaphorePermit,
    /// Held too by a call that does not go first.
    _ordinary: Option<tokio::sync::OwnedSemaphorePermit>,
    _rolling: Option<Arc<dyn labby_runtime::RuntimeDrainLease>>,
}

/// The call slots of one upstream. Calls of a Code Mode client that goes first
/// (`labby_codemode::goes_first`) wait for SLOTS alone. The others need one of
/// ORDINARY before, which is fewer once such a client has called here, so one
/// that goes first finds a slot or waits for the next to end.
#[derive(Clone)]
struct UpstreamCallSlots {
    slots: Arc<tokio::sync::Semaphore>,
    ordinary: Arc<tokio::sync::Semaphore>,
    first_seen: Arc<AtomicBool>,
}

impl UpstreamCallSlots {
    fn new(limit: usize) -> Self {
        Self {
            slots: Arc::new(tokio::sync::Semaphore::new(limit)),
            ordinary: Arc::new(tokio::sync::Semaphore::new(limit)),
            first_seen: Arc::default(),
        }
    }

    /// Take a few of ORDINARY for good, in turn with the calls that wait.
    fn keep_room_for_first(&self, limit: usize) {
        if self.first_seen.swap(true, Ordering::Relaxed) {
            return;
        }
        let kept = labby_codemode::kept_for_first(limit);
        let ordinary = Arc::clone(&self.ordinary);
        tokio::spawn(async move {
            if let Ok(permits) = ordinary.acquire_many_owned(kept as u32).await {
                permits.forget();
            }
        });
    }

    /// How many calls that do not go first can start now.
    fn free(&self) -> usize {
        let ordinary = self.ordinary.available_permits();
        self.slots.available_permits().min(ordinary)
    }
}

/// One permit of SLOTS; QUEUED is set when the call had to wait for it.
async fn take_slot(
    slots: &Arc<tokio::sync::Semaphore>,
    queued: &mut bool,
) -> Result<tokio::sync::OwnedSemaphorePermit, tokio::sync::AcquireError> {
    if let Ok(permit) = Arc::clone(slots).try_acquire_owned() {
        return Ok(permit);
    }
    *queued = true;
    Arc::clone(slots).acquire_owned().await
}

/// Acquired bulkhead permit plus authoritative admission-path observation.
pub(super) struct AcquiredUpstreamCallPermit {
    pub(super) permit: UpstreamCallPermit,
    pub(super) queued: bool,
}

/// Upstream connection pool — holds live connections and discovered tool catalogs.
#[derive(Clone)]
pub struct UpstreamPool {
    /// Immutable process-local identity for this published pool generation.
    revision: u64,
    rolling_source: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    /// Keeps a checked invocation on one live pool while reload drains wait.
    invocation_barrier: Arc<RwLock<()>>,
    /// Discovered upstream state, keyed by upstream name.
    catalog: Arc<RwLock<catalog_publication::CatalogState>>,
    /// Live client connections, keyed by upstream name.
    /// Each is an `Arc<Peer<RoleClient>>` that can `call_tool` / `list_tools`.
    connections: Arc<RwLock<HashMap<String, UpstreamConnection>>>,
    /// Linearizes generic connection/catalog-entry identity publication while allowing
    /// concurrent, consistent routing observations.
    connection_catalog_binding: Arc<RwLock<()>>,
    /// OAuth subject provenance for entries in the generic connection map.
    /// Absence means the generic peer was connected without upstream OAuth.
    generic_oauth_subjects: Arc<RwLock<HashMap<String, String>>>,
    /// Names of upstreams that have `proxy_resources=true`.
    resource_upstreams: Arc<RwLock<Vec<String>>>,
    /// Normalized notification events produced by upstream subscription streams.
    notification_tx: tokio::sync::broadcast::Sender<UpstreamNotificationEvent>,
    /// Cancellation tokens for one active subscriptions/listen stream per upstream.
    subscription_tasks: Arc<RwLock<HashMap<String, Arc<CancellationToken>>>>,
    /// Per-upstream single-flight gates. Only registry lookup holds this mutex;
    /// disjoint snapshots never queue behind another upstream's network I/O.
    resource_snapshot_warmup: Arc<helpers::SnapshotFlights>,
    /// Per-upstream single-flight gates for cold prompt snapshot warm-up.
    prompt_snapshot_warmup: Arc<helpers::SnapshotFlights>,
    /// Last failed prompt warm-up per upstream, keyed to the connection it ran
    /// on. A failed listing leaves no prompt source, so without this an
    /// upstream whose `prompts/list` keeps failing would be re-listed, and
    /// waited on, by every Code Mode run until its breaker opens.
    prompt_warmup_failures:
        Arc<std::sync::Mutex<HashMap<String, (incarnation::ConnectionIncarnation, Instant)>>>,
    /// Upstreams already queued for a background subscription reconcile.
    subscription_refresh_pending: Arc<Mutex<BTreeSet<String>>>,
    /// Cancels queued/in-flight subscription reconcile batches during pool drain.
    subscription_reconcile_cancel: CancellationToken,
    /// Generation-fenced ownership of local subscription setup and workers.
    subscription_workers: subscription_workers::SubscriptionWorkers,
    /// Native resource URIs acknowledged by each upstream subscription.
    subscription_resources: Arc<RwLock<HashMap<String, BTreeSet<String>>>>,
    /// Lock-free gateway-facing snapshot used by synchronous subscription negotiation.
    subscribable_resource_uris: Arc<ArcSwap<BTreeMap<String, BTreeSet<String>>>>,
    /// Per-upstream OAuth managers, keyed by upstream name.
    /// `None` when the server was started without OAuth support.
    oauth_client_cache: Option<OauthClientCache>,
    /// Shared with `OauthClientCache`: readers cover the entire authenticated
    /// connect-and-publish path; credential mutation takes the sole writer.
    oauth_invalidation_barrier: Arc<RwLock<()>>,
    /// One cancellation-independent capacity/rejection drain shared by callers.
    oauth_invalidation_drain: Arc<Mutex<Option<oauth_invalidation::OAuthInvalidationDrain>>>,
    #[cfg(test)]
    oauth_invalidation_drain_probe: Option<Arc<oauth_invalidation::rejection_tests::DrainProbe>>,
    /// Stable config fingerprint for each upstream name. Selective reconcile
    /// replaces changed fingerprints before publishing the new revision so a
    /// request carrying stale config cannot publish or reuse a connection.
    upstream_config_fingerprints: Arc<DashMap<String, String>>,
    /// Ephemeral digests of normalized winning bearer authority. Never logged
    /// or persisted; reconnect intent alone does not invalidate durable tasks.
    upstream_bearer_authorities: Arc<DashMap<String, Option<[u8; 32]>>>,
    /// Trusted definitions for reacquiring durable task routes; never persisted.
    configured_upstreams: Arc<DashMap<String, UpstreamConfig>>,
    /// Background reprobe task cancellation tokens, keyed by upstream name.
    probe_tasks: Arc<RwLock<HashMap<String, Arc<CancellationToken>>>>,
    /// Shared fleet-wide gate for periodic reprobes. Per-upstream tasks retain
    /// independent schedules, but only a bounded number may probe concurrently.
    reprobe_semaphore: Arc<tokio::sync::Semaphore>,
    /// Shared gate for cold subject-scoped catalog fan-outs. Unlike the
    /// per-upstream call bulkheads, this bounds simultaneous OAuth connection
    /// acquisition across the entire fleet and across concurrent callers.
    catalog_fanout_semaphore: Arc<tokio::sync::Semaphore>,
    /// Per-upstream RPC bulkheads. Each upstream receives an independent
    /// semaphore so one slow or reconnecting peer cannot absorb unbounded
    /// concurrent retries.
    call_semaphores: Arc<RwLock<HashMap<String, UpstreamCallSlots>>>,
    /// Per-upstream count of live generations holding each legacy
    /// `resources/subscribe` URI (see `legacy_subscriptions.rs`).
    legacy_subscriptions: legacy_subscriptions::LegacySubscriptions,
    /// Permit count used when lazily creating a per-upstream bulkhead.
    call_concurrency: usize,
    /// Per-upstream lazy connection gates to prevent duplicate cold starts.
    lazy_connect_locks: Arc<RwLock<HashMap<String, Arc<Mutex<()>>>>>,
    /// Reconciles waiting for a connect gate; a connect in progress gives up.
    pending_reconciles: bounded_connect::PendingReconciles,
    /// Cached upstream skill catalogs, keyed by `(upstream, subject)`.
    ///
    /// Sharded per authorization context unconditionally — see
    /// `skills_cache.rs` for why a declared `cacheScope` never widens this.
    skills_cache: Arc<RwLock<HashMap<skills_cache::SkillsCacheKey, skills_cache::CachedSkills>>>,
    /// Monotonic invalidation epoch per skill-cache shard. A refresh captures
    /// the current epoch before I/O and may publish only if it is unchanged,
    /// preventing an in-flight refresh from resurrecting invalidated state.
    skills_cache_epochs: Arc<RwLock<HashMap<String, u64>>>,
    /// Per-key single-flight guards for skill-catalog fetches.
    skills_fetch_locks: Arc<skills_cache::SkillsFetchLocks>,
    /// Tracks detached stale-while-revalidate tasks so pool drain can cancel and await them.
    skills_refresh_tasks: TaskTracker,
    /// Cancels every tracked background Skill refresh when this pool generation drains.
    skills_refresh_cancel: CancellationToken,
    /// Owns long-lived probe and subject/relay sweep tasks so drain can await them.
    lifecycle_tasks: TaskTracker,
    /// Per-`(upstream, subject)` cached connections for the OAuth / subject-scoped
    /// proxy path.  Reused across calls for the same subject so we pay TLS +
    /// `initialize` + `tools/list` only once per idle-TTL window (P-C1 fix).
    ///
    /// Keyed by `(upstream_name, subject)`.
    subject_connections: Arc<RwLock<HashMap<(String, String), SubjectScopedConnection>>>,
    /// Sanitized reason the last connect for an `(upstream, subject)` pair
    /// failed, kept until a connect for that pair succeeds or the pair is
    /// evicted. Identity-scoped views read it so an OAuth upstream whose
    /// subject cannot connect shows why instead of an empty `last_error`.
    subject_connect_errors: Arc<RwLock<HashMap<(String, String), SubjectConnectErrorEntry>>>,
    /// Connect holds after an upstream answered HTTP 429, by `(upstream,
    /// subject)` (empty subject for the shared pool). See `rate_limit.rs`.
    rate_limit_holds: Arc<rate_limit::RateLimitHolds>,
    /// Per-`(upstream, subject)` single-flight locks so concurrent first-requests
    /// for the same key do not open duplicate OAuth connections (mirrors the
    /// `lazy_connect_locks` gate used by the normal pool path).
    subject_connect_locks: Arc<RwLock<HashMap<(String, String), Arc<Mutex<()>>>>>,
    /// Per-`(upstream, downstream-session, oauth-subject)` cached **relay**
    /// connections.
    ///
    /// Distinct from `subject_connections` because the cached connection is
    /// served with a `RelayClientHandler` bound to one specific downstream
    /// agent peer (`UpstreamConnection<RelayClientHandler>`, a different type).
    /// The session component of the key guarantees a cached relay connection is
    /// never reused across agents; the `Option<String>` subject component
    /// guarantees it is never reused across OAuth identities within a session,
    /// so a connection authenticated as subject A can never serve a call made
    /// as subject B (`None` = the non-OAuth/raw proxy path). The capability
    /// fingerprint is also part of the key so a newly negotiated snapshot
    /// cannot drop a connection still serving an older in-flight request.
    /// See `pool/relay.rs`.
    relay_connections:
        Arc<RwLock<HashMap<relay_cache::RelayCacheKey, relay_cache::RelayCachedConnection>>>,
    /// Single-flight locks for the relay-connection cache, mirroring
    /// `subject_connect_locks`. Keyed identically to `relay_connections`.
    relay_connect_locks: Arc<RwLock<HashMap<relay_cache::RelayCacheKey, Arc<Mutex<()>>>>>,
    /// Relayed calls parked while an MRTR client answers a legacy upstream's
    /// server-to-client request, keyed by the `requestState` Labby minted.
    /// In-memory only: a retry must reach this Labby instance.
    relay_inputs: Arc<relay_input::RelayInputStore>,
    /// Ephemeral live relay companions for tasks created by this pool generation.
    /// Durable routing/authorization metadata lives in task_route_store.
    task_routes: Arc<RwLock<HashMap<String, tasks::TaskRoute>>>,
    /// Fixed stripes single-flight cold task acquisition without holding the
    /// upstream-wide definition gate across remote I/O. Warm sends bypass them.
    task_connect_locks: [Arc<Mutex<()>>; 64],
    /// Durable public-to-native task routing metadata. This store never owns
    /// live peers, relay connections, access tokens, or secrets.
    task_route_store: Option<Arc<TaskRouteStore>>,
    /// Cancellation token for the background subject-connection sweep task.
    /// `None` until the first subject-scoped connect arms it; cancelled and
    /// cleared on `drain_for_swap` (P-H2). Mirrors the `probe_tasks` lifecycle.
    subject_sweep_task: Arc<RwLock<Option<Arc<CancellationToken>>>>,
    /// Request/session identity stamped onto spawned stdio upstreams.
    runtime_origin: Option<String>,
    /// Structured owner metadata stamped onto spawned stdio upstreams.
    runtime_owner: Option<UpstreamRuntimeOwner>,
    /// Maximum time to wait for an upstream tool/resource/prompt response.
    request_timeout: Duration,
    /// Maximum time to wait for one *relayed* upstream tool call. Longer than
    /// `request_timeout` because a relayed call blocks on a human answering an
    /// elicitation forwarded from the upstream — see `pool/relay.rs`.
    relay_timeout: Duration,
    /// Whether long-lived upstreams get periodic health/reconnect tasks.
    auto_reconnect: Arc<AtomicBool>,
    /// Optional connector for in-process (built-in) service peers.
    /// When set, built-in lab services are reachable via the upstream pool.
    in_process_connector: Option<InProcessConnector>,
    /// Single-flight guard + last-attempt timestamp for
    /// `ensure_in_process_service_peers`: concurrent catalog builds serialize
    /// here (only one registers; the rest re-check and find entries present),
    /// and a persistently failing peer is retried at most once per cooldown
    /// window instead of on every catalog build. `Arc`-shared so pool clones
    /// serialize on the same guard.
    in_process_ensure_state: Arc<Mutex<Option<Instant>>>,
    /// Shared `reqwest::Client` used for ALL non-OAuth HTTP upstream connections.
    ///
    /// `reqwest::Client` is internally `Arc`-wrapped and holds a connection pool:
    /// sharing it means TLS sessions and keep-alive connections are reused across
    /// upstreams rather than rebuilt on every `connect_http_upstream` call (P-M10).
    pub(super) shared_http_client: Arc<reqwest::Client>,
    /// Optional call-usage recorder. `None` (the default) disables telemetry
    /// capture entirely — most tests and any pool built without an explicit
    /// `.with_usage_store(...)` call never touch SQLite.
    pub(super) usage_store: Option<Arc<crate::usage::UsageStore>>,
    /// Shared per-upstream SEP-2243 recovery metrics. Gateway-managed pools
    /// inherit one process-lifetime store across pool replacement.
    header_recovery_metrics_store: HeaderRecoveryMetricsStore,
    /// Test-local serialization counters live on the pool so parallel catalog
    /// tests cannot contaminate each other's measurement oracles.
    #[cfg(test)]
    pub(super) merged_prompt_measurements: Arc<AtomicUsize>,
    #[cfg(test)]
    pub(super) merged_resource_measurements: Arc<AtomicUsize>,
}

/// Type-erased-over-lifecycle running client service.
///
/// The handler type remains stable for pool and relay caches, while a legacy
/// fallback can wrap it to override the initialize protocol version without
/// discarding server-to-client callbacks.
pub(super) enum UpstreamClientService<H>
where
    H: rmcp::ClientHandler,
{
    Direct(rmcp::service::RunningService<RoleClient, H>),
    Versioned(rmcp::service::RunningService<RoleClient, legacy_client::VersionedClientHandler<H>>),
}

impl<H> From<rmcp::service::RunningService<RoleClient, H>> for UpstreamClientService<H>
where
    H: rmcp::ClientHandler,
{
    fn from(service: rmcp::service::RunningService<RoleClient, H>) -> Self {
        Self::Direct(service)
    }
}

impl<H> UpstreamClientService<H>
where
    H: rmcp::ClientHandler,
{
    pub(super) fn peer(&self) -> &rmcp::service::Peer<RoleClient> {
        match self {
            Self::Direct(service) => service.peer(),
            Self::Versioned(service) => service.peer(),
        }
    }

    pub(super) fn service(&self) -> &H {
        match self {
            Self::Direct(service) => service.service(),
            Self::Versioned(service) => service.service().inner(),
        }
    }

    pub(super) async fn close_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<rmcp::service::QuitReason>, tokio::task::JoinError> {
        match self {
            Self::Direct(service) => service.close_with_timeout(timeout).await,
            Self::Versioned(service) => service.close_with_timeout(timeout).await,
        }
    }
}

impl UpstreamClientService<()> {
    /// Publish a pooled legacy connection's notifications on the pool's bus.
    /// A 2026-07-28 connection delivers them on `subscriptions/listen`
    /// instead, so this does nothing for it.
    fn attach_pooled_events(
        &self,
        upstream: &str,
        events: tokio::sync::broadcast::Sender<UpstreamNotificationEvent>,
    ) {
        if let Self::Versioned(service) = self {
            service.service().pooled_events().attach(upstream, events);
        }
    }

    #[cfg(test)]
    pub(super) fn pooled_events_attached(&self) -> bool {
        matches!(self, Self::Versioned(service) if service.service().pooled_events().is_attached())
    }
}

/// A live connection to an upstream MCP server.
///
/// Generic over the client handler `H` (default `()`). Almost every connection
/// uses the unit handler `()` — which advertises no client input capability
/// and, on a legacy connection, refuses server→client requests with
/// `method_not_found` and publishes its notifications once installed (see
/// `legacy_client::PooledLegacyEvents`) — and is stored in the pool maps as
/// `UpstreamConnection<()>`. The relay path (`pool/relay.rs`) constructs an
/// `UpstreamConnection<RelayClientHandler>` for a dedicated connection that
/// answers elicitation/sampling/roots for the downstream agent. Only the
/// `serve()` handler differs; every field below (peer ops, process reaping,
/// shutdown) is handler-agnostic.
pub struct UpstreamConnection<H = ()>
where
    H: rmcp::ClientHandler,
{
    /// The running client service handle — kept alive to maintain the connection.
    _client_service: UpstreamClientService<H>,
    /// Background task holding an in-process server alive when applicable.
    _server_task: Option<tokio::task::JoinHandle<()>>,
    /// The peer handle for making requests.
    pub(crate) peer: rmcp::service::Peer<RoleClient>,
    /// Runtime metadata for process-backed upstreams.
    pub(crate) runtime: UpstreamRuntimeMetadata,
    header_refresh: Arc<Mutex<Option<Instant>>>,
    incarnation: Option<incarnation::ConnectionIncarnation>,
}

impl UpstreamConnection<()> {
    /// Called when the connection becomes an upstream's shared pooled
    /// connection; see [`legacy_client::PooledLegacyEvents`].
    pub(super) fn attach_pooled_events(
        &self,
        upstream: &str,
        events: tokio::sync::broadcast::Sender<UpstreamNotificationEvent>,
    ) {
        self._client_service.attach_pooled_events(upstream, events);
    }

    #[cfg(test)]
    pub(super) fn pooled_events_attached(&self) -> bool {
        self._client_service.pooled_events_attached()
    }
}

impl<H> UpstreamConnection<H>
where
    H: rmcp::ClientHandler,
{
    pub(super) fn handler(&self) -> &H {
        self._client_service.service()
    }

    /// Build a live upstream connection from its rmcp handles.
    ///
    /// The running service and optional server task are intentionally retained
    /// as private keepalive fields for the connection's lifetime.
    #[must_use]
    pub fn new(
        client_service: rmcp::service::RunningService<RoleClient, H>,
        server_task: Option<tokio::task::JoinHandle<()>>,
        peer: rmcp::service::Peer<RoleClient>,
        runtime: UpstreamRuntimeMetadata,
    ) -> Self {
        Self::new_with_client_service(client_service.into(), server_task, peer, runtime)
    }

    #[must_use]
    pub(super) fn new_with_client_service(
        client_service: UpstreamClientService<H>,
        server_task: Option<tokio::task::JoinHandle<()>>,
        peer: rmcp::service::Peer<RoleClient>,
        mut runtime: UpstreamRuntimeMetadata,
    ) -> Self {
        if let Some(info) = peer.peer_info() {
            if let Some(server_info) = info.server_info.as_ref() {
                runtime.server_name = Some(server_info.name.clone());
                runtime.server_version = Some(server_info.version.clone());
            }
            runtime.protocol_version = Some(info.protocol_version.to_string());
        }
        Self {
            _client_service: client_service,
            _server_task: server_task,
            peer,
            runtime,
            header_refresh: Default::default(),
            incarnation: None,
        }
    }
}

static NEXT_POOL_REVISION: AtomicU64 = AtomicU64::new(1);

pub struct InProcessRegistration {
    pub connection: Option<UpstreamConnection>,
    pub tools: Vec<rmcp::model::Tool>,
    pub entry_name: Arc<str>,
    pub upstream_name: String,
}

pub type InProcessConnector = Arc<
    dyn Fn(Box<dyn InProcessService>) -> BoxFuture<'static, anyhow::Result<InProcessRegistration>>
        + Send
        + Sync,
>;

#[cfg(test)]
type TestUpstreamConnector = Arc<
    dyn Fn(
            UpstreamConfig,
        ) -> BoxFuture<
            'static,
            anyhow::Result<(Option<UpstreamConnection>, Vec<rmcp::model::Tool>)>,
        > + Send
        + Sync,
>;

impl UpstreamPool {
    #[must_use]
    pub fn revision_label(&self) -> String {
        format!("pool:{}", self.revision)
    }

    /// Create a new empty pool.
    #[must_use]
    pub fn new() -> Self {
        // reqwest is built workspace-wide with "rustls-no-provider" (root
        // Cargo.toml) so it never silently pulls in aws-lc-rs; a rustls
        // crypto provider must be installed before the first TLS-capable
        // client is built. `crates/labby/src/entrypoint.rs::run()` does this
        // for the real binary; test binaries never go through it, so this
        // call is also needed here. Idempotent -- Err just means a provider
        // (this one) is already installed, safe to ignore.
        drop(rustls::crypto::ring::default_provider().install_default());
        // Build a shared reqwest::Client that lives for the pool's lifetime.
        // All non-OAuth HTTP connects reuse this client so TLS sessions and
        // keep-alive connections are pooled across upstreams (P-M10).
        let shared_http_client = Arc::new(
            reqwest::Client::builder()
                // The operation/relay owner bounds the complete MCP call. A
                // body deadline here would terminate long-lived SSE responses
                // before the caller's configured budget expires.
                .connect_timeout(DEFAULT_REQUEST_TIMEOUT)
                .redirect(super::http_client::same_origin_redirect_policy())
                .build()
                .expect("upstream HTTP client must build with redirect policy"),
        );
        let (notification_tx, _notification_rx) = Self::notification_channel();
        Self {
            revision: NEXT_POOL_REVISION.fetch_add(1, Ordering::Relaxed),
            rolling_source: None,
            invocation_barrier: Arc::new(RwLock::new(())),
            catalog: Arc::new(RwLock::new(catalog_publication::CatalogState::new())),
            connections: Arc::new(RwLock::new(HashMap::new())),
            connection_catalog_binding: Arc::new(RwLock::new(())),
            generic_oauth_subjects: Arc::new(RwLock::new(HashMap::new())),
            resource_upstreams: Arc::new(RwLock::new(Vec::new())),
            notification_tx,
            subscription_tasks: Arc::new(RwLock::new(HashMap::new())),
            resource_snapshot_warmup: Arc::default(),
            prompt_snapshot_warmup: Arc::default(),
            prompt_warmup_failures: Arc::default(),
            subscription_refresh_pending: Arc::new(Mutex::new(BTreeSet::new())),
            subscription_reconcile_cancel: CancellationToken::new(),
            subscription_workers: subscription_workers::SubscriptionWorkers::default(),
            subscription_resources: Arc::new(RwLock::new(HashMap::new())),
            subscribable_resource_uris: Arc::new(ArcSwap::from_pointee(BTreeMap::new())),
            oauth_client_cache: None,
            oauth_invalidation_barrier: Arc::new(RwLock::new(())),
            oauth_invalidation_drain: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            oauth_invalidation_drain_probe: None,
            upstream_config_fingerprints: Arc::new(DashMap::new()),
            upstream_bearer_authorities: Arc::new(DashMap::new()),
            configured_upstreams: Arc::new(DashMap::new()),
            probe_tasks: Arc::new(RwLock::new(HashMap::new())),
            reprobe_semaphore: Arc::new(tokio::sync::Semaphore::new(
                upstream_discovery_concurrency(None),
            )),
            catalog_fanout_semaphore: Arc::new(tokio::sync::Semaphore::new(
                upstream_discovery_concurrency(None),
            )),
            call_semaphores: Arc::new(RwLock::new(HashMap::new())),
            legacy_subscriptions: legacy_subscriptions::LegacySubscriptions::default(),
            call_concurrency: helpers::upstream_call_concurrency(),
            lazy_connect_locks: Arc::new(RwLock::new(HashMap::new())),
            pending_reconciles: bounded_connect::PendingReconciles::default(),
            skills_cache: Arc::new(RwLock::new(HashMap::new())),
            skills_cache_epochs: Arc::new(RwLock::new(HashMap::new())),
            skills_fetch_locks: Arc::new(skills_cache::SkillsFetchLocks::default()),
            skills_refresh_tasks: TaskTracker::new(),
            skills_refresh_cancel: CancellationToken::new(),
            lifecycle_tasks: TaskTracker::new(),
            subject_connections: Arc::new(RwLock::new(HashMap::new())),
            subject_connect_errors: Arc::new(RwLock::new(HashMap::new())),
            rate_limit_holds: Arc::new(rate_limit::RateLimitHolds::default()),
            subject_connect_locks: Arc::new(RwLock::new(HashMap::new())),
            relay_connections: Arc::new(RwLock::new(HashMap::new())),
            relay_connect_locks: Arc::new(RwLock::new(HashMap::new())),
            relay_inputs: Arc::new(relay_input::RelayInputStore::default()),
            task_routes: Arc::new(RwLock::new(HashMap::new())),
            task_connect_locks: std::array::from_fn(|_| Arc::new(Mutex::new(()))),
            task_route_store: None,
            subject_sweep_task: Arc::new(RwLock::new(None)),
            runtime_origin: None,
            runtime_owner: None,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            relay_timeout: DEFAULT_RELAY_TIMEOUT,
            auto_reconnect: Arc::new(AtomicBool::new(false)),
            in_process_connector: None,
            in_process_ensure_state: Arc::new(Mutex::new(None)),
            shared_http_client,
            usage_store: None,
            header_recovery_metrics_store: HeaderRecoveryMetricsStore::default(),
            #[cfg(test)]
            merged_prompt_measurements: Arc::new(AtomicUsize::new(0)),
            #[cfg(test)]
            merged_resource_measurements: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Attach a connector for in-process (built-in) service peers.
    ///
    /// When provided, built-in lab services are registered as in-process
    /// upstream peers rather than external HTTP/stdio connections.
    #[must_use]
    pub fn with_in_process_connector(mut self, connector: InProcessConnector) -> Self {
        self.in_process_connector = Some(connector);
        self
    }

    /// Attach the per-`(upstream, subject)` OAuth client cache so the pool can
    /// authenticate OAuth-protected upstreams.
    ///
    /// Must be called before `discover_all` for OAuth upstreams to connect successfully.
    #[must_use]
    pub fn with_oauth_client_cache(mut self, cache: OauthClientCache) -> Self {
        self.oauth_invalidation_barrier = cache.invalidation_barrier();
        self.oauth_client_cache = Some(cache);
        self
    }

    fn oauth_lifecycle_epoch(
        &self,
        upstream: &str,
        subject: &str,
    ) -> Option<labby_auth::upstream::cache::OAuthLifecycleEpoch> {
        self.oauth_client_cache
            .as_ref()
            .map(|cache| cache.lifecycle_epoch_for(upstream, subject))
    }

    async fn oauth_publication_guard(
        &self,
        expected_epoch: Option<&labby_auth::upstream::cache::OAuthLifecycleEpoch>,
    ) -> anyhow::Result<Option<tokio::sync::OwnedRwLockReadGuard<()>>> {
        let Some(expected_epoch) = expected_epoch else {
            return Ok(None);
        };
        let guard = self.oauth_invalidation_barrier.clone().read_owned().await;
        if expected_epoch.is_current() {
            Ok(Some(guard))
        } else {
            Err(anyhow::anyhow!(
                "OAuth credentials changed while the upstream connection was being built"
            ))
        }
    }

    #[must_use]
    pub fn with_runtime_origin(mut self, origin: Option<String>) -> Self {
        self.runtime_origin = origin;
        self
    }

    #[must_use]
    pub fn with_runtime_owner(mut self, owner: Option<UpstreamRuntimeOwner>) -> Self {
        self.runtime_owner = owner;
        self
    }

    #[must_use]
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Override the per-upstream RPC concurrency bulkhead. Existing lazily
    /// created semaphores are discarded so the new limit applies consistently.
    #[must_use]
    pub fn with_upstream_call_concurrency(mut self, limit: usize) -> Self {
        self.call_concurrency = limit.clamp(1, 128);
        self.call_semaphores = Arc::new(RwLock::new(HashMap::new()));
        self
    }

    /// Attach installation-owned admission before publishing or using the
    /// pool. Local call permits alone are not whole-source settlement proof.
    #[must_use]
    pub fn with_rolling_source(
        mut self,
        source: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    ) -> Self {
        self.rolling_source = source;
        self
    }

    fn enter_rolling(&self) -> Result<Option<Arc<dyn labby_runtime::RuntimeDrainLease>>, String> {
        self.rolling_source
            .as_ref()
            .map(|source| {
                source
                    .enter()
                    .ok_or_else(|| "upstream admission is closed for a rolling update".to_string())
            })
            .transpose()
    }

    fn enter_snapshot_warmup(&self) -> Result<SnapshotWarmupReceipt, String> {
        Ok(SnapshotWarmupReceipt {
            source: self.rolling_source.clone(),
            lease: self.enter_rolling()?,
            complete: false,
        })
    }

    pub(super) async fn acquire_catalog_fanout_permit(&self) -> Result<UpstreamCallPermit, String> {
        let rolling = self.enter_rolling()?;
        self.acquire_catalog_fanout_permit_owned(rolling).await
    }

    // The outer fan-out already owns its local operation. Keep the same
    // admission through the per-peer queue, rather than re-admitting it.
    async fn acquire_catalog_fanout_permit_owned(
        &self,
        rolling: Option<Arc<dyn labby_runtime::RuntimeDrainLease>>,
    ) -> Result<UpstreamCallPermit, String> {
        Arc::clone(&self.catalog_fanout_semaphore)
            .acquire_owned()
            .await
            .map(|permit| UpstreamCallPermit {
                _slot: permit,
                _ordinary: None,
                _rolling: rolling,
            })
            .map_err(|_| "subject catalog concurrency gate was closed".to_string())
    }

    pub(super) async fn acquire_upstream_call_permit(
        &self,
        upstream_name: &str,
    ) -> Result<UpstreamCallPermit, String> {
        self.acquire_upstream_call_permit_observed(upstream_name)
            .await
            .map(|acquired| acquired.permit)
    }

    pub(super) async fn acquire_upstream_call_permit_observed(
        &self,
        upstream_name: &str,
    ) -> Result<AcquiredUpstreamCallPermit, String> {
        let rolling = self.enter_rolling()?;
        let slots = self.upstream_call_slots(upstream_name).await;
        let mut queued = false;
        let ordinary = if labby_codemode::goes_first() {
            slots.keep_room_for_first(self.call_concurrency);
            None
        } else {
            Some(take_slot(&slots.ordinary, &mut queued).await)
        };
        let ordinary = ordinary.transpose();
        match (ordinary, take_slot(&slots.slots, &mut queued).await) {
            (Ok(ordinary), Ok(slot)) => Ok(AcquiredUpstreamCallPermit {
                permit: UpstreamCallPermit {
                    _slot: slot,
                    _ordinary: ordinary,
                    _rolling: rolling,
                },
                queued,
            }),
            _ => Err(format!(
                "upstream `{upstream_name}` concurrency gate was closed"
            )),
        }
    }

    async fn upstream_call_slots(&self, upstream_name: &str) -> UpstreamCallSlots {
        if let Some(existing) = self.call_semaphores.read().await.get(upstream_name) {
            return existing.clone();
        }
        let mut slots = self.call_semaphores.write().await;
        slots
            .entry(upstream_name.to_string())
            .or_insert_with(|| UpstreamCallSlots::new(self.call_concurrency))
            .clone()
    }

    async fn upstream_call_semaphore(&self, upstream_name: &str) -> Arc<tokio::sync::Semaphore> {
        self.upstream_call_slots(upstream_name).await.slots
    }

    /// Fence heartbeat-driven replacement against this upstream's RPCs.
    /// Acquiring every permit atomically both proves idle and keeps a new call
    /// from dispatching until the replacement has finished. Busy peers defer;
    /// they are never waited on or cancelled by a catalog heartbeat.
    pub(super) async fn try_acquire_upstream_reconnect_permit(
        &self,
        upstream_name: &str,
    ) -> Result<Option<UpstreamCallPermit>, String> {
        let rolling = self.enter_rolling()?;
        let permits = u32::try_from(self.call_concurrency)
            .map_err(|_| "upstream concurrency limit is invalid".to_string())?;
        match self
            .upstream_call_semaphore(upstream_name)
            .await
            .try_acquire_many_owned(permits)
        {
            Ok(permit) => Ok(Some(UpstreamCallPermit {
                _slot: permit,
                _ordinary: None,
                _rolling: rolling,
            })),
            Err(tokio::sync::TryAcquireError::NoPermits) => Ok(None),
            Err(tokio::sync::TryAcquireError::Closed) => Err(format!(
                "upstream `{upstream_name}` concurrency gate was closed"
            )),
        }
    }

    /// Return the exact stdio child generation backing a pooled or
    /// subject-scoped request. HTTP and in-process connections return `None`.
    pub(super) async fn connection_generation(
        &self,
        upstream_name: &str,
        subject: Option<&str>,
    ) -> Option<u64> {
        if let Some(subject) = subject {
            return self
                .subject_connections
                .read()
                .await
                .get(&(upstream_name.to_string(), subject.to_string()))
                .and_then(|entry| entry._connection.runtime.generation);
        }
        self.connections
            .read()
            .await
            .get(upstream_name)
            .and_then(|connection| connection.runtime.generation)
    }

    /// Set the deadline for relayed upstream tool calls (the elicitation-relay
    /// path). Defaults to `DEFAULT_RELAY_TIMEOUT` (5 minutes) so a human has
    /// time to answer an elicitation without the call timing out.
    #[must_use]
    pub fn with_relay_timeout(mut self, timeout: Duration) -> Self {
        self.relay_timeout = timeout;
        self
    }

    /// Enable periodic recovery for disconnected upstream MCP servers.
    #[must_use]
    pub fn with_auto_reconnect(self, enabled: bool) -> Self {
        self.set_auto_reconnect(enabled);
        self
    }

    /// Update periodic recovery for an already-published long-lived pool.
    pub(crate) fn set_auto_reconnect(&self, enabled: bool) {
        self.auto_reconnect.store(enabled, Ordering::Relaxed);
    }

    /// Startup preparation checks that recovery is not currently armed in
    /// the owner-created fresh pool. This observation is not a drain proof.
    pub(crate) async fn startup_recovery_is_unarmed(&self) -> bool {
        let tasks = self.probe_tasks.read().await;
        !self.auto_reconnect.load(Ordering::Relaxed) && tasks.is_empty()
    }

    /// Arm recovery tasks for configured long-lived upstreams.
    pub(crate) async fn ensure_recovery_tasks(&self, configs: &[UpstreamConfig]) {
        {
            let mut tasks = self.probe_tasks.write().await;
            if !self.auto_reconnect.load(Ordering::Relaxed) {
                for (_, cancellation) in tasks.drain() {
                    cancellation.cancel();
                }
                return;
            }
        }
        for config in configs.iter().filter(|config| config.enabled) {
            self.ensure_probe_task(config.clone()).await;
        }
    }

    /// Attach a call-usage recorder. `None` explicitly disables capture even
    /// if the caller previously wired one — used by tests that want a clean
    /// pool without reconstructing it.
    #[must_use]
    pub fn with_usage_store(mut self, store: Option<Arc<crate::usage::UsageStore>>) -> Self {
        self.usage_store = store;
        self
    }

    /// Attach the durable MCP task route store. Task creation fails closed when
    /// no store is configured or when its write cannot commit.
    #[must_use]
    pub fn with_task_route_store(mut self, store: Arc<TaskRouteStore>) -> Self {
        self.task_route_store = Some(store);
        self
    }

    #[cfg(any(test, feature = "testkit"))]
    pub async fn usage_row_count_for_tests(&self) -> i64 {
        let Some(store) = self.usage_store.as_ref() else {
            return 0;
        };
        store
            .with_conn(|connection| {
                connection
                    .query_row("SELECT COUNT(*) FROM upstream_calls", [], |row| row.get(0))
                    .map_err(crate::usage::store::sqlite_error)
            })
            .await
            .expect("test usage count")
    }

    /// Configured wall-clock request budget used by surface adapters that must
    /// compose multiple upstream passes under one absolute deadline.
    pub fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    /// Configured wall-clock budget for an MRTR-capable relayed request.
    pub fn relay_timeout(&self) -> Duration {
        self.relay_timeout
    }

    /// Whether a call-usage recorder is wired for this pool. `usage_store`
    /// itself is `pub(super)` (only visible to `pool/` descendant modules,
    /// e.g. `pool/usage_record.rs`); this accessor is the sanctioned way for
    /// code outside the `upstream` module tree (e.g. gateway manager tests)
    /// to observe whether telemetry capture is enabled.
    #[must_use]
    pub fn usage_store_is_wired(&self) -> bool {
        self.usage_store.is_some()
    }

    /// Reuse an externally owned SEP-2243 metrics store. GatewayManager uses
    /// this so every pool generation contributes to one process-lifetime view.
    #[must_use]
    pub(crate) fn with_header_recovery_metrics_store(
        mut self,
        store: HeaderRecoveryMetricsStore,
    ) -> Self {
        self.header_recovery_metrics_store = store;
        self
    }

    pub(super) fn record_header_mismatch_detected(&self, upstream_name: &str) -> u64 {
        self.header_recovery_metrics_store
            .record_mismatch(upstream_name)
    }

    pub(super) fn record_header_schema_refresh(&self, upstream_name: &str) -> u64 {
        self.header_recovery_metrics_store
            .record_refresh(upstream_name)
    }

    pub(super) fn record_header_schema_retry_success(&self, upstream_name: &str) -> u64 {
        self.header_recovery_metrics_store
            .record_retry_success(upstream_name)
    }

    pub(super) fn record_header_schema_retry_failure(&self, upstream_name: &str) -> u64 {
        self.header_recovery_metrics_store
            .record_retry_failure(upstream_name)
    }

    /// Snapshot cumulative SEP-2243 recovery activity for one upstream.
    #[must_use]
    pub(crate) fn header_recovery_metrics(&self, upstream_name: &str) -> HeaderRecoveryMetrics {
        self.header_recovery_metrics_store.snapshot(upstream_name)
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn header_recovery_is_empty_for_tests(&self, upstream_name: &str) -> bool {
        self.header_recovery_metrics(upstream_name) == HeaderRecoveryMetrics::default()
    }
}

impl Default for UpstreamPool {
    fn default() -> Self {
        Self::new()
    }
}

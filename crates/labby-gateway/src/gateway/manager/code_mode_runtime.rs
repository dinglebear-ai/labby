//! Code Mode runtime readiness and catalog freshness: upstream warm-up,
//! single-flight catalog reprobe with TTL coalescing, and the rendered-catalog
//! cache used by the `search` surface.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::StreamExt as _;
use tokio::time::Instant;

use crate::gateway::SHARED_GATEWAY_OAUTH_SUBJECT;
use crate::gateway::code_mode::{
    CodeModeExecutionSource, CodeModeHistoryEntry, CodeModeSourceLookup,
};
use crate::upstream::pool::{
    CatalogKnowledge, ToolCatalogGeneration, UpstreamPool, connect_failure_kind,
};
use crate::upstream::types::{UpstreamCapability, UpstreamRuntimeOwner, UpstreamTool};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{CodeModeConfig, GatewayConfig, UpstreamConfig};

use super::code_mode_checks::CodeModeReprobeFailure;
use super::{CodeModeEmbeddingFlight, CodeModeRefreshFlight, CodeModeRefreshKey, GatewayManager};

/// How long a waiter may reuse the successful refresh it waited behind.
const CATALOG_REFRESH_TTL: std::time::Duration = std::time::Duration::from_secs(30);
/// How long a run that has tools to offer waits for its re-check of upstreams
/// it already knows. A prompt answer is still used by that run.
const CATALOG_RECHECK_WAIT: std::time::Duration = std::time::Duration::from_millis(250);
/// Limit the request-path OAuth probe; missing subjects continue warming in
/// the background when a public catalog is already usable.
const CODE_MODE_SUBJECT_ENUMERATION_BUDGET: std::time::Duration = std::time::Duration::from_secs(1);

#[cfg(not(test))]
const CATALOG_CACHE_SYNC_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
#[cfg(test)]
const CATALOG_CACHE_SYNC_INTERVAL: std::time::Duration = std::time::Duration::from_millis(20);

/// Cooldown after a TEI failure before the next attempt is tried. Hardcoded
/// per the plan's YAGNI cut — long enough that a flapping/restarting TEI
/// container isn't hit on every search call, short enough that recovery is
/// picked up within one working session.
const SEMANTIC_SEARCH_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);

static CODE_MODE_WARM_UP_IN_FLIGHT: OnceLock<tokio::sync::Mutex<BTreeSet<String>>> =
    OnceLock::new();
#[cfg(test)]
const CODE_MODE_WARM_UP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

struct CodeModeWarmUpAdmission(Arc<AtomicUsize>);

impl CodeModeWarmUpAdmission {
    fn try_acquire(active: &Arc<AtomicUsize>, limit: usize) -> Option<Self> {
        active
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current < limit).then_some(current + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(active)))
    }
}

impl Drop for CodeModeWarmUpAdmission {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) fn code_mode_warm_up_timeout(
    upstream: &UpstreamConfig,
    request_timeout: std::time::Duration,
) -> std::time::Duration {
    crate::upstream::pool::upstream_discovery_timeout(upstream, request_timeout)
        .saturating_add(std::time::Duration::from_secs(5))
}

fn merge_visible_catalog_tools(
    global: Vec<UpstreamTool>,
    subject_scoped: Vec<UpstreamTool>,
) -> Vec<UpstreamTool> {
    let mut by_identity = BTreeMap::new();
    for tool in global.into_iter().chain(subject_scoped) {
        by_identity
            .entry((tool.upstream_name.to_string(), tool.tool.name.to_string()))
            .or_insert(tool);
    }
    // No global cap: the Code Mode catalog never enters model context, and a
    // global cap silently hid every upstream sorting after the cutoff. Each
    // upstream is already bounded by `MAX_UPSTREAM_TOOLS` at discovery.
    by_identity.into_values().collect()
}

async fn healthy_tools_with_generation(
    pool: &UpstreamPool,
    allowed: Option<&BTreeSet<String>>,
) -> (Vec<UpstreamTool>, Option<ToolCatalogGeneration>) {
    let before = pool
        .published_tool_catalog()
        .await
        .ok()
        .map(|snapshot| snapshot.generation());
    // Read per upstream: `healthy_tools_allowed` caps the combined catalog,
    // which would drop late-sorting upstreams from Code Mode.
    let mut tools = Vec::new();
    for upstream in pool
        .routable_upstream_names(UpstreamCapability::Tools)
        .await
    {
        if upstream_allowed(&upstream, allowed) {
            tools.extend(pool.healthy_tools_for_upstream(&upstream).await);
        }
    }
    let after = pool
        .published_tool_catalog()
        .await
        .ok()
        .map(|snapshot| snapshot.generation());
    let generation = if before == after { before } else { None };
    (tools, generation)
}

fn upstream_allowed(upstream: &str, allowed_upstreams: Option<&BTreeSet<String>>) -> bool {
    allowed_upstreams.is_none_or(|allowed| allowed.contains(upstream))
}

/// Whether the catalog holds no tools from a REAL upstream.
///
/// The all-upstreams-down hard error is gated on the healthy tool set being
/// empty. FU-1 plants synthetic `__in_process__*` builtin peers into that same
/// catalog, so a plain `is_empty()` check silently went dead the moment one
/// builtin registered — turning "every upstream you configured is
/// unreachable" into a normal-looking `Ok` with a builtin-only catalog, on
/// both the cold-connect and the warm branch. Excluding the synthetic entries
/// keeps the error contract intact for real upstreams while still letting the
/// builtin catalog serve (which is the point of registering before the
/// refresh).
async fn no_real_upstream_tools(
    pool: &UpstreamPool,
    allowed_upstreams: Option<&BTreeSet<String>>,
) -> bool {
    all_tools_are_in_process(&pool.healthy_tools_allowed(allowed_upstreams).await)
}

/// Shared by both emptiness guards so the synthetic-peer exclusion cannot
/// drift between the warm and cold-connect branches.
fn all_tools_are_in_process(tools: &[UpstreamTool]) -> bool {
    tools.iter().all(|tool| {
        tool.upstream_name
            .starts_with(labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX)
    })
}

/// Wall-clock a Code Mode catalog build may spend contacting upstreams:
/// half the configured execution timeout, so proxy generation leaves the
/// sandbox roughly the other half (less the broker's response reserve and
/// catalog rendering). Shared by one-shot CLI cold-connects and the long-lived
/// MCP refresh path so neither surface can consume the whole execution budget.
fn catalog_connect_budget(code_mode: &CodeModeConfig) -> std::time::Duration {
    std::time::Duration::from_millis(code_mode.timeout_ms) / 2
}

/// Restore configuration order after concurrent probes settle in arbitrary
/// order, so the rendered proxy is stable across runs. (The live catalog path
/// orders alphabetically instead; both orders are deterministic.)
fn sort_tools_by_config_order(tools: &mut [UpstreamTool], upstreams: &[UpstreamConfig]) {
    let position: std::collections::HashMap<&str, usize> = upstreams
        .iter()
        .enumerate()
        .map(|(index, upstream)| (upstream.name.as_str(), index))
        .collect();
    tools.sort_by_key(|tool| {
        position
            .get(tool.upstream_name.as_ref())
            .copied()
            .unwrap_or(usize::MAX)
    });
}

impl GatewayManager {
    pub(crate) async fn catalog_render_flight(
        &self,
        fingerprint: &str,
    ) -> Arc<crate::gateway::code_mode::CatalogRenderFlight> {
        let mut flights = self.code_mode_catalog_render_flights.lock().await;
        flights.retain(|_, flight| flight.strong_count() > 0);
        if let Some(flight) = flights.get(fingerprint).and_then(std::sync::Weak::upgrade) {
            return flight;
        }
        let flight = Arc::new(crate::gateway::code_mode::CatalogRenderFlight::default());
        flights.insert(fingerprint.to_string(), Arc::downgrade(&flight));
        flight
    }

    pub async fn code_mode_config(&self) -> CodeModeConfig {
        self.config.read().await.code_mode.clone()
    }

    /// Nonblocking snapshot for synchronous MCP server discovery. When a config
    /// transaction owns the lock, advertise the limits resource instead of stale defaults.
    #[must_use]
    pub fn code_mode_config_snapshot(&self) -> Option<CodeModeConfig> {
        self.config
            .try_read()
            .ok()
            .map(|config| config.code_mode.clone())
    }

    /// Location of the one-shot CLI catalog cache: the product path unless a
    /// test injected an isolated file.
    pub(crate) fn code_mode_catalog_cache_path(&self) -> PathBuf {
        #[cfg(test)]
        if let Some(path) = &self.code_mode_catalog_cache_path {
            return path.clone();
        }
        crate::gateway::code_mode::catalog_cache::cache_path()
    }

    #[cfg(test)]
    pub(crate) fn set_code_mode_catalog_cache_path_for_tests(&mut self, path: PathBuf) {
        self.code_mode_catalog_cache_path = Some(path);
    }

    /// Shared, long-lived Code Mode warm-runner pool (Perf H1).
    ///
    /// The broker checks out a runner from this pool per execution. The pool is
    /// `Arc`-shared across every `Clone` of the manager so a single set of
    /// long-lived runner processes serves all surfaces.
    pub(crate) fn code_mode_runner_pool(&self) -> &Arc<crate::gateway::code_mode::RunnerPool> {
        &self.code_mode_runner_pool
    }

    /// Drain the Code Mode runner pool before the hosting runtime exits.
    pub async fn shutdown_code_mode_runner_pool(&self) {
        self.code_mode_runner_pool.shutdown().await;
    }

    /// Hold receipt observation across the run and final local persistence,
    /// separate from the runner's process/retirement lease.
    pub fn begin_code_mode_receipt_owner(&self) -> labby_codemode::CodeModeReceiptOwner {
        self.code_mode_runner_pool.begin_receipt_owner()
    }

    /// A real Code Mode execution request can prepare authority or notices
    /// before reaching its runner/receipt owner. It cannot retain unused proof.
    pub fn withdraw_unused_code_mode_qualification(&self) {
        self.code_mode_runner_pool.withdraw_unused_qualification();
    }

    pub async fn record_code_mode_history(&self, owner: [u8; 32], entry: CodeModeHistoryEntry) {
        self.code_mode_history.lock().await.push(owner, entry);
    }

    pub async fn record_code_mode_source(&self, source: CodeModeExecutionSource) {
        self.code_mode_source_store.lock().await.push(source);
    }

    pub async fn resolve_code_mode_source(
        &self,
        execution_id: &str,
        lookup: &CodeModeSourceLookup,
    ) -> Result<CodeModeExecutionSource, ToolError> {
        self.code_mode_source_store
            .lock()
            .await
            .resolve(execution_id, lookup)
    }

    pub async fn code_mode_history_snapshot(&self) -> Vec<CodeModeHistoryEntry> {
        self.code_mode_history.lock().await.snapshot()
    }

    pub async fn code_mode_history_snapshot_for_owner(
        &self,
        owner: &[u8; 32],
    ) -> Vec<CodeModeHistoryEntry> {
        self.code_mode_history
            .lock()
            .await
            .snapshot_for_owner(owner)
    }

    pub async fn code_mode_enabled(&self) -> bool {
        self.config.read().await.code_mode.enabled
    }

    /// Whether the read-only `codemode_read` entry point is advertised and callable.
    pub async fn code_mode_read_tool_enabled(&self) -> bool {
        self.config.read().await.code_mode.read_tool_enabled
    }

    /// Ensure the upstream pool is warm and every enabled upstream has its tool
    /// list connected. Cloudflare-parity: there is no vector/lexical code-mode
    /// index to build — the `search` tool runs the caller's JS over the live
    /// catalog. When `wait_for_refresh` is set, connect upstreams synchronously
    /// so the first cold call sees a populated catalog; otherwise fire-and-forget.
    #[allow(dead_code)]
    pub async fn ensure_search_runtime_ready(
        &self,
        wait_for_refresh: bool,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
    ) -> Result<(), ToolError> {
        self.ensure_search_runtime_ready_allowed(wait_for_refresh, owner, oauth_subject, None)
            .await
    }

    async fn ensure_search_runtime_ready_allowed(
        &self,
        wait_for_refresh: bool,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
        allowed_upstreams: Option<&BTreeSet<String>>,
    ) -> Result<(), ToolError> {
        let cfg = self.config.read().await.clone();
        if !cfg.code_mode.enabled {
            return Ok(());
        }

        let pool = self.ensure_lazy_upstream_pool(owner).await?;
        if wait_for_refresh {
            let mut failures = Vec::new();
            for upstream in cfg
                .upstream
                .iter()
                .filter(|u| u.enabled && upstream_allowed(&u.name, allowed_upstreams))
            {
                if upstream.oauth.is_some() && oauth_subject.is_none() {
                    continue;
                }
                let subject = upstream.oauth.as_ref().and(oauth_subject);
                if let Err(err) = pool
                    .ensure_tools_for_upstream(upstream, subject, owner)
                    .await
                {
                    failures.push(CodeModeReprobeFailure::new(upstream, err.to_string()));
                }
            }
            if !failures.is_empty() && no_real_upstream_tools(&pool, allowed_upstreams).await {
                let details = failures
                    .iter()
                    .map(|failure| format!("{}: {}", failure.upstream, failure.message))
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(ToolError::Sdk {
                    sdk_kind: connect_failure_kind(
                        failures.iter().map(|failure| failure.rate_limited),
                    )
                    .to_string(),
                    message: format!("failed to connect upstreams for code mode: {details}"),
                });
            }
        } else {
            self.spawn_code_mode_upstream_connections(
                pool,
                &cfg,
                owner,
                oauth_subject,
                allowed_upstreams,
            )
            .await;
        }
        Ok(())
    }

    /// Make UPSTREAM_NAME's tools known, connecting when they are not. A
    /// catalog kept from a lost connection will do.
    pub async fn ensure_upstream_tool_runtime_ready(
        &self,
        upstream_name: &str,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
    ) -> Result<(), ToolError> {
        self.ensure_upstream_ready(upstream_name, owner, oauth_subject, false)
            .await
    }

    /// Give UPSTREAM_NAME an open connection, for a caller about to send a
    /// pooled request. A failed restart keeps the catalog but no connection,
    /// which is enough to list tools and not to call one.
    pub async fn ensure_upstream_call_ready(
        &self,
        upstream_name: &str,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
    ) -> Result<(), ToolError> {
        self.ensure_upstream_ready(upstream_name, owner, oauth_subject, true)
            .await
    }

    async fn ensure_upstream_ready(
        &self,
        upstream_name: &str,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
        connected: bool,
    ) -> Result<(), ToolError> {
        let Some(upstream) = self.upstream_config(upstream_name).await else {
            return Err(ToolError::Sdk {
                sdk_kind: "unknown_upstream".to_string(),
                message: format!("unknown upstream `{upstream_name}`"),
            });
        };

        let pool = self.ensure_lazy_upstream_pool(owner).await?;

        let subject = upstream.oauth.as_ref().and(oauth_subject);
        let ensured = if connected {
            pool.ensure_connection_for_upstream(&upstream, subject, owner)
                .await
        } else {
            pool.ensure_tools_for_upstream(&upstream, subject, owner)
                .await
        };
        ensured.map_err(|err| {
                if let Some(error) = err.downcast_ref::<ToolError>() {
                    return error.clone();
                }
                if let Some(error) = err.downcast_ref::<labby_auth::upstream::types::OauthError>() {
                    return ToolError::Sdk {
                        sdk_kind: error.kind().to_owned(),
                        message: labby_runtime::agent_error::sanitize_error_text(&error.to_string(), 512),
                    };
                }
                let recovery = if subject.is_some_and(|subject| subject != SHARED_GATEWAY_OAUTH_SUBJECT)
                    && upstream.oauth.as_ref().is_some_and(|oauth| !oauth.credential.is_google_provider())
                {
                    " If credentials are missing, use the native gateway action gateway.oauth.authorize with this upstream name from a lab-scoped connector for the same account (lab:read alone cannot create credentials), open its authorization_url in a browser signed into the same Labby account, then retry. Do not repeat shared gateway authorization or request admin scope for a restricted connector."
                } else { "" };
                ToolError::Sdk {
                    sdk_kind: connect_failure_kind([UpstreamPool::connect_rate_limit_applies(
                        &upstream,
                        &err.to_string(),
                    )])
                    .to_string(),
                    message: format!("failed to connect upstream `{upstream_name}`: {err}{recovery}"),
                }
            })?;
        Ok(())
    }

    async fn ensure_lazy_upstream_pool(
        &self,
        owner: Option<&UpstreamRuntimeOwner>,
    ) -> Result<Arc<UpstreamPool>, ToolError> {
        if self.runtime.publication_closed() {
            return Err(ToolError::internal_message(
                "upstream pool publication is closed",
            ));
        }
        // Published pools are owned by configuration reconciliation. A request
        // snapshot must never reseed them or overwrite their recovery policy.
        if let Some(pool) = self.runtime.current_pool().await {
            return Ok(pool);
        }

        let _init_guard = self.lazy_pool_init.lock().await;
        let _publication = self.publication_barrier.write().await;
        if self.runtime.publication_closed() {
            return Err(ToolError::internal_message(
                "upstream pool publication is closed",
            ));
        }
        if let Some(pool) = self.runtime.current_pool_sync() {
            return Ok(pool);
        }
        // Read current configuration inside the publication boundary, after
        // waiting for any reload, rather than using the caller's older snapshot.
        let cfg = self.config.read().await.clone();
        let base_pool = self
            .new_base_pool(
                cfg.upstream_request_timeout(),
                cfg.upstream_relay_timeout(),
                cfg.gateway.auto_reconnect,
            )
            .with_runtime_owner(Some(owner.cloned().unwrap_or_else(|| {
                UpstreamRuntimeOwner {
                    surface: "dispatch".to_string(),
                    subject: Some(SHARED_GATEWAY_OAUTH_SUBJECT.to_string()),
                    request_id: None,
                    session_id: None,
                    client_name: None,
                    raw: None,
                }
            })));
        let pool = Arc::new(base_pool);
        pool.seed_lazy_upstreams(&cfg.upstream).await;
        if !self.runtime.try_swap(Some(Arc::clone(&pool))).await {
            return Err(ToolError::internal_message(
                "upstream pool publication is closed",
            ));
        }
        pool.ensure_recovery_tasks(&cfg.upstream).await;
        Ok(pool)
    }

    #[allow(dead_code)]
    pub async fn code_mode_catalog_tools(
        &self,
        allow_cold_connect: bool,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
    ) -> Result<Vec<UpstreamTool>, ToolError> {
        self.code_mode_catalog_tools_allowed(allow_cold_connect, owner, oauth_subject, None)
            .await
    }

    pub async fn code_mode_catalog_tools_allowed(
        &self,
        allow_cold_connect: bool,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
        allowed_upstreams: Option<&BTreeSet<String>>,
    ) -> Result<Vec<UpstreamTool>, ToolError> {
        self.code_mode_catalog_tools_allowed_with_generation(
            allow_cold_connect,
            owner,
            oauth_subject,
            allowed_upstreams,
        )
        .await
        .map(|(tools, _)| tools)
    }

    pub(crate) async fn code_mode_catalog_tools_allowed_with_generation(
        &self,
        allow_cold_connect: bool,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
        allowed_upstreams: Option<&BTreeSet<String>>,
    ) -> Result<(Vec<UpstreamTool>, Option<ToolCatalogGeneration>), ToolError> {
        // FU-1 (issue #210, lab-48z4k): builtin services join the Code Mode
        // catalog as in-process upstream peers so schema and capability
        // arrive together. Root scope only — a ProtectedSubset route's
        // allowlist should never contain the synthetic `__in_process__*`
        // names, and the downstream `upstream_allowed` filter keeps protected
        // routes builtin-free. Gated on the config flag so a gateway with
        // Code Mode disabled never plants synthetic entries into the shared
        // pool. Runs BEFORE the upstream refresh so an all-upstreams-down
        // gateway still serves the builtin catalog: the refresh's hard-error
        // path fires only when the healthy tool set is empty, and the builtin
        // `gateway` tool is most needed exactly when every upstream is broken.
        // A caller who only goes without the administrators' upstreams has an
        // allowlist that names the peers.
        if allowed_upstreams.is_none_or(|allowed| {
            allowed.iter().any(|name| {
                name.starts_with(labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX)
            })
        }) {
            let enabled = self.config.read().await.code_mode.enabled;
            if enabled {
                let pool = self.ensure_lazy_upstream_pool(owner).await?;
                let registry = self.builtin_service_registry();
                pool.ensure_in_process_service_peers(registry.as_ref())
                    .await;
            }
        }
        // The long-lived pool already reprobes configured upstreams in the
        // background when auto-reconnect is enabled. Once a real tool is
        // available, a request can use that catalog instead of waiting for an
        // unrelated slow upstream to consume the full refresh budget.
        let warm_config_generation = self.current_runtime_config_generation();
        let mut warm_global = None;
        let has_warm_catalog = if allow_cold_connect {
            let auto_reconnect = self.config.read().await.gateway.auto_reconnect;
            if auto_reconnect {
                if let Some(pool) = self.current_pool().await {
                    let (tools, generation) =
                        healthy_tools_with_generation(&pool, allowed_upstreams).await;
                    if all_tools_are_in_process(&tools) {
                        false
                    } else {
                        warm_global = Some((pool, tools, generation));
                        true
                    }
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };
        let mut refresh_timed_out = false;
        if allow_cold_connect && !has_warm_catalog {
            let budget = {
                let cfg = self.config.read().await;
                catalog_connect_budget(&cfg.code_mode)
            };
            match tokio::time::timeout(
                budget,
                self.refresh_code_mode_catalog_allowed(owner, oauth_subject, allowed_upstreams),
            )
            .await
            {
                Ok(result) => result?,
                Err(_) => {
                    refresh_timed_out = true;
                    tracing::warn!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "code_mode.refresh_catalog",
                        budget_ms = budget.as_millis(),
                        "Code Mode catalog refresh exceeded its wall-clock budget; using already healthy upstreams"
                    );
                }
            }
        } else if !allow_cold_connect {
            self.ensure_search_runtime_ready_allowed(
                false,
                owner,
                oauth_subject,
                allowed_upstreams,
            )
            .await?;
        }
        // The startup watcher can republish config during warm-up. Take the
        // subject snapshot now and reuse only a matching public projection.
        let guard = self.publication_barrier.read().await;
        let config_generation = self.current_runtime_config_generation();
        let publication = self.runtime.published_pool_snapshot();
        let pool_generation = publication.generation();
        let Some(pool) = publication.into_pool() else {
            return Ok((Vec::new(), None));
        };
        let subject_config = match oauth_subject {
            Some(subject) => Some((subject, self.config.read().await.clone())),
            None => None,
        };
        drop(guard);
        let (global, generation) = match warm_global {
            Some((warm_pool, tools, generation))
                if warm_config_generation == config_generation
                    && Arc::ptr_eq(&warm_pool, &pool) =>
            {
                (tools, generation)
            }
            _ => healthy_tools_with_generation(&pool, allowed_upstreams).await,
        };
        if has_warm_catalog {
            self.schedule_code_mode_catalog_cache_sync(Arc::clone(&pool))
                .await;
        }
        let subject_scoped = if let Some((subject, cfg)) = subject_config {
            if has_warm_catalog {
                self.spawn_code_mode_upstream_connections(
                    Arc::clone(&pool),
                    &cfg,
                    owner,
                    Some(subject),
                    allowed_upstreams,
                )
                .await;
            }
            let tools = pool
                .subject_scoped_upstream_tools_allowed_with_deadline(
                    &cfg.upstream,
                    subject,
                    allowed_upstreams,
                    // Uncapped across upstreams; each is bounded at discovery.
                    usize::MAX,
                    CODE_MODE_SUBJECT_ENUMERATION_BUDGET,
                )
                .await;
            // Discovery can overlap an in-place reload or a pool replacement.
            let _publication = self.publication_barrier.read().await;
            if self.current_runtime_config_generation() != config_generation
                || self.current_pool_publication_generation() != pool_generation
            {
                return Ok((Vec::new(), None));
            }
            tools
        } else {
            Vec::new()
        };
        // Subject-only descriptors have their own lifecycle. An empty addition
        // leaves the bracketed public projection valid for any caller.
        let public_only = subject_scoped.is_empty();
        let visible = merge_visible_catalog_tools(global, subject_scoped);
        if refresh_timed_out && all_tools_are_in_process(&visible) {
            return Err(ToolError::Sdk {
                sdk_kind: "upstream_connect_error".to_string(),
                message: "Code Mode catalog refresh timed out before any real upstream was usable"
                    .to_string(),
            });
        }
        Ok((visible, if public_only { generation } else { None }))
    }

    /// Background recovery keeps the live pool current; publish its healthy
    /// non-OAuth tools to the separate one-shot CLI cache at a bounded rate.
    /// The old synchronous full-fleet refresh performed this write as a side
    /// effect, so the warm fast path needs an independent publication path.
    async fn schedule_code_mode_catalog_cache_sync(&self, pool: Arc<UpstreamPool>) {
        let mut next = self.code_mode_cache_sync_after.lock().await;
        let now = Instant::now();
        let pool_identity = Arc::as_ptr(&pool) as usize;
        if next.is_some_and(|(identity, deadline)| identity == pool_identity && now < deadline) {
            return;
        }
        *next = Some((pool_identity, now + CATALOG_CACHE_SYNC_INTERVAL));
        drop(next);

        let manager = self.clone();
        tokio::spawn(async move {
            if !manager
                .current_pool()
                .await
                .is_some_and(|current| Arc::ptr_eq(&current, &pool))
            {
                return;
            }
            let cfg = manager.config.read().await.clone();
            let mut updates = Vec::new();
            for upstream in cfg
                .upstream
                .iter()
                .filter(|u| u.enabled && u.oauth.is_none())
            {
                let tools = pool.healthy_tools_for_upstream(&upstream.name).await;
                if !tools.is_empty() {
                    updates.push(
                        crate::gateway::code_mode::catalog_cache::CatalogCacheUpdate {
                            upstream_name: upstream.name.clone(),
                            fingerprint: crate::gateway::code_mode::catalog_cache::fingerprint(
                                upstream,
                            ),
                            tools,
                        },
                    );
                }
            }
            if updates.is_empty()
                || !manager
                    .current_pool()
                    .await
                    .is_some_and(|current| Arc::ptr_eq(&current, &pool))
            {
                return;
            }
            crate::gateway::code_mode::catalog_cache::merge_and_store(
                manager.code_mode_catalog_cache_path(),
                updates,
                Vec::new(),
            )
            .await;
        });
    }

    /// One-shot CLI variant of `code_mode_catalog_tools`: serve the codemode
    /// proxy catalog from the on-disk cache, connecting only upstreams whose
    /// cache entry is missing, stale, or fingerprint-mismatched. OAuth upstreams
    /// are subject-scoped, so they are probed on every run (when a subject is
    /// present, which the gateway host always supplies) and never cached.
    ///
    /// A one-shot `labby code run` must not connect the full upstream
    /// fleet per invocation just to generate the `codemode.*` proxy. Tool calls
    /// still resolve live (`resolve_code_mode_upstream_tool` ensures the target
    /// upstream), so a stale cache can only mis-shape the proxy — `callTool`
    /// remains the always-fresh escape hatch. The same path serves
    /// `snippets.exec`, whose executions run on the CLI surface.
    ///
    /// Uncached upstreams are probed concurrently (bounded by
    /// `upstream_discovery_concurrency()`) under a wall-clock budget of half the
    /// configured Code Mode timeout, so proxy generation leaves the sandbox
    /// roughly the other half. This runs inside the broker's proxy-generation
    /// deadline, and a per-upstream discovery timeout is as long as or longer
    /// than that whole deadline (30s HTTP, 60s stdio by default against a 30s
    /// Code Mode timeout): a serial pass let one stalled stdio child spend the
    /// entire budget before any other upstream was reached, and a pass cut off
    /// by the deadline persisted nothing, so every later run was just as cold.
    ///
    /// Partial is loud and never empty: upstreams that fail, are still
    /// connecting, or were never attempted when the budget ends are omitted
    /// from the proxy and are named in a warning; a pass that would leave the
    /// catalog with nothing from cache and nothing connected is an error
    /// instead. Every upstream that did complete is persisted even when the
    /// budget cut the pass short.
    ///
    /// An upstream whose probe genuinely *failed* is additionally recorded as a
    /// short-lived negative cache entry and skipped while that window holds, so
    /// a fleet of dead upstreams stops re-consuming the cold-connect budget on
    /// every invocation. Being cut off by the budget is not a failure and is
    /// never suppressed. Suppression expires on its own and any config edit
    /// clears it, so a recovered upstream returns without operator action.
    #[allow(dead_code)]
    pub async fn code_mode_catalog_tools_cached(
        &self,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
    ) -> Result<Vec<UpstreamTool>, ToolError> {
        self.code_mode_catalog_tools_cached_allowed(owner, oauth_subject, None)
            .await
    }

    pub async fn code_mode_catalog_tools_cached_allowed(
        &self,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
        allowed_upstreams: Option<&BTreeSet<String>>,
    ) -> Result<Vec<UpstreamTool>, ToolError> {
        use crate::gateway::code_mode::catalog_cache;

        let cfg = self.config.read().await.clone();
        // The enabled flag controls synthetic MCP advertisement. Native saved
        // workflows still need authorized, bounded metadata in raw-tool mode.
        if allowed_upstreams.is_some_and(BTreeSet::is_empty) {
            return Ok(Vec::new());
        }

        let cache_path = self.code_mode_catalog_cache_path();
        let cache = catalog_cache::CatalogCache::load_from(&cache_path);
        let mut tools = Vec::new();
        let mut cache_hits = 0usize;
        // Upstreams skipped outright because a recent failure is still
        // suppressed. Reported like any other omission so a partial catalog
        // never goes unexplained.
        let mut suppressed: Vec<String> = Vec::new();
        // Upstreams that need a live probe, carrying the fingerprint their
        // fresh tools are stored under (`None` for subject-scoped OAuth probes,
        // which are never cached).
        let mut pending: Vec<(UpstreamConfig, Option<String>)> = Vec::new();
        for upstream in cfg
            .upstream
            .iter()
            .filter(|u| u.enabled && upstream_allowed(&u.name, allowed_upstreams))
        {
            if upstream.oauth.is_some() {
                if oauth_subject.is_some() {
                    pending.push((upstream.clone(), None));
                }
                continue;
            }
            let fingerprint = catalog_cache::fingerprint(upstream);
            if let Some(cached) = cache.fresh_tools(&upstream.name, &fingerprint) {
                cache_hits += 1;
                tools.extend(cached);
                continue;
            }
            if cache.probe_suppressed(&upstream.name, &fingerprint) {
                suppressed.push(upstream.name.clone());
                continue;
            }
            pending.push((upstream.clone(), Some(fingerprint)));
        }
        if pending.is_empty() {
            if !suppressed.is_empty() {
                if cache_hits == 0 {
                    tracing::warn!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "code_mode.catalog_cache",
                        suppressed_upstreams = ?suppressed,
                        "one-shot Code Mode catalog has no usable upstreams"
                    );
                    return Err(ToolError::Sdk {
                        sdk_kind: "upstream_connect_error".to_string(),
                        message: format!(
                            "no Code Mode upstream connected for the one-shot catalog: \
                             all upstreams are suppressed by recent probe failures: {}",
                            suppressed.join(", ")
                        ),
                    });
                }
                warn_suppressed(&suppressed);
            }
            sort_tools_by_config_order(&mut tools, &cfg.upstream);
            return Ok(tools);
        }

        // Rotate cold admissions across CLI invocations. Budget cancellation
        // records progress, not a failure or a suppression of slow upstreams.
        if let Some(cursor) = cache.probe_cursor.as_deref()
            && let Some(last) = cfg.upstream.iter().position(|entry| entry.name == cursor)
        {
            pending.sort_by_key(|(entry, _)| {
                let index = cfg
                    .upstream
                    .iter()
                    .position(|candidate| candidate.name == entry.name)
                    .unwrap_or(0);
                (index + cfg.upstream.len() - (last + 1) % cfg.upstream.len()) % cfg.upstream.len()
            });
        }
        let pending_order = pending
            .iter()
            .map(|(entry, _)| entry.name.clone())
            .collect::<Vec<_>>();
        let pool = self.ensure_lazy_upstream_pool(owner).await?;
        let concurrency = crate::upstream::pool::upstream_discovery_concurrency(
            cfg.gateway.upstream_discovery_concurrency,
        );
        let budget = catalog_connect_budget(&cfg.code_mode);
        let deadline = Instant::now() + budget;
        let fingerprints: BTreeMap<String, Option<String>> = pending
            .iter()
            .map(|(upstream, fingerprint)| (upstream.name.clone(), fingerprint.clone()))
            .collect();
        let mut outstanding: BTreeSet<String> = fingerprints.keys().cloned().collect();
        // `buffer_unordered` polls at most `concurrency` probes at once, so at
        // the deadline the rest were never attempted; report them as such.
        let started: Arc<std::sync::Mutex<BTreeSet<String>>> = Arc::default();
        let owner_cloned = owner.cloned();
        let oauth_subject_cloned = oauth_subject.map(ToOwned::to_owned);
        let mut probes = Box::pin(
            futures::stream::iter(pending)
                .map(|(upstream, fingerprint)| {
                    let pool = Arc::clone(&pool);
                    let owner = owner_cloned.clone();
                    let oauth_subject = oauth_subject_cloned.clone();
                    let started = Arc::clone(&started);
                    async move {
                        started
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert(upstream.name.clone());
                        let subject = upstream.oauth.as_ref().and(oauth_subject.as_deref());
                        let outcome = pool
                            .ensure_tools_for_upstream(&upstream, subject, owner.as_ref())
                            .await;
                        let live = match (&outcome, subject) {
                            (Err(_), _) => Vec::new(),
                            (Ok(_), Some(subject)) => {
                                pool.subject_scoped_upstream_tools_allowed(
                                    std::slice::from_ref(&upstream),
                                    subject,
                                    None,
                                )
                                .await
                            }
                            (Ok(_), None) => pool.healthy_tools_for_upstream(&upstream.name).await,
                        };
                        (upstream, fingerprint, outcome.map(|_| live))
                    }
                })
                .buffer_unordered(concurrency),
        );

        let mut updates = Vec::new();
        let mut connected = 0usize;
        let mut failures = Vec::new();
        let mut rate_limited = Vec::new();
        let mut failed_upstream_names = Vec::new();
        let mut failed_probes = Vec::new();
        let budget_exhausted = loop {
            match tokio::time::timeout_at(deadline, probes.next()).await {
                Ok(Some((upstream, fingerprint, Ok(live)))) => {
                    outstanding.remove(&upstream.name);
                    connected += 1;
                    if let Some(fingerprint) = fingerprint {
                        updates.push(catalog_cache::CatalogCacheUpdate {
                            upstream_name: upstream.name.clone(),
                            fingerprint,
                            tools: live.clone(),
                        });
                    }
                    tools.extend(live);
                }
                Ok(Some((upstream, _, Err(error)))) => {
                    outstanding.remove(&upstream.name);
                    tracing::debug!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "code_mode.catalog_cache",
                        upstream = %upstream.name,
                        error = %error,
                        "upstream connect failed; omitting from codemode proxy and \
                         suppressing retries briefly"
                    );
                    failed_upstream_names.push(upstream.name.clone());
                    rate_limited.push(UpstreamPool::connect_rate_limit_applies(
                        &upstream,
                        &error.to_string(),
                    ));
                    failures.push(format!("{}: {error}", upstream.name));
                    // Only this arm is a real failure. The budget-exhausted
                    // paths below are not, and must not be suppressed.
                    if let Some(Some(fingerprint)) = fingerprints.get(&upstream.name) {
                        failed_probes.push(catalog_cache::CatalogCacheFailure {
                            upstream_name: upstream.name.clone(),
                            fingerprint: fingerprint.clone(),
                        });
                    }
                }
                Ok(None) => break false,
                Err(_elapsed) => break true,
            }
        };
        // Dropping the stream cancels in-flight connects the same way the
        // per-upstream discovery timeout does; the stdio process-group guard
        // reaps any child that was still starting.
        drop(probes);

        let mut in_flight = Vec::new();
        let mut not_attempted = Vec::new();
        if budget_exhausted {
            let started = started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            for name in outstanding {
                // A connect also refreshes the upstream's resource and prompt
                // caches after its tools are installed, so a probe cut off in
                // that tail is still a connected upstream: keep its tools.
                if let Some(Some(fingerprint)) = fingerprints.get(&name) {
                    let live = pool.healthy_tools_for_upstream(&name).await;
                    if !live.is_empty() {
                        connected += 1;
                        updates.push(catalog_cache::CatalogCacheUpdate {
                            upstream_name: name.clone(),
                            fingerprint: fingerprint.clone(),
                            tools: live.clone(),
                        });
                        tools.extend(live);
                        continue;
                    }
                }
                if started.contains(&name) {
                    in_flight.push(name);
                } else {
                    not_attempted.push(name);
                }
            }
        }
        let probe_cursor = {
            let started = started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pending_order
                .into_iter()
                .rev()
                .find(|name| started.contains(name))
        };
        catalog_cache::merge_and_store_with_cursor(
            cache_path,
            updates,
            failed_probes,
            probe_cursor,
        )
        .await;

        // Partial means partial, not empty: with nothing served from cache and
        // nothing connected, the proxy would offer no upstream helpers at all,
        // and a silent empty catalog is exactly what the broker's fail-closed
        // contract forbids.
        if cache_hits == 0 && connected == 0 {
            // Upstreams that did not fail are missing for another reason.
            let others = [&suppressed, &in_flight, &not_attempted]
                .iter()
                .any(|names| !names.is_empty());
            let sdk_kind =
                connect_failure_kind(rate_limited.into_iter().chain(others.then_some(false)));
            let mut details = failures;
            if !suppressed.is_empty() {
                details.push(format!(
                    "suppressed by recent probe failures: {}",
                    suppressed.join(", ")
                ));
            }
            if !in_flight.is_empty() {
                details.push(format!(
                    "still connecting when the {}ms cold-connect budget ended: {}",
                    budget.as_millis(),
                    in_flight.join(", ")
                ));
            }
            if !not_attempted.is_empty() {
                details.push(format!(
                    "not attempted within the cold-connect budget: {}",
                    not_attempted.join(", ")
                ));
            }
            tracing::warn!(
                surface = "dispatch",
                service = "gateway",
                action = "code_mode.catalog_cache",
                failed_upstreams = ?failed_upstream_names,
                suppressed_upstreams = ?suppressed,
                in_flight_upstreams = ?in_flight,
                not_attempted_upstreams = ?not_attempted,
                budget_ms = budget.as_millis(),
                "one-shot Code Mode catalog has no usable upstreams"
            );
            return Err(ToolError::Sdk {
                sdk_kind: sdk_kind.to_string(),
                message: format!(
                    "no Code Mode upstream connected for the one-shot catalog: {}",
                    details.join("; ")
                ),
            });
        }
        if !failed_upstream_names.is_empty() {
            tracing::warn!(
                surface = "dispatch",
                service = "gateway",
                action = "code_mode.catalog_cache",
                failed_upstreams = ?failed_upstream_names,
                "one-shot Code Mode catalog is partial because upstream probes failed"
            );
        }
        if !suppressed.is_empty() {
            warn_suppressed(&suppressed);
        }
        if !in_flight.is_empty() || !not_attempted.is_empty() {
            tracing::info!(
                surface = "dispatch",
                service = "gateway",
                action = "code_mode.catalog_cache",
                budget_ms = budget.as_millis(),
                in_flight_upstreams = ?in_flight,
                not_attempted_upstreams = ?not_attempted,
                "cold-connect budget exhausted; omitting unfinished upstreams from codemode proxy (not cached)"
            );
        }
        sort_tools_by_config_order(&mut tools, &cfg.upstream);
        Ok(tools)
    }

    /// Refresh the transient Code Mode catalog from live upstream metadata.
    ///
    /// This is intentionally a manager-level policy for cold catalogs and
    /// installations without background recovery. When auto-reconnect is on,
    /// the pool's periodic probes keep a warm catalog current and requests skip
    /// this refresh.
    ///
    /// Every enabled upstream is checked, but once any of them has tools to
    /// offer, only an upstream this refresh is the first to contact is waited
    /// for, up to its own discovery limit. Known upstreams get
    /// `CATALOG_RECHECK_WAIT`; a check that needs longer finishes in the
    /// background for a later run. One that keeps failing is checked again only
    /// after a pause.
    ///
    /// **P-H1 improvements:**
    /// - Single-flight + TTL coalescing: while one refresh is in flight, a
    ///   concurrent caller that arrives within `CATALOG_REFRESH_TTL` of the last
    ///   completed refresh skips its own reprobe and rides on the in-flight one.
    ///   This bounds the cost of bursty back-to-back `search` calls **without**
    ///   delaying a cold caller. The TTL suppresses redundant concurrent work;
    ///   the warm catalog path relies on the pool's background probes instead.
    /// - Parallel reprobe: enabled upstreams are probed concurrently, connects bounded by
    ///   `upstream_discovery_concurrency()` (default 3, env `LABBY_UPSTREAM_DISCOVERY_CONCURRENCY`).
    #[allow(dead_code)]
    pub async fn refresh_code_mode_catalog(
        &self,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
    ) -> Result<(), ToolError> {
        self.refresh_code_mode_catalog_allowed(owner, oauth_subject, None)
            .await
    }

    pub(crate) async fn refresh_code_mode_catalog_allowed(
        &self,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
        allowed_upstreams: Option<&BTreeSet<String>>,
    ) -> Result<(), ToolError> {
        let started = Instant::now();
        let cfg = self.config.read().await.clone();
        if !cfg.code_mode.enabled {
            return Ok(());
        }

        let pool = self.ensure_lazy_upstream_pool(owner).await?;
        let key = CodeModeRefreshKey {
            pool_identity: Arc::as_ptr(&pool) as usize,
            oauth_subject: oauth_subject.map(ToOwned::to_owned),
            allowed_upstreams: allowed_upstreams.map(|scope| scope.iter().cloned().collect()),
        };
        let flight = {
            let mut flights = self.code_mode_refresh_flights.lock().await;
            flights.retain(|_, value| value.strong_count() > 0);
            flights
                .get(&key)
                .and_then(std::sync::Weak::upgrade)
                .unwrap_or_else(|| {
                    let flight = Arc::new(CodeModeRefreshFlight::default());
                    flights.insert(key, Arc::downgrade(&flight));
                    flight
                })
        };

        // --- Scope-keyed single-flight + TTL coalescing ---
        // Only callers that actually waited for another refresh may reuse its
        // successful result. A lone later caller still reprobes.
        let _inflight_guard = match flight.in_flight.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                let guard = flight.in_flight.lock().await;
                let within_ttl = {
                    let deadline_guard = flight.deadline.lock().await;
                    deadline_guard.is_some_and(|deadline| Instant::now() < deadline)
                };
                if within_ttl {
                    tracing::debug!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "code_mode.refresh_catalog",
                        "concurrent refresh in flight within TTL, coalescing"
                    );
                    return Ok(());
                }
                guard
            }
        };
        *flight.deadline.lock().await = None;

        let connects = Arc::new(tokio::sync::Semaphore::new(
            crate::upstream::pool::upstream_discovery_concurrency(
                cfg.gateway.upstream_discovery_concurrency,
            ),
        ));
        let mut enabled_upstreams = Vec::new();
        for upstream in cfg.upstream.iter().filter(|u| {
            u.enabled
                && upstream_allowed(&u.name, allowed_upstreams)
                && (u.oauth.is_none() || oauth_subject.is_some())
        }) {
            let knowledge = pool.catalog_knowledge(upstream, oauth_subject).await;
            enabled_upstreams.push((upstream, knowledge));
        }
        // With nothing to offer yet, the run has every reason to wait for, and
        // to retry, whatever upstream it can get.
        let usable = enabled_upstreams.iter().any(|(upstream, knowledge)| {
            upstream.oauth.is_some() && *knowledge == CatalogKnowledge::Serving
        }) || !no_real_upstream_tools(&pool, allowed_upstreams).await;

        let mut checks = futures::stream::FuturesUnordered::new();
        let mut awaited = BTreeSet::new();
        let mut known_failing = BTreeSet::new();
        let mut unfinished = BTreeSet::new();
        for (upstream, knowledge) in enabled_upstreams {
            if usable && knowledge == CatalogKnowledge::CoolingDown {
                tracing::debug!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "code_mode.refresh_catalog",
                    upstream = %upstream.name,
                    "upstream keeps failing; not checked again yet"
                );
                continue;
            }
            let (check, started_here) = self.code_mode_upstream_checks.start(
                &pool,
                upstream,
                oauth_subject,
                owner,
                (knowledge != CatalogKnowledge::Serving).then(|| Arc::clone(&connects)),
            );
            if usable && !started_here {
                continue;
            }
            if !usable || knowledge == CatalogKnowledge::Unknown {
                awaited.insert(upstream.name.as_str());
            }
            if matches!(
                knowledge,
                CatalogKnowledge::Failed | CatalogKnowledge::CoolingDown
            ) {
                known_failing.insert(upstream.name.as_str());
            }
            unfinished.insert(upstream.name.as_str());
            checks.push(async move { (upstream, check.await) });
        }

        let mut failures = Vec::new();
        let mut cache_updates = Vec::new();
        // Leave time for completed checks to be published even when another
        // upstream hangs. Unfinished ones go on without this run.
        let deadline = started
            + catalog_connect_budget(&cfg.code_mode)
                .saturating_sub(std::time::Duration::from_millis(250));
        let recheck_deadline = deadline.min(started + CATALOG_RECHECK_WAIT);
        while !checks.is_empty() {
            let wait_until = if awaited.is_empty() {
                recheck_deadline
            } else {
                deadline
            };
            let Ok(Some((upstream, outcome))) =
                tokio::time::timeout_at(wait_until, checks.next()).await
            else {
                break;
            };
            awaited.remove(upstream.name.as_str());
            unfinished.remove(upstream.name.as_str());
            match outcome {
                Ok(()) => {
                    // Something answered: stop waiting for those that did not
                    // the last time either.
                    awaited.retain(|upstream| !known_failing.contains(upstream));
                    // Keep the one-shot CLI catalog cache warm from the
                    // long-lived surface so `code run` rarely has to
                    // cold-connect upstreams for proxy generation.
                    if upstream.oauth.is_none() {
                        cache_updates.push(
                            crate::gateway::code_mode::catalog_cache::CatalogCacheUpdate {
                                upstream_name: upstream.name.clone(),
                                fingerprint: crate::gateway::code_mode::catalog_cache::fingerprint(
                                    upstream,
                                ),
                                tools: pool.healthy_tools_for_upstream(&upstream.name).await,
                            },
                        );
                    }
                }
                Err(failure) => failures.push(failure),
            }
        }
        drop(checks);
        let timed_out = !awaited.is_empty();
        if timed_out || !failures.is_empty() {
            tracing::warn!(
                surface = "dispatch",
                service = "gateway",
                action = "code_mode.refresh_catalog",
                failed_upstreams = ?failures
                    .iter()
                    .map(|failure| failure.upstream.as_str())
                    .collect::<Vec<_>>(),
                unfinished_upstreams = ?awaited,
                "Code Mode catalog may lack tools of upstreams that did not answer"
            );
        }
        // No negative entries from this path: the long-lived MCP surface keeps
        // its own reprobe state and re-probes per call, so cross-invocation
        // suppression here would only mask upstream recovery. The negative cache
        // exists for one-shot CLI runs, which have no such in-process state.
        let cache_path = self.code_mode_catalog_cache_path();
        let cache_write = tokio::spawn(async move {
            crate::gateway::code_mode::catalog_cache::merge_and_store(
                cache_path,
                cache_updates,
                Vec::new(),
            )
            .await;
        });
        if let Err(err) = cache_write.await {
            tracing::warn!(error = %err, "Code Mode catalog cache publication task failed");
        }

        // origin/main widened this to include subject-scoped tools; #210 excludes
        // the synthetic in-process builtin peers. Both matter: the error must
        // still fire when every REAL upstream is unreachable, whether the
        // caller's tools come from the shared pool or an OAuth subject scope.
        let mut available = pool.healthy_tools_allowed(allowed_upstreams).await;
        if let Some(subject) = oauth_subject
            && all_tools_are_in_process(&available)
        {
            available.extend(
                pool.subject_scoped_upstream_tools_allowed_with_deadline(
                    &cfg.upstream,
                    subject,
                    allowed_upstreams,
                    crate::upstream::pool::MAX_UPSTREAM_TOOLS,
                    CODE_MODE_SUBJECT_ENUMERATION_BUDGET,
                )
                .await,
            );
        }
        if (!unfinished.is_empty() || !failures.is_empty()) && all_tools_are_in_process(&available)
        {
            let details = failures
                .iter()
                .map(|failure| format!("{}: {}", failure.upstream, failure.message))
                .chain(
                    unfinished
                        .iter()
                        .map(|upstream| format!("{upstream}: no answer yet")),
                )
                .collect::<Vec<_>>()
                .join("; ");
            let message = if timed_out {
                format!(
                    "Code Mode catalog refresh timed out before any real upstream was usable: \
                     {details}"
                )
            } else {
                format!("failed to refresh Code Mode catalog: {details}")
            };
            let sdk_kind = if !unfinished.is_empty() {
                "upstream_connect_error"
            } else {
                connect_failure_kind(failures.iter().map(|failure| failure.rate_limited))
            };
            return Err(ToolError::Sdk {
                sdk_kind: sdk_kind.to_string(),
                message,
            });
        }

        // Stamp the TTL deadline so a *concurrent* caller that arrives while a
        // later refresh is in flight can coalesce within the freshness window.
        {
            let mut deadline_guard = flight.deadline.lock().await;
            *deadline_guard = Some(Instant::now() + CATALOG_REFRESH_TTL);
        }

        Ok(())
    }

    /// Store a freshly rendered catalog in the manager-level render cache.
    ///
    /// Called by Code Mode catalog discovery after a cache miss so subsequent
    /// lookups within the same healthy-tool fingerprint skip `generate_tool_types`
    /// per entry.
    pub(crate) async fn store_catalog_render_cache(
        &self,
        cache: crate::gateway::code_mode::CatalogRenderCache,
    ) {
        let mut guard = self.code_mode_catalog_render_cache.lock().await;
        guard.put(cache.fingerprint.clone(), cache);
    }

    #[cfg(test)]
    pub(crate) async fn cached_embeddings(
        &self,
        fingerprint: &str,
    ) -> Option<super::EmbeddingRows> {
        let endpoint = self.code_mode_config().await.semantic_search.tei_url?;
        self.code_mode_embedding_cache
            .lock()
            .await
            .get(&(
                endpoint.trim_end_matches('/').to_owned(),
                fingerprint.to_owned(),
            ))
            .map(|corpus| corpus.rows.clone())
    }

    #[cfg(test)]
    pub(crate) async fn ensure_embeddings_for_fingerprint(
        &self,
        fingerprint: &str,
        entries: &[crate::gateway::code_mode::CatalogDescriptor],
    ) -> super::EmbeddingRows {
        let config = self.code_mode_config().await.semantic_search;
        match config.tei_url.as_deref().filter(|_| config.is_configured()) {
            Some(endpoint) => {
                self.ensure_embeddings_at(endpoint, fingerprint, entries)
                    .await
            }
            None => Arc::default(),
        }
    }

    /// Share vectors for identical TEI inputs across cached scopes. IDs come
    /// only from this request's visible entries. Never hold a cache lock over I/O.
    pub(crate) async fn ensure_embeddings_at(
        &self,
        endpoint: &str,
        fingerprint: &str,
        entries: &[crate::gateway::code_mode::CatalogDescriptor],
    ) -> super::EmbeddingRows {
        use sha2::{Digest as _, Sha256};
        use std::collections::{HashMap, HashSet};

        if entries.is_empty() {
            return Arc::default();
        }
        let key = (
            endpoint.trim_end_matches('/').to_owned(),
            fingerprint.to_owned(),
        );
        if let Some(corpus) = self.code_mode_embedding_cache.lock().await.get(&key) {
            return corpus.rows.clone();
        }
        let flight = {
            let mut flights = self.code_mode_embedding_flights.lock().await;
            flights.retain(|_, value| value.strong_count() > 0);
            flights
                .get(&key)
                .and_then(std::sync::Weak::upgrade)
                .unwrap_or_else(|| {
                    let flight = Arc::new(CodeModeEmbeddingFlight::default());
                    flights.insert(key.clone(), Arc::downgrade(&flight));
                    flight
                })
        };
        let _build_guard = flight.build.lock().await;
        let hashes: Vec<[u8; 32]> = entries
            .iter()
            .map(|entry| Sha256::digest(entry.description.as_bytes()).into())
            .collect();
        let mut by_text = HashMap::new();
        let mut missing = Vec::new();
        let mut texts = Vec::new();
        {
            let mut cache = self.code_mode_embedding_cache.lock().await;
            if let Some(corpus) = cache.get(&key) {
                return corpus.rows.clone();
            }
            let mut seen = HashSet::new();
            for (entry, &hash) in entries.iter().zip(&hashes) {
                if !seen.insert(hash) {
                    continue;
                }
                let reused = cache
                    .iter()
                    .filter(|((url, _), _)| url == &key.0)
                    .find_map(|(_, corpus)| corpus.by_text.get(&hash));
                if let Some(vector) = reused {
                    by_text.insert(hash, vector.clone());
                } else {
                    missing.push(hash);
                    texts.push(entry.description.clone());
                }
            }
        }
        if !texts.is_empty() {
            if !self.semantic_search_available_locked().await {
                return Arc::default();
            }
            match crate::gateway::code_mode::embeddings::embed_via_tei(endpoint, &texts).await {
                Ok(vectors) if vectors.len() == missing.len() => {
                    by_text.extend(
                        missing
                            .into_iter()
                            .zip(vectors.into_iter().map(Arc::<[f32]>::from)),
                    );
                    self.record_semantic_search_recovery().await;
                }
                Ok(_) => {
                    self.record_semantic_search_failure(
                        "TEI returned a different number of embeddings than inputs",
                    )
                    .await;
                    return Arc::default();
                }
                Err(err) => {
                    self.record_semantic_search_failure(&err.to_string()).await;
                    return Arc::default();
                }
            }
        }
        let rows: super::EmbeddingRows = Arc::new(
            entries
                .iter()
                .zip(hashes)
                .map(|(entry, hash)| (entry.id.clone(), by_text[&hash].clone()))
                .collect(),
        );
        // Conservative across scopes: shared arcs may be charged more than
        // once. Caller-held rows do not extend the cache's memory budget.
        let retained_bytes = by_text
            .values()
            .map(|v| size_of_val(v.as_ref()) + 32)
            .sum::<usize>()
            + rows
                .iter()
                .map(|(id, _)| id.len() + size_of::<(String, Arc<[f32]>)>())
                .sum::<usize>();
        const MAX_BYTES: usize = crate::gateway::code_mode::embeddings::TEI_MAX_RESPONSE_BYTES;
        if retained_bytes <= MAX_BYTES {
            let mut cache = self.code_mode_embedding_cache.lock().await;
            let mut total = cache
                .iter()
                .map(|(_, corpus)| corpus.retained_bytes)
                .sum::<usize>()
                + retained_bytes;
            while total > MAX_BYTES {
                let Some((_, old)) = cache.pop_lru() else {
                    break;
                };
                total -= old.retained_bytes;
            }
            cache.put(
                key,
                super::CachedEmbeddingCorpus {
                    rows: rows.clone(),
                    by_text,
                    retained_bytes,
                },
            );
        }
        rows
    }

    /// True when the semantic search cooldown has elapsed (or no failure has
    /// been recorded yet) — i.e. it is safe to attempt a TEI call.
    async fn semantic_search_available_locked(&self) -> bool {
        let guard = self.semantic_search_last_failure.read().await;
        match *guard {
            None => true,
            Some(last_failure) => last_failure.elapsed() >= SEMANTIC_SEARCH_COOLDOWN,
        }
    }

    /// Public cooldown check for callers that are NOT already holding the
    /// embedding-cache lock (e.g. a `semantic_rank` call that skips catalog
    /// warming entirely because the cache is already warm).
    pub(crate) async fn semantic_search_available(&self) -> bool {
        self.semantic_search_available_locked().await
    }

    /// Record a TEI failure, starting/refreshing the cooldown window. This is a
    /// recovered optional-dependency degradation, so log the healthy→failing
    /// transition at INFO; repeated failures during an active cooldown stay
    /// silent and normal CLI output is not polluted by a fallback that worked.
    pub(crate) async fn record_semantic_search_failure(&self, reason: &str) {
        let mut guard = self.semantic_search_last_failure.write().await;
        let was_healthy = guard.is_none();
        *guard = Some(Instant::now());
        drop(guard);
        if was_healthy {
            tracing::info!(
                surface = "dispatch",
                service = "code_mode",
                action = "semantic_search",
                kind = "tei_unavailable",
                reason,
                "Code Mode semantic search TEI call failed; falling back to lexical-only search until cooldown elapses"
            );
        }
    }

    /// Clear the failure cooldown after a successful TEI call. Logs
    /// `tracing::info!` only on the failing→healthy transition.
    pub(crate) async fn record_semantic_search_recovery(&self) {
        let mut guard = self.semantic_search_last_failure.write().await;
        let was_failing = guard.is_some();
        *guard = None;
        drop(guard);
        if was_failing {
            tracing::info!(
                surface = "dispatch",
                service = "code_mode",
                action = "semantic_search",
                kind = "tei_recovered",
                "Code Mode semantic search TEI call succeeded again; resuming semantic blend"
            );
        }
    }

    /// Return the immutable descriptor and embedding identities from one publication.
    pub(crate) async fn cached_catalog_render(
        &self,
        fingerprint: &str,
    ) -> Option<crate::gateway::code_mode::CatalogRenderCache> {
        self.code_mode_catalog_render_cache
            .lock()
            .await
            .get(fingerprint)
            .cloned()
    }

    pub(crate) async fn cached_snippet_metadata(
        &self,
        fingerprint: &str,
    ) -> Option<Vec<labby_codemode::snippet::store::SnippetInfo>> {
        let guard = self.code_mode_snippet_metadata_cache.lock().await;
        guard
            .as_ref()
            .and_then(|cache| (cache.fingerprint == fingerprint).then(|| cache.entries.clone()))
    }

    pub(crate) async fn store_snippet_metadata_cache(
        &self,
        cache: crate::gateway::code_mode::SnippetMetadataCache,
    ) {
        let mut guard = self.code_mode_snippet_metadata_cache.lock().await;
        *guard = Some(cache);
    }

    /// Fire-and-forget: spawn per-upstream connection tasks for exclusive code mode.
    ///
    /// Unlike `refresh_code_mode_indexes_if_stale` this does NOT build vector
    /// search indexes.  It only ensures each enabled upstream has its tool list
    /// in the pool so `healthy_tools()` is non-empty.
    async fn spawn_code_mode_upstream_connections(
        &self,
        pool: Arc<UpstreamPool>,
        cfg: &GatewayConfig,
        owner: Option<&UpstreamRuntimeOwner>,
        oauth_subject: Option<&str>,
        allowed_upstreams: Option<&BTreeSet<String>>,
    ) {
        let owner = owner.cloned();
        let oauth_subject = oauth_subject.map(ToOwned::to_owned);
        let per_request_limit = crate::upstream::pool::upstream_discovery_concurrency(
            cfg.gateway.upstream_discovery_concurrency,
        );
        let mut admitted = 0;
        for upstream in cfg
            .upstream
            .iter()
            .filter(|u| u.enabled && upstream_allowed(&u.name, allowed_upstreams))
        {
            if admitted >= per_request_limit {
                break;
            }
            if upstream.oauth.is_some() && oauth_subject.is_none() {
                continue;
            }
            let already_warm = if upstream.oauth.is_some() {
                pool.has_cached_subject_tools_for_upstream(
                    &upstream.name,
                    oauth_subject
                        .as_deref()
                        .expect("OAuth subject checked above"),
                )
                .await
            } else {
                pool.has_healthy_tools_for_upstream(&upstream.name).await
            };
            if already_warm {
                continue;
            }
            let warm_up_key = format!(
                "{:p}:{}:{}",
                Arc::as_ptr(&pool),
                upstream.name,
                oauth_subject.as_deref().unwrap_or("")
            );
            let Some(warm_up_admission) = CodeModeWarmUpAdmission::try_acquire(
                &self.code_mode_warm_up_active,
                per_request_limit,
            ) else {
                // Opportunistic warm-up can be retried by a later request.
                // Never queue a task beyond this request's lifetime.
                continue;
            };
            {
                let mut in_flight = CODE_MODE_WARM_UP_IN_FLIGHT
                    .get_or_init(|| tokio::sync::Mutex::new(BTreeSet::new()))
                    .lock()
                    .await;
                if !in_flight.insert(warm_up_key.clone()) {
                    continue;
                }
            }
            admitted += 1;
            let pool = Arc::clone(&pool);
            let upstream = upstream.clone();
            let owner = owner.clone();
            let oauth_subject = oauth_subject.clone();
            #[cfg(not(test))]
            let warm_up_timeout = code_mode_warm_up_timeout(&upstream, pool.request_timeout());
            #[cfg(test)]
            let warm_up_timeout = CODE_MODE_WARM_UP_TIMEOUT;
            #[cfg(test)]
            self.code_mode_warm_up_task_spawns
                .fetch_add(1, Ordering::Relaxed);
            tokio::spawn(async move {
                let _warm_up_admission = warm_up_admission;
                // `ensure_tools_for_upstream` skips the upstream internally
                // when it already has healthy tools.
                let subject = upstream.oauth.as_ref().and(oauth_subject.as_deref());
                match tokio::time::timeout(
                    warm_up_timeout,
                    pool.ensure_tools_for_upstream(&upstream, subject, owner.as_ref()),
                )
                .await
                {
                    Ok(Ok(_)) => tracing::debug!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "code_mode.warm_upstream",
                        upstream = %upstream.name,
                        "code_mode upstream connected"
                    ),
                    Ok(Err(err)) => tracing::warn!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "code_mode.warm_upstream",
                        upstream = %upstream.name,
                        error = %err,
                        "code_mode upstream connection failed during warm-up"
                    ),
                    Err(_) => tracing::warn!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "code_mode.warm_upstream",
                        upstream = %upstream.name,
                        timeout_seconds = warm_up_timeout.as_secs(),
                        "code_mode upstream connection timed out during warm-up"
                    ),
                }
                CODE_MODE_WARM_UP_IN_FLIGHT
                    .get_or_init(|| tokio::sync::Mutex::new(BTreeSet::new()))
                    .lock()
                    .await
                    .remove(&warm_up_key);
            });
        }
    }
}

/// Report upstreams skipped because a recent probe failure is still suppressed.
///
/// Separate from the budget-exhaustion warning: those upstreams may be perfectly
/// healthy and merely slow, while these are known to have failed.
fn warn_suppressed(suppressed: &[String]) {
    tracing::info!(
        surface = "dispatch",
        service = "gateway",
        action = "code_mode.catalog_cache",
        suppressed_upstreams = ?suppressed,
        "omitting upstreams from codemode proxy while their recent probe failures are suppressed"
    );
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // test fixtures construct upstream Tool values directly
mod catalog_merge_tests {
    use super::*;

    fn tool(upstream: &str, name: &str) -> UpstreamTool {
        UpstreamTool {
            tool: rmcp::model::Tool::new(name.to_string(), "", Arc::new(serde_json::Map::new())),
            input_schema: None,
            output_schema: None,
            upstream_name: Arc::from(upstream),
            destructive: false,
        }
    }

    #[test]
    fn combined_catalog_keeps_same_named_tools_from_distinct_upstreams() {
        let merged = merge_visible_catalog_tools(
            vec![tool("public", "search")],
            vec![tool("private", "search")],
        );
        let identities = merged
            .iter()
            .map(|tool| (tool.upstream_name.as_ref(), tool.tool.name.as_ref()))
            .collect::<Vec<_>>();
        assert_eq!(
            identities,
            vec![("private", "search"), ("public", "search")]
        );
    }

    #[test]
    fn combined_catalog_keeps_late_sorting_upstreams_past_the_per_upstream_cap() {
        let per_upstream = crate::upstream::pool::MAX_UPSTREAM_TOOLS / 2 + 1;
        let global = ["a-big", "m-big", "z-vml"]
            .into_iter()
            .flat_map(|upstream| {
                (0..per_upstream).map(move |index| tool(upstream, &format!("tool_{index:04}")))
            })
            .collect();
        let merged = merge_visible_catalog_tools(global, vec![tool("zz-subject", "private")]);

        assert_eq!(merged.len(), per_upstream * 3 + 1);
        assert!(merged.len() > crate::upstream::pool::MAX_UPSTREAM_TOOLS);
        assert_eq!(
            merged
                .iter()
                .filter(|tool| tool.upstream_name.as_ref() == "z-vml")
                .count(),
            per_upstream
        );
        assert_eq!(merged.last().unwrap().upstream_name.as_ref(), "zz-subject");
    }
}

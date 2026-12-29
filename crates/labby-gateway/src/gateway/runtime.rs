use std::collections::{BTreeSet, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;

use arc_swap::ArcSwap;
use futures::StreamExt;
use sha2::{Digest, Sha256};

use crate::gateway::manager::GatewayManager;
use crate::gateway::projection::{
    operator_visible_upstream_error, redacted_gateway_target, redacted_stdio_command,
    upstream_summary_with_health,
};
use crate::upstream::pool::{UpstreamPool, UpstreamRestart, connect_failure_kind};
use crate::upstream::types::{UpstreamRuntimeMetadata, UpstreamRuntimeOwner};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};
use labby_runtime::redact::redact_secret_like_segments;

static NEXT_POOL_PUBLICATION_GENERATION: AtomicU64 = AtomicU64::new(1);

mod owned_process;
mod retirement;
mod status_snapshot;
use owned_process::{
    OwnedProcess, persisted_runtime_process_still_matches, reap_owned_processes,
    record_process_identity,
};
pub(crate) use retirement::RetirementAdmission;
pub(super) use status_snapshot::RuntimeProcessSnapshotCache;

fn next_pool_publication_generation() -> u64 {
    NEXT_POOL_PUBLICATION_GENERATION
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |generation| {
            generation.checked_add(1)
        })
        .expect("gateway pool publication generation exhausted")
}

/// Opaque process-local identity of a published pool revision.
///
/// Equality is meaningful only within this process. Every publication receives
/// a fresh identity, even when it republishes the same pool or `None`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PoolPublicationGeneration(u64);

impl PoolPublicationGeneration {
    #[must_use]
    pub fn fingerprint_bytes(self) -> [u8; 8] {
        self.0.to_be_bytes()
    }
}

struct PublishedPoolState {
    // Consumed by the manager publication composer in the next bounded wave.
    #[allow(dead_code)]
    generation: PoolPublicationGeneration,
    pool: Option<Arc<UpstreamPool>>,
}

/// A pool and its publication identity read from one immutable state.
pub(crate) struct PublishedPoolSnapshot {
    state: Arc<PublishedPoolState>,
}

impl PublishedPoolSnapshot {
    // Consumed by the manager publication composer in the next bounded wave.
    #[allow(dead_code)]
    pub(crate) fn generation(&self) -> PoolPublicationGeneration {
        self.state.generation
    }

    // Consumed by the manager publication composer in the next bounded wave.
    #[allow(dead_code)]
    pub(crate) fn pool(&self) -> Option<&Arc<UpstreamPool>> {
        self.state.pool.as_ref()
    }

    pub(crate) fn into_pool(self) -> Option<Arc<UpstreamPool>> {
        self.state.pool.clone()
    }
}

#[derive(Clone)]
pub struct GatewayRuntimeHandle {
    published_pool: Arc<ArcSwap<PublishedPoolState>>,
    pool_publication: Arc<tokio::sync::RwLock<()>>,
    pool_changes: tokio::sync::watch::Sender<Option<Arc<UpstreamPool>>>,
    retired_pools: tokio_util::task::TaskTracker,
    publication_closed: Arc<AtomicBool>,
    local_closure_clean: Arc<AtomicBool>,
}

impl Default for GatewayRuntimeHandle {
    fn default() -> Self {
        let (pool_changes, _receiver) = tokio::sync::watch::channel(None);
        Self {
            published_pool: Arc::new(ArcSwap::from_pointee(PublishedPoolState {
                generation: PoolPublicationGeneration(next_pool_publication_generation()),
                pool: None,
            })),
            pool_publication: Arc::new(tokio::sync::RwLock::new(())),
            pool_changes,
            retired_pools: tokio_util::task::TaskTracker::new(),
            publication_closed: Arc::new(AtomicBool::new(false)),
            local_closure_clean: Arc::new(AtomicBool::new(true)),
        }
    }
}

impl GatewayRuntimeHandle {
    pub(crate) async fn apply_to_exact_pool_publication<T, F, Fut>(
        &self,
        expected_generation: PoolPublicationGeneration,
        expected_pool: &Arc<UpstreamPool>,
        apply: F,
    ) -> Option<T>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let _publication = self.pool_publication.read().await;
        if self.publication_closed() {
            return None;
        }
        let current = self.published_pool_snapshot();
        if current.generation() != expected_generation
            || current
                .pool()
                .is_none_or(|pool| !Arc::ptr_eq(pool, expected_pool))
        {
            return None;
        }
        Some(apply().await)
    }

    pub fn current_pool_sync(&self) -> Option<Arc<UpstreamPool>> {
        self.published_pool_snapshot().into_pool()
    }

    pub async fn current_pool(&self) -> Option<Arc<UpstreamPool>> {
        self.current_pool_sync()
    }

    pub async fn swap(&self, pool: Option<Arc<UpstreamPool>>) {
        self.try_swap(pool).await;
    }

    pub(crate) fn publication_closed(&self) -> bool {
        self.publication_closed.load(Ordering::Acquire)
    }

    pub(crate) fn request_publication_close(&self) {
        self.publication_closed.store(true, Ordering::Release);
    }

    pub(crate) fn withdraw_local_closure(&self) {
        self.local_closure_clean.store(false, Ordering::Release);
    }

    pub(crate) async fn try_swap(&self, pool: Option<Arc<UpstreamPool>>) -> bool {
        // Keep generation allocation, coherent-state publication, and the
        // compatibility watch notification in one total order. Without this
        // lease concurrent swaps could publish generations out of order.
        let _publication = self.pool_publication.write().await;
        if self.publication_closed() {
            return false;
        }
        if self
            .current_pool_sync()
            .is_some_and(|old| pool.as_ref().is_none_or(|new| !Arc::ptr_eq(&old, new)))
        {
            // An untracked replacement is not an owned retirement.
            self.local_closure_clean.store(false, Ordering::Release);
        }
        self.publish(pool);
        true
    }

    /// Publish and transfer the actual retiring pool to an owned local task
    /// in the same publication critical section. The retirement admission is
    /// acquired before any replacement preparation and lasts through drain exit.
    pub(crate) async fn swap_and_retire(
        &self,
        pool: Option<Arc<UpstreamPool>>,
        admission: RetirementAdmission,
    ) -> bool {
        let _publication = self.pool_publication.write().await;
        if self.publication_closed() {
            return false;
        }
        let old = self
            .current_pool_sync()
            .filter(|old| pool.as_ref().is_none_or(|new| !Arc::ptr_eq(old, new)));
        self.publish(pool);
        if let Some(old) = old {
            let mut receipt = retirement::LocalClosure::new(Arc::clone(&self.local_closure_clean));
            drop(admission.spawn(&self.retired_pools, async move {
                tracing::info!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "gateway.reload",
                    event = "old_pool.drain.start",
                    phase = "pool.drain.start",
                    "gateway old upstream pool drain start"
                );
                if old
                    .drain_for_swap_receipt("gateway.reload.after_swap")
                    .await
                {
                    receipt.complete();
                }
                tracing::info!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "gateway.reload",
                    event = "old_pool.drain.finish",
                    phase = "pool.drain.finish",
                    "gateway old upstream pool drain finish"
                );
            }));
        }
        true
    }

    /// Close this actual publication domain before joining the retired tracker.
    /// A successful result covers local pool closure only, not upstream work.
    pub(crate) async fn close_and_drain_local(&self, retirement_grace: Duration) -> bool {
        let mut receipt = retirement::LocalClosure::new(Arc::clone(&self.local_closure_clean));
        self.request_publication_close();
        // Exact-publication readers may be awaiting an actual request. Do not
        // turn ordinary bounded shutdown into an unlimited wait on them.
        let publication = tokio::time::timeout(
            retirement_grace.min(Duration::from_secs(1)),
            self.pool_publication.write(),
        )
        .await;
        let publication_closed_in_order = publication.is_ok();
        self.retired_pools.close();
        let current = self.current_pool_sync();
        drop(publication);
        let (current_closed, retired_joined) = tokio::join!(
            async {
                match current {
                    Some(pool) => pool.drain_for_exit_receipt().await,
                    None => true,
                }
            },
            tokio::time::timeout(retirement_grace, self.retired_pools.wait()),
        );
        if publication_closed_in_order && current_closed && retired_joined.is_ok() {
            receipt.complete();
        }
        drop(receipt);
        self.local_closure_clean.load(Ordering::Acquire)
    }

    fn publish(&self, pool: Option<Arc<UpstreamPool>>) {
        self.published_pool.store(Arc::new(PublishedPoolState {
            generation: PoolPublicationGeneration(next_pool_publication_generation()),
            pool: pool.clone(),
        }));
        self.pool_changes.send_replace(pool);
    }

    pub(crate) fn published_pool_snapshot(&self) -> PublishedPoolSnapshot {
        PublishedPoolSnapshot {
            state: self.published_pool.load_full(),
        }
    }

    pub fn subscribe_pool_changes(
        &self,
    ) -> tokio::sync::watch::Receiver<Option<Arc<UpstreamPool>>> {
        self.pool_changes.subscribe()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct PersistedGatewayRuntimeState {
    #[serde(default)]
    reconciled_at_epoch_secs: Option<u64>,
    #[serde(default)]
    entries: Vec<PersistedGatewayRuntimeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct PersistedGatewayRuntimeEntry {
    upstream: String,
    pid: u32,
    #[serde(default)]
    pgid: Option<u32>,
    #[serde(default)]
    started_at_epoch_secs: Option<u64>,
    /// Linux /proc start ticks for PID-reuse fencing. Older state files omit it
    /// and fall back to the existing PID/PGID check until rewritten.
    #[serde(default)]
    process_start_ticks: Option<u64>,
    #[serde(default)]
    observed_at_epoch_secs: u64,
    /// PID of the gateway process that started this runtime. Recorded, with
    /// the start ticks, only while that gateway is the runtime's parent;
    /// cleanup signals nothing without both.
    #[serde(default)]
    gateway_pid: Option<u32>,
    /// Boot in which the identity above was recorded.
    #[serde(default)]
    boot_id: Option<String>,
    #[serde(default)]
    origin: Option<String>,
    #[serde(default)]
    owner: Option<crate::gateway::types::GatewayRuntimeOwnerView>,
    #[serde(default)]
    transport: Option<String>,
    #[serde(default)]
    target: Option<String>,
}

impl GatewayManager {
    fn runtime_state_path(&self) -> PathBuf {
        let parent = self
            .path
            .parent()
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| PathBuf::from("."));
        let stem = self
            .path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("gateway");
        parent.join(format!("{stem}.runtime.json"))
    }

    async fn load_runtime_state(&self) -> Result<PersistedGatewayRuntimeState, ToolError> {
        let path = self.runtime_state_path();
        // Read bytes, not text: content that is not UTF-8 is corrupt content and
        // belongs in the quarantine branch below, not among the I/O errors.
        let raw = match tokio::fs::read(&path).await {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(PersistedGatewayRuntimeState::default());
            }
            Err(error) => {
                return Err(ToolError::internal_message(format!(
                    "failed to read gateway runtime state {}: {error}",
                    path.display()
                )));
            }
        };
        match serde_json::from_slice(&raw) {
            Ok(state) => Ok(state),
            Err(error) => {
                let quarantine_suffix = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos();
                let quarantine = path.with_extension(format!("corrupt-{quarantine_suffix}.json"));
                match tokio::fs::rename(&path, &quarantine).await {
                    Ok(()) => {}
                    // A concurrent load moved the same content aside and reports
                    // it. The file is now missing, which is an empty state.
                    Err(rename_error) if rename_error.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(PersistedGatewayRuntimeState::default());
                    }
                    Err(rename_error) => {
                        return Err(ToolError::internal_message(format!(
                            "gateway runtime state {} is corrupt ({error}) and could not be quarantined: {rename_error}",
                            path.display()
                        )));
                    }
                }
                Err(ToolError::internal_message(format!(
                    "gateway runtime state {} is corrupt and was quarantined at {}: {error}",
                    path.display(),
                    quarantine.display()
                )))
            }
        }
    }

    async fn persist_runtime_state(
        &self,
        state: &PersistedGatewayRuntimeState,
    ) -> Result<(), ToolError> {
        let path = self.runtime_state_path();
        let parent = path
            .parent()
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| PathBuf::from("."));
        tokio::fs::create_dir_all(&parent).await.map_err(|error| {
            ToolError::internal_message(format!(
                "failed to create runtime state directory {}: {error}",
                parent.display()
            ))
        })?;
        let body = serde_json::to_vec_pretty(state).map_err(|error| {
            ToolError::internal_message(format!("failed to serialize runtime state: {error}"))
        })?;
        // O-M3: atomic write — temporary file + sync_all + persist to avoid a
        // corrupt runtime.json if the process crashes mid-write.
        tokio::task::spawn_blocking(move || {
            let mut tmp = labby_runtime::private_temp::new_in(&parent).map_err(|error| {
                ToolError::internal_message(format!(
                    "failed to create temp file in {}: {error}",
                    parent.display()
                ))
            })?;
            use std::io::Write as _;
            tmp.write_all(&body).map_err(|error| {
                ToolError::internal_message(format!(
                    "failed to write runtime state temp file: {error}"
                ))
            })?;
            tmp.as_file().sync_all().map_err(|error| {
                ToolError::internal_message(format!(
                    "failed to sync runtime state temp file: {error}"
                ))
            })?;
            tmp.persist(&path).map_err(|error| {
                ToolError::internal_message(format!(
                    "failed to persist runtime state {}: {}",
                    path.display(),
                    error.error
                ))
            })?;
            Ok(())
        })
        .await
        .map_err(|error| {
            ToolError::internal_message(format!("runtime state write task panicked: {error}"))
        })?
    }

    pub(super) async fn reconcile_runtime_state(
        &self,
        cfg: &GatewayConfig,
        pool: Option<&UpstreamPool>,
    ) -> Result<PersistedGatewayRuntimeState, ToolError> {
        let state = self.load_runtime_state().await?;
        let mut live_entries = Vec::new();
        if let Some(pool) = pool {
            for upstream in &cfg.upstream {
                if let Some(runtime) = pool.upstream_runtime_metadata(&upstream.name).await
                    && let Some(pid) = runtime.pid
                {
                    live_entries.push(live_runtime_entry(upstream, pid, &runtime));
                }
            }
        }
        let mut state = run_runtime_inspection(move || {
            let mut state = state;
            state
                .entries
                .retain(persisted_runtime_process_still_matches);
            for mut entry in live_entries {
                state
                    .entries
                    .retain(|old| !(old.upstream == entry.upstream && old.pid == entry.pid));
                record_process_identity(&mut entry);
                state.entries.push(entry);
            }
            state
        })
        .await?;

        state.reconciled_at_epoch_secs = Some(epoch_now_secs());
        state.entries.sort_by(|left, right| {
            left.upstream
                .cmp(&right.upstream)
                .then(left.pid.cmp(&right.pid))
        });
        self.persist_runtime_state(&state).await?;
        Ok(state)
    }

    /// Complete admitted runtime restarts independently of the request lifetime.
    /// Desired configuration is never toggled to express a transient restart.
    ///
    /// The restart is one transaction on the upstream's connect gate: the owned
    /// connection is shut down, stale runtime processes from earlier gateway
    /// generations are reaped (`aggressive` also reaps their detached
    /// descendants, exactly as `gateway.mcp.cleanup` does), and the replacement
    /// connects. The response
    /// is the `GatewayView` plus that cleanup result, as the action metadata
    /// promises on every surface.
    ///
    /// Restarts are deduplicated per upstream: while one is in flight, another
    /// request for the same upstream returns `{completed: false, in_flight:
    /// true}` at once instead of queueing a second reconnect. A restart writes
    /// no configuration, so it takes no configuration-mutation lease and its
    /// network phase cannot block `gateway.add`, `update`, `remove`, or
    /// `reload`; the pool's connect gate already fences it against a
    /// concurrent configuration change.
    ///
    /// The stop and cleanup phases are the transaction; whether the
    /// replacement connects is runtime state, not the action's result. A
    /// reconnect failure, whether the caller is still waiting or not, is
    /// recorded as the upstream's `last_error` so operators see the reason
    /// rather than a log line, and the action still completes with the view
    /// reporting `connected: false`, exactly as `gateway.test` reports a
    /// failed probe. The action fails only when the transaction cannot run:
    /// the upstream is unknown or disabled, the runtime is not initialized,
    /// its configuration changed under the connect gate, a 429 holds new
    /// connects (kind `rate_limited`; the live connection is kept), or the
    /// cleanup itself failed.
    pub async fn restart_mcp_upstream(
        &self,
        name: &str,
        aggressive: bool,
        scope: crate::gateway::params::GatewayEnrichmentScope,
        owner: Option<UpstreamRuntimeOwner>,
        wait: Duration,
    ) -> Result<serde_json::Value, ToolError> {
        scope.ensure_visible(name)?;
        let Some(in_flight) = RestartInFlight::claim(&self.restarts_in_flight, name) else {
            tracing::info!(
                action = "gateway.mcp.restart",
                upstream = %name,
                "restart already in flight; reporting instead of queueing another"
            );
            return Ok(serde_json::json!({ "completed": false, "in_flight": true }));
        };
        let manager = self.clone();
        let name = name.to_owned();
        let mut task = tokio::spawn(async move {
            let _in_flight = in_flight;
            let upstream = manager
                .upstream_config(&name)
                .await
                .ok_or_else(|| ToolError::Sdk {
                    sdk_kind: "not_found".to_owned(),
                    message: format!("upstream MCP server '{name}' was not found"),
                })?;
            if !upstream.enabled {
                return Err(ToolError::InvalidParam {
                    message: format!(
                        "upstream MCP server '{name}' is disabled; enable it before restarting its connection"
                    ),
                    param: "name".to_owned(),
                });
            }
            let pool = manager.current_pool().await.ok_or_else(|| ToolError::Sdk {
                sdk_kind: "service_unavailable".to_owned(),
                message: "gateway runtime is not initialized".to_owned(),
            })?;
            let UpstreamRestart {
                between: cleanup,
                reconnect,
            } = pool
                .restart_upstream(
                    &upstream,
                    scope.oauth_subject.as_deref(),
                    owner.as_ref(),
                    || manager.kill_upstream_processes(&name, aggressive, false),
                )
                .await
                .map_err(|error| {
                    let message = error.to_string();
                    let limited = UpstreamPool::connect_rate_limit_applies(&upstream, &message);
                    ToolError::Sdk {
                        sdk_kind: connect_failure_kind([limited]).to_owned(),
                        message,
                    }
                })?;
            let cleanup = cleanup?;
            if let Err(error) = &reconnect {
                let message = labby_runtime::redact::sanitize_error_text(&error.to_string(), 512);
                tracing::warn!(
                    action = "gateway.mcp.restart",
                    upstream = %name,
                    error = %message,
                    "restart replaced the connection but the replacement did not connect"
                );
                // The subject-scoped OAuth path records its own failure on
                // the subject's cached summary; a shared connection's
                // failure belongs to the upstream's runtime state.
                if upstream.oauth.is_none() || scope.oauth_subject.is_none() {
                    pool.record_restart_failure(
                        &upstream,
                        &error.to_string(),
                        format!("upstream restart failed: {message}"),
                    )
                    .await;
                }
            }
            if reconnect.is_ok()
                && upstream.oauth.is_some()
                && let Some(subject) = scope.oauth_subject.as_deref()
            {
                let configs = std::slice::from_ref(&upstream);
                let resources = async {
                    if upstream.proxy_resources {
                        pool.subject_scoped_resources(configs, subject).await;
                    }
                };
                let prompts = async {
                    if upstream.proxy_prompts {
                        pool.subject_scoped_prompts(configs, subject, &[]).await;
                    }
                };
                tokio::join!(resources, prompts);
            }
            let cfg = manager.config.read().await.clone();
            manager.reconcile_runtime_state(&cfg, Some(&pool)).await?;
            let gateway = manager.get_scoped(&name, &scope).await?;
            Ok::<_, ToolError>((gateway, cleanup))
        });
        match tokio::time::timeout(wait, &mut task).await {
            Ok(result) => {
                let (gateway, cleanup) = result.map_err(|error| {
                    ToolError::internal_message(format!("gateway restart task failed: {error}"))
                })??;
                Ok(serde_json::json!({
                    "completed": true,
                    "gateway": gateway,
                    "cleanup": cleanup,
                }))
            }
            Err(_) => {
                tokio::spawn(async move {
                    match task.await {
                        Ok(Ok(_)) => tracing::info!(
                            action = "gateway.mcp.restart",
                            "background restart completed"
                        ),
                        Ok(Err(error)) => {
                            tracing::warn!(action = "gateway.mcp.restart", error = %error, "background restart failed")
                        }
                        Err(error) => {
                            tracing::warn!(action = "gateway.mcp.restart", error = %error, "background restart task failed")
                        }
                    }
                });
                Ok(serde_json::json!({ "completed": false }))
            }
        }
    }

    pub async fn mcp_runtime_list(
        &self,
        name: Option<&str>,
        scope: &crate::gateway::params::GatewayEnrichmentScope,
    ) -> Result<Vec<super::types::GatewayMcpRuntimeView>, ToolError> {
        if let Some(name) = name {
            scope.ensure_visible(name)?;
        }
        // Process/journal observations are internal fleet snapshots. Visible
        // rows and all subject/capability observations remain request-scoped.
        let context = self.runtime_status_process_context().await?;
        let cfg = &context.config;
        let pool = &context.pool;
        let live_runtimes = &context.live;
        let persisted = context.persisted();
        let mut rows = Vec::with_capacity(cfg.upstream.len());
        for upstream in &cfg.upstream {
            if name.is_some_and(|name| name != upstream.name)
                || scope
                    .route_visible_upstreams
                    .as_ref()
                    .is_some_and(|visible| !visible.contains(&upstream.name))
            {
                continue;
            }
            let (mut summary, health) =
                upstream_summary_with_health(pool.as_deref(), &upstream.name).await;
            let scoped = if upstream.oauth.is_some() {
                Some(match pool.as_deref() {
                    Some(pool) => {
                        pool.cached_subject_summary(upstream, scope.oauth_subject.as_deref())
                            .await
                    }
                    None => Default::default(),
                })
            } else {
                None
            };
            if let Some(scoped) = &scoped {
                summary = scoped.summary;
            }
            let runtime = live_runtimes.get(&upstream.name).cloned();
            let live_pid = runtime.as_ref().and_then(|meta| meta.pid);
            let persisted_rows: Vec<&PersistedGatewayRuntimeEntry> = persisted
                .entries
                .iter()
                .filter(|entry| entry.upstream == upstream.name)
                .collect();
            let stale_identities = context.stale_processes(&upstream.name);
            let stale_count = stale_identities.len();
            let mut notification_incidents = match pool.as_deref() {
                Some(pool) => pool.notification_incidents(&upstream.name).await,
                None => Default::default(),
            };
            if let Some(identity) = stale_incident_identity(&stale_identities) {
                notification_incidents.insert("stale".to_owned(), identity);
            }
            let fallback = if let Some(pid) = live_pid {
                persisted_rows.into_iter().find(|entry| entry.pid == pid)
            } else {
                persisted_rows.into_iter().max_by_key(|entry| {
                    entry
                        .started_at_epoch_secs
                        .unwrap_or(entry.observed_at_epoch_secs)
                })
            };
            let last_error = match &scoped {
                Some(scoped) => scoped.last_error.clone(),
                None => operator_visible_upstream_error(match pool.as_deref() {
                    Some(pool) => pool.upstream_last_error(&upstream.name).await,
                    None => None,
                }),
            };
            let exposing_capabilities = summary.exposed_tool_count > 0
                || summary.exposed_resource_count > 0
                || summary.exposed_prompt_count > 0
                || summary.exposed_skill_count > 0;
            let health_ok = health.map(|health| health.is_routable()).unwrap_or(false);
            let (transport_available, capability_observation) = match &scoped {
                Some(scoped) => (Some(scoped.connected), scoped.observation()),
                None => match pool.as_deref() {
                    Some(pool) => pool.cached_global_status_observation(&upstream.name).await,
                    None => (None, Default::default()),
                },
            };
            let connected = scoped.as_ref().map_or_else(
                || {
                    upstream.enabled
                        && transport_available != Some(false)
                        && last_error.is_none()
                        && (exposing_capabilities || health_ok)
                },
                |scoped| scoped.connected,
            );
            rows.push(super::types::GatewayMcpRuntimeView {
                capability_observation: Some(capability_observation),
                notification_incidents,
                name: upstream.name.clone(),
                enabled: upstream.enabled,
                connected,
                discovered_tool_count: summary.discovered_tool_count,
                exposed_tool_count: summary.exposed_tool_count,
                discovered_resource_count: summary.discovered_resource_count,
                exposed_resource_count: summary.exposed_resource_count,
                discovered_prompt_count: summary.discovered_prompt_count,
                exposed_prompt_count: summary.exposed_prompt_count,
                discovered_skill_count: summary.discovered_skill_count,
                exposed_skill_count: summary.exposed_skill_count,
                supports_skills: summary.supports_skills,
                server_name: runtime.as_ref().and_then(|meta| meta.server_name.clone()),
                server_version: runtime
                    .as_ref()
                    .and_then(|meta| meta.server_version.clone()),
                protocol_version: runtime
                    .as_ref()
                    .and_then(|meta| meta.protocol_version.clone()),
                likely_stale_count: stale_count,
                pid: live_pid.or_else(|| fallback.map(|entry| entry.pid)),
                pgid: runtime
                    .as_ref()
                    .and_then(|meta| meta.pgid)
                    .or_else(|| fallback.and_then(|entry| entry.pgid)),
                age_seconds: runtime
                    .as_ref()
                    .and_then(|meta| meta.started_at)
                    .and_then(|started_at| {
                        std::time::SystemTime::now().duration_since(started_at).ok()
                    })
                    .map(|elapsed: Duration| elapsed.as_secs())
                    .or_else(|| {
                        fallback
                            .and_then(|entry| entry.started_at_epoch_secs)
                            .and_then(age_from_epoch_secs)
                    }),
                origin: runtime
                    .as_ref()
                    .and_then(|meta| meta.origin.clone())
                    .or_else(|| fallback.and_then(|entry| entry.origin.clone())),
                owner: runtime
                    .as_ref()
                    .and_then(|meta| meta.owner.as_ref().map(runtime_owner_view))
                    .or_else(|| fallback.and_then(|entry| entry.owner.clone())),
                transport: Some(if upstream.command.is_some() {
                    "stdio".to_string()
                } else {
                    "http".to_string()
                }),
                target: fallback
                    .and_then(|entry| entry.target.clone())
                    .or_else(|| redacted_gateway_target(upstream)),
                runtime_state_path: Some(self.runtime_state_path().display().to_string()),
                reconciled_at: persisted
                    .reconciled_at_epoch_secs
                    .and_then(epoch_secs_to_rfc3339),
            });
        }
        Ok(rows)
    }

    pub(super) async fn refresh_mcp_runtime_catalog_bounded(
        &self,
        cfg: &GatewayConfig,
        pool: Option<&UpstreamPool>,
        allowed_upstreams: Option<&BTreeSet<String>>,
        oauth_subject: Option<&str>,
        action: &'static str,
    ) {
        let timeout = mcp_runtime_warm_timeout(cfg);
        if tokio::time::timeout(
            timeout,
            self.refresh_mcp_runtime_catalog(cfg, pool, allowed_upstreams, oauth_subject),
        )
        .await
        .is_err()
        {
            tracing::warn!(
                surface = "dispatch",
                service = "gateway",
                action,
                timeout_ms = timeout.as_millis(),
                "gateway MCP runtime catalog refresh timed out; returning current snapshot"
            );
        }
    }

    pub(super) async fn refresh_mcp_runtime_catalog(
        &self,
        cfg: &GatewayConfig,
        pool: Option<&UpstreamPool>,
        allowed_upstreams: Option<&BTreeSet<String>>,
        oauth_subject: Option<&str>,
    ) {
        let Some(pool) = pool else {
            return;
        };

        let concurrency = crate::upstream::pool::upstream_discovery_concurrency(
            cfg.gateway.upstream_discovery_concurrency,
        );
        let upstreams: Vec<UpstreamConfig> = cfg
            .upstream
            .iter()
            .filter(|upstream| {
                upstream.enabled
                    && allowed_upstreams.is_none_or(|allowed| allowed.contains(&upstream.name))
                    && (upstream.oauth.is_none() || oauth_subject.is_some())
            })
            .cloned()
            .collect();

        // A cold explicit refresh must establish snapshot entries before the
        // reprobe writes discovered capabilities into them. Read-only list
        // actions deliberately no longer perform this initialization.
        pool.seed_lazy_upstreams(&upstreams).await;

        let mut stream = futures::stream::iter(upstreams)
            .map(|upstream| async move {
                let name = upstream.name.clone();
                tracing::info!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "gateway.catalog.refresh.started",
                    upstream = %name,
                    oauth_scoped = upstream.oauth.is_some(),
                    proxy_resources = upstream.proxy_resources,
                    proxy_prompts = upstream.proxy_prompts,
                    "gateway catalog refresh started"
                );
                let result = pool
                    .reprobe_tools_for_upstream_as(&upstream, oauth_subject, None)
                    .await;
                if result.is_ok()
                    && upstream.oauth.is_some()
                    && let Some(subject) = oauth_subject
                {
                    let configs = std::slice::from_ref(&upstream);
                    let resources = async {
                        if upstream.proxy_resources {
                            pool.subject_scoped_resources(configs, subject).await;
                        }
                    };
                    let prompts = async {
                        if upstream.proxy_prompts {
                            pool.subject_scoped_prompts(configs, subject, &[]).await;
                        }
                    };
                    tokio::join!(resources, prompts);
                }
                let summary = if result.is_ok() {
                    pool.cached_upstream_summary(&name).await
                } else {
                    None
                };
                (name, result, summary)
            })
            .buffer_unordered(concurrency);

        while let Some((upstream, result, summary)) = stream.next().await {
            match result {
                Ok(changed) => {
                    tracing::info!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "gateway.catalog.refresh.completed",
                        upstream = upstream.as_str(),
                        changed,
                        discovered_tool_count = summary
                            .as_ref()
                            .map_or(0, |summary| summary.discovered_tool_count),
                        exposed_tool_count = summary
                            .as_ref()
                            .map_or(0, |summary| summary.exposed_tool_count),
                        discovered_resource_count = summary
                            .as_ref()
                            .map_or(0, |summary| summary.discovered_resource_count),
                        discovered_prompt_count = summary
                            .as_ref()
                            .map_or(0, |summary| summary.discovered_prompt_count),
                        discovered_skill_count = summary
                            .as_ref()
                            .map_or(0, |summary| summary.discovered_skill_count),
                        "gateway catalog refresh completed"
                    );
                }
                Err(error) => {
                    let error = redact_secret_like_segments(&error.to_string());
                    tracing::warn!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "gateway.catalog.refresh.failed",
                        upstream = upstream.as_str(),
                        error = %error,
                        "gateway catalog refresh failed"
                    );
                }
            }
        }
    }

    pub async fn cleanup_upstream_processes(
        &self,
        name: &str,
        aggressive: bool,
        dry_run: bool,
    ) -> Result<super::types::GatewayCleanupView, ToolError> {
        let view = self
            .kill_upstream_processes(name, aggressive, dry_run)
            .await?;
        self.reconcile_after_upstream_cleanup(name, dry_run).await?;
        Ok(view)
    }

    /// The process half of `gateway.mcp.cleanup`, without the pool
    /// reconciliation that follows it. `restart_mcp_upstream` runs this between
    /// its own shutdown and reconnect phases, where the restart's reconnect and
    /// runtime-state reconcile supersede a separate reconcile.
    ///
    /// Candidates come only from this gateway's own records: the runtime
    /// journal and the live connection. Command lines are never matched, so a
    /// program the gateway did not start is out of reach however it is named.
    /// The `local_*` lane of the view is retained for clients and is always
    /// empty.
    pub(crate) async fn kill_upstream_processes(
        &self,
        name: &str,
        aggressive: bool,
        dry_run: bool,
    ) -> Result<super::types::GatewayCleanupView, ToolError> {
        let upstream = self
            .upstream_config(name)
            .await
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: format!("gateway `{name}` not found"),
            })?;

        // Read the journal before the live registrations, so a process that is
        // registered to another upstream in between is seen as protected.
        let journal = self.load_runtime_state().await?;
        let registered = match self.runtime.current_pool().await.as_deref() {
            Some(pool) => pool.upstream_runtime_metadata_snapshot().await,
            None => Default::default(),
        };
        let mut candidates: Vec<_> = journal
            .entries
            .into_iter()
            .filter(|entry| entry.upstream == name)
            .collect();
        let live = registered
            .get(name)
            .and_then(|runtime| Some(live_runtime_entry(&upstream, runtime.pid?, runtime)));
        let protected_pids: HashSet<u32> = registered
            .iter()
            .filter(|(candidate, _)| candidate.as_str() != name)
            .filter_map(|(_, runtime)| runtime.pid)
            .collect();
        let protected_runtime_count = protected_pids.len();

        // Process inspection and signalling are synchronous; keep them off the
        // async executor.
        let (matched, detached, matched_killed, detached_killed) =
            run_runtime_inspection(move || {
                if let Some(mut live) = live {
                    candidates.retain(|entry| entry.pid != live.pid);
                    record_process_identity(&mut live);
                    candidates.push(live);
                }
                let matched: Vec<_> = candidates
                    .iter()
                    .filter(|entry| !protected_pids.contains(&entry.pid))
                    .filter_map(OwnedProcess::reapable)
                    .collect();
                let detached = if aggressive {
                    OwnedProcess::detached_descendants(&matched)
                } else {
                    Vec::new()
                };
                let (matched_killed, detached_killed) = if dry_run {
                    (matched.len(), detached.len())
                } else {
                    reap_owned_processes(&matched, &detached)
                };
                (matched, detached, matched_killed, detached_killed)
            })
            .await?;

        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.cleanup.requested",
            upstream = %upstream.name,
            aggressive,
            dry_run,
            gateway_matched = matched.len(),
            aggressive_matched = detached.len(),
            gateway_killed = matched_killed,
            aggressive_killed = detached_killed,
            protected_runtime_count,
            "gateway cleanup evaluated process ownership"
        );

        let (command, args) = redacted_stdio_command(&upstream);
        let label = command.map_or_else(
            || upstream.name.clone(),
            |command| {
                std::iter::once(command)
                    .chain(args)
                    .collect::<Vec<_>>()
                    .join(" ")
            },
        );
        let matches = |processes: &[OwnedProcess]| {
            if processes.is_empty() {
                return Vec::new();
            }
            vec![super::types::GatewayCleanupMatchView {
                pattern: label.clone(),
                pids: processes.iter().map(OwnedProcess::pid).collect(),
            }]
        };
        Ok(super::types::GatewayCleanupView {
            upstream: upstream.name.clone(),
            aggressive,
            dry_run,
            gateway_matched: matched.len(),
            aggressive_matched: detached.len(),
            gateway_killed: matched_killed,
            aggressive_killed: detached_killed,
            gateway_matches: matches(&matched),
            aggressive_matches: matches(&detached),
            ..Default::default()
        })
    }
}

// One boundary for synchronous process inspection; keep async pool locks outside it.
async fn run_runtime_inspection<T: Send + 'static>(
    inspect: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ToolError> {
    tokio::task::spawn_blocking(inspect).await.map_err(|error| {
        ToolError::internal_message(format!("runtime inspection task failed: {error}"))
    })
}

/// Marks one upstream's restart as in flight until the restart task ends,
/// however it ends. `Drop` releases the slot so a failed or panicked restart
/// cannot leave the upstream reported as restarting forever.
struct RestartInFlight {
    registry: Arc<std::sync::Mutex<HashSet<String>>>,
    upstream: String,
}

impl RestartInFlight {
    fn claim(registry: &Arc<std::sync::Mutex<HashSet<String>>>, upstream: &str) -> Option<Self> {
        let mut in_flight = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !in_flight.insert(upstream.to_owned()) {
            return None;
        }
        Some(Self {
            registry: Arc::clone(registry),
            upstream: upstream.to_owned(),
        })
    }
}

impl Drop for RestartInFlight {
    fn drop(&mut self) {
        self.registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.upstream);
    }
}

pub(super) fn mcp_runtime_warm_timeout(cfg: &GatewayConfig) -> Duration {
    std::env::var("LABBY_GATEWAY_MCP_LIST_WARM_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .or(cfg.gateway.mcp_list_warm_timeout_ms)
        .map(Duration::from_millis)
        .filter(|duration| !duration.is_zero())
        .unwrap_or(Duration::from_secs(5))
}

/// Journal entry for the runtime currently registered for UPSTREAM. The caller
/// adds the process identity with [`record_process_identity`].
fn live_runtime_entry(
    upstream: &UpstreamConfig,
    pid: u32,
    runtime: &UpstreamRuntimeMetadata,
) -> PersistedGatewayRuntimeEntry {
    PersistedGatewayRuntimeEntry {
        upstream: upstream.name.clone(),
        pid,
        pgid: runtime.pgid,
        started_at_epoch_secs: runtime.started_at.and_then(system_time_to_epoch_secs),
        process_start_ticks: None,
        observed_at_epoch_secs: epoch_now_secs(),
        gateway_pid: None,
        boot_id: None,
        origin: runtime.origin.clone(),
        owner: runtime.owner.as_ref().map(runtime_owner_view),
        transport: Some(
            if upstream.command.is_some() {
                "stdio"
            } else {
                "http"
            }
            .to_string(),
        ),
        target: redacted_gateway_target(upstream),
    }
}

fn stale_incident_identity(identities: &BTreeSet<String>) -> Option<String> {
    if identities.is_empty() {
        return None;
    }
    let mut digest = Sha256::new();
    for identity in identities {
        digest.update(identity.as_bytes());
        digest.update([0]);
    }
    Some(hex::encode(digest.finalize()))
}

fn epoch_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn system_time_to_epoch_secs(time: std::time::SystemTime) -> Option<u64> {
    time.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs())
}

fn age_from_epoch_secs(epoch_secs: u64) -> Option<u64> {
    let started_at = std::time::UNIX_EPOCH.checked_add(Duration::from_secs(epoch_secs))?;
    std::time::SystemTime::now()
        .duration_since(started_at)
        .ok()
        .map(|elapsed| elapsed.as_secs())
}

fn epoch_secs_to_rfc3339(epoch_secs: u64) -> Option<String> {
    let seconds = i64::try_from(epoch_secs).ok()?;
    let timestamp = jiff::Timestamp::from_second(seconds).ok()?;
    Some(timestamp.to_string())
}

pub(super) fn runtime_origin_tag(origin: Option<&str>) -> Option<String> {
    origin
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn runtime_owner_view(
    owner: &UpstreamRuntimeOwner,
) -> crate::gateway::types::GatewayRuntimeOwnerView {
    crate::gateway::types::GatewayRuntimeOwnerView {
        surface: owner.surface.clone(),
        subject: owner.subject.clone(),
        request_id: owner.request_id.clone(),
        session_id: owner.session_id.clone(),
        client_name: owner.client_name.clone(),
        raw: owner.raw.clone(),
    }
}

#[cfg(test)]
#[path = "runtime"]
mod tests {
    mod regressions;

    #[tokio::test(flavor = "current_thread")]
    async fn runtime_process_inspection_runs_off_the_async_executor() {
        let executor_thread = std::thread::current().id();
        let inspection_thread = run_runtime_inspection(|| std::thread::current().id())
            .await
            .expect("inspection completes");
        assert_ne!(
            executor_thread, inspection_thread,
            "blocking proc inspection must use a worker"
        );
    }

    #[tokio::test]
    #[allow(
        clippy::panic,
        reason = "Exercises conversion of a panicking inspection worker into an error"
    )]
    async fn runtime_inspection_panics_are_reported_as_errors() {
        let error = run_runtime_inspection(|| panic!("inspection regression panic"))
            .await
            .expect_err("failed worker must be visible");
        assert!(
            error
                .user_message()
                .contains("runtime inspection task failed")
        );
    }

    #[test]
    fn stale_incident_identity_tracks_processes_not_count_or_order() {
        let first = stale_incident_identity(
            &["process:boot:12:100".to_owned(), "journal:12:50".to_owned()].into(),
        );
        let reordered = stale_incident_identity(
            &["journal:12:50".to_owned(), "process:boot:12:100".to_owned()].into(),
        );
        let reused_pid = stale_incident_identity(
            &["process:boot:12:200".to_owned(), "journal:12:50".to_owned()].into(),
        );
        assert_eq!(
            first.as_deref(),
            Some("199dff389ef9cae6a70161eb04dd36a903d12d03a981628940de5ce3a805f69c")
        );
        assert_eq!(first, reordered);
        assert_ne!(first, reused_pid);
        assert_eq!(stale_incident_identity(&Default::default()), None);
    }

    use super::*;

    #[tokio::test]
    async fn pool_publication_generations_are_clone_shared_and_handle_unique() {
        let handle = GatewayRuntimeHandle::default();
        let clone = handle.clone();
        let distinct = GatewayRuntimeHandle::default();

        assert_eq!(
            handle.published_pool_snapshot().generation(),
            clone.published_pool_snapshot().generation()
        );
        assert_ne!(
            handle.published_pool_snapshot().generation(),
            distinct.published_pool_snapshot().generation()
        );

        clone.swap(None).await;
        assert_eq!(
            handle.published_pool_snapshot().generation(),
            clone.published_pool_snapshot().generation()
        );
    }

    #[tokio::test]
    async fn every_pool_swap_advances_generation_including_identical_none_and_aba() {
        let handle = GatewayRuntimeHandle::default();
        let pool_a = Arc::new(UpstreamPool::new());
        let pool_b = Arc::new(UpstreamPool::new());
        let mut generations = vec![handle.published_pool_snapshot().generation()];

        handle.swap(None).await;
        generations.push(handle.published_pool_snapshot().generation());
        handle.swap(Some(pool_a.clone())).await;
        generations.push(handle.published_pool_snapshot().generation());
        handle.swap(Some(pool_a.clone())).await;
        generations.push(handle.published_pool_snapshot().generation());
        handle.swap(Some(pool_b)).await;
        generations.push(handle.published_pool_snapshot().generation());
        handle.swap(Some(pool_a.clone())).await;
        let aba = handle.published_pool_snapshot();
        generations.push(aba.generation());
        handle.swap(None).await;
        generations.push(handle.published_pool_snapshot().generation());
        handle.swap(None).await;
        generations.push(handle.published_pool_snapshot().generation());

        for (index, generation) in generations.iter().enumerate() {
            assert!(
                !generations[..index].contains(generation),
                "publication {index} reused a generation"
            );
        }
        assert!(Arc::ptr_eq(aba.pool().expect("ABA pool"), &pool_a));
    }

    #[tokio::test]
    async fn identical_pool_swaps_preserve_legacy_watch_notifications() {
        let handle = GatewayRuntimeHandle::default();
        let pool = Arc::new(UpstreamPool::new());
        let mut changes = handle.subscribe_pool_changes();

        handle.swap(Some(pool.clone())).await;
        changes.changed().await.expect("first Some notification");
        assert!(Arc::ptr_eq(
            changes.borrow().as_ref().expect("watched pool"),
            &pool
        ));

        handle.swap(Some(pool.clone())).await;
        changes
            .changed()
            .await
            .expect("identical Some notification");
        assert!(Arc::ptr_eq(
            changes.borrow().as_ref().expect("watched pool"),
            &pool
        ));

        handle.swap(None).await;
        changes.changed().await.expect("first None notification");
        assert!(changes.borrow().is_none());
        handle.swap(None).await;
        changes
            .changed()
            .await
            .expect("identical None notification");
        assert!(changes.borrow().is_none());
        assert!(handle.current_pool_sync().is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pool_snapshot_reader_observes_coherent_old_or_new_state() {
        let handle = GatewayRuntimeHandle::default();
        let old = handle.published_pool_snapshot();
        let new_pool = Arc::new(UpstreamPool::new());
        let reader = handle.clone();
        let start = Arc::new(tokio::sync::Barrier::new(2));
        let reader_start = start.clone();

        let reads = tokio::spawn(async move {
            reader_start.wait().await;
            (0..10_000)
                .map(|_| {
                    let snapshot = reader.published_pool_snapshot();
                    (snapshot.generation(), snapshot.pool().cloned())
                })
                .collect::<Vec<_>>()
        });
        start.wait().await;
        handle.swap(Some(new_pool.clone())).await;
        let new = handle.published_pool_snapshot();
        let reads = reads.await.expect("reader task");

        assert_ne!(old.generation(), new.generation());
        for (generation, pool) in reads {
            if generation == old.generation() {
                assert!(pool.is_none());
            } else {
                assert_eq!(generation, new.generation());
                assert!(Arc::ptr_eq(pool.as_ref().expect("new pool"), &new_pool));
            }
        }
    }

    #[tokio::test]
    async fn malformed_runtime_state_is_quarantined_instead_of_overwritten() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config.toml");
        let manager = GatewayManager::new(config, GatewayRuntimeHandle::default());
        let state_path = manager.runtime_state_path();
        tokio::fs::write(&state_path, b"{not-json")
            .await
            .expect("write corrupt state");

        let error = manager
            .load_runtime_state()
            .await
            .expect_err("corrupt state must be visible");
        assert!(error.user_message().contains("quarantined"));
        assert!(!state_path.exists(), "corrupt source must be moved aside");
        let quarantined = std::fs::read_dir(dir.path())
            .expect("read state dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .find(|name| name.starts_with("config.runtime.corrupt-") && name.ends_with(".json"));
        assert!(quarantined.is_some(), "forensic copy must be preserved");
    }

    #[tokio::test]
    async fn missing_runtime_state_defaults_but_other_io_failures_do_not() {
        let dir = tempfile::tempdir().expect("tempdir");
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        );
        assert_eq!(
            manager
                .load_runtime_state()
                .await
                .expect("missing defaults"),
            PersistedGatewayRuntimeState::default()
        );

        std::fs::create_dir(manager.runtime_state_path()).expect("directory at state path");
        let error = manager
            .load_runtime_state()
            .await
            .expect_err("a directory is an I/O failure");
        assert!(
            error
                .user_message()
                .contains("failed to read gateway runtime state"),
            "{}",
            error.user_message()
        );
        assert!(
            manager.runtime_state_path().is_dir(),
            "an I/O failure must not move the path aside"
        );
    }

    #[tokio::test]
    async fn runtime_state_atomic_write_surfaces_unwritable_parent_shape() {
        let dir = tempfile::tempdir().expect("tempdir");
        let parent_file = dir.path().join("not-a-directory");
        std::fs::create_dir(&parent_file).expect("temporary config parent");
        let manager = GatewayManager::new(
            parent_file.join("config.toml"),
            GatewayRuntimeHandle::default(),
        );
        std::fs::remove_dir(&parent_file).expect("remove temporary config parent");
        std::fs::write(&parent_file, "x").expect("parent file");
        assert!(
            manager
                .persist_runtime_state(&PersistedGatewayRuntimeState::default())
                .await
                .is_err(),
            "durable write failures must be observable"
        );
    }

    #[tokio::test]
    async fn runtime_state_failure_does_not_publish_candidate_pool_or_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("config.toml");
        crate::gateway::config::write_gateway_config(
            &config_path,
            &GatewayConfig {
                code_mode: labby_runtime::gateway_config::CodeModeConfig {
                    enabled: false,
                    ..Default::default()
                },
                ..GatewayConfig::default()
            },
        )
        .expect("seed config");
        let manager = GatewayManager::new(config_path.clone(), GatewayRuntimeHandle::default());
        manager
            .reload_with_origin(None, None)
            .await
            .expect("initial reload");
        let initial_pool = manager.runtime.current_pool().await.expect("initial pool");
        let state_path = manager.runtime_state_path();
        std::fs::remove_file(&state_path).expect("remove initial state");
        std::fs::create_dir(&state_path).expect("block runtime-state write");

        let mut candidate = GatewayConfig::default();
        candidate.code_mode.enabled = true;
        crate::gateway::config::write_gateway_config(&config_path, &candidate)
            .expect("write candidate");

        manager
            .reload_with_origin(None, None)
            .await
            .expect_err("runtime-state failure must abort publication");
        let current_pool = manager.runtime.current_pool().await.expect("current pool");
        assert!(Arc::ptr_eq(&initial_pool, &current_pool));
        assert!(!manager.current_config().await.code_mode.enabled);
    }
}

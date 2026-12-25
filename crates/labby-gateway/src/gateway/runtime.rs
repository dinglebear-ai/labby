#[cfg(target_os = "linux")]
use std::collections::BTreeMap;
use std::collections::{BTreeSet, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

use arc_swap::ArcSwap;
use futures::StreamExt;
#[cfg(unix)]
use nix::errno::Errno;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::gateway::manager::GatewayManager;
use crate::gateway::projection::{
    operator_visible_upstream_error, redacted_gateway_target, redacted_stdio_command,
    upstream_summary_with_health,
};
#[cfg(all(unix, target_os = "linux"))]
use crate::process::unix::terminate_process_group_sigkill;
#[cfg(unix)]
use crate::process::unix::{pid_is_alive, terminate_sigkill};
#[cfg(target_os = "linux")]
use crate::process::unix::{process_group_id, process_has_ancestor, read_cmdline};
use crate::upstream::pool::{UpstreamPool, UpstreamRestart, connect_failure_kind};
use crate::upstream::types::{UpstreamRuntimeMetadata, UpstreamRuntimeOwner};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};
use labby_runtime::redact::redact_secret_like_segments;

static NEXT_POOL_PUBLICATION_GENERATION: AtomicU64 = AtomicU64::new(1);

mod status_snapshot;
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
        // Keep generation allocation, coherent-state publication, and the
        // compatibility watch notification in one total order. Without this
        // lease concurrent swaps could publish generations out of order.
        let _publication = self.pool_publication.write().await;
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
        // O-M3: atomic write — NamedTempFile + sync_all + persist to avoid a
        // corrupt runtime.json if the process crashes mid-write.
        tokio::task::spawn_blocking(move || {
            let mut tmp = NamedTempFile::new_in(&parent).map_err(|error| {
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
                    live_entries.push(PersistedGatewayRuntimeEntry {
                        upstream: upstream.name.clone(),
                        pid,
                        pgid: runtime.pgid,
                        started_at_epoch_secs: runtime
                            .started_at
                            .and_then(system_time_to_epoch_secs),
                        process_start_ticks: None,
                        observed_at_epoch_secs: epoch_now_secs(),
                        origin: runtime.origin.clone(),
                        owner: runtime.owner.as_ref().map(runtime_owner_view),
                        transport: Some(if upstream.command.is_some() {
                            "stdio".to_string()
                        } else {
                            "http".to_string()
                        }),
                        target: redacted_gateway_target(upstream),
                    });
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
                entry.process_start_ticks = runtime_process_start_ticks(entry.pid);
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
    /// generations are reaped (`aggressive` widens the process match exactly as
    /// `gateway.mcp.cleanup` does), and the replacement connects. The response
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
            let persisted_stale_count = persisted_rows
                .iter()
                .filter(|entry| Some(entry.pid) != live_pid)
                .count();
            let live_stale_groups = context.stale_groups(&upstream.name);
            let stale_count = persisted_stale_count.max(live_stale_groups.len());
            let mut notification_incidents = match pool.as_deref() {
                Some(pool) => pool.notification_incidents(&upstream.name).await,
                None => Default::default(),
            };
            let mut stale_identities = live_stale_groups;
            for entry in &persisted_rows {
                if Some(entry.pid) != live_pid {
                    stale_identities.insert(format!(
                        "journal:{}:{}",
                        entry.pid,
                        entry
                            .process_start_ticks
                            .or(entry.started_at_epoch_secs)
                            .unwrap_or(0)
                    ));
                }
            }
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

    /// The process-scan-and-kill half of `gateway.mcp.cleanup`, without the
    /// pool reconciliation that follows it. `restart_mcp_upstream` runs this
    /// between its own shutdown and reconnect phases, where the restart's
    /// reconnect and runtime-state reconcile supersede a separate reconcile.
    pub(crate) async fn kill_upstream_processes(
        &self,
        name: &str,
        aggressive: bool,
        dry_run: bool,
    ) -> Result<super::types::GatewayCleanupView, ToolError> {
        let config = self.config.read().await.clone();
        let upstream = config
            .upstream
            .iter()
            .find(|existing| existing.name == name)
            .cloned()
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: format!("gateway `{name}` not found"),
            })?;

        // Retain the pool handle across the process scan, then snapshot
        // ownership *after* scanning and immediately before filtering/killing.
        // A process spawned after the scan cannot be in the match set; a process
        // that became registered during the scan is therefore protected.
        let pool = self.runtime.current_pool().await;

        let gateway_patterns = upstream_cleanup_patterns(&upstream, false);
        let local_patterns = local_cleanup_patterns();
        let aggressive_patterns = if aggressive {
            upstream_cleanup_patterns(&upstream, true)
        } else {
            Vec::new()
        };

        // I-M2: matching_processes does a synchronous /proc scan; offload to
        // a blocking thread so we don't stall the async executor.
        let (gateway_matches, local_matches, aggressive_matches) = {
            let gp = gateway_patterns.clone();
            let lp = local_patterns.clone();
            let ap = aggressive_patterns.clone();
            let do_aggressive = aggressive;
            tokio::task::spawn_blocking(move || {
                let g = matching_processes(&gp);
                let l = matching_processes(&lp);
                let a = if do_aggressive {
                    matching_processes(&ap)
                } else {
                    Vec::new()
                };
                (g, l, a)
            })
            .await
            .map_err(|error| {
                ToolError::internal_message(format!("process scan task panicked: {error}"))
            })?
        };

        // A cleanup for one upstream must never signal another upstream's
        // currently registered runtime, even when their argv share SSH keys,
        // known_hosts files, hostnames, wrapper prefixes, or other fragments.
        let protected_runtime_snapshot = match pool.as_deref() {
            Some(pool) => pool.upstream_runtime_metadata_snapshot().await,
            None => Default::default(),
        };
        let protected_live_runtimes = registered_runtime_identities(
            protected_runtime_snapshot
                .iter()
                .filter(|(candidate, _)| candidate.as_str() != name)
                .map(|(_, runtime)| runtime),
        );

        let (gateway_matches, mut protected_pids) =
            exclude_registered_runtime_processes(gateway_matches, &protected_live_runtimes);
        let (local_matches, local_protected_pids) =
            exclude_registered_runtime_processes(local_matches, &protected_live_runtimes);
        let (aggressive_matches, aggressive_protected_pids) =
            exclude_registered_runtime_processes(aggressive_matches, &protected_live_runtimes);
        protected_pids.extend(local_protected_pids);
        protected_pids.extend(aggressive_protected_pids);

        let (command, _) = redacted_stdio_command(&upstream);
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.cleanup.requested",
            upstream = %upstream.name,
            aggressive,
            dry_run,
            command = ?command,
            arg_count = upstream.args.len(),
            gateway_matched = count_matched_processes(&gateway_matches),
            local_matched = count_matched_processes(&local_matches),
            aggressive_matched = count_matched_processes(&aggressive_matches),
            protected_runtime_count = protected_live_runtimes.len(),
            "gateway cleanup evaluated process ownership"
        );
        if !protected_pids.is_empty() {
            tracing::warn!(
                surface = "dispatch",
                service = "gateway",
                action = "gateway.cleanup.ownership_refused",
                upstream = %upstream.name,
                protected_pids = ?protected_pids,
                "cleanup refused processes owned by other live upstream runtimes"
            );
        }

        let view = super::types::GatewayCleanupView {
            upstream: upstream.name,
            aggressive,
            dry_run,
            gateway_matched: count_matched_processes(&gateway_matches),
            local_matched: count_matched_processes(&local_matches),
            aggressive_matched: if aggressive {
                count_matched_processes(&aggressive_matches)
            } else {
                0
            },
            gateway_killed: if dry_run {
                count_matched_processes(&gateway_matches)
            } else {
                kill_matched_processes(&gateway_matches)
            },
            local_killed: if dry_run {
                count_matched_processes(&local_matches)
            } else {
                kill_matched_processes(&local_matches)
            },
            aggressive_killed: if aggressive {
                if dry_run {
                    count_matched_processes(&aggressive_matches)
                } else {
                    kill_matched_processes(&aggressive_matches)
                }
            } else {
                0
            },
            gateway_matches: gateway_matches.iter().map(cleanup_match_view).collect(),
            local_matches: local_matches.iter().map(cleanup_match_view).collect(),
            aggressive_matches: aggressive_matches.iter().map(cleanup_match_view).collect(),
        };

        Ok(view)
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

fn local_cleanup_patterns() -> Vec<String> {
    vec![
        "labby mcp".to_string(),
        "target/debug/labby mcp".to_string(),
    ]
}

fn registered_runtime_identities<'a>(
    runtimes: impl Iterator<Item = &'a UpstreamRuntimeMetadata>,
) -> Vec<(u32, u32)> {
    runtimes
        .filter_map(|runtime| runtime.pid.map(|pid| (pid, runtime.pgid.unwrap_or(pid))))
        .collect()
}

#[cfg(target_os = "linux")]
fn likely_stale_process_groups(
    upstream: &UpstreamConfig,
    live_runtime: Option<(u32, u32)>,
    registered_live_runtimes: &[(u32, u32)],
    matches: &[GatewayCleanupMatch],
) -> BTreeSet<String> {
    let patterns = upstream_cleanup_patterns(upstream, false);
    let mut groups = BTreeSet::new();
    for matched in matches
        .iter()
        .filter(|matched| patterns.contains(&matched.pattern))
    {
        for &pid in &matched.pids {
            let group = process_group_id(pid).unwrap_or(pid);
            if live_runtime.is_some_and(|(live_pid, live_pgid)| {
                group == live_pgid || process_has_ancestor(pid, live_pid)
            }) || registered_live_runtimes
                .iter()
                .any(|&(registered_pid, registered_pgid)| {
                    group == registered_pgid || process_has_ancestor(pid, registered_pid)
                })
            {
                continue;
            }
            groups.insert(group);
        }
    }
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    groups
        .into_iter()
        .map(|group| {
            let start = std::fs::read_to_string(format!("/proc/{group}/stat"))
                .ok()
                .and_then(|stat| process_start_ticks(&stat))
                .unwrap_or(0);
            format!("process:{}:{group}:{start}", boot.trim())
        })
        .collect()
}

// Linux comm may contain spaces and parentheses; fields after the final ')' begin at field 3.
#[cfg(any(target_os = "linux", test))]
fn process_start_ticks(stat: &str) -> Option<u64> {
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

#[cfg(target_os = "linux")]
fn runtime_process_start_ticks(pid: u32) -> Option<u64> {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| process_start_ticks(&stat))
}

#[cfg(not(target_os = "linux"))]
fn runtime_process_start_ticks(_pid: u32) -> Option<u64> {
    None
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

#[cfg(not(target_os = "linux"))]
fn likely_stale_process_groups(
    _upstream: &UpstreamConfig,
    _live_runtime: Option<(u32, u32)>,
    _registered_live_runtimes: &[(u32, u32)],
    _matches: &[GatewayCleanupMatch],
) -> BTreeSet<String> {
    BTreeSet::new()
}

pub(super) fn upstream_cleanup_patterns(
    upstream: &UpstreamConfig,
    aggressive: bool,
) -> Vec<String> {
    let mut patterns = Vec::new();
    let command = upstream.command.as_deref().unwrap_or("");
    let joined_args = upstream.args.join(" ");
    let joined = if command.is_empty() {
        joined_args.clone()
    } else if joined_args.is_empty() {
        command.to_string()
    } else {
        format!("{command} {joined_args}")
    };
    if let Some(command) = upstream.command.as_deref() {
        let mut joined = command.to_string();
        for arg in &upstream.args {
            joined.push(' ');
            joined.push_str(arg);
        }
        // The full argv-derived command is the generic ownership signature.
        // Never promote a single argument merely because it contains the
        // upstream name: SSH keys, known_hosts paths, hostnames, and wrapper
        // paths are routinely shared by independent upstreams and substring
        // matching them creates cross-upstream false positives. Known wrapper
        // families that require looser matching are added explicitly below.
        patterns.push(joined);
    }
    if joined.contains("chrome-devtools-mcp") || upstream.name.contains("chrome-devtools") {
        patterns.push("chrome-devtools-mcp".to_string());
        patterns.push("chrome-devtools".to_string());
        patterns.push("chrome-devtools-mcp/build/src/telemetry/watchdog/main.js".to_string());
        patterns.push("npm exec chrome-devtools-mcp@latest".to_string());
    }
    if joined.contains("github-chat-mcp") || upstream.name.contains("github-chat") {
        patterns.push("github-chat-mcp".to_string());
        patterns.push("uvx github-chat-mcp".to_string());
        patterns.push("uv tool uvx github-chat-mcp".to_string());
        patterns.push("uv run github-chat-mcp".to_string());
        patterns.push("github-chat".to_string());
        patterns.push("/github-chat-mcp".to_string());
    }
    if aggressive {
        patterns.push(upstream.name.clone());
    }
    patterns.sort();
    patterns.dedup();
    patterns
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

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    pid_is_alive(pid)
}

#[cfg(not(unix))]
fn process_is_alive(_pid: u32) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn persisted_runtime_process_still_matches(entry: &PersistedGatewayRuntimeEntry) -> bool {
    if !process_is_alive(entry.pid) {
        return false;
    }
    if let Some(stored_start_ticks) = entry.process_start_ticks {
        if runtime_process_start_ticks(entry.pid) != Some(stored_start_ticks) {
            return false;
        }
    }
    entry
        .pgid
        .is_none_or(|stored_pgid| process_group_id(entry.pid) == Some(stored_pgid))
}

#[cfg(not(target_os = "linux"))]
fn persisted_runtime_process_still_matches(entry: &PersistedGatewayRuntimeEntry) -> bool {
    process_is_alive(entry.pid)
}

#[derive(Debug, Clone, Default)]
struct GatewayCleanupMatch {
    pattern: String,
    pids: Vec<u32>,
}

#[cfg(target_os = "linux")]
fn exclude_registered_runtime_processes(
    matches: Vec<GatewayCleanupMatch>,
    registered_live_runtimes: &[(u32, u32)],
) -> (Vec<GatewayCleanupMatch>, BTreeSet<u32>) {
    let mut protected_pids = BTreeSet::new();
    let mut filtered = Vec::with_capacity(matches.len());

    for mut matched in matches {
        matched.pids.retain(|&pid| {
            let group = process_group_id(pid).unwrap_or(pid);
            let protected =
                registered_live_runtimes
                    .iter()
                    .any(|&(registered_pid, registered_pgid)| {
                        group == registered_pgid || process_has_ancestor(pid, registered_pid)
                    });
            if protected {
                protected_pids.insert(pid);
            }
            !protected
        });
        if !matched.pids.is_empty() {
            filtered.push(matched);
        }
    }

    (filtered, protected_pids)
}

#[cfg(not(target_os = "linux"))]
fn exclude_registered_runtime_processes(
    matches: Vec<GatewayCleanupMatch>,
    _registered_live_runtimes: &[(u32, u32)],
) -> (Vec<GatewayCleanupMatch>, BTreeSet<u32>) {
    (matches, BTreeSet::new())
}

fn cleanup_match_view(matched: &GatewayCleanupMatch) -> super::types::GatewayCleanupMatchView {
    super::types::GatewayCleanupMatchView {
        pattern: matched.pattern.clone(),
        pids: matched.pids.clone(),
    }
}

#[cfg(target_os = "linux")]
fn current_and_parent_pids() -> HashSet<u32> {
    let mut pids = HashSet::from([std::process::id()]);
    let parent = nix::unistd::getppid();
    if parent.as_raw() > 0 {
        pids.insert(parent.as_raw() as u32);
    }
    pids
}

#[cfg(target_os = "linux")]
fn matching_processes(patterns: &[String]) -> Vec<GatewayCleanupMatch> {
    let excluded_pids = current_and_parent_pids();
    let mut matched: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for entry in std::fs::read_dir("/proc")
        .ok()
        .into_iter()
        .flatten()
        .flatten()
    {
        let pid_str = entry.file_name();
        let Ok(pid) = pid_str.to_string_lossy().parse::<u32>() else {
            continue;
        };
        if excluded_pids.contains(&pid) {
            continue;
        }
        let Some(cmdline) = read_cmdline(pid) else {
            continue;
        };
        for pattern in patterns.iter().filter(|pattern| !pattern.trim().is_empty()) {
            if cmdline.contains(pattern) {
                matched.entry(pattern.clone()).or_default().insert(pid);
            }
        }
    }
    matched
        .into_iter()
        .map(|(pattern, pids)| GatewayCleanupMatch {
            pattern,
            pids: pids.into_iter().collect(),
        })
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn matching_processes(_patterns: &[String]) -> Vec<GatewayCleanupMatch> {
    Vec::new()
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn process_matches_patterns(cmdline: &str, patterns: &[String]) -> bool {
    patterns
        .iter()
        .filter(|pattern| !pattern.trim().is_empty())
        .any(|pattern| cmdline.contains(pattern))
}

fn count_matched_processes(matches: &[GatewayCleanupMatch]) -> usize {
    let mut unique = BTreeSet::new();
    for matched in matches {
        unique.extend(matched.pids.iter().copied());
    }
    unique.len()
}

fn kill_matched_processes(matches: &[GatewayCleanupMatch]) -> usize {
    let mut unique_pids = BTreeSet::new();
    let mut unique_groups = BTreeSet::new();
    for matched in matches {
        for pid in matched.pids.iter().copied() {
            let target = process_kill_target(pid);
            match target {
                ProcessKillTarget::Pid(pid) => {
                    unique_pids.insert(pid);
                }
                ProcessKillTarget::Group(pgid) => {
                    unique_groups.insert(pgid);
                }
            }
        }
    }
    for pgid in &unique_groups {
        let _ = terminate_process_group(*pgid);
    }
    for pid in &unique_pids {
        let _ = terminate_process(*pid);
    }
    unique_groups.len() + unique_pids.len()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ProcessKillTarget {
    Pid(u32),
    // constructed only on Linux; match arm retained for exhaustiveness on all platforms
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Group(u32),
}

#[cfg(target_os = "linux")]
fn process_kill_target(pid: u32) -> ProcessKillTarget {
    let pgid = process_group_id(pid).unwrap_or(pid);
    let current_pgid = process_group_id(std::process::id());
    if Some(pgid) == current_pgid {
        ProcessKillTarget::Pid(pid)
    } else {
        ProcessKillTarget::Group(pgid)
    }
}

#[cfg(not(target_os = "linux"))]
fn process_kill_target(pid: u32) -> ProcessKillTarget {
    ProcessKillTarget::Pid(pid)
}

#[cfg(all(unix, target_os = "linux"))]
fn terminate_process_group(pgid: u32) -> Result<(), Errno> {
    terminate_process_group_sigkill(pgid)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn terminate_process_group(pgid: u32) -> Result<(), Errno> {
    terminate_process(pgid)
}

#[cfg(unix)]
fn terminate_process(pid: u32) -> Result<(), Errno> {
    terminate_sigkill(pid)
}

#[cfg(not(unix))]
fn terminate_process(_pid: u32) -> Result<(), ()> {
    Ok(())
}

#[cfg(not(unix))]
fn terminate_process_group(_pid: u32) -> Result<(), ()> {
    Ok(())
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn process_start_ticks_handles_parentheses_in_command() {
        assert_eq!(
            process_start_ticks(
                "12 (worker (old)) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 12345 20"
            ),
            Some(12345)
        );
        assert_eq!(process_start_ticks("incomplete"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn registered_live_runtime_is_never_classified_or_returned_as_stale() {
        let pid = std::process::id();
        let pgid = process_group_id(pid).expect("test process group");
        let registered = vec![(pid, pgid)];
        let matches = vec![GatewayCleanupMatch {
            pattern: "/usr/bin/example --shared".to_string(),
            pids: vec![pid],
        }];

        let (filtered, protected) =
            exclude_registered_runtime_processes(matches.clone(), &registered);
        assert!(filtered.is_empty());
        assert_eq!(protected, BTreeSet::from([pid]));

        let upstream = UpstreamConfig {
            secret_env: Default::default(),
            name: "target".to_string(),
            display_name: None,
            lifecycle: None,
            enabled: true,
            priority: 1.0,
            url: None,
            transport: None,
            socket_path: None,
            headers: Default::default(),
            headers_env: Default::default(),
            agent_host_url: None,
            bearer_token_env: None,
            command: Some("/usr/bin/example".to_string()),
            args: vec!["--shared".to_string()],
            env: Default::default(),
            proxy_resources: false,
            proxy_prompts: false,
            expose_tools: None,
            expose_resources: None,
            expose_prompts: None,
            proxy_skills: false,
            proxy_apps: false,
            expose_skills: None,
            code_mode_hint: None,
            oauth: None,
            imported_from: None,
        };
        assert!(
            likely_stale_process_groups(&upstream, None, &registered, &matches).is_empty(),
            "a runtime registered to another upstream is owned, not stale"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn persisted_runtime_rejects_pid_reuse_by_process_start_identity() {
        let pid = std::process::id();
        let pgid = process_group_id(pid).expect("test process group");
        let start_ticks = runtime_process_start_ticks(pid).expect("test process start ticks");
        let base = PersistedGatewayRuntimeEntry {
            upstream: "fixture".to_string(),
            pid,
            pgid: Some(pgid),
            started_at_epoch_secs: None,
            process_start_ticks: Some(start_ticks),
            observed_at_epoch_secs: 0,
            origin: None,
            owner: None,
            transport: Some("stdio".to_string()),
            target: None,
        };

        assert!(persisted_runtime_process_still_matches(&base));

        let reused = PersistedGatewayRuntimeEntry {
            process_start_ticks: Some(start_ticks.saturating_add(1)),
            ..base.clone()
        };
        assert!(
            !persisted_runtime_process_still_matches(&reused),
            "a recycled PID must not inherit an older runtime's ownership"
        );

        let legacy = PersistedGatewayRuntimeEntry {
            process_start_ticks: None,
            ..base
        };
        assert!(
            persisted_runtime_process_still_matches(&legacy),
            "legacy runtime journals remain backward compatible until rewritten"
        );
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
    async fn non_utf8_runtime_state_is_quarantined_and_the_next_load_recovers() {
        let not_text: &[u8] = &[0xff, 0xfe, 0x00, 0x9c, 0x80];
        // Damage inside an otherwise well-formed document.
        let damaged_string: &[u8] = b"{\"entries\":[{\"upstream\":\"\xff\xfe\",\"pid\":1}]}";
        let utf16 = "\u{feff}{\"entries\":[]}"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        for content in [
            not_text,
            damaged_string,
            &utf16,
            b"",
            &[0; 4096],
            b"{\"entries\":[",
            b"{\"entries\":{}}",
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let manager = GatewayManager::new(
                dir.path().join("config.toml"),
                GatewayRuntimeHandle::default(),
            );
            let state_path = manager.runtime_state_path();
            std::fs::write(&state_path, content).expect("write corrupt state");

            let error = manager
                .load_runtime_state()
                .await
                .expect_err("corrupt state must be visible");
            assert!(
                error.user_message().contains("was quarantined at"),
                "{}",
                error.user_message()
            );
            assert!(!state_path.exists(), "corrupt source must be moved aside");
            let copies = std::fs::read_dir(dir.path())
                .expect("read state dir")
                .map(|entry| entry.expect("dir entry").path())
                .collect::<Vec<_>>();
            assert_eq!(copies.len(), 1, "{copies:?}");
            assert_eq!(
                std::fs::read(&copies[0]).expect("read forensic copy"),
                content,
                "forensic copy must keep the original bytes"
            );

            assert_eq!(
                manager
                    .load_runtime_state()
                    .await
                    .expect("next load starts from an empty state"),
                PersistedGatewayRuntimeState::default()
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_loads_of_corrupt_runtime_state_quarantine_it_once() {
        for _ in 0..50 {
            let dir = tempfile::tempdir().expect("tempdir");
            let manager = GatewayManager::new(
                dir.path().join("config.toml"),
                GatewayRuntimeHandle::default(),
            );
            std::fs::write(manager.runtime_state_path(), b"\xff").expect("write corrupt state");

            let start = Arc::new(tokio::sync::Barrier::new(8));
            let loads = (0..8).map(|_| {
                let (manager, start) = (manager.clone(), start.clone());
                tokio::spawn(async move {
                    start.wait().await;
                    manager.load_runtime_state().await
                })
            });
            let mut reported = 0;
            for load in futures::future::join_all(loads).await {
                match load.expect("load task") {
                    Ok(state) => assert_eq!(state, PersistedGatewayRuntimeState::default()),
                    Err(error) => {
                        let message = error.user_message();
                        assert!(message.contains("was quarantined at"), "{message}");
                        reported += 1;
                    }
                }
            }
            assert_eq!(reported, 1, "exactly one load moves and reports the file");
        }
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

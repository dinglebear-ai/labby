//! Pool bootstrap and reload: swap-and-drain reconciliation, catalog snapshot
//! diffing.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::StreamExt as _;

use tokio::time::Instant;

use crate::gateway::config::{load_gateway_config, parse_gateway_config};
use crate::gateway::protected_routes::ProtectedRouteIndex;
use crate::gateway::runtime::runtime_origin_tag;
use crate::gateway::types::GatewayCatalogDiff;
use crate::upstream::pool::UpstreamPool;
use crate::upstream::types::UpstreamRuntimeOwner;
use labby_runtime::catalog_notify::{
    SOURCE_GATEWAY_RELOAD_FULL, SOURCE_GATEWAY_RELOAD_SELECTIVE, SOURCE_MCP_EXTENSIONS_SET,
};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::GatewayConfig;

use super::GatewayManager;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GatewayCatalogSnapshot {
    pub tools: BTreeSet<String>,
    pub resources: BTreeSet<String>,
    pub prompts: BTreeSet<String>,
}

pub fn diff_catalogs(
    before: &GatewayCatalogSnapshot,
    after: &GatewayCatalogSnapshot,
) -> GatewayCatalogDiff {
    GatewayCatalogDiff {
        tools_changed: before.tools != after.tools,
        resources_changed: before.resources != after.resources,
        prompts_changed: before.prompts != after.prompts,
    }
}

/// Process-lifetime count of reconciles where the raw upstream tool set moved
/// but the Code-Mode-visible contract did not — i.e. churn that would have
/// broadcast a spurious `tools/list_changed` before the visible-contract
/// projection landed. A steadily climbing value is the normal, healthy signal
/// that raw upstreams are flapping and clients are being shielded from it.
static SUPPRESSED_RAW_CHURN_TOTAL: AtomicU64 = AtomicU64::new(0);

/// Cap on how many tool names a single delta log line will render. Reconciles
/// after a cold start legitimately add hundreds of tools; the point of the
/// field is diagnosing repeated small deltas, not dumping the catalog.
const MAX_LOGGED_DELTA_NAMES: usize = 20;

/// Prefix marking a synthetic namespace-description determinant inside a Code
/// Mode-visible snapshot. The control character cannot occur in a valid
/// upstream or tool name, keeping these entries disjoint from real tool names.
const NS_TOKEN_PREFIX: &str = "\u{1}ns\u{1}";

/// Stable synthetic tool advertised whenever the gateway is in Code Mode.
/// Keeping it in the projected snapshot makes raw↔Code Mode transitions visible
/// even when the gateway has no connected upstreams.
const CODE_MODE_SYNTHETIC_TOOL_NAME: &str = "codemode";
const CODE_MODE_READ_TOOL_NAME: &str = "codemode_read";
const CODE_MODE_UI_TOOL_NAME: &str = "codemode_ui";
const CODE_MODE_APP_CONTROL_TOOL_NAME: &str = "mcp_app";

/// The rendered delta between two catalog snapshots.
#[derive(Debug, Default, PartialEq, Eq)]
struct CatalogToolDelta {
    added: Vec<String>,
    removed: Vec<String>,
    namespaces_added: Vec<String>,
    namespaces_removed: Vec<String>,
    truncated: usize,
}

impl CatalogToolDelta {
    fn describe(before: &BTreeSet<String>, after: &BTreeSet<String>) -> Self {
        let mut delta = Self::default();
        for (source, tools, namespaces) in [
            (
                after.difference(before),
                &mut delta.added,
                &mut delta.namespaces_added,
            ),
            (
                before.difference(after),
                &mut delta.removed,
                &mut delta.namespaces_removed,
            ),
        ] {
            for entry in source {
                if let Some(rest) = entry.strip_prefix(NS_TOKEN_PREFIX) {
                    let name = rest.split('\u{1}').next().unwrap_or(rest);
                    namespaces.push(name.to_string());
                } else {
                    tools.push(entry.clone());
                }
            }
        }
        delta.truncate_names();
        delta
    }

    fn truncate_names(&mut self) {
        for names in [
            &mut self.added,
            &mut self.removed,
            &mut self.namespaces_added,
            &mut self.namespaces_removed,
        ] {
            if names.len() > MAX_LOGGED_DELTA_NAMES {
                self.truncated += names.len() - MAX_LOGGED_DELTA_NAMES;
                names.truncate(MAX_LOGGED_DELTA_NAMES);
            }
        }
    }
}

/// Result of a detached reload: `completed: false` means the reconcile is
/// still running in its owned task and will apply on its own; the flattened
/// catalog diff is present only when the reload finished within the wait
/// budget.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct GatewayReloadOutcome {
    pub completed: bool,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub diff: Option<GatewayCatalogDiff>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl GatewayManager {
    /// Reconcile cleanup against the current committed configuration, serialized
    /// with reloads so an older cleanup cannot rearm a replaced pool or policy.
    pub(crate) async fn reconcile_after_upstream_cleanup(
        &self,
        name: &str,
        dry_run: bool,
    ) -> Result<(), ToolError> {
        let mutation_guard = self.acquire_config_mutation().await?;
        let manager = self.clone();
        let name = name.to_string();
        tokio::spawn(async move {
            // Like configuration commits, cleanup owns its mutation lease until
            // reconciliation and recovery rearming finish, even if its caller leaves.
            let _mutation_guard = mutation_guard;
            let cfg = manager.config.read().await.clone();
            let current_pool = manager.runtime.current_pool().await;
            if !dry_run && let Some(pool) = current_pool.as_deref() {
                pool.reconcile_lazy_upstreams(
                    &cfg.upstream,
                    &HashSet::from([name]),
                    "gateway.mcp.cleanup",
                )
                .await;
                pool.ensure_recovery_tasks(&cfg.upstream).await;
            }
            manager
                .reconcile_runtime_state(&cfg, current_pool.as_deref())
                .await
                .map(|_| ())
        })
        .await
        .map_err(|error| {
            ToolError::internal_message(format!(
                "gateway cleanup reconciliation task failed: {error}"
            ))
        })?
    }

    pub async fn reload_with_origin(
        &self,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
    ) -> Result<GatewayCatalogDiff, ToolError> {
        let _mutation_guard = self.acquire_config_mutation().await?;
        let env_path = self.env_path();
        tokio::task::spawn_blocking(move || refuse_invalid_dotenv(&env_path))
            .await
            .map_err(|e| ToolError::internal_message(format!("config read task failed: {e}")))??;
        self.reload_with_origin_unlocked(origin, owner).await
    }

    /// Reload in an owned task so the reconcile survives caller cancellation.
    ///
    /// Dispatch surfaces run inside request futures that the HTTP stack is
    /// free to drop (the API router's 30s `TimeoutLayer`, client disconnects).
    /// A full pool rebuild probes every upstream and routinely outlives those
    /// deadlines, so driving `reload_with_origin` directly from the request
    /// future silently discards the pending config at the timeout. Spawning
    /// decouples the reconcile from the request lifetime; the bounded wait
    /// keeps the common fast path returning a real diff.
    pub async fn reload_with_origin_detached(
        &self,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
        wait: std::time::Duration,
    ) -> Result<GatewayReloadOutcome, ToolError> {
        let manager = self.clone();
        let origin = origin.map(str::to_owned);
        let mut task =
            tokio::spawn(async move { manager.reload_with_origin(origin.as_deref(), owner).await });
        match tokio::time::timeout(wait, &mut task).await {
            Ok(Ok(result)) => result.map(|diff| GatewayReloadOutcome {
                completed: true,
                diff: Some(diff),
                note: None,
            }),
            Ok(Err(join_error)) => Err(ToolError::internal_message(format!(
                "gateway reload task failed: {join_error}"
            ))),
            Err(_elapsed) => {
                tokio::spawn(async move {
                    match task.await {
                        Ok(Ok(diff)) => tracing::info!(
                            surface = "dispatch",
                            service = "gateway",
                            action = "gateway.reload",
                            event = "background.finish",
                            tools_changed = diff.tools_changed,
                            resources_changed = diff.resources_changed,
                            prompts_changed = diff.prompts_changed,
                            "backgrounded gateway reload finished"
                        ),
                        Ok(Err(error)) => tracing::warn!(
                            surface = "dispatch",
                            service = "gateway",
                            action = "gateway.reload",
                            event = "background.error",
                            error = %error,
                            "backgrounded gateway reload failed"
                        ),
                        Err(join_error) => tracing::warn!(
                            surface = "dispatch",
                            service = "gateway",
                            action = "gateway.reload",
                            event = "background.panic",
                            error = %join_error,
                            "backgrounded gateway reload task failed"
                        ),
                    }
                });
                Ok(GatewayReloadOutcome {
                    completed: false,
                    diff: None,
                    note: Some(
                        "reload is still reconciling upstreams in the background; \
                         check `gateway list` for the applied state"
                            .to_string(),
                    ),
                })
            }
        }
    }

    /// Reload after `config.toml` or the `.env` beside it changed on disk.
    ///
    /// Unlike a manual `gateway.reload`, this reconnects only upstreams whose
    /// configuration or resolved bearer credential actually changed, so the
    /// watcher firing on Labby's own config writes is a cheap no-op. The
    /// reconcile runs in an owned task like [`Self::reload_with_origin_detached`].
    ///
    /// `credentials_changed` names upstreams whose credential values changed
    /// in a way the pool cannot observe by itself, such as a stdio
    /// `secret_env` value; they are reconnected even when their TOML is
    /// unchanged.
    pub async fn reload_after_file_change(
        &self,
        origin: &str,
        wait: std::time::Duration,
        credentials_changed: Vec<String>,
        host: Box<dyn FileChangeHost>,
    ) -> Result<GatewayReloadOutcome, ToolError> {
        let mut task = tokio::spawn(file_change_reconcile(
            self.clone(),
            origin.to_owned(),
            credentials_changed,
            host,
        ));
        match tokio::time::timeout(wait, &mut task).await {
            Ok(Ok(result)) => result.map(|diff| GatewayReloadOutcome {
                completed: true,
                diff: Some(diff),
                note: None,
            }),
            Ok(Err(join_error)) => Err(ToolError::internal_message(format!(
                "gateway reload task failed: {join_error}"
            ))),
            Err(_elapsed) => {
                // Keep observing the reconcile so a late failure is still logged.
                tokio::spawn(async move {
                    match task.await {
                        Ok(Ok(diff)) => tracing::info!(
                            surface = "dispatch",
                            service = "gateway",
                            action = "gateway.reload",
                            event = "background.finish",
                            trigger = "file_change",
                            tools_changed = diff.tools_changed,
                            resources_changed = diff.resources_changed,
                            prompts_changed = diff.prompts_changed,
                            "backgrounded file-change reload finished"
                        ),
                        Ok(Err(error)) => tracing::warn!(
                            surface = "dispatch",
                            service = "gateway",
                            action = "gateway.reload",
                            event = "background.error",
                            trigger = "file_change",
                            error = %error,
                            "backgrounded file-change reload failed; the running gateway keeps its previous config"
                        ),
                        Err(join_error) => tracing::warn!(
                            surface = "dispatch",
                            service = "gateway",
                            action = "gateway.reload",
                            event = "background.panic",
                            trigger = "file_change",
                            error = %join_error,
                            "backgrounded file-change reload task failed"
                        ),
                    }
                });
                Ok(GatewayReloadOutcome {
                    completed: false,
                    diff: None,
                    note: Some(
                        "reload is still reconciling upstreams in the background".to_string(),
                    ),
                })
            }
        }
    }

    pub(super) async fn reload_with_origin_unlocked(
        &self,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
    ) -> Result<GatewayCatalogDiff, ToolError> {
        self.reload_with_origin_unlocked_mode(origin, owner, false, &[], None)
            .await
    }

    /// Transaction-owned reload path. Config transactions already execute in
    /// an owned task, so per-upstream changes may reconcile the published pool
    /// in place without inheriting caller-cancellation risk. Direct/manual
    /// reloads keep the private replacement-pool path below.
    pub(super) async fn reload_with_origin_unlocked_transactional(
        &self,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
    ) -> Result<GatewayCatalogDiff, ToolError> {
        self.reload_with_origin_unlocked_mode(origin, owner, true, &[], None)
            .await
    }

    pub(super) async fn reload_with_credentials_changed(
        &self,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
        upstreams: &[String],
    ) -> Result<GatewayCatalogDiff, ToolError> {
        if upstreams.is_empty() {
            return self
                .reload_with_origin_unlocked_transactional(origin, owner)
                .await;
        }
        self.reload_with_origin_unlocked_mode(origin, owner, true, upstreams, None)
            .await
    }

    async fn reload_with_origin_unlocked_mode(
        &self,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
        allow_in_place_selective: bool,
        credentials_changed: &[String],
        snapshot: Option<String>,
    ) -> Result<GatewayCatalogDiff, ToolError> {
        // The inner reload publishes the pool-wide defaults read outside
        // `GatewayConfig` before its fallible steps. A refused reload keeps the
        // previous config and pool, so it must keep their defaults too.
        let published = PublishedPoolDefaults::capture();
        let applied = snapshot.clone();
        let diff = match self
            .reload_with_origin_unlocked_mode_inner(
                origin,
                owner,
                allow_in_place_selective,
                credentials_changed,
                snapshot,
            )
            .await
        {
            Ok(diff) => diff,
            Err(error) => {
                published.restore();
                return Err(error);
            }
        };
        // Every trigger (SIGUSR1, the file watcher, `gateway.reload`, and
        // config transactions) tells the host the file applied cleanly, so
        // the host's last-good copy never trails the running config.
        let store = Arc::clone(&self.store);
        let path = self.path.clone();
        if let Err(error) =
            tokio::task::spawn_blocking(move || store.config_applied(&path, applied.as_deref()))
                .await
        {
            tracing::warn!(
                surface = "dispatch",
                service = "gateway",
                action = "gateway.reload",
                error = %error,
                "config-applied hook task failed"
            );
        }
        Ok(diff)
    }

    async fn reload_with_origin_unlocked_mode_inner(
        &self,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
        allow_in_place_selective: bool,
        credentials_changed: &[String],
        snapshot: Option<String>,
    ) -> Result<GatewayCatalogDiff, ToolError> {
        let started = Instant::now();
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.reload",
            event = "catalog.refresh.start",
            phase = "config.load.start",
            "gateway reconcile"
        );
        let path = self.path.clone();
        let cfg = tokio::task::spawn_blocking(move || {
            let cfg = match snapshot {
                Some(raw) => parse_gateway_config(&raw, &path)?,
                None => load_gateway_config(&path)?,
            };
            // A key the gateway slice does not read (often a top-level setting
            // written under `[gateway]` or an `[[upstream]]`) would otherwise
            // vanish without a trace on every reload.
            labby_runtime::gateway_config::warn_ignored_config_keys::<GatewayConfig>(
                &path,
                crate::gateway::config::KNOWN_LAB_CONFIG_KEYS,
            );
            Ok::<_, ToolError>(cfg)
        })
        .await
        .map_err(|e| ToolError::internal_message(format!("config read task failed: {e}")))??;
        // Publish the config.toml fallbacks for the small set of pool-internal
        // settings read outside `GatewayConfig` (see `pool/helpers.rs` /
        // `pool/stdio_stderr.rs`). Each reload replaces the previous value; the
        // matching env vars still take precedence.
        crate::upstream::pool::install_max_response_bytes_default(
            cfg.gateway.upstream_max_response_bytes,
        );
        crate::upstream::pool::install_upstream_tool_limit_default(cfg.gateway.upstream_max_tools);
        crate::upstream::pool::install_upstream_stderr_level_default(
            cfg.gateway.upstream_stderr_level.clone(),
        );
        crate::upstream::pool::install_upstream_discovery_concurrency_default(
            cfg.gateway.upstream_discovery_concurrency,
        );
        let runtime_cfg = {
            let current = self.config.read().await;
            super::config_transaction::runtime_config_for_desired(&current, &cfg)
        };
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.reload",
            event = "catalog.config.loaded",
            phase = "config.load.finish",
            upstream_count = cfg.upstream.len(),
            "gateway reconcile"
        );
        {
            let current = self.config.read().await;
            self.reconcile_upstream_oauth_managers(&current, &cfg);
        }

        // Project catalog snapshots through the visible Code Mode contract so
        // `tools/list_changed` fires on real client-facing changes only. The
        // "before" snapshot uses the currently-active regime; the "after"
        // snapshot uses the incoming config. When Code Mode itself toggles this
        // correctly captures the raw↔`codemode` transition as a real change.
        // The synthetic tool names are stable, while enabled upstream namespace
        // names and normalized operator hints are intentionally rendered into
        // their descriptions. Snapshot those determinants so hint/name changes
        // publish a real tools/list_changed notification.
        let labels_changed = labby_runtime::mcp_extensions::take_listing_change();
        let (
            old_code_mode_enabled,
            old_mcp_ui_enabled,
            old_ns_tokens,
            lab_owned_surface_changed,
            exposure_changes,
        ) = {
            let current = self.config.read().await;
            (
                current.code_mode.enabled,
                current.code_mode.mcp_ui_enabled,
                code_mode_namespace_tokens(&current),
                current.code_mode.enabled != runtime_cfg.code_mode.enabled
                    || current
                        .code_mode
                        .advertised_surface_differs(&runtime_cfg.code_mode)
                    || current.mcp_apps != runtime_cfg.mcp_apps
                    || current.protected_mcp_routes != runtime_cfg.protected_mcp_routes
                    || labels_changed,
                exposure_changes(&current, &runtime_cfg),
            )
        };
        let new_code_mode_enabled = runtime_cfg.code_mode.enabled;
        let new_mcp_ui_enabled = runtime_cfg.code_mode.mcp_ui_enabled;
        let new_ns_tokens = code_mode_namespace_tokens(&runtime_cfg);

        let (previous_cfg, pool_settings_unchanged, mut changed_upstreams) = {
            let current = self.config.read().await;
            let mut changed_upstreams = upstream_changed_names(&current, &cfg);
            changed_upstreams.extend(credentials_changed.iter().cloned());
            // Manual reload also refreshes credential inputs outside TOML.
            // Reconnect configured bearer peers even when authority is unchanged.
            if !allow_in_place_selective {
                changed_upstreams.extend(
                    cfg.upstream
                        .iter()
                        .filter(|upstream| upstream.bearer_token_env.is_some())
                        .map(|upstream| upstream.name.clone()),
                );
            }
            (
                current.clone(),
                pool_settings_fingerprint(&current) == pool_settings_fingerprint(&cfg),
                changed_upstreams,
            )
        };
        let existing_pool = self.runtime.current_pool().await;
        // Connection refresh and permanent authority replacement are separate
        // boundaries. Compare the live pool's runtime-only bearer observations
        // using the same normalized process/file resolution as its transports.
        let mut task_revocations = upstream_changed_names(&previous_cfg, &cfg);
        if let Some(pool) = existing_pool.as_ref() {
            task_revocations.extend(pool.task_bearer_authority_changed_names(&cfg.upstream));
        }
        // Secret stdio env values carry no authority digest, so the names the
        // caller reports as credential changes join the revocation set. A
        // full pool swap then fences their task definitions as well.
        task_revocations.extend(credentials_changed.iter().cloned());
        changed_upstreams.extend(task_revocations.iter().cloned());
        if pool_settings_unchanged && existing_pool.is_some() && changed_upstreams.is_empty() {
            self.reconcile_runtime_state(&cfg, existing_pool.as_deref())
                .await?;
            let _publication = self.publication_barrier.write().await;
            self.store
                .set_process_code_mode_enabled(runtime_cfg.code_mode.enabled);
            self.code_mode_app_state
                .set_enabled(runtime_cfg.code_mode.mcp_ui_enabled);
            *self.protected_route_index.write().await =
                ProtectedRouteIndex::from_routes(&runtime_cfg.protected_mcp_routes);
            self.publish_runtime_config(runtime_cfg).await;
            let diff = GatewayCatalogDiff {
                tools_changed: lab_owned_surface_changed,
                resources_changed: lab_owned_surface_changed,
                prompts_changed: exposure_changes.prompts_changed,
            };
            self.notify_catalog_changes(&diff, SOURCE_GATEWAY_RELOAD_SELECTIVE);
            tracing::info!(
                surface = "dispatch",
                service = "gateway",
                action = "gateway.reload",
                event = "catalog.refresh.finish",
                phase = "finish",
                pool_rebuild_skipped = true,
                lab_owned_surface_changed,
                tools_changed = diff.tools_changed,
                elapsed_ms = started.elapsed().as_millis(),
                "gateway reconcile (upstream runtime inputs unchanged; live pool preserved)"
            );
            return Ok(diff);
        }

        if allow_in_place_selective
            && pool_settings_unchanged
            && !changed_upstreams.is_empty()
            && let Some(pool) = existing_pool.as_ref()
        {
            let before = snapshot_from_pool(
                Some(Arc::clone(pool)),
                old_code_mode_enabled,
                old_mcp_ui_enabled,
                &old_ns_tokens,
            )
            .await;
            // Wait out any generic connect already using the old revision while
            // that revision is still published. The publication writer then
            // performs only in-memory detach/seed work; detached peers are shut
            // down after readers can observe the new coherent revision.
            let reconcile_guards = pool
                .prepare_lazy_upstream_reconcile(&changed_upstreams)
                .await;
            let reconcile_cleanup = {
                let _publication = self.publication_barrier.write().await;
                self.store
                    .set_process_code_mode_enabled(runtime_cfg.code_mode.enabled);
                self.code_mode_app_state
                    .set_enabled(runtime_cfg.code_mode.mcp_ui_enabled);
                *self.protected_route_index.write().await =
                    ProtectedRouteIndex::from_routes(&runtime_cfg.protected_mcp_routes);
                self.publish_runtime_config(runtime_cfg.clone()).await;
                pool.apply_lazy_upstream_reconcile(
                    &cfg.upstream,
                    &changed_upstreams,
                    &reconcile_guards,
                )
                .await
            };
            drop(reconcile_guards);
            reconcile_cleanup
                .finish("gateway.reload.transactional_selective")
                .await;

            // Only the changed upstreams are cold-probed, after the candidate
            // revision is published. During this wait the pool/config pair is a
            // valid lazy-runtime state rather than a private candidate leaking
            // behind the old config revision.
            probe_reload_upstreams(
                Arc::clone(pool),
                &cfg,
                Some(&changed_upstreams),
                owner.as_ref(),
            )
            .await;
            let after = snapshot_from_pool(
                Some(Arc::clone(pool)),
                new_code_mode_enabled,
                new_mcp_ui_enabled,
                &new_ns_tokens,
            )
            .await;

            // Runtime-state persistence is the only fallible step after the
            // in-place reconcile. If it fails, restore both the published config
            // and the changed pool entries before surfacing the error; otherwise
            // the outer disk rollback would see the old config already live and
            // incorrectly treat the candidate-mutated pool as a no-op reload.
            if let Err(error) = self
                .reconcile_runtime_state(&cfg, Some(pool.as_ref()))
                .await
            {
                tracing::warn!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "gateway.reload",
                    event = "selective.rollback.start",
                    phase = "runtime_state",
                    error = %error,
                    changed_upstream_count = changed_upstreams.len(),
                    "transactional selective reconcile failed; restoring prior live revision"
                );
                let rollback_guards = pool
                    .prepare_lazy_upstream_reconcile(&changed_upstreams)
                    .await;
                let rollback_cleanup = {
                    let _publication = self.publication_barrier.write().await;
                    self.store
                        .set_process_code_mode_enabled(previous_cfg.code_mode.enabled);
                    self.code_mode_app_state
                        .set_enabled(previous_cfg.code_mode.mcp_ui_enabled);
                    *self.protected_route_index.write().await =
                        ProtectedRouteIndex::from_routes(&previous_cfg.protected_mcp_routes);
                    self.publish_runtime_config(previous_cfg.clone()).await;
                    pool.apply_lazy_upstream_reconcile(
                        &previous_cfg.upstream,
                        &changed_upstreams,
                        &rollback_guards,
                    )
                    .await
                };
                drop(rollback_guards);
                rollback_cleanup
                    .finish("gateway.reload.transactional_selective.rollback")
                    .await;
                // Restore recovery as well as lazy entries: the candidate
                // eviction cancelled the previous upstream's task.
                pool.ensure_recovery_tasks(&previous_cfg.upstream).await;
                // Leave restored upstreams lazy. Rollback must not depend on
                // network availability; the next real request can reconnect the
                // previous runtime on demand.
                if let Err(rollback_error) = self
                    .reconcile_runtime_state(&previous_cfg, Some(pool.as_ref()))
                    .await
                {
                    tracing::error!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "gateway.reload",
                        event = "selective.rollback.runtime_state_error",
                        error = %rollback_error,
                        "prior live revision restored but runtime-state persistence still failed"
                    );
                }
                tracing::warn!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "gateway.reload",
                    event = "selective.rollback.finish",
                    changed_upstream_count = changed_upstreams.len(),
                    "transactional selective live revision restored"
                );
                return Err(error);
            }

            // The selective revision is now durable. Only committed configs
            // may own recurring reconnect work.
            pool.ensure_recovery_tasks(&cfg.upstream).await;
            let observed = ReconcileCatalogObservation::observe(
                &before,
                &after,
                new_code_mode_enabled,
                lab_owned_surface_changed || exposure_changes.tools_changed,
            );
            let mut diff = observed.diff.clone();
            diff.resources_changed |= exposure_changes.resources_changed;
            diff.prompts_changed |= exposure_changes.prompts_changed;
            self.notify_catalog_changes(&diff, SOURCE_GATEWAY_RELOAD_SELECTIVE);
            tracing::info!(
                surface = "dispatch",
                service = "gateway",
                action = "gateway.reload",
                event = "catalog.refresh.finish",
                phase = "finish",
                source = SOURCE_GATEWAY_RELOAD_SELECTIVE,
                pool_rebuild_skipped = true,
                transactional_selective = true,
                changed_upstream_count = changed_upstreams.len(),
                lab_owned_surface_changed,
                projection = observed.projection,
                tools_changed = diff.tools_changed,
                resources_changed = diff.resources_changed,
                prompts_changed = diff.prompts_changed,
                tools_added = ?observed.delta.added,
                tools_removed = ?observed.delta.removed,
                namespaces_added = ?observed.delta.namespaces_added,
                namespaces_removed = ?observed.delta.namespaces_removed,
                delta_truncated_count = observed.delta.truncated,
                raw_tools_changed = observed.raw_tools_changed,
                suppressed_raw_churn = observed.suppressed_raw_churn,
                suppressed_raw_churn_total = observed.suppressed_raw_churn_total,
                elapsed_ms = started.elapsed().as_millis(),
                "gateway reconcile (transactional per-upstream selective)"
            );
            return Ok(diff);
        }

        let old_pool = existing_pool;
        // Manual/full publication has the same permanent revocation boundary
        // as a transactional reconcile. Preserve unchanged definitions across
        // pool replacement; only changed/removed authority gets durable intent.
        if let Some(pool) = old_pool.as_ref() {
            pool.prepare_task_config_revocation(task_revocations.iter().cloned().collect())
                .await
                .map_err(ToolError::internal_message)?;
        }
        let before = snapshot_from_pool(
            old_pool.clone(),
            old_code_mode_enabled,
            old_mcp_ui_enabled,
            &old_ns_tokens,
        )
        .await;
        let old_pool_present = old_pool.is_some();
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.reload",
            event = "pool.seed.start",
            operation = "lazy_runtime_seed",
            phase = "pool.build.start",
            upstream_count = cfg.upstream.len(),
            "gateway reconcile"
        );
        let fresh_pool = {
            let base_pool = self.new_base_pool(
                cfg.upstream_request_timeout(),
                cfg.upstream_relay_timeout(),
                cfg.gateway.auto_reconnect,
            );
            let pool = Arc::new(
                base_pool
                    .with_runtime_origin(runtime_origin_tag(origin))
                    .with_runtime_owner(owner),
            );
            pool.seed_lazy_upstreams(&cfg.upstream).await;
            Some(pool)
        };
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.reload",
            event = "pool.seed.finish",
            operation = "lazy_runtime_seed",
            phase = "pool.build.finish",
            elapsed_ms = started.elapsed().as_millis(),
            "gateway reconcile"
        );

        // Full/manual reloads retain the private replacement-pool semantics,
        // including eager discovery of every enabled upstream so raw-mode
        // catalog diffs remain exact. Transactional mutations take the
        // selective branch above and probe only changed upstreams.
        if let Some(ref pool) = fresh_pool {
            probe_reload_upstreams(Arc::clone(pool), &cfg, None, None).await;
        }

        let after = snapshot_from_pool(
            fresh_pool.clone(),
            new_code_mode_enabled,
            new_mcp_ui_enabled,
            &new_ns_tokens,
        )
        .await;
        // Runtime-state persistence is fallible. Complete it while the fresh
        // pool is still private so failure cannot publish a pool/config pair
        // that the caller subsequently rolls back on disk.
        self.reconcile_runtime_state(&cfg, fresh_pool.as_deref())
            .await?;
        let task_definition_guards = match old_pool.as_ref() {
            Some(pool) => Some(
                pool.prepare_lazy_upstream_reconcile(&changed_upstreams)
                    .await,
            ),
            None => None,
        };
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.reload",
            event = "pool.swap",
            phase = "pool.swap",
            old_pool_present,
            "gateway reconcile"
        );
        // Serialize publication with credential invalidation. A revocation
        // that wins first leaves no subject-authenticated state in this cold
        // pool; one that wins second observes this pool as current and drains
        // it. This prevents revocation from targeting the old pool while a
        // replacement is concurrently published behind it.
        let oauth_barrier = self
            .oauth_client_cache
            .as_ref()
            .map(|cache| cache.invalidation_barrier());
        let _oauth_publication_guard = match oauth_barrier {
            Some(barrier) => Some(barrier.write_owned().await),
            None => None,
        };
        let _publication = self.publication_barrier.write().await;
        if let Some(pool) = old_pool.as_ref() {
            pool.complete_task_config_revocation()
                .await
                .map_err(ToolError::internal_message)?;
            pool.fence_replaced_task_definitions(&task_revocations);
        }
        self.store
            .set_process_code_mode_enabled(runtime_cfg.code_mode.enabled);
        self.code_mode_app_state
            .set_enabled(runtime_cfg.code_mode.mcp_ui_enabled);
        self.runtime.swap(fresh_pool.clone()).await;
        // Keep the old pool serving throughout build/probe and publish the
        // replacement before draining. A dropped/timeout-cancelled reload can
        // therefore never leave `runtime` as None. Drain in an owned task so
        // cancellation immediately after the atomic swap cannot leak children.
        if let Some(old_pool) = old_pool {
            tokio::spawn(async move {
                tracing::info!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "gateway.reload",
                    event = "old_pool.drain.start",
                    phase = "pool.drain.start",
                    "gateway old upstream pool drain start"
                );
                old_pool.drain_for_swap("gateway.reload.after_swap").await;
                tracing::info!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "gateway.reload",
                    event = "old_pool.drain.finish",
                    phase = "pool.drain.finish",
                    "gateway old upstream pool drain finish"
                );
            });
        }
        *self.protected_route_index.write().await =
            ProtectedRouteIndex::from_routes(&runtime_cfg.protected_mcp_routes);
        self.publish_runtime_config(runtime_cfg).await;
        drop(task_definition_guards);
        // A private candidate must not retain itself through background tasks
        // if validation/persistence fails or reload is cancelled before swap.
        if let Some(pool) = fresh_pool {
            pool.ensure_recovery_tasks(&cfg.upstream).await;
        }
        let observed = ReconcileCatalogObservation::observe(
            &before,
            &after,
            new_code_mode_enabled,
            lab_owned_surface_changed || exposure_changes.tools_changed,
        );
        let mut diff = observed.diff.clone();
        diff.resources_changed |= exposure_changes.resources_changed;
        diff.prompts_changed |= exposure_changes.prompts_changed;
        self.notify_catalog_changes(&diff, SOURCE_GATEWAY_RELOAD_FULL);
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.reload",
            event = "catalog.refresh.finish",
            phase = "finish",
            source = SOURCE_GATEWAY_RELOAD_FULL,
            lab_owned_surface_changed,
            projection = observed.projection,
            tools_changed = diff.tools_changed,
            resources_changed = diff.resources_changed,
            prompts_changed = diff.prompts_changed,
            tools_added = ?observed.delta.added,
            tools_removed = ?observed.delta.removed,
            namespaces_added = ?observed.delta.namespaces_added,
            namespaces_removed = ?observed.delta.namespaces_removed,
            delta_truncated_count = observed.delta.truncated,
            raw_tools_changed = observed.raw_tools_changed,
            suppressed_raw_churn = observed.suppressed_raw_churn,
            suppressed_raw_churn_total = observed.suppressed_raw_churn_total,
            before_tool_count = before.visible.tools.len(),
            after_tool_count = after.visible.tools.len(),
            before_raw_tool_count = before.raw_tools.len(),
            after_raw_tool_count = after.raw_tools.len(),
            before_resource_count = before.visible.resources.len(),
            after_resource_count = after.visible.resources.len(),
            before_prompt_count = before.visible.prompts.len(),
            after_prompt_count = after.visible.prompts.len(),
            elapsed_ms = started.elapsed().as_millis(),
            "gateway reconcile"
        );
        Ok(diff)
    }

    /// Tell clients to list again after `[mcp.extensions]` changed: an
    /// extension can bring its own tools and resources.
    pub fn notify_mcp_extensions_changed(&self) {
        let diff = GatewayCatalogDiff {
            tools_changed: true,
            resources_changed: true,
            ..GatewayCatalogDiff::default()
        };
        self.notify_catalog_changes(&diff, SOURCE_MCP_EXTENSIONS_SET);
    }

    /// `source` is the emitting site, carried through to the MCP peer fanout so
    /// every `tools/list_changed` is attributable. Use a label from
    /// `labby_runtime::catalog_notify`.
    pub(super) fn notify_catalog_changes(&self, diff: &GatewayCatalogDiff, source: &'static str) {
        if !diff.tools_changed && !diff.resources_changed && !diff.prompts_changed {
            return;
        }

        if let Some(notifier) = &self.notifier {
            notifier.notify_catalog_changes(diff, source);
        }
    }
}

async fn probe_reload_upstreams(
    pool: Arc<UpstreamPool>,
    cfg: &GatewayConfig,
    allowed_names: Option<&HashSet<String>>,
    runtime_owner: Option<&UpstreamRuntimeOwner>,
) {
    let concurrency = crate::upstream::pool::upstream_discovery_concurrency(
        cfg.gateway.upstream_discovery_concurrency,
    );
    let enabled = cfg
        .upstream
        .iter()
        .filter(|upstream| upstream.enabled)
        .filter(|upstream| allowed_names.is_none_or(|names| names.contains(upstream.name.as_str())))
        .cloned()
        .collect::<Vec<_>>();
    futures::stream::iter(enabled)
        .map(|upstream| {
            let pool = Arc::clone(&pool);
            async move {
                let name = upstream.name.clone();
                match pool
                    .ensure_tools_for_upstream(&upstream, None, runtime_owner)
                    .await
                {
                    Ok(true) => tracing::info!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "gateway.reload",
                        event = "upstream.probe.connected",
                        upstream = %name,
                        "upstream probed and connected on reload"
                    ),
                    Ok(false) => tracing::debug!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "gateway.reload",
                        event = "upstream.probe.cached",
                        upstream = %name,
                        "upstream already healthy; probe skipped"
                    ),
                    Err(error) => tracing::warn!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "gateway.reload",
                        event = "upstream.probe.error",
                        upstream = %name,
                        error = %error,
                        "upstream probe failed on reload"
                    ),
                }
            }
        })
        .buffer_unordered(concurrency)
        .collect::<Vec<_>>()
        .await;
}

/// Fingerprint of pool-wide settings that require rebuilding the whole pool.
///
/// Per-upstream add/update/remove is handled by selective reconciliation. These
/// settings apply to the pool object itself, so changing them still forces a
/// full swap-and-drain.
fn pool_settings_fingerprint(cfg: &GatewayConfig) -> String {
    use sha2::{Digest, Sha256};

    // The prompt menu is Labby's own; no connection depends on it.
    let mut gateway = cfg.gateway.clone();
    gateway.prompt_menu.clear();
    let mut hasher = Sha256::new();
    hasher.update(serde_json::to_vec(&gateway).unwrap_or_default());
    hasher.update([0u8]);
    hasher.update(serde_json::to_vec(&cfg.code_mode).unwrap_or_default());
    hasher.update([0u8]);
    hasher.update(cfg.upstream_request_timeout().as_millis().to_le_bytes());
    hasher.update([0u8]);
    hasher.update(cfg.upstream_relay_timeout().as_millis().to_le_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn upstream_changed_names(current: &GatewayConfig, next: &GatewayConfig) -> HashSet<String> {
    let current = upstream_fingerprint_map(current);
    let next = upstream_fingerprint_map(next);
    current
        .keys()
        .chain(next.keys())
        .filter(|name| current.get(*name) != next.get(*name))
        .cloned()
        .collect()
}

fn upstream_fingerprint_map(cfg: &GatewayConfig) -> BTreeMap<String, String> {
    cfg.upstream
        .iter()
        .map(|upstream| {
            (
                upstream.name.clone(),
                crate::gateway::code_mode::catalog_cache::fingerprint(upstream),
            )
        })
        .collect()
}

/// The lists that change because an upstream enabled in both configurations
/// exposes something else. The catalog snapshots do not show it: they hold only
/// upstream names for resources and prompts, and under Code Mode no raw tools,
/// although a raw protected route lists them. `tools_changed` is a hint; each
/// peer's own contract decides whether it is told.
fn exposure_changes(current: &GatewayConfig, next: &GatewayConfig) -> GatewayCatalogDiff {
    let mut changes = GatewayCatalogDiff {
        // The entries that Labby adds to the prompt menu itself.
        prompts_changed: current.gateway.prompt_menu != next.gateway.prompt_menu,
        ..GatewayCatalogDiff::default()
    };
    for new in next.upstream.iter().filter(|upstream| upstream.enabled) {
        let Some(old) = current
            .upstream
            .iter()
            .find(|upstream| upstream.enabled && upstream.name == new.name)
        else {
            continue;
        };
        changes.tools_changed |= old.expose_tools != new.expose_tools;
        changes.resources_changed |= old.expose_resources != new.expose_resources
            || old.proxy_resources != new.proxy_resources
            || old.proxy_apps != new.proxy_apps;
        changes.prompts_changed |=
            old.expose_prompts != new.expose_prompts || old.proxy_prompts != new.proxy_prompts;
    }
    changes
}

/// Tokens mirroring the global config-derived determinants of each peer's
/// route-scoped Code Mode description. Route scope itself is tracked by
/// `lab_owned_surface_changed`; this global superset catches upstream
/// add/remove/enable, sharing, and normalized hint edits without reacting to runtime
/// health or discovered-tool churn.
fn code_mode_namespace_tokens(cfg: &GatewayConfig) -> BTreeSet<String> {
    cfg.upstream
        .iter()
        .filter(|upstream| upstream.enabled)
        .map(|upstream| {
            let hint = upstream
                .code_mode_hint
                .as_deref()
                .and_then(labby_runtime::gateway_config::normalize_code_mode_hint)
                .unwrap_or_default();
            // Who may use it decides whose description names it.
            let audience = if upstream.is_admin_only() {
                "\u{1}admin"
            } else {
                ""
            };
            format!("{NS_TOKEN_PREFIX}{}\u{1}{hint}{audience}", upstream.name)
        })
        .collect()
}

/// Snapshot the pool's catalog for `tools/list_changed` change detection.
///
/// `code_mode_enabled` selects the **externally visible** tool projection so
/// the diff reflects the client-facing contract, not raw internal pool state.
/// When Code Mode is enabled the MCP surface hides every raw upstream tool
/// behind the `codemode` tool. Diffing raw
/// `healthy_tools()` in that mode makes ordinary upstream churn — an upstream
/// becoming healthy, discovering tools, or being added — flip `tools_changed`
/// and emit a spurious `tools/list_changed`, even though the visible contract
/// (the Lab-owned Code Mode tools and their configured namespace descriptions)
/// never moved. That notification churn is what makes
/// clients discard and rebuild the canonical `codemode` binding. So under Code
/// Mode we snapshot the Lab-owned tools (`codemode_read`, `codemode`,
/// `mcp_app`, and optional `codemode_ui`) plus synthetic tokens for the enabled
/// upstream names and normalized hints rendered into their descriptions.
/// Runtime health, discovered tools, and UI callbacks do not alter those
/// descriptors. The projected set is unchanged during ordinary upstream churn,
/// while configuration changes to names or hints remain observable, and a
/// raw↔Code Mode regime transition observable even with an empty pool.
///
/// The raw tool set is captured alongside the visible one so the reconcile log
/// can report *suppressed* churn — raw upstream movement that correctly did not
/// notify. Without that field the fix is invisible in production: a quiet log
/// looks identical whether nothing happened or everything was filtered.
async fn snapshot_from_pool(
    pool: Option<Arc<UpstreamPool>>,
    code_mode_enabled: bool,
    mcp_ui_enabled: bool,
    namespace_tokens: &BTreeSet<String>,
) -> ProjectedCatalogSnapshot {
    let raw_tools: BTreeSet<String> = match pool.as_ref() {
        Some(pool) => pool
            .healthy_tools()
            .await
            .into_iter()
            .map(|tool| tool.tool.name.to_string())
            .collect(),
        None => BTreeSet::new(),
    };

    let tools = if code_mode_enabled {
        let mut tools = BTreeSet::from([
            CODE_MODE_READ_TOOL_NAME.to_string(),
            CODE_MODE_SYNTHETIC_TOOL_NAME.to_string(),
            CODE_MODE_APP_CONTROL_TOOL_NAME.to_string(),
        ]);
        if mcp_ui_enabled {
            tools.insert(CODE_MODE_UI_TOOL_NAME.to_string());
        }
        tools.extend(namespace_tokens.iter().cloned());
        tools
    } else {
        raw_tools.clone()
    };

    let (resources, prompts) = match pool.as_ref() {
        Some(pool) => (
            pool.routable_upstream_names(crate::upstream::types::UpstreamCapability::Resources)
                .await
                .into_iter()
                .collect(),
            pool.routable_upstream_names(crate::upstream::types::UpstreamCapability::Prompts)
                .await
                .into_iter()
                .collect(),
        ),
        None => (BTreeSet::new(), BTreeSet::new()),
    };

    ProjectedCatalogSnapshot {
        visible: GatewayCatalogSnapshot {
            tools,
            resources,
            prompts,
        },
        raw_tools,
    }
}

/// A reconcile snapshot in both projections: the client-visible contract that
/// drives `tools/list_changed`, and the raw upstream tool set behind it.
#[derive(Debug, Default)]
struct ProjectedCatalogSnapshot {
    visible: GatewayCatalogSnapshot,
    raw_tools: BTreeSet<String>,
}

/// Everything the reconcile finish log needs to say about a catalog transition:
/// what the client will be told, what actually moved underneath, and whether
/// raw churn was correctly withheld.
struct ReconcileCatalogObservation {
    diff: GatewayCatalogDiff,
    delta: CatalogToolDelta,
    projection: &'static str,
    raw_tools_changed: bool,
    suppressed_raw_churn: bool,
    suppressed_raw_churn_total: u64,
}

impl ReconcileCatalogObservation {
    /// Compares both projections and, as a side effect, advances the
    /// process-lifetime suppressed-churn counter when this reconcile withheld a
    /// notification. Call exactly once per reconcile.
    fn observe(
        before: &ProjectedCatalogSnapshot,
        after: &ProjectedCatalogSnapshot,
        code_mode_enabled: bool,
        force_tools_changed: bool,
    ) -> Self {
        let mut diff = diff_catalogs(&before.visible, &after.visible);
        diff.tools_changed |= force_tools_changed;
        let raw_tools_changed = before.raw_tools != after.raw_tools;
        let suppressed_raw_churn = raw_tools_changed && !diff.tools_changed;
        // `fetch_add` returns the previous value; report the post-increment
        // total so the log reads as "this is the Nth suppression".
        let suppressed_raw_churn_total = if suppressed_raw_churn {
            SUPPRESSED_RAW_CHURN_TOTAL.fetch_add(1, Ordering::Relaxed) + 1
        } else {
            SUPPRESSED_RAW_CHURN_TOTAL.load(Ordering::Relaxed)
        };

        Self {
            delta: CatalogToolDelta::describe(&before.visible.tools, &after.visible.tools),
            diff,
            projection: if code_mode_enabled {
                "code_mode_visible"
            } else {
                "raw"
            },
            raw_tools_changed,
            suppressed_raw_churn,
            suppressed_raw_churn_total,
        }
    }
}

/// Pool-wide defaults that a reload publishes outside `GatewayConfig`.
/// The host's part in a file-change reload. Both calls run under the config
/// mutation lock, so host state always matches the text being reconciled.
pub trait FileChangeHost: Send + 'static {
    /// Validate the exact `config.toml` text the reload will apply, and stage
    /// any host state the reconcile reads. An `Err` refuses the reload.
    fn prepare(&mut self, raw: &str) -> Result<(), String>;

    /// Called once with the reconcile's terminal outcome, also when it
    /// finishes after `reload_after_file_change` returned. A host undoes its
    /// staged state when `applied` is false.
    fn finish(self: Box<Self>, applied: bool);
}

/// Read `config.toml` once under the mutation lock, have the host validate and
/// stage it, and reconcile exactly those bytes. A save that lands while this
/// waits for the lock is never applied unvalidated; its own watcher event
/// validates and applies it next.
async fn file_change_reconcile(
    manager: GatewayManager,
    origin: String,
    credentials_changed: Vec<String>,
    mut host: Box<dyn FileChangeHost>,
) -> Result<GatewayCatalogDiff, ToolError> {
    let _mutation_guard = match manager.acquire_config_mutation().await {
        Ok(guard) => guard,
        Err(error) => {
            host.finish(false);
            return Err(error);
        }
    };
    let path = manager.path.clone();
    let env_path = manager.env_path();
    let (host, snapshot) = tokio::task::spawn_blocking(move || {
        let snapshot = read_config_snapshot(&path).and_then(|raw| {
            refuse_invalid_dotenv(&env_path)?;
            host.prepare(&raw).map_err(|message| ToolError::Sdk {
                sdk_kind: "invalid_param".to_string(),
                message,
            })?;
            Ok(raw)
        });
        (host, snapshot)
    })
    .await
    .map_err(|e| ToolError::internal_message(format!("config read task failed: {e}")))?;
    let snapshot = match snapshot {
        Ok(snapshot) => snapshot,
        Err(error) => {
            host.finish(false);
            return Err(error);
        }
    };
    let result = reconcile_snapshot(&manager, &origin, &credentials_changed, snapshot).await;
    host.finish(result.is_ok());
    result
}

/// Refuse to reload while the `.env` beside `config.toml` does not parse, as
/// startup does. Every credential from its first broken line on would read as
/// missing, and the reload would drop the servers that use them.
fn refuse_invalid_dotenv(path: &std::path::Path) -> Result<(), ToolError> {
    let parsed = match dotenvy::from_path_iter(path) {
        Err(error) if error.not_found() => return Ok(()),
        parsed => parsed.and_then(|mut entries| entries.try_for_each(|entry| entry.map(drop))),
    };
    parsed.map_err(|error| ToolError::Sdk {
        sdk_kind: "invalid_param".to_string(),
        message: labby_runtime::dotenv::describe_file_error(path, &error),
    })
}

fn read_config_snapshot(path: &std::path::Path) -> Result<String, ToolError> {
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            crate::gateway::config::refuse_emptied_config(path, &raw)?;
            Ok(raw)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(ToolError::internal_message(format!(
            "failed to read {}: {error}",
            path.display()
        ))),
    }
}

async fn reconcile_snapshot(
    manager: &GatewayManager,
    origin: &str,
    credentials_changed: &[String],
    snapshot: String,
) -> Result<GatewayCatalogDiff, ToolError> {
    // Secret stdio env values carry no retained-task authority digest, so a
    // changed value revokes the tasks of the upstreams that use it, exactly
    // as a managed credential write does. The value on disk has already
    // changed, so the revocation completes even if the reconcile fails.
    let revoking = !credentials_changed.is_empty();
    if revoking && let Some(pool) = manager.current_pool_sync() {
        pool.prepare_task_config_revocation(credentials_changed.to_vec())
            .await
            .map_err(ToolError::internal_message)?;
    }
    let result = manager
        .reload_with_origin_unlocked_mode(
            Some(origin),
            None,
            true,
            credentials_changed,
            Some(snapshot),
        )
        .await;
    if revoking && let Some(pool) = manager.current_pool_sync() {
        pool.complete_task_config_revocation()
            .await
            .map_err(ToolError::internal_message)?;
    }
    result
}

pub(super) struct PublishedPoolDefaults {
    max_response_bytes: Option<usize>,
    tool_limit: Option<usize>,
    stderr_level: Option<String>,
    discovery_concurrency: Option<usize>,
}

impl PublishedPoolDefaults {
    pub(super) fn capture() -> Self {
        Self {
            max_response_bytes: crate::upstream::pool::published_max_response_bytes_default(),
            tool_limit: crate::upstream::pool::published_upstream_tool_limit_default(),
            stderr_level: crate::upstream::pool::published_upstream_stderr_level_default(),
            discovery_concurrency:
                crate::upstream::pool::published_upstream_discovery_concurrency_default(),
        }
    }

    pub(super) fn restore(self) {
        crate::upstream::pool::install_max_response_bytes_default(self.max_response_bytes);
        crate::upstream::pool::install_upstream_tool_limit_default(self.tool_limit);
        crate::upstream::pool::install_upstream_stderr_level_default(self.stderr_level);
        crate::upstream::pool::install_upstream_discovery_concurrency_default(
            self.discovery_concurrency,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{
        CatalogToolDelta, GatewayCatalogSnapshot, MAX_LOGGED_DELTA_NAMES, NS_TOKEN_PREFIX,
        ProjectedCatalogSnapshot, ReconcileCatalogObservation, diff_catalogs, snapshot_from_pool,
    };

    fn snapshot(tools: BTreeSet<String>) -> GatewayCatalogSnapshot {
        GatewayCatalogSnapshot {
            tools,
            resources: BTreeSet::new(),
            prompts: BTreeSet::new(),
        }
    }

    fn names(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn projected(visible: &[&str], raw: &[&str]) -> ProjectedCatalogSnapshot {
        ProjectedCatalogSnapshot {
            visible: snapshot(names(visible)),
            raw_tools: names(raw),
        }
    }

    #[tokio::test]
    async fn code_mode_projection_includes_lab_owned_tools_and_description_determinants() {
        let namespace_tokens = names(&[&format!(
            "{NS_TOKEN_PREFIX}apps\u{1}Search connected application data"
        )]);
        let snapshot = snapshot_from_pool(None, true, true, &namespace_tokens).await;

        assert!(snapshot.visible.tools.contains("codemode"));
        assert!(snapshot.visible.tools.contains("codemode_read"));
        assert!(snapshot.visible.tools.contains("codemode_ui"));
        assert!(snapshot.visible.tools.contains("mcp_app"));
        assert!(snapshot.visible.tools.is_superset(&namespace_tokens));
        assert!(snapshot.raw_tools.is_empty());

        let without_ui = snapshot_from_pool(None, true, false, &namespace_tokens).await;
        assert!(!without_ui.visible.tools.contains("codemode_ui"));
        assert!(without_ui.visible.tools.is_superset(&namespace_tokens));
        assert!(diff_catalogs(&without_ui.visible, &snapshot.visible).tools_changed);

        let raw = snapshot_from_pool(None, false, false, &namespace_tokens).await;
        assert!(diff_catalogs(&raw.visible, &snapshot.visible).tools_changed);
    }

    #[test]
    fn namespace_description_changes_are_logged_and_notify_clients() {
        let before = names(&[&format!("{NS_TOKEN_PREFIX}apps\u{1}old hint")]);
        let after = names(&[&format!("{NS_TOKEN_PREFIX}apps\u{1}new hint")]);

        let delta = CatalogToolDelta::describe(&before, &after);

        assert_eq!(delta.namespaces_added, ["apps"]);
        assert_eq!(delta.namespaces_removed, ["apps"]);
        assert!(diff_catalogs(&snapshot(before), &snapshot(after)).tools_changed);
    }

    #[test]
    fn delta_caps_logged_names_and_reports_the_remainder() {
        // A cold-start reconcile legitimately adds hundreds of tools; the log
        // line must stay bounded while still saying how much it dropped.
        let before = BTreeSet::new();
        let after: BTreeSet<String> = (0..MAX_LOGGED_DELTA_NAMES + 7)
            .map(|index| format!("tool_{index:03}"))
            .collect();

        let delta = CatalogToolDelta::describe(&before, &after);

        assert_eq!(delta.added.len(), MAX_LOGGED_DELTA_NAMES);
        assert_eq!(delta.truncated, 7);
    }

    #[test]
    fn observation_flags_suppressed_raw_churn_under_code_mode() {
        // The incident shape: an upstream comes online and discovers tools, but
        // the Code-Mode-visible contract is unmoved. No notification is due —
        // and the reconcile log must still say the raw set moved, otherwise the
        // suppression is invisible in production.
        let before = projected(&["codemode"], &["youtube_search_ui"]);
        let after = projected(&["codemode"], &["youtube_search_ui", "search"]);

        let observed = ReconcileCatalogObservation::observe(&before, &after, true, false);

        assert!(!observed.diff.tools_changed, "no visible change; no notify");
        assert!(observed.raw_tools_changed);
        assert!(observed.suppressed_raw_churn);
        assert!(observed.suppressed_raw_churn_total >= 1);
        assert_eq!(observed.projection, "code_mode_visible");
    }

    #[test]
    fn observation_does_not_flag_suppression_for_a_real_visible_change() {
        let before = projected(&["youtube_search_ui"], &["youtube_search_ui"]);
        let after = projected(
            &["youtube_search_ui", "podcast_ui"],
            &["youtube_search_ui", "podcast_ui"],
        );

        let observed = ReconcileCatalogObservation::observe(&before, &after, true, false);

        assert!(observed.diff.tools_changed);
        assert!(observed.raw_tools_changed);
        assert!(
            !observed.suppressed_raw_churn,
            "a notified change is not a suppression"
        );
        assert_eq!(observed.delta.added, vec!["podcast_ui".to_string()]);
    }

    #[test]
    fn observation_outside_code_mode_reports_the_raw_projection() {
        let before = projected(&["search"], &["search"]);
        let after = projected(&["search", "download"], &["search", "download"]);

        let observed = ReconcileCatalogObservation::observe(&before, &after, false, false);

        assert_eq!(observed.projection, "raw");
        assert!(observed.diff.tools_changed);
        assert!(
            !observed.suppressed_raw_churn,
            "raw churn is a visible change when Code Mode is off, never suppressed"
        );
    }

    #[test]
    fn lab_owned_policy_change_forces_peer_recomputation_without_raw_churn() {
        let before = projected(&["codemode"], &["search"]);
        let after = projected(&["codemode"], &["search"]);

        let observed = ReconcileCatalogObservation::observe(&before, &after, true, true);

        assert!(observed.diff.tools_changed);
        assert!(!observed.raw_tools_changed);
        assert!(!observed.suppressed_raw_churn);
    }
}

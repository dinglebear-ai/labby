//! Background reprobe scheduling and the reprobe/heartbeat engine.
//!
//! `ensure_probe_task` spawns a per-upstream background loop that periodically
//! calls `reprobe_upstream` (heartbeat existing connections, reconnect on
//! failure) with jittered backoff. Manager and discovery paths schedule tasks;
//! on-demand readiness also uses the reprobe engine.

use std::sync::Arc;
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use labby_runtime::gateway_config::UpstreamConfig;

use super::super::transport::websocket::{jitter_delay, reprobe_backoff};
use super::super::types;
use super::super::types::UpstreamCapability;
use super::super::types::UpstreamRuntimeOwner;
use super::UpstreamPool;
use super::bounded_connect::BoundedConnectError;
use super::catalog_pagination;
use super::connect::stable_jitter_seed;
use super::helpers::{
    AUTH_FAILURE_REPROBE_ATTEMPT_FLOOR, DISCOVERY_TIMEOUT, auth_error_should_backoff_aggressively,
    classify_upstream_error, upstream_name_is_uri_safe, upstream_transport,
};
use super::skills_list::peer_declares_skills;
use super::tools::MAX_UPSTREAM_TOOLS;
use super::validate::validate_upstream_config;

#[cfg(any(test, feature = "testkit"))]
static PROBE_TASK_SCHEDULE_COUNTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, usize>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

impl UpstreamPool {
    pub(crate) async fn ensure_probe_task(&self, config: UpstreamConfig) {
        if !config.enabled || config.oauth.is_some() {
            return;
        }

        if !upstream_name_is_uri_safe(&config.name) || validate_upstream_config(&config).is_err() {
            tracing::warn!(upstream = %config.name, "skipping recovery for invalid upstream configuration");
            return;
        }

        let mut tasks = self.probe_tasks.write().await;
        // Disable drains this map under the same lock. Check the flag only
        // after acquiring it so a waiter cannot resurrect a cancelled task.
        if !self
            .auto_reconnect
            .load(std::sync::atomic::Ordering::Relaxed)
            || tasks.contains_key(&config.name)
        {
            return;
        }
        let cancel = Arc::new(CancellationToken::new());
        tasks.insert(config.name.clone(), Arc::clone(&cancel));
        drop(tasks);
        #[cfg(any(test, feature = "testkit"))]
        {
            let mut counts = PROBE_TASK_SCHEDULE_COUNTS
                .lock()
                .expect("probe task schedule counts lock");
            *counts.entry(config.name.clone()).or_default() += 1;
        }
        tracing::info!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "upstream.reprobe",
            event = "scheduled",
            operation = "health",
            upstream = %config.name,
            transport = upstream_transport(&config),
            "upstream reprobe scheduled"
        );

        let pool = self.clone();
        self.lifecycle_tasks.spawn(async move {
            let mut attempt = 0_u32;
            loop {
                let sleep_for = reprobe_sleep_for(&config.name, attempt);
                tracing::debug!(
                    surface = "dispatch",
                    service = "upstream.pool",
                    action = "upstream.reprobe",
                    event = "sleep",
                    operation = "health",
                    upstream = %config.name,
                    transport = upstream_transport(&config),
                    attempt,
                    sleep_ms = sleep_for.as_millis(),
                    "upstream reprobe sleep scheduled"
                );
                tokio::select! {
                    _ = cancel.cancelled() => {
                        tracing::info!(
                            surface = "dispatch",
                            service = "upstream.pool",
                            action = "upstream.reprobe",
                            event = "cancelled",
                            operation = "health",
                            upstream = %config.name,
                            transport = upstream_transport(&config),
                            attempt,
                            "upstream reprobe cancelled"
                        );
                        break;
                    },
                    _ = tokio::time::sleep(sleep_for) => {}
                }

                let permit = tokio::select! {
                    _ = cancel.cancelled() => break,
                    permit = pool.reprobe_semaphore.clone().acquire_owned() => {
                        match permit {
                            Ok(permit) => permit,
                            Err(_) => break,
                        }
                    }
                };
                let reprobe_started = Instant::now();
                let result = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break,
                    result = pool.reprobe_tools_for_upstream_as(&config, None, None) => result,
                };
                match result {
                    Ok(true) => {
                        // A healthy heartbeat repeats every interval for every
                        // upstream, so it is DEBUG. A success after failures is
                        // a recovery and gets its own INFO line.
                        tracing::debug!(
                            surface = "dispatch",
                            service = "upstream.pool",
                            action = "upstream.reprobe",
                            event = "finish",
                            operation = "health",
                            upstream = %config.name,
                            transport = upstream_transport(&config),
                            attempt,
                            elapsed_ms = reprobe_started.elapsed().as_millis(),
                            changed = true,
                            "upstream reprobe succeeded"
                        );
                        if attempt > 0 {
                            tracing::info!(
                                surface = "dispatch",
                                service = "upstream.pool",
                                action = "upstream.reprobe",
                                event = "recovered",
                                operation = "health",
                                upstream = %config.name,
                                transport = upstream_transport(&config),
                                attempt,
                                "upstream reprobe recovered"
                            );
                        }
                        attempt = 0;
                    }
                    Ok(false) => {
                        tracing::debug!(
                            surface = "dispatch",
                            service = "upstream.pool",
                            action = "upstream.reprobe",
                            event = "finish",
                            operation = "health",
                            upstream = %config.name,
                            transport = upstream_transport(&config),
                            attempt,
                            elapsed_ms = reprobe_started.elapsed().as_millis(),
                            changed = false,
                            "upstream reprobe skipped"
                        );
                    }
                    Err(error) => {
                        let kind = classify_upstream_error(&error.to_string());
                        attempt = attempt.saturating_add(1);
                        if auth_error_should_backoff_aggressively(kind) {
                            attempt = attempt.max(AUTH_FAILURE_REPROBE_ATTEMPT_FLOOR);
                        }
                        tracing::warn!(
                            surface = "dispatch",
                            service = "upstream.pool",
                            action = "upstream.reprobe",
                            event = "error",
                            operation = "health",
                            upstream = %config.name,
                            transport = upstream_transport(&config),
                            attempt,
                            elapsed_ms = reprobe_started.elapsed().as_millis(),
                            kind,
                            error = %error,
                            "upstream reprobe failed"
                        );
                    }
                }
                drop(permit);
            }
            let mut tasks = pool.probe_tasks.write().await;
            if tasks
                .get(&config.name)
                .is_some_and(|current| Arc::ptr_eq(current, &cancel))
            {
                tasks.remove(&config.name);
            }
        });
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn reset_probe_task_schedule_count_for_tests(upstream: &str) {
        PROBE_TASK_SCHEDULE_COUNTS
            .lock()
            .expect("probe task schedule counts lock")
            .remove(upstream);
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn probe_task_schedule_count_for_tests(upstream: &str) -> usize {
        PROBE_TASK_SCHEDULE_COUNTS
            .lock()
            .expect("probe task schedule counts lock")
            .get(upstream)
            .copied()
            .unwrap_or_default()
    }

    /// Heartbeat the existing connection and reconnect when it is gone or
    /// unresponsive.
    ///
    /// The heartbeat (`tools/list` on the current peer) runs without the
    /// upstream's connect gate: its publication is incarnation-fenced, so a
    /// concurrent replacement cannot be overwritten by a stale listing, and
    /// callers that need the gate are not parked behind a slow listing for up
    /// to the discovery timeout. Only the reconnect holds the gate, and the
    /// prompt/resource cache refresh that follows runs after it is released.
    pub(super) async fn reprobe_upstream(
        &self,
        config: &UpstreamConfig,
        oauth_subject: Option<&str>,
        runtime_owner: Option<&UpstreamRuntimeOwner>,
    ) -> anyhow::Result<bool> {
        let started = Instant::now();
        tracing::debug!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "upstream.reprobe",
            event = "start",
            operation = "health",
            upstream = %config.name,
            transport = upstream_transport(config),
            "upstream reprobe start"
        );
        let heartbeat_of = match self.heartbeat_existing_connection(config, started).await {
            Heartbeat::Published => return Ok(true),
            Heartbeat::Stale => return Ok(false),
            Heartbeat::Reconnect { previous } => previous,
        };
        {
            let gate = self.lazy_connect_lock(&config.name).await;
            let waited_from = Instant::now();
            let _guard = gate.lock().await;
            anyhow::ensure!(
                self.lazy_connect_gate_is_current(&config.name, &gate).await,
                "upstream configuration changed before reprobe"
            );
            // Whoever held the gate may have just found out that the upstream
            // does not answer: that is this probe's result too, not a reason to
            // wait for the same silence again.
            if let Some(error) = self.connect_failure_since(&config.name, waited_from).await {
                anyhow::bail!(error);
            }
            // Another connect may have replaced the peer while the heartbeat
            // ran gate-free; a replacement is not something to tear down.
            let current = self
                .observe_connection_catalog_entry(&config.name)
                .await
                .map(|observed| observed.incarnation());
            if current != heartbeat_of {
                tracing::debug!(
                    surface = "dispatch",
                    service = "upstream.pool",
                    action = "upstream.reprobe",
                    event = "superseded",
                    operation = "health",
                    upstream = %config.name,
                    "connection replaced during heartbeat; skipping reconnect"
                );
                return Ok(false);
            }
            let Some(_idle_peer) = self
                .try_acquire_upstream_reconnect_permit(&config.name)
                .await
                .map_err(anyhow::Error::msg)?
            else {
                tracing::info!(
                    surface = "dispatch",
                    service = "upstream.pool",
                    action = "upstream.reprobe",
                    event = "reconnect.deferred",
                    operation = "health",
                    upstream = %config.name,
                    "heartbeat recovery deferred while upstream calls are active"
                );
                return Ok(false);
            };
            let reconnected = self
                .reconnect_upstream(config, oauth_subject, runtime_owner)
                .await;
            if let Err(error) = reconnected {
                // A failed heartbeat has recorded this outage already.
                if heartbeat_of.is_none() {
                    self.record_cold_connect_failure(config, &error).await;
                }
                return Err(error);
            }
        }
        self.refresh_capability_caches_after_connect(config).await;
        Ok(true)
    }

    /// The error of a tools failure recorded for UPSTREAM after SINCE.
    async fn connect_failure_since(&self, upstream: &str, since: Instant) -> Option<String> {
        let catalog = self.catalog.read().await;
        let entry = catalog.get(upstream)?;
        entry
            .unhealthy_since_for(UpstreamCapability::Tools)
            .filter(|failed| *failed > since)?;
        entry
            .last_error_for(UpstreamCapability::Tools)
            .map(ToOwned::to_owned)
    }

    /// Show why CONFIG has no connection. A 429 and a replaced definition are
    /// not failures of the upstream, and an open circuit that is still cooling
    /// down keeps its clock: probes outside its schedule must not extend it.
    async fn record_cold_connect_failure(&self, config: &UpstreamConfig, error: &anyhow::Error) {
        if !self.upstream_config_matches(config)
            || matches!(
                error.downcast_ref::<BoundedConnectError>(),
                Some(BoundedConnectError::Superseded)
            )
        {
            return;
        }
        let error = error.to_string();
        if Self::connect_rate_limit_applies(config, &error) {
            return;
        }
        let message = format!(
            "upstream connect failed: {}",
            labby_runtime::redact::sanitize_error_text(&error, 512)
        );
        let mut catalog = self.catalog_health_write(&config.name).await;
        let Some(entry) = catalog.get_mut(&config.name) else {
            return;
        };
        if super::health::tool_circuit_is_cooling_down(entry) {
            entry.set_last_error_for(UpstreamCapability::Tools, Some(message));
        } else {
            super::health::record_failure_on_entry(
                &config.name,
                entry,
                UpstreamCapability::Tools,
                message,
            );
        }
    }

    async fn heartbeat_existing_connection(
        &self,
        config: &UpstreamConfig,
        started: Instant,
    ) -> Heartbeat {
        let Some(observed) = self.observe_connection_catalog_entry(&config.name).await else {
            // Cold one-shot catalog construction legitimately reprobes before a
            // connection exists, then immediately falls through to reconnect.
            // That is expected control flow, not an operator-actionable failure.
            tracing::info!(
                surface = "dispatch",
                service = "upstream.pool",
                action = "upstream.reprobe",
                event = "empty",
                operation = "health",
                upstream = %config.name,
                transport = upstream_transport(config),
                elapsed_ms = started.elapsed().as_millis(),
                kind = "upstream_not_connected",
                "upstream reprobe found no existing connection; reconnecting"
            );
            return Heartbeat::Reconnect { previous: None };
        };
        // With every call slot taken, the listing would queue behind the calls
        // and its timeout would count against a server that is only busy. The
        // calls themselves report whether it answers.
        if self
            .upstream_call_semaphore(&config.name)
            .await
            .available_permits()
            == 0
        {
            return Heartbeat::Stale;
        }
        match catalog_pagination::list_tools(&observed.peer, DISCOVERY_TIMEOUT, MAX_UPSTREAM_TOOLS)
            .await
        {
            Ok(tools) => {
                if !self.publish_observed_tools(&observed, tools).await {
                    return Heartbeat::Stale;
                }
                tracing::info!(
                    surface = "dispatch",
                    service = "upstream.pool",
                    action = "upstream.reprobe",
                    event = "heartbeat.finish",
                    operation = "health",
                    upstream = %config.name,
                    transport = upstream_transport(config),
                    elapsed_ms = started.elapsed().as_millis(),
                    "upstream heartbeat succeeded"
                );
                Heartbeat::Published
            }
            Err(error) => {
                // The peer answered with a 429: it is alive, and a reconnect
                // would be one more request against the same limit. Hold only
                // while OBSERVED is still the live incarnation, checked under
                // the same lock that replacement takes, so a late 429 from a
                // replaced endpoint never holds its replacement.
                let text = error.bounded_text();
                if Self::connect_rate_limit_applies(config, &text) {
                    self.hold_observed_after_rate_limit(&observed, config, &text)
                        .await;
                    return Heartbeat::Stale;
                }
                if self
                    .apply_to_observed_entry(&observed, |entry| {
                        super::health::record_failure_on_entry(
                            &config.name,
                            entry,
                            UpstreamCapability::Tools,
                            format!("upstream heartbeat failed: {}", error.bounded_text()),
                        );
                    })
                    .await
                    .is_none()
                {
                    return Heartbeat::Stale;
                }
                tracing::warn!(
                    surface = "dispatch",
                    service = "upstream.pool",
                    action = "upstream.reprobe",
                    event = "heartbeat.error",
                    operation = "health",
                    upstream = %config.name,
                    transport = upstream_transport(config),
                    elapsed_ms = started.elapsed().as_millis(),
                    kind = error.kind(),
                    error = %error.bounded_text(),
                    "upstream heartbeat failed"
                );
                Heartbeat::Reconnect {
                    previous: Some(observed.incarnation()),
                }
            }
        }
    }

    /// Replace the upstream's connection. The caller holds the upstream's
    /// connect gate; the capability cache refresh is deliberately not part of
    /// this step so the caller can release the gate before running it.
    pub(super) async fn reconnect_upstream(
        &self,
        config: &UpstreamConfig,
        oauth_subject: Option<&str>,
        runtime_owner: Option<&UpstreamRuntimeOwner>,
    ) -> anyhow::Result<()> {
        let started = Instant::now();
        // Held after a 429: keep the current connection and its catalog, and
        // send nothing until the hold ends.
        let hold_epoch = self
            .begin_held_connect(&config.name, "")
            .map_err(anyhow::Error::msg)?;
        let stale_connection = self.remove_connection_binding(&config.name).await;
        if let Some(connection) = stale_connection {
            connection
                .shutdown(&config.name, "upstream.reprobe.reconnect")
                .await;
        }
        // A skill catalog belongs to the connection that produced it. The peer
        // is being replaced, so anything cached against the old one must go —
        // otherwise a read could be routed against a manifest the reconnected
        // upstream never published.
        self.invalidate_upstream_skills(&config.name).await;

        let subject = config.oauth.as_ref().and(oauth_subject);
        let runtime_owner = runtime_owner.or(self.runtime_owner.as_ref());
        let (conn, tools) = self
            .connect_bounded(config, subject, runtime_owner)
            .await
            .map_err(|error| {
                if let BoundedConnectError::Failed(error) = &error {
                    self.settle_held_connect(config, "", hold_epoch, Some(&error.to_string()));
                }
                error.into_error("upstream reconnect")
            })?;
        self.settle_held_connect(config, "", hold_epoch, None);
        anyhow::ensure!(
            self.upstream_config_matches(config),
            "upstream configuration changed while reconnect was being built"
        );
        let supports_skills = peer_declares_skills(&conn.peer);
        self.install_connected_tools(config, conn, tools, Some(supports_skills))
            .await?;
        self.record_success_for(&config.name, UpstreamCapability::Tools)
            .await;
        tracing::info!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "upstream.reprobe",
            event = "reconnect.finish",
            operation = "health",
            upstream = %config.name,
            transport = upstream_transport(config),
            elapsed_ms = started.elapsed().as_millis(),
            "upstream reprobe reconnect succeeded"
        );
        Ok(())
    }
}

/// Outcome of heartbeating an upstream's existing connection.
enum Heartbeat {
    /// The peer answered and its tool catalog was published.
    Published,
    /// Nothing to publish: the peer is busy with calls or rate limited, or the
    /// catalog it belonged to has been replaced.
    Stale,
    /// No usable peer; reconnect unless `previous` is no longer current.
    Reconnect {
        previous: Option<super::incarnation::ConnectionIncarnation>,
    },
}

fn reprobe_sleep_for(upstream: &str, attempt: u32) -> std::time::Duration {
    let base = if attempt == 0 {
        types::REPROBE_INTERVAL
    } else {
        reprobe_backoff(attempt)
    };
    // Healthy upstreams used to all wake on the exact same first interval.
    // Stable jitter on every interval spreads fleet work while remaining
    // deterministic for a given upstream/attempt pair.
    jitter_delay(base, stable_jitter_seed(upstream, attempt))
}

#[cfg(test)]
mod tests {
    use rmcp::model::{
        ErrorData, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    };
    use rmcp::service::RequestContext;
    use rmcp::{RoleServer, ServerHandler};

    use super::super::testsupport::*;
    use super::*;

    /// A server whose `tools/list` is slow, standing in for a wedged upstream
    /// under heartbeat.
    #[derive(Clone, Default)]
    struct SlowListToolsServer;

    impl ServerHandler for SlowListToolsServer {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
        }

        async fn list_tools(
            &self,
            _request: Option<PaginatedRequestParams>,
            _context: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, ErrorData> {
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            Ok(ListToolsResult::with_all_items(vec![test_tool("slow")]))
        }
    }

    /// The heartbeat of a connected upstream must not hold that upstream's
    /// connect gate: callers that need the gate (a cooling-down or
    /// not-yet-connected caller) would otherwise wait behind a slow
    /// `tools/list` for up to the discovery timeout.
    #[tokio::test]
    async fn heartbeat_does_not_block_ready_check_for_callers() {
        let pool = catalog_pool_with_server("slow-heartbeat", SlowListToolsServer).await;
        let config = named_test_upstream_config("slow-heartbeat");
        let heartbeat = tokio::spawn({
            let pool = Arc::clone(&pool);
            let config = config.clone();
            async move {
                pool.reprobe_tools_for_upstream_as(&config, None, None)
                    .await
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let started = Instant::now();
        pool.ensure_connection_for_upstream(&config, None, None)
            .await
            .expect("ready upstream");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(200),
            "ready check waited behind the heartbeat: {:?}",
            started.elapsed()
        );
        let gate = pool.lazy_connect_lock("slow-heartbeat").await;
        assert!(
            gate.try_lock().is_ok(),
            "the heartbeat must not hold the connect gate while its tools/list is in flight"
        );
        heartbeat
            .await
            .expect("heartbeat task")
            .expect("heartbeat succeeds");
    }

    /// Every call slot in use says the server is busy, not that it is gone: a
    /// listing would only queue behind the calls and time out.
    #[tokio::test(start_paused = true)]
    async fn heartbeat_skips_a_server_whose_call_slots_are_all_in_use() {
        let pool = catalog_pool_with_server("busy", SlowListToolsServer).await;
        let slots = pool.upstream_call_semaphore("busy").await;
        let calls = slots
            .acquire_many(slots.available_permits() as u32)
            .await
            .unwrap();
        let config = named_test_upstream_config("busy");
        let started = tokio::time::Instant::now();
        assert!(!pool.reprobe_tools_for_upstream(&config).await.unwrap());
        assert!(
            started.elapsed().is_zero(),
            "nothing was sent or waited for"
        );
        assert_eq!(pool.upstream_last_error("busy").await, None);
        drop(calls);
        assert!(pool.reprobe_tools_for_upstream(&config).await.unwrap());
    }

    #[tokio::test]
    async fn ensure_probe_task_registers_before_returning() {
        let pool = UpstreamPool::new().with_auto_reconnect(true);
        let config = named_test_upstream_config("probe-race");
        UpstreamPool::reset_probe_task_schedule_count_for_tests("probe-race");

        pool.ensure_probe_task(config).await;

        assert_eq!(
            UpstreamPool::probe_task_schedule_count_for_tests("probe-race"),
            1
        );
        assert_eq!(pool.probe_tasks.read().await.len(), 1);

        pool.drain_for_swap("probe.registration.test").await;
        assert!(pool.probe_tasks.read().await.is_empty());
    }

    #[tokio::test]
    async fn recovery_does_not_schedule_invalid_upstreams() {
        let pool = UpstreamPool::new().with_auto_reconnect(true);
        let mut bind_all = named_test_upstream_config("bind-all-recovery");
        bind_all.url = Some("http://0.0.0.0:8000/mcp".into());
        let unsafe_name = named_test_upstream_config("unsafe/name");
        let mut disabled = named_test_upstream_config("disabled-recovery");
        disabled.enabled = false;
        for config in [bind_all, unsafe_name, disabled] {
            pool.ensure_probe_task(config).await;
        }
        assert!(pool.probe_tasks.read().await.is_empty());
    }

    #[tokio::test]
    async fn disabling_recovery_prevents_waiting_registration() {
        let pool = UpstreamPool::new().with_auto_reconnect(true);
        let tasks = pool.probe_tasks.write().await;
        let config = named_test_upstream_config("disabled-during-registration");
        let registration = pool.ensure_probe_task(config);
        tokio::pin!(registration);
        assert!(futures::poll!(&mut registration).is_pending());
        pool.set_auto_reconnect(false);
        drop(tasks);
        registration.await;
        assert!(pool.probe_tasks.read().await.is_empty());
    }

    #[tokio::test]
    async fn recovery_rechecks_enabled_state_before_draining_waiting_tasks() {
        let pool = UpstreamPool::new();
        let mut tasks = pool.probe_tasks.write().await;
        let cancel = Arc::new(CancellationToken::new());
        let reconciliation = pool.ensure_recovery_tasks(&[]);
        tokio::pin!(reconciliation);
        assert!(futures::poll!(&mut reconciliation).is_pending());
        // A newer enable operation supersedes the waiting disable operation.
        pool.set_auto_reconnect(true);
        tasks.insert("newer-recovery".into(), cancel.clone());
        drop(tasks);
        reconciliation.await;
        assert!(!cancel.is_cancelled());
        assert_eq!(pool.probe_tasks.read().await.len(), 1);
        pool.drain_for_swap("test.recovery_enable_wins").await;
    }

    #[tokio::test]
    async fn cancelled_cleanup_request_still_rearms_recovery() {
        use crate::gateway::manager::{GatewayManager, GatewayRuntimeHandle};
        use labby_runtime::gateway_config::GatewayConfig;
        use std::sync::Arc;

        let name = "cancelled-cleanup-recovery";
        let mut upstream = named_test_upstream_config(name);
        upstream.command = None;
        upstream.url = Some("http://127.0.0.1:9/mcp".to_string());
        let mut cfg = GatewayConfig::default();
        cfg.gateway.auto_reconnect = true;
        cfg.upstream.push(upstream.clone());
        let dir = tempfile::tempdir().unwrap();
        let runtime = GatewayRuntimeHandle::default();
        let manager = GatewayManager::new(dir.path().join("config.toml"), runtime.clone());
        manager.seed_config(cfg.clone()).await;
        let pool = Arc::new(UpstreamPool::new().with_auto_reconnect(true));
        pool.seed_lazy_upstreams(&cfg.upstream).await;
        pool.ensure_probe_task(upstream).await;
        runtime.swap(Some(Arc::clone(&pool))).await;
        let original_task = pool.probe_tasks.read().await.get(name).unwrap().clone();
        let connections = pool.connections.write().await;
        let worker = manager.clone();
        let cleanup =
            tokio::spawn(async move { worker.reconcile_after_upstream_cleanup(name, false).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), original_task.cancelled())
            .await
            .expect("cleanup must cancel the original task before blocking on connections");
        assert!(pool.probe_tasks.read().await.is_empty());
        cleanup.abort();
        assert!(cleanup.await.unwrap_err().is_cancelled());
        drop(connections);
        let rearmed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if pool.probe_tasks.read().await.contains_key(name) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        })
        .await;
        let _mutation_guard = manager.acquire_config_mutation().await.unwrap();
        pool.drain_for_swap("test.cancelled_cleanup").await;
        rearmed.expect("cleanup must finish rearming after its request is cancelled");
    }

    #[tokio::test(start_paused = true)]
    async fn disabling_recovery_cancels_an_active_probe() {
        let pool = UpstreamPool::new().with_auto_reconnect(true);
        let config = named_test_upstream_config("cancel-active-reprobe");
        // Hold the connection map so the heartbeat stalls after it obtains its
        // concurrency permit, before it can inspect or replace a transport.
        let connections = pool.connections.write().await;
        let permits = pool.reprobe_semaphore.available_permits();
        pool.ensure_probe_task(config).await;
        tokio::time::timeout(std::time::Duration::from_mins(2), async {
            while pool.reprobe_semaphore.available_permits() == permits {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        })
        .await
        .expect("the periodic probe must obtain its concurrency permit");
        assert_eq!(pool.reprobe_semaphore.available_permits(), permits - 1);
        pool.set_auto_reconnect(false);
        pool.ensure_recovery_tasks(&[]).await;
        let released = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            pool.reprobe_semaphore.acquire_many(permits as u32),
        )
        .await
        .expect("cancellation must release the active probe permit")
        .unwrap();
        drop(released);
        assert_eq!(pool.reprobe_semaphore.available_permits(), permits);
        assert!(pool.probe_tasks.read().await.is_empty());
        drop(connections);
    }

    #[tokio::test]
    async fn auto_reconnect_option_controls_recovery_task_schedule() {
        let upstream = "auto-reconnect-option";
        let config = named_test_upstream_config(upstream);
        UpstreamPool::reset_probe_task_schedule_count_for_tests(upstream);

        let disabled = UpstreamPool::new();
        disabled
            .ensure_recovery_tasks(std::slice::from_ref(&config))
            .await;
        assert_eq!(
            UpstreamPool::probe_task_schedule_count_for_tests(upstream),
            0
        );

        let enabled = UpstreamPool::new().with_auto_reconnect(true);
        enabled
            .ensure_recovery_tasks(std::slice::from_ref(&config))
            .await;
        assert_eq!(
            UpstreamPool::probe_task_schedule_count_for_tests(upstream),
            1
        );
        assert_eq!(enabled.probe_tasks.read().await.len(), 1);

        enabled.set_auto_reconnect(false);
        enabled
            .ensure_recovery_tasks(std::slice::from_ref(&config))
            .await;
        assert!(enabled.probe_tasks.read().await.is_empty());

        enabled.drain_for_swap("test.auto_reconnect").await;
    }

    #[tokio::test]
    async fn disabled_upstream_reprobe_is_inert() {
        let pool = UpstreamPool::new();
        let mut config = test_upstream_config();
        config.enabled = false;
        config.command = Some("definitely-not-spawned".to_string());

        let result = pool
            .reprobe_tools_for_upstream(&config)
            .await
            .expect("disabled reprobe should not error");

        assert!(!result);
        assert!(pool.find_tool("anything").await.is_none());
    }

    #[test]
    fn healthy_reprobe_intervals_are_stably_jittered() {
        let alpha = reprobe_sleep_for("alpha", 0);
        assert_eq!(alpha, reprobe_sleep_for("alpha", 0));
        assert_ne!(alpha, reprobe_sleep_for("bravo", 0));
        assert_ne!(alpha, types::REPROBE_INTERVAL);
    }

    #[tokio::test]
    async fn reprobe_gate_caps_peak_fleet_concurrency() {
        let pool = UpstreamPool::new();
        let limit = super::super::helpers::upstream_discovery_concurrency(None);
        let mut held = Vec::new();
        for _ in 0..limit {
            held.push(
                pool.reprobe_semaphore
                    .clone()
                    .try_acquire_owned()
                    .expect("permit below configured limit"),
            );
        }
        assert!(pool.reprobe_semaphore.try_acquire().is_err());
        drop(held.pop());
        assert!(pool.reprobe_semaphore.try_acquire().is_ok());
    }

    #[test]
    fn observability_source_covers_pool_acquire_reprobe_and_drain_events() {
        // The pool was split into `pool.rs` + the `pool/` child modules, so the
        // observability instrumentation now lives across several files. Scan the
        // whole upstream-pool source tree (pool.rs + every pool/*.rs) so this
        // guard stays robust as code relocates between modules. A missing string
        // here means a real dropped-instrumentation regression — never delete an
        // assertion to make this test pass; add the file the string moved into.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/upstream");
        let mut source =
            std::fs::read_to_string(format!("{dir}/pool.rs")).expect("read pool.rs source");
        let pool_dir = format!("{dir}/pool");
        if let Ok(entries) = std::fs::read_dir(&pool_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                    source.push_str(
                        &std::fs::read_to_string(&path).expect("read pool child module source"),
                    );
                }
            }
        }
        for expected in [
            "action = \"upstream.acquire\"",
            "elapsed_ms",
            "pool_size",
            "connection_count",
            "action = \"upstream.reprobe\"",
            "operation = \"health\"",
            "action = \"upstream.pool.drain\"",
            "cancelled_probe_count",
            "kind = \"upstream_pool_empty\"",
            "kind = \"upstream_not_connected\"",
            "fn log_upstream_request_start",
            "fn log_upstream_request_finish",
            "fn log_upstream_request_error",
            "action = \"upstream.request\"",
        ] {
            assert!(
                source.contains(expected),
                "missing upstream pool observability field `{expected}`"
            );
        }
    }
}

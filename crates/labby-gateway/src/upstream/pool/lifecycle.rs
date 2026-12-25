//! Pool lifecycle: selective upstream reconciliation plus `drain_for_swap`, which
//! tears down all connections, probe tasks, and catalog state when the pool is
//! swapped out (e.g. on config reload), and `drain_for_exit`, its bounded form
//! for a process that is about to end.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use futures::{StreamExt, future::join_all};

use labby_runtime::gateway_config::UpstreamConfig;

use super::helpers::CONNECTION_SHUTDOWN_CONCURRENCY;
use super::relay::RelayClientHandler;
use super::{UpstreamConnection, UpstreamPool};

/// Time a stopping process gives its upstreams to close by themselves. Covers
/// the subject, relay and generic connections one after the other, each up to
/// `STDIO_SHUTDOWN_TIMEOUT` plus the pause before `SIGKILL`.
const EXIT_DRAIN_GRACE: Duration = Duration::from_secs(10);
/// Part of `EXIT_DRAIN_GRACE` in which calls that still run may end.
const EXIT_CALL_GRACE: Duration = Duration::from_secs(1);
/// Time to detach whatever the grace period left behind.
const EXIT_DETACH_TIMEOUT: Duration = Duration::from_secs(1);

pub(crate) struct UpstreamReconcileGuards {
    _connect_guards: Vec<tokio::sync::OwnedMutexGuard<()>>,
}

pub(crate) struct UpstreamReconcileCleanup {
    regular: Vec<(String, UpstreamConnection)>,
    relay: Vec<(String, UpstreamConnection<RelayClientHandler>)>,
    removed_catalog_count: usize,
    cancelled_probe_count: usize,
}

impl UpstreamReconcileCleanup {
    pub(crate) async fn finish(self, reason: &'static str) -> (usize, usize, usize) {
        let regular_count = self.regular.len();
        let relay_count = self.relay.len();
        let regular = futures::stream::iter(self.regular)
            .map(|(name, connection)| async move { connection.shutdown(&name, reason).await })
            .buffer_unordered(CONNECTION_SHUTDOWN_CONCURRENCY)
            .collect::<Vec<_>>();
        let relay = futures::stream::iter(self.relay)
            .map(|(name, connection)| async move { connection.shutdown(&name, reason).await })
            .buffer_unordered(CONNECTION_SHUTDOWN_CONCURRENCY)
            .collect::<Vec<_>>();
        tokio::join!(regular, relay);
        (
            regular_count + relay_count,
            self.removed_catalog_count,
            self.cancelled_probe_count,
        )
    }
}

impl UpstreamPool {
    pub fn runtime_identity_matches(
        &self,
        origin: &Option<String>,
        owner: Option<&crate::upstream::types::UpstreamRuntimeOwner>,
    ) -> bool {
        self.runtime_origin == *origin && self.runtime_owner.as_ref() == owner
    }

    pub(crate) async fn complete_task_config_revocation(&self) -> Result<(), String> {
        if let Some(store) = &self.task_route_store {
            store.complete_prepared_revocations().await?;
        }
        Ok(())
    }

    pub(crate) async fn prepare_task_config_revocation(
        &self,
        upstreams: Vec<String>,
    ) -> Result<(), String> {
        if !upstreams.is_empty()
            && let Some(store) = &self.task_route_store
        {
            store.prepare_upstream_revocation(upstreams).await?;
        }
        Ok(())
    }

    /// Called while the changed definitions' reconcile gates are held, directly
    /// before a replacement pool is published. Late work holding the old pool
    /// must fail its final binding check even after prepared intent is consumed.
    pub(crate) fn fence_replaced_task_definitions(&self, upstreams: &HashSet<String>) {
        for upstream in upstreams {
            self.upstream_config_fingerprints.remove(upstream);
            self.upstream_bearer_authorities.remove(upstream);
            self.configured_upstreams.remove(upstream);
            self.rate_limit_holds.clear_upstream(upstream);
        }
    }

    /// Take the connect gate of every changed upstream. A connect in progress
    /// gives up rather than being waited for: its definition is being replaced,
    /// and the caller holds the configuration mutation lease.
    pub(crate) async fn prepare_lazy_upstream_reconcile(
        &self,
        reconnect_names: &HashSet<String>,
    ) -> UpstreamReconcileGuards {
        let _pending = self.pending_reconciles.begin(reconnect_names);
        let mut names = reconnect_names.iter().collect::<Vec<_>>();
        names.sort_unstable();
        let mut connect_guards = Vec::with_capacity(names.len());
        for name in names {
            connect_guards.push(self.lazy_connect_lock(name).await.lock_owned().await);
        }
        UpstreamReconcileGuards {
            _connect_guards: connect_guards,
        }
    }

    pub(crate) async fn apply_lazy_upstream_reconcile(
        &self,
        configs: &[UpstreamConfig],
        reconnect_names: &HashSet<String>,
        _guards: &UpstreamReconcileGuards,
    ) -> UpstreamReconcileCleanup {
        // A removed/replaced definition permanently invalidates prior bindings,
        // even when a later configuration restores the same fingerprint.
        let revoked_names = reconnect_names
            .iter()
            .filter(|name| {
                configs
                    .iter()
                    .find(|config| config.name == **name)
                    .is_none_or(|config| {
                        !self.upstream_config_matches(config)
                            || !self.task_bearer_authority_matches(config)
                    })
            })
            .cloned()
            .collect::<Vec<_>>();
        let task_connections = {
            let mut tasks = self.task_routes.write().await;
            let ids = tasks
                .iter()
                .filter(|(_, route)| reconnect_names.contains(&route.record.upstream_name))
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            ids.into_iter()
                .filter_map(|id| tasks.remove(&id))
                .flat_map(|route| {
                    let name = route.record.upstream_name;
                    route
                        .companions
                        .into_iter()
                        .map(move |companion| (name.clone(), companion.connection._connection))
                })
                .collect::<Vec<_>>()
        };
        for upstream_name in reconnect_names {
            if let Some(config) = configs.iter().find(|config| config.name == *upstream_name) {
                self.configured_upstreams
                    .insert(upstream_name.clone(), config.clone());
                self.upstream_config_fingerprints.insert(
                    upstream_name.clone(),
                    crate::gateway::code_mode::catalog_cache::fingerprint(config),
                );
                self.replace_task_bearer_authority(config);
            } else {
                self.upstream_config_fingerprints.remove(upstream_name);
                self.upstream_bearer_authorities.remove(upstream_name);
                self.configured_upstreams.remove(upstream_name);
            }
        }

        if !revoked_names.is_empty()
            && let Some(store) = &self.task_route_store
            && let Err(error) = store.remove_upstreams(revoked_names).await
        {
            tracing::error!(action = "task.routes.reconcile", error = %error,
                "task routing quarantined after configuration revocation failure");
        }
        let cancelled_probe_count = {
            let mut tasks = self.probe_tasks.write().await;
            let mut count = 0usize;
            for upstream_name in reconnect_names {
                if let Some(cancel) = tasks.remove(upstream_name) {
                    cancel.cancel();
                    count += 1;
                }
            }
            count
        };

        let mut regular = Vec::new();
        let mut relay = task_connections;
        for upstream_name in reconnect_names {
            regular.extend(self.detach_subject_connections_for(upstream_name).await);
            relay.extend(self.detach_relay_connections_for(upstream_name).await);
        }

        let (generic, removed_catalog_count) = self
            .remove_connection_catalog_entries(reconnect_names.iter())
            .await;
        regular.extend(generic);
        // At the detach boundary, after the old entries are gone: this bumps
        // the clear epoch, so a connect or call that read it earlier records
        // no hold, and a heartbeat's 429 fails its incarnation check. Holds
        // the replacement earns after this point stay.
        for upstream_name in reconnect_names {
            self.rate_limit_holds.clear_upstream(upstream_name);
        }
        self.seed_lazy_upstreams(configs).await;
        {
            let mut locks = self.lazy_connect_locks.write().await;
            for name in reconnect_names {
                locks.remove(name);
            }
        }

        UpstreamReconcileCleanup {
            regular,
            relay,
            removed_catalog_count,
            cancelled_probe_count,
        }
    }

    pub async fn reconcile_lazy_upstreams(
        &self,
        configs: &[UpstreamConfig],
        reconnect_names: &HashSet<String>,
        reason: &'static str,
    ) {
        let started = Instant::now();
        tracing::info!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "upstream.pool.reconcile",
            event = "start",
            operation = "pool.reconcile",
            reason,
            reconnect_count = reconnect_names.len(),
            "upstream pool selective reconcile start"
        );

        let guards = self.prepare_lazy_upstream_reconcile(reconnect_names).await;
        let cleanup = self
            .apply_lazy_upstream_reconcile(configs, reconnect_names, &guards)
            .await;
        drop(guards);
        let (drained_connection_count, removed_catalog_count, cancelled_probe_count) =
            cleanup.finish(reason).await;

        tracing::info!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "upstream.pool.reconcile",
            event = "finish",
            operation = "pool.reconcile",
            reason,
            elapsed_ms = started.elapsed().as_millis(),
            removed_catalog_count,
            drained_connection_count,
            cancelled_probe_count,
            "upstream pool selective reconcile finish"
        );
    }

    pub async fn drain_for_swap(&self, reason: &'static str) {
        let _invocations = self.invocation_barrier.write().await;
        self.drain_connections(reason).await;
    }

    async fn drain_connections(&self, reason: &'static str) {
        // Connects in progress end with the pool instead of outliving it.
        let configured = self
            .configured_upstreams
            .iter()
            .map(|entry| entry.key().clone())
            .collect::<HashSet<_>>();
        let _pending = self.pending_reconciles.begin(&configured);
        let started = Instant::now();
        let catalog_count = self.catalog.read().await.len();
        let connection_count = self.connections.read().await.len();
        let probe_task_count = self.probe_tasks.read().await.len();
        tracing::info!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "upstream.pool.drain",
            event = "start",
            operation = "pool.drain",
            reason,
            pool_size = catalog_count,
            connection_count,
            probe_task_count,
            "upstream pool drain start"
        );

        // Cancel the background subject-connection sweep task (P-H2) before
        // evicting connections so it does not race the drain.
        if let Some(cancel) = self.subject_sweep_task.write().await.take() {
            cancel.cancel();
        }
        let cancelled_probe_count = {
            let mut tasks = self.probe_tasks.write().await;
            let count = tasks.len();
            for cancel in tasks.values() {
                cancel.cancel();
            }
            tasks.clear();
            count
        };
        self.lifecycle_tasks.close();
        self.lifecycle_tasks.wait().await;

        // Evict all subject-scoped cached connections first so the
        // per-`(upstream, subject)` handles are dropped before the pool-level
        // connections are shut down (P-C1 cleanup).
        self.evict_all_subject_connections().await;

        // Evict all cached relay connections (and reap any stdio children they
        // hold) before the pool-level connections are torn down.
        self.evict_all_relay_connections().await;
        self.close_task_companions(reason).await;
        self.refuse_new_connections();
        self.rate_limit_holds.clear_all();
        self.cancel_all_upstream_subscriptions().await;

        // Cancel and await stale-while-revalidate work before dropping the cache.
        // This prevents detached refreshes from outliving the pool generation and
        // complements the cache epoch fence that rejects late publication.
        self.skills_refresh_cancel.cancel();
        self.skills_refresh_tasks.close();
        self.skills_refresh_tasks.wait().await;

        // Drop every cached skill catalog. A snapshot that outlived the drain
        // would describe skills belonging to connections this pool no longer
        // holds, and a later read against it could route to a detached
        // upstream — the catalog must not survive the config it came from.
        self.clear_all_cached_skills().await;

        let (drained, drained_catalog_count) = self.drain_connection_catalog_bindings().await;
        let drained_connection_count = {
            let count = drained.len();
            // Shut down all connections in parallel so an N-upstream pool
            // drains in ~1 shutdown timeout rather than N × shutdown timeout
            // (P-H2).
            let futs: Vec<_> = drained
                .into_iter()
                .map(|(upstream_name, connection)| async move {
                    connection.shutdown(&upstream_name, reason).await;
                })
                .collect();
            join_all(futs).await;
            count
        };
        self.resource_upstreams.write().await.clear();

        tracing::info!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "upstream.pool.drain",
            event = "finish",
            operation = "pool.drain",
            reason,
            elapsed_ms = started.elapsed().as_millis(),
            drained_catalog_count,
            drained_connection_count,
            cancelled_probe_count,
            "upstream pool drain finish"
        );
    }

    /// Forget the published definitions: a connection that is still being opened
    /// fails its final definition check and is dropped with its process group.
    fn refuse_new_connections(&self) {
        self.configured_upstreams.clear();
        self.upstream_config_fingerprints.clear();
        self.upstream_bearer_authorities.clear();
    }

    /// Drain the pool of a process that is about to end.
    ///
    /// Nothing drops the published pool at process exit, so without this a
    /// stdio upstream that ignores the end of its input outlives Labby. A call
    /// that is still running holds this up only for `EXIT_CALL_GRACE`; its
    /// caller has already been given the time to finish. After
    /// `EXIT_DRAIN_GRACE` every remaining connection is dropped, which kills
    /// its process group.
    pub async fn drain_for_exit(&self) {
        self.drain_for_exit_within(EXIT_CALL_GRACE, EXIT_DRAIN_GRACE)
            .await;
    }

    async fn drain_for_exit_within(&self, call_grace: Duration, grace: Duration) {
        let drain = async {
            let _calls = tokio::time::timeout(call_grace, self.invocation_barrier.write()).await;
            self.refuse_new_connections();
            self.drain_connections("process.exit").await;
        };
        if tokio::time::timeout(grace, drain).await.is_ok() {
            return;
        }
        tracing::warn!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "upstream.pool.drain",
            event = "timeout",
            operation = "pool.drain",
            reason = "process.exit",
            timeout_ms = grace.as_millis(),
            "upstream pool drain deadline reached; dropping the remaining connections"
        );
        // Independent of each other, so one held lock cannot keep the rest.
        tokio::join!(
            detach(async { self.subject_connections.write().await.clear() }),
            detach(async { self.relay_connections.write().await.clear() }),
            detach(async { self.task_routes.write().await.clear() }),
            detach(async { drop(self.drain_connection_catalog_bindings().await) }),
        );
    }
}

async fn detach(connections: impl Future<Output = ()>) {
    if tokio::time::timeout(EXIT_DETACH_TIMEOUT, connections)
        .await
        .is_err()
    {
        tracing::warn!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "upstream.pool.drain",
            event = "error",
            operation = "pool.drain",
            reason = "process.exit",
            "upstream connections are still in use at process exit"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::testsupport::*;
    use super::UpstreamPool;
    use std::time::Duration;

    /// P-H2: after `drain_for_swap`, the drained pool's connections, catalog,
    /// and subject-connection cache are all empty.  The purpose of the test is
    /// to confirm the parallel-drain path reaches completion correctly (not just
    /// that the serial path works) and that subject connections are evicted as
    /// part of the drain.
    #[tokio::test]
    async fn drain_for_swap_clears_all_pool_state() {
        let pool = static_catalog_pool("alpha").await;

        // Confirm the pool is non-empty before draining.
        assert_eq!(pool.connection_count_for_tests().await, 1);
        assert!(pool.cached_upstream_summary("alpha").await.is_some());

        pool.drain_for_swap("test.drain").await;

        assert_eq!(pool.connection_count_for_tests().await, 0);
        assert!(pool.cached_upstream_summary("alpha").await.is_none());
        assert!(pool.subject_connections.read().await.is_empty());
    }

    /// P-H2: `drain_for_swap` on a pool with multiple upstreams completes
    /// correctly in parallel — all connections and catalog entries removed.
    #[tokio::test]
    async fn drain_for_swap_clears_multiple_upstreams_in_parallel() {
        // Build a pool with two independent upstreams using the in-process fixture.
        let pool = static_catalog_pool("alpha").await;
        pool.insert_live_tool_server_for_tests(
            "beta",
            std::sync::Arc::new(tokio::sync::RwLock::new(vec!["beta.tool".to_string()])),
        )
        .await;

        assert_eq!(pool.connection_count_for_tests().await, 2);

        pool.drain_for_swap("test.multi_drain").await;

        assert_eq!(pool.connection_count_for_tests().await, 0);
        assert_eq!(pool.catalog.read().await.len(), 0);
    }

    /// A pool whose upstream `alpha` owns the returned process.
    #[cfg(unix)]
    async fn pool_with_process() -> (std::sync::Arc<UpstreamPool>, tokio::process::Child) {
        let pool = static_catalog_pool("alpha").await;
        let child = tokio::process::Command::new("sleep")
            .arg("300")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .expect("spawn an upstream process");
        pool.connections
            .write()
            .await
            .get_mut("alpha")
            .expect("connected")
            .runtime
            .pgid = child.id();
        (pool, child)
    }

    #[cfg(unix)]
    async fn assert_exits(mut child: tokio::process::Child) {
        tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("the upstream process is stopped")
            .expect("exit status");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn drain_for_exit_waits_for_a_running_call_only_for_a_moment() {
        let (pool, child) = pool_with_process().await;
        let config = named_test_upstream_config("alpha");
        pool.seed_lazy_upstreams(std::slice::from_ref(&config))
            .await;
        assert!(pool.upstream_config_matches(&config));
        let _running_call = pool.invocation_barrier.read().await;

        let started = std::time::Instant::now();
        pool.drain_for_exit_within(Duration::from_millis(50), Duration::from_secs(60))
            .await;

        assert!(started.elapsed() < Duration::from_secs(10));
        assert_exits(child).await;
        assert_eq!(pool.connection_count_for_tests().await, 0);
        assert!(!pool.upstream_config_matches(&config));
    }

    /// Work that never ends keeps the drain from reaching the connections.
    #[cfg(unix)]
    #[tokio::test]
    async fn drain_for_exit_kills_upstream_processes_at_its_deadline() {
        let (pool, child) = pool_with_process().await;
        let config = named_test_upstream_config("alpha");
        pool.seed_lazy_upstreams(std::slice::from_ref(&config))
            .await;
        pool.lifecycle_tasks.spawn(std::future::pending::<()>());

        tokio::time::timeout(
            Duration::from_secs(5),
            pool.drain_for_exit_within(Duration::from_millis(50), Duration::from_millis(100)),
        )
        .await
        .expect("the drain is bounded");

        assert_exits(child).await;
        assert_eq!(pool.connection_count_for_tests().await, 0);
        assert!(!pool.upstream_config_matches(&config));
    }

    #[tokio::test]
    async fn drain_for_exit_is_repeatable_and_accepts_an_empty_pool() {
        let pool = static_catalog_pool("alpha").await;
        pool.drain_for_exit().await;
        pool.drain_for_exit().await;
        assert_eq!(pool.connection_count_for_tests().await, 0);
        UpstreamPool::new().drain_for_exit().await;
    }

    /// P-H2 + pool-swap semantics: a FRESH pool installed BEFORE the old pool is
    /// drained is immediately accessible — the new pool's upstreams are reachable
    /// even while the old pool is being shut down.
    ///
    /// This exercises the build-first / swap / drain-after pattern introduced by
    /// P-H2 at the `GatewayManager` level, verified here at the pool level by
    /// simulating the swap sequence with two pools and an `Arc<RwLock<_>>` swap
    /// handle (analogous to `GatewayRuntimeHandle`).
    #[tokio::test]
    async fn selective_reconcile_advances_config_fence_before_late_publication() {
        use std::collections::HashSet;

        let pool = UpstreamPool::new();
        let old = named_test_upstream_config("alpha");
        pool.seed_lazy_upstreams(std::slice::from_ref(&old)).await;
        assert!(pool.upstream_config_matches(&old));

        let mut next = old.clone();
        next.url = Some("http://127.0.0.1:9999/mcp".to_string());
        let changed = HashSet::from(["alpha".to_string()]);
        let guards = pool.prepare_lazy_upstream_reconcile(&changed).await;
        let cleanup = pool
            .apply_lazy_upstream_reconcile(std::slice::from_ref(&next), &changed, &guards)
            .await;

        assert!(!pool.upstream_config_matches(&old));
        assert!(pool.upstream_config_matches(&next));
        drop(guards);
        cleanup.finish("test.config_fence").await;
    }

    #[tokio::test]
    async fn selective_reconcile_removes_deleted_config_fence() {
        use std::collections::HashSet;

        let pool = UpstreamPool::new();
        let old = named_test_upstream_config("alpha");
        pool.seed_lazy_upstreams(std::slice::from_ref(&old)).await;
        let changed = HashSet::from(["alpha".to_string()]);
        let guards = pool.prepare_lazy_upstream_reconcile(&changed).await;
        let cleanup = pool
            .apply_lazy_upstream_reconcile(&[], &changed, &guards)
            .await;

        assert!(!pool.upstream_config_matches(&old));
        drop(guards);
        cleanup.finish("test.config_removed").await;
    }

    #[tokio::test]
    async fn fresh_pool_reachable_while_old_pool_drains() {
        use std::sync::Arc;
        use tokio::sync::RwLock;

        // Old pool: has upstream "alpha".
        let old_pool = static_catalog_pool("alpha").await;
        assert_eq!(old_pool.connection_count_for_tests().await, 1);

        // Fresh pool: has upstream "beta" (simulates a reload that changed one upstream).
        let fresh_pool = static_catalog_pool("beta").await;

        // Simulate the swap: install fresh_pool into the shared handle FIRST.
        let handle: Arc<RwLock<Option<Arc<_>>>> =
            Arc::new(RwLock::new(Some(Arc::clone(&fresh_pool))));

        // Fresh pool is immediately reachable after swap.
        let live = handle.read().await.clone().expect("pool is live");
        assert!(live.cached_upstream_summary("beta").await.is_some());
        assert!(live.cached_upstream_summary("alpha").await.is_none());

        // Now drain the old pool (happens after the swap in the real reload path).
        old_pool.drain_for_swap("test.after_swap_drain").await;

        // Fresh pool (beta) is still intact — drain only affected old_pool.
        let live = handle
            .read()
            .await
            .clone()
            .expect("pool still live after drain");
        assert!(live.cached_upstream_summary("beta").await.is_some());
        assert_eq!(live.connection_count_for_tests().await, 1);
    }
}

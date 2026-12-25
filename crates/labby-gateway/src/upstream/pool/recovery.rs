//! Per-upstream recovery and incarnation-fenced tool catalog publication.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use labby_runtime::gateway_config::UpstreamConfig;

use super::super::types::{UpstreamCapability, UpstreamRuntimeOwner};
use super::UpstreamPool;
use super::helpers::cached_upstream_tool;
use super::incarnation::ObservedConnectionCatalogEntry;

/// Outcome of one [`UpstreamPool::restart_upstream`] transaction. By the time
/// it is returned the owned connection has been shut down and the
/// between-stop-and-start hook has run; `reconnect` says whether the
/// replacement connected.
#[derive(Debug)]
pub struct UpstreamRestart<T> {
    /// Output of the between-stop-and-start hook.
    pub between: T,
    /// `Err` when the replacement failed to connect. The old connection is
    /// already gone, so the upstream stays down until a later connect
    /// succeeds; the caller decides how to record and report the failure.
    pub reconnect: anyhow::Result<()>,
}

impl UpstreamPool {
    /// Restart the selected runtime without changing its desired enabled state.
    /// The manager owns the task so a disconnected operator request cannot
    /// interrupt the stop/start transaction.
    ///
    /// `between_stop_and_start` runs after the owned connection has been shut
    /// down and before the replacement connects, while the per-upstream
    /// connect gate is still held. The manager uses it to reap stale runtime
    /// processes from earlier generations: running it after the reconnect
    /// would match the replacement child, and running it before the shutdown
    /// would race the graceful process-group teardown. Its output is returned
    /// unchanged so the caller can report it alongside the restart.
    ///
    /// The stop and hook phases are the transaction. The replacement's connect
    /// result is returned in [`UpstreamRestart::reconnect`] rather than as this
    /// function's error: by then the old connection is already gone and the
    /// hook's output still has to reach the caller. This function fails only
    /// when the transaction cannot run, because the upstream is disabled, its
    /// configuration changed before the connect gate was acquired, or a 429
    /// holds new connects to it.
    pub async fn restart_upstream<C, F>(
        &self,
        config: &UpstreamConfig,
        oauth_subject: Option<&str>,
        owner: Option<&UpstreamRuntimeOwner>,
        between_stop_and_start: C,
    ) -> anyhow::Result<UpstreamRestart<F::Output>>
    where
        C: FnOnce() -> F,
        F: Future,
    {
        anyhow::ensure!(config.enabled, "upstream `{}` is disabled", config.name);
        // A runtime swap may publish a fresh pool before its normal lazy-seed
        // reconciliation has run. Restart remains self-contained in that
        // window instead of failing because the catalog row is absent.
        self.ensure_lazy_upstream_entry(config).await;
        let gate = self.lazy_connect_lock(&config.name).await;
        let guard = gate.lock().await;
        anyhow::ensure!(
            self.lazy_connect_gate_is_current(&config.name, &gate).await,
            "upstream configuration changed before restart"
        );
        // Held after a 429: the replacement could not connect, so keep the
        // connection there is.
        let hold_subject = config.oauth.as_ref().and(oauth_subject).unwrap_or("");
        self.begin_held_connect(&config.name, hold_subject)
            .map_err(anyhow::Error::msg)?;
        if config.oauth.is_some()
            && let Some(subject) = oauth_subject
        {
            self.invalidate_oauth_subject_sessions(&config.name, subject, "upstream.restart")
                .await;
            let between = between_stop_and_start().await;
            let reconnect = self.acquire_subject_peer(config, subject).await.map(drop);
            return Ok(UpstreamRestart { between, reconnect });
        }
        self.begin_subscription_generation(&config.name).await;
        if let Some(connection) = self.remove_connection_binding(&config.name).await {
            connection.shutdown(&config.name, "upstream.restart").await;
        }
        let between = between_stop_and_start().await;
        let reconnect = self.reconnect_upstream(config, oauth_subject, owner).await;
        // The connect attempt is over; callers waiting on the gate can proceed
        // now. The prompt/resource cache refresh is served by the replacement
        // connection and needs no gate, so it runs after the release.
        drop(guard);
        if reconnect.is_ok() {
            self.refresh_capability_caches_after_connect(config).await;
        }
        Ok(UpstreamRestart { between, reconnect })
    }

    /// Leave ERROR, why a restart of CONFIG did not reconnect, as MESSAGE on the
    /// shared connection's `last_error`. A 429 says why the server is down but
    /// is not a circuit-breaker failure.
    pub async fn record_restart_failure(
        &self,
        config: &UpstreamConfig,
        error: &str,
        message: String,
    ) {
        if Self::connect_rate_limit_applies(config, error) {
            let mut catalog = self.catalog_health_write(&config.name).await;
            if let Some(entry) = catalog.get_mut(&config.name) {
                entry.set_last_error_for(UpstreamCapability::Tools, Some(message));
            }
        } else {
            self.record_failure_for(&config.name, UpstreamCapability::Tools, message)
                .await;
        }
    }

    /// Leave why a probe of CONFIG could not connect as its `last_error`, so a
    /// server that was tried and failed is not reported as connected.
    ///
    /// Status only: the circuit breaker counts failed calls and heartbeats, and
    /// a probe that found no connection is neither.
    pub(super) async fn note_failed_connect(&self, config: &UpstreamConfig, error: &anyhow::Error) {
        if !self.upstream_config_matches(config) {
            return;
        }
        let message = labby_runtime::redact::sanitize_error_text(&format!("{error:#}"), 512);
        let mut catalog = self.catalog_health_write(&config.name).await;
        if let Some(entry) = catalog.get_mut(&config.name) {
            entry.set_last_error_for(
                UpstreamCapability::Tools,
                Some(format!("upstream connect failed: {message}")),
            );
        }
    }

    pub(super) async fn lazy_connect_gate_is_current(
        &self,
        upstream: &str,
        gate: &Arc<tokio::sync::Mutex<()>>,
    ) -> bool {
        self.lazy_connect_locks
            .read()
            .await
            .get(upstream)
            .is_some_and(|current| Arc::ptr_eq(current, gate))
    }

    pub(super) async fn publish_observed_tools(
        &self,
        observed: &ObservedConnectionCatalogEntry,
        tools: Vec<rmcp::model::Tool>,
    ) -> bool {
        let name: Arc<str> = Arc::from(observed.upstream());
        let tools = tools
            .into_iter()
            .map(|tool| cached_upstream_tool(tool, &name))
            .collect::<HashMap<_, _>>();
        self.apply_to_observed_entry(observed, |entry| {
            entry.tools = tools;
            super::health::record_success_on_entry(
                observed.upstream(),
                entry,
                UpstreamCapability::Tools,
            );
        })
        .await
        .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::super::testsupport::{StaticCatalogServer, catalog_pool_with_server, test_tool};

    #[tokio::test]
    async fn late_tool_catalog_cannot_overwrite_replacement() {
        let pool = catalog_pool_with_server("server", StaticCatalogServer::default()).await;
        let old = pool
            .observe_connection_catalog_entry("server")
            .await
            .unwrap();
        let replacement = catalog_pool_with_server("server", StaticCatalogServer::default()).await;
        let (connection, entry) = replacement.remove_connection_catalog_entry("server").await;
        pool.install_connection_catalog_entry("server".into(), connection.unwrap(), entry.unwrap())
            .await
            .unwrap();
        let current = pool
            .observe_connection_catalog_entry("server")
            .await
            .unwrap();
        assert!(
            pool.publish_observed_tools(&current, vec![test_tool("current")])
                .await
        );
        assert!(
            !pool
                .publish_observed_tools(&old, vec![test_tool("obsolete")])
                .await
        );
        assert!(pool.observed_entry_is_current(&current).await);
        let tools = pool.healthy_tools_for_upstream("server").await;
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].tool.name.as_ref(), "current");
    }
}

#[cfg(test)]
mod catalog_isolation_tests {
    use super::super::testsupport::catalog_pool_with_server;
    use super::UpstreamPool;
    use rmcp::model::{
        ErrorData, ListPromptsResult, ListResourcesResult, PaginatedRequestParams, Prompt,
        Resource, ServerCapabilities, ServerConfig,
    };
    use rmcp::service::RequestContext;
    use rmcp::{RoleServer, ServerHandler};
    use std::sync::Arc;

    struct ManyCatalogs;
    impl ServerHandler for ManyCatalogs {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(
                ServerCapabilities::builder()
                    .enable_resources()
                    .enable_prompts()
                    .build(),
            )
        }
        async fn list_resources(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> Result<ListResourcesResult, ErrorData> {
            Ok(ListResourcesResult::with_all_items(
                (0..600)
                    .map(|i| Resource::new(format!("test://{i}"), format!("r{i}")))
                    .collect(),
            ))
        }
        async fn list_prompts(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> Result<ListPromptsResult, ErrorData> {
            Ok(ListPromptsResult::with_all_items(
                (0..600)
                    .map(|i| Prompt::new(format!("p{i}"), None::<String>, None))
                    .collect(),
            ))
        }
    }

    async fn two_catalogs() -> Arc<UpstreamPool> {
        let pool = catalog_pool_with_server("alpha", ManyCatalogs).await;
        let second = catalog_pool_with_server("beta", ManyCatalogs).await;
        let (connection, entry) = second.remove_connection_catalog_entry("beta").await;
        pool.install_connection_catalog_entry("beta".into(), connection.unwrap(), entry.unwrap())
            .await
            .unwrap();
        pool.resource_upstreams.write().await.push("beta".into());
        pool
    }

    #[tokio::test]
    async fn fleet_resource_limit_never_poison_other_servers_health_or_counts() {
        let pool = two_catalogs().await;
        let resources = pool.list_upstream_resources_allowed(None).await;
        assert_eq!(resources.len(), 1_000, "merged envelope stays bounded");
        let catalog = pool.catalog.read().await;
        for name in ["alpha", "beta"] {
            let entry = catalog.get(name).unwrap();
            assert_eq!(
                entry.resource_count, 600,
                "{name} retains its complete source count"
            );
            assert_eq!(entry.resource_uris.len(), 600);
            assert!(entry.resource_last_error.is_none());
            assert!(entry.resource_health.is_routable());
        }
    }

    #[tokio::test]
    async fn fleet_prompt_limit_never_poison_other_servers_health_or_counts() {
        let pool = two_catalogs().await;
        let prompts = pool.list_upstream_prompts(&[]).await;
        assert_eq!(prompts.len(), 1_000, "merged envelope stays bounded");
        let catalog = pool.catalog.read().await;
        for name in ["alpha", "beta"] {
            let entry = catalog.get(name).unwrap();
            assert_eq!(
                entry.prompt_count, 600,
                "{name} retains its complete source count"
            );
            assert_eq!(entry.prompt_names.len(), 600);
            assert!(entry.prompt_last_error.is_none());
            assert!(entry.prompt_health.is_routable());
        }
    }
}

#[cfg(test)]
mod gate_release_tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    use super::super::testsupport::test_upstream_config;
    use super::UpstreamPool;

    /// A handshake slow enough for a waiter to arrive before the connection
    /// is installed, a fast tool listing, and slow prompt and resource
    /// listings.
    struct SlowCapabilityResponder {
        handshake_delay: Duration,
        delay: Duration,
    }

    impl Respond for SlowCapabilityResponder {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let body: Value = serde_json::from_slice(&request.body).expect("JSON-RPC request");
            let method = body
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let id = body.get("id").cloned().unwrap_or(Value::Null);
            let reply = |result: Value| {
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            };
            match method {
                "server/discover" => reply(json!({
                    "resultType": "complete",
                    "supportedVersions": ["2026-07-28"],
                    "capabilities": {"tools": {}, "prompts": {}, "resources": {}},
                    "serverInfo": {"name": "gate-release", "version": "1.0.0"},
                    "ttlMs": 0,
                    "cacheScope": "private"
                }))
                .set_delay(self.handshake_delay),
                "tools/list" => reply(json!({"tools": [{
                    "name": "gate_echo",
                    "description": "gate release proof",
                    "inputSchema": {"type": "object"}
                }]})),
                "prompts/list" => reply(json!({"prompts": []})).set_delay(self.delay),
                "resources/list" => reply(json!({"resources": []})).set_delay(self.delay),
                "resources/templates/list" => reply(json!({"resourceTemplates": []})),
                _ => ResponseTemplate::new(202),
            }
        }
    }

    /// A restart holds the upstream's connect gate only through the
    /// reconnect. The prompt/resource cache refresh that follows runs after
    /// the gate is released, so a caller waiting to connect proceeds as soon
    /// as the replacement connection is installed.
    #[tokio::test]
    async fn restart_releases_connect_gate_before_capability_refresh() {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/mcp"))
            .respond_with(SlowCapabilityResponder {
                handshake_delay: Duration::from_millis(300),
                delay: Duration::from_millis(1500),
            })
            .mount(&server)
            .await;
        let mut config = test_upstream_config();
        config.name = "gate-release".into();
        config.url = Some(format!("{}/mcp", server.uri()));
        config.proxy_prompts = true;
        config.proxy_resources = true;
        let pool = Arc::new(UpstreamPool::new());
        pool.seed_lazy_upstreams(std::slice::from_ref(&config))
            .await;

        let restart = tokio::spawn({
            let pool = Arc::clone(&pool);
            let config = config.clone();
            async move {
                pool.restart_upstream(&config, None, None, || async {})
                    .await
            }
        });
        // Wait until the restart owns the gate so the caller below is a
        // genuine waiter rather than the connector.
        let gate = pool.lazy_connect_lock("gate-release").await;
        for _ in 0..200 {
            if gate.try_lock().is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(gate.try_lock().is_err(), "restart must be holding the gate");

        let started = Instant::now();
        pool.ensure_connection_for_upstream(&config, None, None)
            .await
            .expect("connection becomes ready");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the waiter must not sit behind the capability refresh: {:?}",
            started.elapsed()
        );
        let restarted = restart.await.expect("restart task").expect("restart");
        restarted.reconnect.expect("the replacement connects");
    }

    /// While a 429 holds connects, a restart could not bring the upstream
    /// back, so it fails before it stops anything.
    #[tokio::test]
    async fn a_held_restart_keeps_the_live_connection() {
        let pool = super::super::testsupport::catalog_pool_with_server(
            "held-restart",
            super::super::testsupport::StaticCatalogServer::default(),
        )
        .await;
        let mut config = test_upstream_config();
        config.name = "held-restart".into();
        config.url = Some("http://127.0.0.1:1/mcp".into());
        pool.rate_limit_holds
            .record(&config.name, "", "HTTP 429; retry after 40 s");
        let hook_ran = std::sync::atomic::AtomicBool::new(false);

        let error = pool
            .restart_upstream(&config, None, None, || async {
                hook_ran.store(true, std::sync::atomic::Ordering::SeqCst);
            })
            .await
            .expect_err("held");

        assert!(
            super::super::rate_limit::is_rate_limited(&error.to_string()),
            "{error}"
        );
        assert!(!hook_ran.load(std::sync::atomic::Ordering::SeqCst));
        assert!(pool.connections.read().await.contains_key("held-restart"));
        assert_eq!(pool.upstream_tool_last_error("held-restart").await, None);
    }
}

#[cfg(all(test, unix))]
mod process_cleanup_tests {
    use super::super::testsupport::{StaticCatalogServer, catalog_pool_with_server};
    use std::time::Duration;
    use tokio::process::Command;

    #[tokio::test]
    async fn shutdown_reaps_group_members_after_leader_exit() {
        let mut leader = Command::new("sleep")
            .arg("60")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pgid = leader.id().unwrap();
        let mut member = Command::new("sleep")
            .arg("60")
            .process_group(pgid as i32)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        leader.kill().await.unwrap();
        leader.wait().await.unwrap();
        assert!(member.try_wait().unwrap().is_none());
        let pool = catalog_pool_with_server("process", StaticCatalogServer::default()).await;
        let mut connection = pool.remove_connection_binding("process").await.unwrap();
        connection.runtime.pid = Some(pgid);
        connection.runtime.pgid = Some(pgid);
        connection.shutdown("process", "test.leader_exited").await;
        tokio::time::timeout(Duration::from_secs(2), member.wait())
            .await
            .expect("remaining group member must exit after graceful shutdown")
            .unwrap();
    }

    #[tokio::test]
    async fn cancelled_shutdown_keeps_process_group_cleanup_owner() {
        use std::process::Stdio;
        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut member = Command::new("sh")
            .args(["-c", "trap '' TERM; echo ready; exec sleep 60"])
            .stdout(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pgid = member.id().unwrap();
        let mut output = BufReader::new(member.stdout.take().unwrap()).lines();
        assert_eq!(output.next_line().await.unwrap().as_deref(), Some("ready"));
        let pool = catalog_pool_with_server("cancel", StaticCatalogServer::default()).await;
        let mut connection = pool.remove_connection_binding("cancel").await.unwrap();
        connection.runtime.pid = Some(pgid);
        connection.runtime.pgid = Some(pgid);
        // Closing this already-live local session reaches the graceful TERM
        // delay. The member ignores TERM, so only cancellation Drop can reap it.
        let result = tokio::time::timeout(
            Duration::from_millis(50),
            connection.shutdown("cancel", "test.cancel_shutdown"),
        )
        .await;
        assert!(
            result.is_err(),
            "shutdown remains in its graceful cleanup window"
        );
        tokio::time::timeout(Duration::from_secs(2), member.wait())
            .await
            .expect("cancelling shutdown must still SIGKILL the owned group")
            .unwrap();
    }
}

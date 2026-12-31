//! Discovery of raw tools at a cold start.

use std::sync::Arc;

use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use labby_runtime::catalog_notify::SOURCE_GATEWAY_TOOL_DISCOVERY;
use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};

use super::GatewayManager;
use super::code_mode_checks::UpstreamCheck;
use crate::gateway::types::GatewayCatalogDiff;
use crate::upstream::pool::{CatalogKnowledge, UpstreamPool, upstream_discovery_concurrency};

fn shared_upstreams(config: &GatewayConfig) -> impl Iterator<Item = &UpstreamConfig> {
    config
        .upstream
        .iter()
        .filter(|upstream| upstream.enabled && upstream.oauth.is_none())
}

impl GatewayManager {
    /// Start to load the raw tools without waiting for them, when a gateway
    /// starts with Code Mode off. Clients keep the tool names they were given
    /// before a restart, so a call may come before any listing.
    pub async fn start_raw_tool_discovery(&self) {
        let config = self.current_config().await;
        if config.code_mode.enabled {
            return;
        }
        if let Some(pool) = self.current_pool().await {
            let first_contacts = self.start_first_contacts(&pool, &config).await;
            self.announce_late_tools(first_contacts);
        }
    }

    /// Contact enabled upstreams whose tools are not known yet, so that the
    /// first `tools/list` names them without some other request going first.
    ///
    /// The wait is bounded by the configured MCP warm-up budget and applies
    /// only to upstreams that have not been contacted before: one that failed
    /// is retried in the background, after its cooldown. A connect outlives the
    /// budget; its tools are then announced as a catalog change. OAuth upstreams stay on the
    /// caller-subject path.
    pub async fn ensure_tool_upstreams_ready(&self, pool: &Arc<UpstreamPool>) {
        let config = self.current_config().await;
        let budget = super::super::runtime::mcp_runtime_warm_timeout(&config);
        let deadline = tokio::time::Instant::now() + budget;
        let mut first_contacts = self.start_first_contacts(pool, &config).await;
        while !first_contacts.is_empty() {
            match tokio::time::timeout_at(deadline, first_contacts.next()).await {
                Ok(Some(Err(failure))) => tracing::warn!(
                    surface = "dispatch", service = "gateway",
                    action = "tools.discovery", upstream = %failure.upstream,
                    error = %failure.message, "tool upstream discovery failed"
                ),
                Ok(_) => {}
                Err(_) => {
                    tracing::warn!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "tools.discovery",
                        timeout_ms = budget.as_millis(),
                        unfinished = first_contacts.len(),
                        "tool discovery deadline reached; returning current catalog"
                    );
                    self.announce_late_tools(first_contacts);
                    break;
                }
            }
        }
    }

    /// Check each shared upstream without usable tools, unless it failed a
    /// moment ago, and return the checks of those never contacted before.
    async fn start_first_contacts(
        &self,
        pool: &Arc<UpstreamPool>,
        config: &GatewayConfig,
    ) -> FuturesUnordered<UpstreamCheck> {
        let connects = Arc::new(tokio::sync::Semaphore::new(upstream_discovery_concurrency(
            config.gateway.upstream_discovery_concurrency,
        )));
        let first_contacts = FuturesUnordered::new();
        for upstream in shared_upstreams(config) {
            let knowledge = pool.catalog_knowledge(upstream, None).await;
            if matches!(
                knowledge,
                CatalogKnowledge::Serving | CatalogKnowledge::CoolingDown
            ) {
                continue;
            }
            let (check, _) = self.code_mode_upstream_checks.start(
                pool,
                upstream,
                None,
                None,
                Some(Arc::clone(&connects)),
            );
            if knowledge == CatalogKnowledge::Unknown {
                first_contacts.push(check);
            }
        }
        first_contacts
    }

    fn announce_changed_tools(&self) {
        self.notify_catalog_changes(
            &GatewayCatalogDiff {
                tools_changed: true,
                ..GatewayCatalogDiff::default()
            },
            SOURCE_GATEWAY_TOOL_DISCOVERY,
        );
    }

    /// Clients list tools once and again only after a change, so say when an
    /// upstream that missed the listing has answered.
    fn announce_late_tools(&self, mut first_contacts: FuturesUnordered<UpstreamCheck>) {
        let manager = self.clone();
        drop(tokio::spawn(async move {
            while let Some(outcome) = first_contacts.next().await {
                if outcome.is_ok() {
                    manager.announce_changed_tools();
                }
            }
        }));
    }
}

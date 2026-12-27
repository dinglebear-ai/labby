//! Bounded cold-start discovery for the raw tool listing.

use std::sync::Arc;

use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use labby_runtime::catalog_notify::SOURCE_GATEWAY_TOOL_DISCOVERY;

use super::GatewayManager;
use super::code_mode_checks::UpstreamCheck;
use crate::gateway::types::GatewayCatalogDiff;
use crate::upstream::pool::{CatalogKnowledge, UpstreamPool, upstream_discovery_concurrency};

impl GatewayManager {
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
        let connects = Arc::new(tokio::sync::Semaphore::new(upstream_discovery_concurrency(
            config.gateway.upstream_discovery_concurrency,
        )));
        let mut first_contacts = FuturesUnordered::new();
        for upstream in config
            .upstream
            .iter()
            .filter(|upstream| upstream.enabled && upstream.oauth.is_none())
        {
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

    /// Clients list tools once and again only after a change, so say when an
    /// upstream that missed the listing has answered.
    fn announce_late_tools(&self, mut first_contacts: FuturesUnordered<UpstreamCheck>) {
        let manager = self.clone();
        drop(tokio::spawn(async move {
            while let Some(outcome) = first_contacts.next().await {
                if outcome.is_ok() {
                    manager.notify_catalog_changes(
                        &GatewayCatalogDiff {
                            tools_changed: true,
                            ..GatewayCatalogDiff::default()
                        },
                        SOURCE_GATEWAY_TOOL_DISCOVERY,
                    );
                }
            }
        }));
    }
}

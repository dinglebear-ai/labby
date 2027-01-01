//! Discovery of raw tools: cold start, and tools that changed since.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use labby_runtime::catalog_notify::SOURCE_GATEWAY_TOOL_DISCOVERY;
use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};
use tokio::sync::Semaphore;

use super::GatewayManager;
use super::code_mode_checks::UpstreamCheck;
use crate::gateway::types::GatewayCatalogDiff;
use crate::upstream::pool::{CatalogKnowledge, UpstreamPool, upstream_discovery_concurrency};

/// How long a listing waits for upstreams whose tools it already has. A prompt
/// answer is still used; a later one is announced.
const RECHECK_WAIT: Duration = Duration::from_millis(250);

fn shared_upstreams(config: &GatewayConfig) -> impl Iterator<Item = &UpstreamConfig> {
    config
        .upstream
        .iter()
        .filter(|upstream| upstream.enabled && upstream.oauth.is_none())
}

fn connect_permits(config: &GatewayConfig) -> Arc<Semaphore> {
    Arc::new(Semaphore::new(upstream_discovery_concurrency(
        config.gateway.upstream_discovery_concurrency,
    )))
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
    /// first `tools/list` names them without some other request going first,
    /// and ask the others whether their tools changed.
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
        self.recheck_raw_tools(pool, None).await;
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
    /// moment ago, and return the checks of those never contacted before. The
    /// tools of the others are announced when they are back.
    async fn start_first_contacts(
        &self,
        pool: &Arc<UpstreamPool>,
        config: &GatewayConfig,
    ) -> FuturesUnordered<UpstreamCheck> {
        let connects = connect_permits(config);
        let first_contacts = FuturesUnordered::new();
        let retries = FuturesUnordered::new();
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
            } else {
                retries.push(check);
            }
        }
        if !retries.is_empty() {
            self.announce_late_tools(retries);
        }
        first_contacts
    }

    /// Ask the upstreams in ALLOWED that have tools for their current ones, as
    /// each Code Mode run does: a server may have been replaced by another
    /// version, and nothing else tells. The catalog keeps the old tools until
    /// an upstream answers.
    pub async fn recheck_raw_tools(
        &self,
        pool: &Arc<UpstreamPool>,
        allowed: Option<&BTreeSet<String>>,
    ) {
        let config = self.current_config().await;
        // A check connects again where the connection is gone.
        let connects = connect_permits(&config);
        let mut rechecks = FuturesUnordered::new();
        for upstream in shared_upstreams(&config) {
            if allowed.is_some_and(|allowed| !allowed.contains(&upstream.name))
                || pool.catalog_knowledge(upstream, None).await != CatalogKnowledge::Serving
            {
                continue;
            }
            let before = tool_contracts(pool, &upstream.name).await;
            let (check, _) = self.code_mode_upstream_checks.start(
                pool,
                upstream,
                None,
                None,
                Some(Arc::clone(&connects)),
            );
            let pool = Arc::clone(pool);
            let name = upstream.name.clone();
            rechecks.push(async move {
                check.await.is_ok() && tool_contracts(&pool, &name).await != before
            });
        }
        if rechecks.is_empty() {
            return;
        }
        let manager = self.clone();
        let announced = tokio::spawn(async move {
            while let Some(changed) = rechecks.next().await {
                if changed {
                    manager.announce_changed_tools();
                }
            }
        });
        drop(tokio::time::timeout(RECHECK_WAIT, announced).await);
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

/// What a client has to know to call the tools of `upstream`, and what decides
/// who is listed them: the annotations, the `ui` metadata and, while they are on,
/// the labels. Not their texts:
/// a server that writes the time into them would have every listing announce a
/// change, and so lead to the next listing.
async fn tool_contracts(pool: &UpstreamPool, upstream: &str) -> Vec<impl PartialEq + use<>> {
    let labels = crate::labels::LabelRules::current().is_some();
    let tools = pool.healthy_tools_for_upstream(upstream).await;
    tools
        .into_iter()
        .map(|tool| {
            let tool = tool.tool;
            let labels = labels.then(|| crate::labels::tool_claims(&tool));
            let annotations = tool.annotations.map(|mut annotations| {
                annotations.title = None;
                annotations.extra.clear();
                annotations
            });
            let ui = tool.meta.and_then(|meta| meta.get("ui").cloned());
            (
                tool.name,
                tool.input_schema,
                tool.output_schema,
                annotations,
                ui,
                labels,
            )
        })
        .collect()
}

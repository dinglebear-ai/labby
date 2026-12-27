use futures::StreamExt;
use futures::future::join_all;

use crate::mcp::catalog::{CatalogChangeSet, ToolCatalogSnapshot};
use crate::mcp::peers::{PeerRegistry, RegisteredPeer};

/// Close the publication gap between a completed `tools/list` and a later
/// subscription registration.
///
/// A catalog trigger can be fully processed while no subscription exists. Once
/// the sink is registered, compare the live contract with the last complete
/// contract this session actually received and send one catch-up signal when
/// they differ. Races with the normal fanout may produce a harmless duplicate;
/// they must never lose the only signal that tells the client to relist.
pub(crate) async fn catch_up_tool_contract(peers: &PeerRegistry, registration_id: u64) {
    let Some(registered) = crate::mcp::peers::current_peers(peers)
        .await
        .into_iter()
        .find(|peer| peer.registration_id == registration_id)
    else {
        return;
    };
    if !registered.target.wants_tool_list_changed() {
        return;
    }

    let published = registered.last_contract.clone();
    let current = registered.contract.visible_contract().await;
    if published.as_ref() == Some(&current) {
        return;
    }

    let timeout = crate::config::resolved_catalog_notification_timeout();
    let delivered = tokio::time::timeout(timeout, registered.target.notify_tool_list_changed())
        .await
        .is_ok_and(|result| result.is_ok());

    let mut guard = peers.write().await;
    let Some(index) = guard
        .iter()
        .position(|peer| peer.registration_id == registration_id)
    else {
        return;
    };
    if !delivered {
        guard.remove(index).target.cancel_subscription();
        tracing::warn!(
            surface = "mcp",
            service = "peers",
            action = "peer.disconnect",
            phase = "tools.catchup",
            timeout_ms = timeout.as_millis(),
            "tool-contract catch-up notification failed; pruning stale session"
        );
        return;
    }

    // Do not overwrite a newer contract published concurrently by normal
    // fanout. The notification itself is content-free, so either delivery
    // causes the client to relist the current contract.
    if guard[index].last_contract == published {
        guard[index].last_contract = Some(current);
    }
    tracing::info!(
        surface = "mcp",
        service = "peers",
        action = "catalog.notify.catchup",
        phase = "subscription.catchup",
        had_complete_baseline = published.is_some(),
        "notified newly subscribed MCP peer about an unpublished tool contract"
    );
}

#[cfg(feature = "gateway")]
use crate::dispatch::gateway::types::GatewayCatalogDiff;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CatalogNotificationChanges {
    pub(crate) tools_changed: bool,
    pub(crate) resources_changed: bool,
    pub(crate) prompts_changed: bool,
    resource_upstreams: Option<std::sync::Arc<std::collections::BTreeSet<String>>>,
    prompt_upstreams: Option<std::sync::Arc<std::collections::BTreeSet<String>>>,
    /// The resource change is only to Labby's own `skill://` manifests, so it
    /// reaches only peers whose route exposes skills.
    resources_skills_only: bool,
}

impl CatalogNotificationChanges {
    pub(crate) const fn new(
        tools_changed: bool,
        resources_changed: bool,
        prompts_changed: bool,
    ) -> Self {
        Self {
            tools_changed,
            resources_changed,
            prompts_changed,
            resource_upstreams: None,
            prompt_upstreams: None,
            resources_skills_only: false,
        }
    }

    /// A change to Labby's own skill manifests in `resources/list`.
    pub(crate) const fn skills_resources() -> Self {
        let mut changes = Self::new(false, true, false);
        changes.resources_skills_only = true;
        changes
    }

    pub(crate) fn for_upstream(mut self, upstream: impl Into<String>) -> Self {
        let upstream = upstream.into();
        if self.resources_changed {
            self.resource_upstreams = Some(std::sync::Arc::new(
                std::iter::once(upstream.clone()).collect(),
            ));
        }
        if self.prompts_changed {
            self.prompt_upstreams = Some(std::sync::Arc::new(std::iter::once(upstream).collect()));
        }
        self
    }

    pub(crate) const fn any(&self) -> bool {
        self.tools_changed || self.resources_changed || self.prompts_changed
    }

    /// Union of two triggers. Coalescing must never drop a kind because a
    /// later trigger in the batch only moved a different one.
    pub(crate) fn merged_with(self, other: Self) -> Self {
        let resources_changed = self.resources_changed || other.resources_changed;
        let prompts_changed = self.prompts_changed || other.prompts_changed;
        Self {
            tools_changed: self.tools_changed || other.tools_changed,
            resources_changed,
            prompts_changed,
            resource_upstreams: merge_changed_upstream_scopes(
                self.resources_changed.then_some(self.resource_upstreams),
                other.resources_changed.then_some(other.resource_upstreams),
            ),
            prompt_upstreams: merge_changed_upstream_scopes(
                self.prompts_changed.then_some(self.prompt_upstreams),
                other.prompts_changed.then_some(other.prompt_upstreams),
            ),
            // Narrow only while every active resource trigger is skills-only;
            // any other resource change is visible beyond skills.
            resources_skills_only: resources_changed
                && (!self.resources_changed || self.resources_skills_only)
                && (!other.resources_changed || other.resources_skills_only),
        }
    }

    fn resource_visible_to(&self, registered: &RegisteredPeer) -> bool {
        if self.resources_skills_only {
            return registered.contract.route_scope.exposes_skills();
        }
        self.resource_upstreams.as_ref().is_none_or(|upstreams| {
            upstreams
                .iter()
                .any(|upstream| registered.contract.route_scope.allows_upstream(upstream))
        })
    }

    fn prompt_visible_to(&self, registered: &RegisteredPeer) -> bool {
        self.prompt_upstreams.as_ref().is_none_or(|upstreams| {
            upstreams
                .iter()
                .any(|upstream| registered.contract.route_scope.allows_upstream(upstream))
        })
    }
}

fn merge_changed_upstream_scopes(
    left: Option<Option<std::sync::Arc<std::collections::BTreeSet<String>>>>,
    right: Option<Option<std::sync::Arc<std::collections::BTreeSet<String>>>>,
) -> Option<std::sync::Arc<std::collections::BTreeSet<String>>> {
    match (left, right) {
        (Some(Some(mut left)), Some(Some(right))) => {
            std::sync::Arc::make_mut(&mut left).extend(right.iter().cloned());
            Some(left)
        }
        // An active global signal dominates an active scoped signal.
        (Some(None), _) | (_, Some(None)) => None,
        // An inactive kind contributes no scope and must not widen the active
        // event from the other side.
        (Some(Some(scope)), None) | (None, Some(Some(scope))) => Some(scope),
        (None, None) => None,
    }
}

impl From<CatalogChangeSet> for CatalogNotificationChanges {
    fn from(changes: CatalogChangeSet) -> Self {
        Self::new(
            changes.tools_changed,
            changes.resources_changed,
            changes.prompts_changed,
        )
    }
}

#[cfg(feature = "gateway")]
impl From<&GatewayCatalogDiff> for CatalogNotificationChanges {
    fn from(diff: &GatewayCatalogDiff) -> Self {
        Self::new(
            diff.tools_changed,
            diff.resources_changed,
            diff.prompts_changed,
        )
    }
}

/// Fan a catalog change out to every connected peer.
///
/// `source` attributes the emission to a call site (see
/// `labby_runtime::catalog_notify`); it is the field that makes notification
/// churn diagnosable, so callers must pass a real label rather than a
/// convenient constant.
///
/// This is the single choke point every emitter funnels through, which is why
/// churn is recorded here and nowhere else — recording per emitter would count
/// a diff once per peer.
pub(crate) async fn notify_catalog_peers(
    peers: &PeerRegistry,
    changes: CatalogNotificationChanges,
    source: &'static str,
) {
    if !changes.any() {
        return;
    }

    let peer_snapshot = crate::mcp::peers::current_peers(peers).await;
    let peer_count = peer_snapshot.len();
    for registered in &peer_snapshot {
        tracing::debug!(
            surface = "mcp",
            service = "peers",
            action = "catalog.notify.peer_capabilities",
            subsystem = "mcp_server",
            source,
            registration_id = registered.registration_id,
            accepts_tools_list_changed = registered.target.wants_tool_list_changed(),
            accepts_resources_list_changed = registered.target.wants_resource_list_changed(),
            accepts_prompts_list_changed = registered.target.wants_prompt_list_changed(),
            requested_tools_changed = changes.tools_changed,
            requested_resources_changed = changes.resources_changed,
            requested_prompts_changed = changes.prompts_changed,
            "evaluated MCP peer catalog notification capabilities"
        );
    }
    let evaluated = evaluate_peers(peer_snapshot, changes.clone()).await;
    let peers_notified = evaluated
        .iter()
        .filter(|evaluated| evaluated.changes.any())
        .count();
    // Nothing to say to anyone: the trigger did not move any peer's visible
    // contract. This is the healthy outcome for raw upstream churn under Code
    // Mode, and it must not count as a notification.
    if peers_notified == 0 {
        tracing::debug!(
            surface = "mcp",
            service = "peers",
            action = "catalog.notify.skipped",
            subsystem = "mcp_server",
            source,
            peer_count,
            "catalog change moved no peer's visible contract; nothing broadcast"
        );
        return;
    }
    let churn = crate::mcp::catalog_churn::record_notification();
    // `during_tool_call` is the field to reach for first when a client reports
    // "the tool disappeared mid-turn": a notification emitted while a call is
    // open invalidates the binding that call is using.
    let during_tool_call = churn.in_flight_tool_calls > 0;
    tracing::info!(
        surface = "mcp",
        service = "peers",
        action = "catalog.notify",
        subsystem = "mcp_server",
        phase = "catalog.notify",
        source,
        peer_count,
        peers_notified,
        peers_skipped = peer_count.saturating_sub(peers_notified),
        tools_changed = changes.tools_changed,
        resources_changed = changes.resources_changed,
        prompts_changed = changes.prompts_changed,
        notify_total = churn.total,
        since_last_ms = churn.since_last_ms,
        window_count = churn.window_count,
        window_secs = churn.window_secs,
        in_flight_tool_calls = churn.in_flight_tool_calls,
        during_tool_call,
        "notifying MCP peers about catalog change"
    );
    if churn.is_churning() {
        tracing::warn!(
            surface = "mcp",
            service = "peers",
            action = "catalog.notify.churn",
            subsystem = "mcp_server",
            phase = "catalog.notify",
            source,
            peer_count,
            peers_notified,
            notify_total = churn.total,
            since_last_ms = churn.since_last_ms,
            window_count = churn.window_count,
            window_secs = churn.window_secs,
            threshold = churn.threshold,
            in_flight_tool_calls = churn.in_flight_tool_calls,
            during_tool_call,
            "catalog notification churn: clients are rebuilding their tool bindings repeatedly"
        );
    }

    let notification_timeout = crate::config::resolved_catalog_notification_timeout();
    let notify_futures = evaluated.iter().enumerate().map(|(peer_index, evaluated)| {
        let target = evaluated.registered.target.clone();
        let registration_id = evaluated.registered.registration_id;
        let changes = evaluated.changes.clone();
        async move {
            let result = tokio::time::timeout(notification_timeout, async {
                if changes.tools_changed && target.notify_tool_list_changed().await.is_err() {
                    tracing::warn!(
                        surface = "mcp",
                        service = "peers",
                        action = "peer.disconnect",
                        source,
                        registration_id,
                        peer_index,
                        phase = "tools",
                        tools_changed = changes.tools_changed,
                        resources_changed = changes.resources_changed,
                        prompts_changed = changes.prompts_changed,
                        "failed to notify peer about catalog change; pruning stale session"
                    );
                    return false;
                }
                if changes.resources_changed && target.notify_resource_list_changed().await.is_err()
                {
                    tracing::warn!(
                        surface = "mcp",
                        service = "peers",
                        action = "peer.disconnect",
                        source,
                        registration_id,
                        peer_index,
                        phase = "resources",
                        tools_changed = changes.tools_changed,
                        resources_changed = changes.resources_changed,
                        prompts_changed = changes.prompts_changed,
                        "failed to notify peer about catalog change; pruning stale session"
                    );
                    return false;
                }
                if changes.prompts_changed && target.notify_prompt_list_changed().await.is_err() {
                    tracing::warn!(
                        surface = "mcp",
                        service = "peers",
                        action = "peer.disconnect",
                        source,
                        registration_id,
                        peer_index,
                        phase = "prompts",
                        tools_changed = changes.tools_changed,
                        resources_changed = changes.resources_changed,
                        prompts_changed = changes.prompts_changed,
                        "failed to notify peer about catalog change; pruning stale session"
                    );
                    return false;
                }
                tracing::info!(
                    surface = "mcp",
                    service = "peers",
                    action = "catalog.notify.peer",
                    source,
                    registration_id,
                    peer_index,
                    tools_changed = changes.tools_changed,
                    resources_changed = changes.resources_changed,
                    prompts_changed = changes.prompts_changed,
                    "catalog change delivered to MCP peer"
                );
                true
            })
            .await;

            match result {
                Ok(alive) => alive,
                Err(_elapsed) => {
                    tracing::warn!(
                        surface = "mcp",
                        service = "peers",
                        action = "peer.disconnect",
                        source,
                        registration_id,
                        peer_index,
                        timeout_ms = notification_timeout.as_millis(),
                        tools_changed = changes.tools_changed,
                        resources_changed = changes.resources_changed,
                        prompts_changed = changes.prompts_changed,
                        "peer notification timed out; pruning stale session"
                    );
                    false
                }
            }
        }
    });

    let results = join_all(notify_futures).await;
    // A peer that was successfully told about its new contract has now been
    // told; record that so the next fanout diffs against what it actually
    // received. A peer that failed is being pruned, so its bookkeeping is moot.
    let outcomes: Vec<_> = evaluated.into_iter().zip(results).collect();

    let mut guard = peers.write().await;
    let mut pruned = 0;
    for (evaluated, ok) in &outcomes {
        if !ok {
            continue;
        }
        let registration_id = evaluated.registered.registration_id;
        if let Some(index) = guard
            .iter()
            .position(|current| current.registration_id == registration_id)
        {
            publish_contract_if_baseline_matches(
                &mut guard[index].last_contract,
                &evaluated.registered.last_contract,
                evaluated.next_contract.as_ref(),
            );
        }
    }
    for (evaluated, ok) in outcomes {
        if ok {
            continue;
        }
        if let Some(index) = guard
            .iter()
            .position(|current| current.registration_id == evaluated.registered.registration_id)
        {
            guard.remove(index).target.cancel_subscription();
            pruned += 1;
        }
    }
    tracing::info!(
        surface = "mcp",
        service = "peers",
        action = "peer.gc",
        pruned_count = pruned,
        active_count = guard.len(),
        "MCP peer catalog-change notification complete"
    );
}

/// Replay recent resource updates to one newly registered subscription.
///
/// rmcp emits `subscriptions/acknowledged` before invoking Labby's `listen`
/// handler. The upstream notifier journals resource updates before fanout, so
/// this replay closes the acknowledgement-to-registration gap for edge events.
pub(crate) async fn catch_up_resource_updates(peers: &PeerRegistry, registered: &RegisteredPeer) {
    let updates = peers.recent_resource_updates_for(registered).await;
    if updates.is_empty() {
        return;
    }
    let notification_timeout = crate::config::resolved_catalog_notification_timeout();
    let replay = async {
        for (_upstream, uri) in &updates {
            if registered
                .target
                .notify_resource_updated(uri)
                .await
                .is_err()
            {
                return false;
            }
        }
        true
    };
    // Bound the complete catch-up, not each individual event, so even a full
    // journal cannot multiply the configured notification timeout.
    let ok = tokio::time::timeout(notification_timeout, replay)
        .await
        .unwrap_or(false);
    if ok {
        tracing::debug!(
            surface = "mcp",
            service = "peers",
            action = "resource.notify.catchup",
            registration_id = registered.registration_id,
            update_count = updates.len(),
            "replayed recent resource updates to newly registered subscription"
        );
        return;
    }
    registered.target.cancel_subscription();
    peers
        .write()
        .await
        .retain(|peer| peer.registration_id != registered.registration_id);
}

/// Forward one normalized resource update to subscriptions that accepted the
/// exact URI and whose protected route exposes the owning upstream.
pub(crate) async fn notify_resource_update_peers(peers: &PeerRegistry, upstream: &str, uri: &str) {
    let deliveries = crate::mcp::peers::current_peers(peers)
        .await
        .iter()
        .filter(|registered| {
            registered.contract.route_scope.allows_upstream(upstream)
                && registered.target.wants_resource_update(uri)
        })
        .map(|registered| (registered.registration_id, registered.target.clone()))
        .collect::<Vec<_>>();
    let notification_timeout = crate::config::resolved_catalog_notification_timeout();
    let outcomes = join_all(
        deliveries
            .into_iter()
            .map(|(registration_id, target)| async move {
                let ok =
                    tokio::time::timeout(notification_timeout, target.notify_resource_updated(uri))
                        .await
                        .is_ok_and(|result| result.is_ok());
                if !ok {
                    target.cancel_subscription();
                }
                (registration_id, ok)
            }),
    )
    .await;

    if outcomes.iter().all(|(_, ok)| *ok) {
        return;
    }
    let failed = outcomes
        .into_iter()
        .filter_map(|(registration_id, ok)| (!ok).then_some(registration_id))
        .collect::<std::collections::HashSet<_>>();
    peers
        .write()
        .await
        .retain(|registered| !failed.contains(&registered.registration_id));
}

/// One peer's evaluated outcome for a single fanout: what it will be told, and
/// the contract to remember if that succeeds.
#[derive(Clone)]
struct EvaluatedPeer {
    registered: RegisteredPeer,
    changes: CatalogNotificationChanges,
    /// Freshly computed contract, present only when tools were re-evaluated.
    next_contract: Option<ToolCatalogSnapshot>,
}

fn publish_contract_if_baseline_matches(
    current: &mut Option<ToolCatalogSnapshot>,
    evaluated_baseline: &Option<ToolCatalogSnapshot>,
    next: Option<&ToolCatalogSnapshot>,
) -> bool {
    let Some(next) = next else {
        return false;
    };
    // Catch-up or another fanout may have published a newer baseline while
    // this notification was in flight. Advance only from the exact baseline
    // this evaluation observed; never regress to a stale contract.
    if current != evaluated_baseline {
        return false;
    }
    *current = Some(next.clone());
    true
}

/// Re-derive each peer's visible contract and decide what that peer is owed.
///
/// `changes.tools_changed` arrives as a *hint* — "something happened that could
/// move a tool list" — not a verdict. The verdict is per peer, because two
/// sessions can see different contracts from the same gateway state (see
/// `peer_contract.rs`). Named upstream resource and prompt signals are filtered
/// through the same route scope; global reconcile signals remain conservative.
///
/// Contracts are computed off the registry lock: `visible_contract()` takes
/// gateway config and pool locks, and holding the peer registry across that
/// would serialize notification against session registration for no benefit.
async fn evaluate_peers(
    peer_snapshot: Vec<RegisteredPeer>,
    changes: CatalogNotificationChanges,
) -> Vec<EvaluatedPeer> {
    let timeout = crate::config::resolved_catalog_notification_timeout();
    let changes = &changes;
    let mut groups: Vec<Vec<RegisteredPeer>> = Vec::new();
    for peer in peer_snapshot {
        if let Some(group) = groups
            .iter_mut()
            .find(|group| group[0].contract.same_inputs(&peer.contract))
        {
            group.push(peer);
        } else {
            groups.push(vec![peer]);
        }
    }
    futures::stream::iter(groups)
        .map(|group| async move {
            let observed = if changes.tools_changed
                && group
                    .iter()
                    .any(|peer| peer.target.wants_tool_list_changed())
            {
                tokio::time::timeout(timeout, group[0].contract.visible_contract())
                    .await
                    .ok()
            } else {
                None
            };
            group.into_iter().map(move |registered| {
                let wants_tools =
                    changes.tools_changed && registered.target.wants_tool_list_changed();
                let next_contract = if wants_tools { observed.clone() } else { None };
                // An unobserved contract must not suppress a real change.
                let tools_changed = wants_tools
                    && next_contract.as_ref().is_none_or(|next| {
                        registered
                            .last_contract
                            .as_ref()
                            .is_none_or(|published| next != published)
                    });
                let resources_changed = changes.resources_changed
                    && changes.resource_visible_to(&registered)
                    && registered.target.wants_resource_list_changed();
                let prompts_changed = changes.prompts_changed
                    && changes.prompt_visible_to(&registered)
                    && registered.target.wants_prompt_list_changed();
                EvaluatedPeer {
                    registered,
                    changes: CatalogNotificationChanges::new(
                        tools_changed,
                        resources_changed,
                        prompts_changed,
                    ),
                    next_contract,
                }
            })
        })
        .buffered(8)
        .flat_map(futures::stream::iter)
        .collect()
        .await
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, MutexGuard};
    use std::time::Duration;

    use rmcp::service::{MaybeSendFuture, NotificationContext};
    use rmcp::{ClientHandler, RoleClient, ServerHandler, ServiceExt};
    use tokio::sync::Notify;

    use super::{
        CatalogNotificationChanges, catch_up_resource_updates, notify_catalog_peers,
        publish_contract_if_baseline_matches,
    };
    use crate::mcp::catalog::CatalogChangeSet;
    use crate::mcp::catalog_churn::InFlightToolCall;
    use crate::mcp::catalog_coalesce::{reset_for_test, schedule_catalog_notification};
    use crate::mcp::peers::{PeerRegistry, RegisteredPeer, prune_closed_peers};

    fn serial_catalog() -> MutexGuard<'static, ()> {
        crate::test_support::CATALOG_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[tokio::test]
    async fn resource_only_subscription_skips_tool_contract_rebuild() {
        let _catalog_lock = serial_catalog();
        use rmcp::ClientServiceExt as _;
        #[derive(Clone)]
        struct SubscriptionServer(PeerRegistry);
        impl ServerHandler for SubscriptionServer {
            fn get_info(&self) -> rmcp::model::ServerConfig {
                rmcp::model::ServerConfig::new(
                    rmcp::model::ServerCapabilities::builder()
                        .enable_tools()
                        .enable_tool_list_changed()
                        .enable_resources()
                        .enable_resources_list_changed()
                        .build(),
                )
                .with_protocol_version(rmcp::model::ProtocolVersion::V_2026_07_28)
            }
            fn accepted_subscription_filter(
                &self,
                requested: &rmcp::model::SubscriptionFilter,
            ) -> Option<rmcp::model::SubscriptionFilter> {
                Some(requested.clone())
            }
            async fn listen(
                &self,
                context: rmcp::service::SubscriptionContext,
            ) -> Result<(), rmcp::ErrorData> {
                let peer = RegisteredPeer::stale_for_test(context.request_context().peer.clone());
                self.0.write().await.push(RegisteredPeer::from_subscription(
                    context.sink().clone(),
                    context.request_context().ct.clone(),
                    None,
                    peer.contract,
                    None,
                ));
                context.cancelled().await;
                Ok(())
            }
        }
        let peers: PeerRegistry = Default::default();
        let server = SubscriptionServer(Arc::clone(&peers));
        let (left, right) = tokio::io::duplex(65536);
        let task = tokio::spawn(async move { server.serve(left).await.unwrap().waiting().await });
        let client = ()
            .serve_with_lifecycle(
                right,
                rmcp::service::ClientLifecycleMode::Discover {
                    preferred_versions: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
                },
            )
            .await
            .unwrap();
        let mut subscription = client
            .peer()
            .listen(
                rmcp::model::SubscriptionFilter::builder()
                    .resources_list_changed()
                    .build(),
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            while peers.read().await.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let snapshot = peers.read().await.clone();
        let evaluated =
            super::evaluate_peers(snapshot, CatalogNotificationChanges::new(true, true, false))
                .await;
        assert!(
            evaluated[0].next_contract.is_none(),
            "resource-only subscriber must not rebuild the tool contract"
        );
        assert!(evaluated[0].changes.resources_changed);
        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::new(true, true, false),
            labby_runtime::catalog_notify::SOURCE_MCP_CALL_UPSTREAM,
        )
        .await;
        assert!(
            tokio::time::timeout(Duration::from_secs(1), subscription.next())
                .await
                .unwrap()
                .unwrap()
                .is_some()
        );
        client.cancel().await.unwrap();
        task.abort();
    }

    #[test]
    fn stale_fanout_cannot_overwrite_a_newer_catchup_baseline() {
        let contract = |name: &str| {
            crate::mcp::catalog::ToolCatalogSnapshot::from_names(
                std::iter::once(name.to_string()).collect(),
            )
        };
        let baseline_a = Some(contract("a"));
        let next_b = contract("b");
        let mut current = Some(contract("c"));

        assert!(!publish_contract_if_baseline_matches(
            &mut current,
            &baseline_a,
            Some(&next_b),
        ));
        assert_eq!(current, Some(contract("c")));
    }

    #[derive(Clone)]
    struct TestServer {
        peers: PeerRegistry,
        /// Whether this session registers as "my contract has moved since I was
        /// last notified" (true) or "already in sync" (false).
        stale: bool,
    }

    impl ServerHandler for TestServer {
        fn on_initialized(
            &self,
            context: NotificationContext<rmcp::RoleServer>,
        ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
            let peers = Arc::clone(&self.peers);
            let peer = context.peer.clone();
            let stale = self.stale;
            async move {
                let registered = if stale {
                    RegisteredPeer::stale_for_test(peer)
                } else {
                    RegisteredPeer::current_for_test(peer)
                };
                peers.write().await.push(registered);
            }
        }
    }

    #[derive(Clone, Default)]
    struct TestClient {
        tool_count: Arc<AtomicUsize>,
        resource_count: Arc<AtomicUsize>,
        resource_update_count: Arc<AtomicUsize>,
        prompt_count: Arc<AtomicUsize>,
        notify: Arc<Notify>,
    }

    impl TestClient {
        async fn wait_for_notifications(&self, expected_total: usize) {
            tokio::time::timeout(Duration::from_secs(5), async {
                while self.total() < expected_total {
                    self.notify.notified().await;
                }
            })
            .await
            .expect("timed out waiting for catalog notification");
        }

        fn total(&self) -> usize {
            self.tool_count.load(Ordering::SeqCst)
                + self.resource_count.load(Ordering::SeqCst)
                + self.prompt_count.load(Ordering::SeqCst)
        }
    }

    impl ClientHandler for TestClient {
        fn on_tool_list_changed(
            &self,
            _context: NotificationContext<RoleClient>,
        ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
            self.tool_count.fetch_add(1, Ordering::SeqCst);
            self.notify.notify_one();
            std::future::ready(())
        }

        fn on_resource_list_changed(
            &self,
            _context: NotificationContext<RoleClient>,
        ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
            self.resource_count.fetch_add(1, Ordering::SeqCst);
            self.notify.notify_one();
            std::future::ready(())
        }

        fn on_prompt_list_changed(
            &self,
            _context: NotificationContext<RoleClient>,
        ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
            self.prompt_count.fetch_add(1, Ordering::SeqCst);
            self.notify.notify_one();
            std::future::ready(())
        }

        fn on_resource_updated(
            &self,
            _params: rmcp::model::ResourceUpdatedNotificationParam,
            _context: NotificationContext<RoleClient>,
        ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
            self.resource_update_count.fetch_add(1, Ordering::SeqCst);
            self.notify.notify_one();
            std::future::ready(())
        }
    }

    async fn connected_peer_fixture() -> (
        PeerRegistry,
        TestClient,
        rmcp::service::RunningService<RoleClient, TestClient>,
        tokio::task::JoinHandle<
            Result<
                rmcp::service::RunningService<rmcp::RoleServer, TestServer>,
                rmcp::service::ServerInitializeError,
            >,
        >,
    ) {
        let peers = Default::default();
        let (client, client_service, server_handle) = connect_peer(&peers, true).await;
        (peers, client, client_service, server_handle)
    }

    /// Attach one more session to an existing registry, registering it as
    /// stale (owed a notification) or already in sync.
    async fn connect_peer(
        peers: &PeerRegistry,
        stale: bool,
    ) -> (
        TestClient,
        rmcp::service::RunningService<RoleClient, TestClient>,
        tokio::task::JoinHandle<
            Result<
                rmcp::service::RunningService<rmcp::RoleServer, TestServer>,
                rmcp::service::ServerInitializeError,
            >,
        >,
    ) {
        let expected_peer_count = peers.read().await.len() + 1;
        let server = TestServer {
            peers: Arc::clone(peers),
            stale,
        };
        let client = TestClient::default();
        let (server_transport, client_transport) = tokio::io::duplex(4096);
        let server_handle = tokio::spawn(async move { server.serve(server_transport).await });
        let client_service = client
            .clone()
            .serve(client_transport)
            .await
            .expect("client starts");

        tokio::time::timeout(Duration::from_secs(5), async {
            while peers.read().await.len() < expected_peer_count {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("server peer registered");

        (client, client_service, server_handle)
    }

    #[tokio::test]
    async fn resource_update_catchup_replays_an_event_journaled_before_registration() {
        let peers: PeerRegistry = Default::default();
        let uri = "lab://upstream/leaf/file:///tmp/subscription-resource";
        peers.record_resource_update("leaf", uri).await;

        let (client, client_service, server_handle) = connect_peer(&peers, true).await;
        let registered = {
            let mut guard = peers.write().await;
            guard[0].contract.route_scope = crate::mcp::route_scope::McpRouteScope::Root;
            guard[0].clone()
        };
        // A legacy session only receives updates for URIs it subscribed.
        let crate::mcp::peers::NotificationTarget::LegacyPeer(target) = &registered.target else {
            panic!("fixture registers a legacy peer");
        };
        target.subscribe_resource(uri);
        catch_up_resource_updates(&peers, &registered).await;

        tokio::time::timeout(Duration::from_secs(5), async {
            while client.resource_update_count.load(Ordering::SeqCst) < 1 {
                client.notify.notified().await;
            }
        })
        .await
        .expect("journaled resource update replayed after registration");
        assert_eq!(client.resource_update_count.load(Ordering::SeqCst), 1);

        drop(client_service);
        server_handle.abort();
    }

    #[test]
    fn catalog_notification_changes_reports_any_changed_kind() {
        assert!(!CatalogNotificationChanges::new(false, false, false).any());
        assert!(CatalogNotificationChanges::new(true, false, false).any());
        assert!(CatalogNotificationChanges::new(false, true, false).any());
        assert!(CatalogNotificationChanges::new(false, false, true).any());
    }

    #[test]
    fn catalog_notification_changes_preserves_catalog_change_set_fields() {
        let changes = CatalogNotificationChanges::from(CatalogChangeSet {
            tools_changed: false,
            resources_changed: true,
            prompts_changed: true,
        });

        assert_eq!(changes, CatalogNotificationChanges::new(false, true, true));
    }

    /// The upstream `list_changed` consumer forwards all three kinds through
    /// one `for_upstream` call, which is only equivalent to the previous
    /// per-kind handling because a tools change stays a global signal: every
    /// peer must re-evaluate its own contract hash. Adding a `tool_upstreams`
    /// scope here would silently narrow that signal, so pin it.
    #[test]
    fn for_upstream_leaves_a_tools_change_unscoped() {
        let tools = CatalogNotificationChanges::new(true, false, false).for_upstream("alpha");

        assert!(tools.tools_changed);
        assert!(
            tools.resource_upstreams.is_none() && tools.prompt_upstreams.is_none(),
            "an inactive kind contributes no scope"
        );
        assert_eq!(
            tools,
            CatalogNotificationChanges::new(true, false, false),
            "a tools-only change is unchanged by scoping it to an upstream"
        );
    }

    #[test]
    fn mixed_kind_coalesce_does_not_widen_scoped_resource_or_prompt_events() {
        let resource = CatalogNotificationChanges::new(false, true, false).for_upstream("alpha");
        let prompt = CatalogNotificationChanges::new(false, false, true).for_upstream("beta");

        let merged = resource.merged_with(prompt);

        assert_eq!(
            merged
                .resource_upstreams
                .as_deref()
                .expect("resource scope stays bounded")
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["alpha"]
        );
        assert_eq!(
            merged
                .prompt_upstreams
                .as_deref()
                .expect("prompt scope stays bounded")
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["beta"]
        );
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn catalog_notification_changes_preserves_gateway_diff_fields() {
        let changes = CatalogNotificationChanges::from(
            &crate::dispatch::gateway::types::GatewayCatalogDiff {
                tools_changed: true,
                resources_changed: false,
                prompts_changed: true,
            },
        );

        assert_eq!(changes, CatalogNotificationChanges::new(true, false, true));
    }

    #[tokio::test]
    async fn notify_catalog_peers_sends_only_changed_kinds() {
        let _catalog_lock = serial_catalog();
        let (peers, client, client_service, server_handle) = connected_peer_fixture().await;

        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::new(true, false, false),
            labby_runtime::catalog_notify::SOURCE_MCP_CALL_UPSTREAM,
        )
        .await;
        client.wait_for_notifications(1).await;
        assert_eq!(client.tool_count.load(Ordering::SeqCst), 1);
        assert_eq!(client.resource_count.load(Ordering::SeqCst), 0);
        assert_eq!(client.prompt_count.load(Ordering::SeqCst), 0);

        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::new(false, true, true),
            labby_runtime::catalog_notify::SOURCE_MCP_CALL_UPSTREAM,
        )
        .await;
        client.wait_for_notifications(3).await;
        assert_eq!(client.tool_count.load(Ordering::SeqCst), 1);
        assert_eq!(client.resource_count.load(Ordering::SeqCst), 1);
        assert_eq!(client.prompt_count.load(Ordering::SeqCst), 1);

        client_service.cancel().await.expect("client cancels");
        server_handle.abort();
    }

    #[tokio::test]
    async fn upstream_list_changes_only_notify_routes_that_expose_that_upstream() {
        let _catalog_lock = serial_catalog();
        let peers = Default::default();
        let (alpha, alpha_service, alpha_handle) = connect_peer(&peers, false).await;
        let (beta, beta_service, beta_handle) = connect_peer(&peers, false).await;
        {
            let mut registered = peers.write().await;
            registered[0].contract.route_scope =
                crate::mcp::route_scope::McpRouteScope::protected_subset(
                    "alpha-route",
                    ["alpha"],
                    std::iter::empty::<&str>(),
                    false,
                );
            registered[1].contract.route_scope =
                crate::mcp::route_scope::McpRouteScope::protected_subset(
                    "beta-route",
                    ["beta"],
                    std::iter::empty::<&str>(),
                    false,
                );
        }

        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::new(false, true, true).for_upstream("alpha"),
            "upstream.subscription",
        )
        .await;

        alpha.wait_for_notifications(2).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(alpha.resource_count.load(Ordering::SeqCst), 1);
        assert_eq!(alpha.prompt_count.load(Ordering::SeqCst), 1);
        assert_eq!(beta.total(), 0, "hidden upstream churn must stay hidden");

        alpha_service.cancel().await.expect("alpha cancels");
        beta_service.cancel().await.expect("beta cancels");
        alpha_handle.abort();
        beta_handle.abort();
    }

    #[tokio::test]
    async fn skill_resource_changes_only_notify_routes_that_expose_skills() {
        let _catalog_lock = serial_catalog();
        let peers = Default::default();
        let (shown, shown_service, shown_handle) = connect_peer(&peers, false).await;
        let (hidden, hidden_service, hidden_handle) = connect_peer(&peers, false).await;
        {
            let mut registered = peers.write().await;
            let mut scope = crate::mcp::route_scope::McpRouteScope::protected_subset(
                "no-skills",
                ["alpha"],
                std::iter::empty::<&str>(),
                false,
            );
            if let crate::mcp::route_scope::McpRouteScope::ProtectedSubset {
                expose_skills, ..
            } = &mut scope
            {
                *expose_skills = false;
            }
            registered[1].contract.route_scope = scope;
        }

        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::skills_resources(),
            labby_runtime::catalog_notify::SOURCE_SKILLS_DIRECTORY,
        )
        .await;
        shown.wait_for_notifications(1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(shown.resource_count.load(Ordering::SeqCst), 1);
        assert_eq!(
            hidden.total(),
            0,
            "a route without skills sees no skill churn"
        );

        // Merged with an ordinary resource change, the signal is global again.
        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::skills_resources()
                .merged_with(CatalogNotificationChanges::new(false, true, false)),
            labby_runtime::catalog_notify::SOURCE_COALESCED,
        )
        .await;
        hidden.wait_for_notifications(1).await;
        assert_eq!(hidden.resource_count.load(Ordering::SeqCst), 1);

        shown_service.cancel().await.expect("shown cancels");
        hidden_service.cancel().await.expect("hidden cancels");
        shown_handle.abort();
        hidden_handle.abort();
    }

    #[tokio::test]
    async fn notify_catalog_peers_all_false_is_noop() {
        let _catalog_lock = serial_catalog();
        let (peers, client, client_service, server_handle) = connected_peer_fixture().await;

        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::new(false, false, false),
            labby_runtime::catalog_notify::SOURCE_MCP_CALL_UPSTREAM,
        )
        .await;

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(client.total(), 0);
        assert_eq!(peers.read().await.len(), 1);

        client_service.cancel().await.expect("client cancels");
        server_handle.abort();
    }

    /// A relisted upstream whose visible tools are unchanged must remain quiet
    /// for that peer even though resources and prompts carry global signals.
    #[tokio::test]
    async fn unchanged_upstream_tool_signal_remains_suppressed_for_a_current_peer() {
        let _catalog_lock = serial_catalog();
        let peers = Default::default();
        let (client, client_service, server_handle) = connect_peer(&peers, false).await;

        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::new(true, true, true),
            "upstream.subscription",
        )
        .await;

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            (
                client.tool_count.load(Ordering::SeqCst),
                client.resource_count.load(Ordering::SeqCst),
                client.prompt_count.load(Ordering::SeqCst),
            ),
            (0, 1, 1),
            "an unchanged visible tool contract must not trigger a rebuild"
        );

        client_service.cancel().await.expect("client cancels");
        server_handle.abort();
    }

    /// A subscription without a completed `tools/list` baseline must receive
    /// the next relevant trigger even when its current contract is empty.
    #[tokio::test]
    async fn unpublished_subscription_receives_first_tool_change_signal() {
        let _catalog_lock = serial_catalog();
        let peers = Default::default();
        let (client, client_service, server_handle) = connect_peer(&peers, false).await;
        peers.write().await[0].last_contract = None;

        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::new(true, false, false),
            labby_runtime::catalog_notify::SOURCE_GATEWAY_RELOAD_FULL,
        )
        .await;

        client.wait_for_notifications(1).await;
        assert_eq!(client.tool_count.load(Ordering::SeqCst), 1);

        client_service.cancel().await.expect("client cancels");
        server_handle.abort();
    }

    /// Regression: one trigger, two sessions, only the one whose contract
    /// actually moved is notified.
    ///
    /// A `tools_changed` trigger is a hint that something *might* have moved,
    /// not a verdict for every peer — two sessions can hold different contracts
    /// over the same gateway state (see `peer_contract.rs`). Broadcasting the
    /// hint verbatim is what made unrelated sessions rebuild their bindings.
    #[tokio::test]
    async fn notify_catalog_peers_notifies_only_peers_whose_contract_moved() {
        let _catalog_lock = serial_catalog();
        let peers = Default::default();
        let (moved_client, moved_service, moved_handle) = connect_peer(&peers, true).await;
        let (unchanged_client, unchanged_service, unchanged_handle) =
            connect_peer(&peers, false).await;

        {
            let mut registered = peers.write().await;
            registered[1].contract = registered[0].contract.clone();
        }
        let builds = crate::mcp::peer_contract::CONTRACT_BUILD_COUNT.get();
        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::new(true, false, false),
            labby_runtime::catalog_notify::SOURCE_GATEWAY_RELOAD_FULL,
        )
        .await;

        assert_eq!(
            crate::mcp::peer_contract::CONTRACT_BUILD_COUNT.get() - builds,
            1
        );
        moved_client.wait_for_notifications(1).await;
        assert_eq!(moved_client.tool_count.load(Ordering::SeqCst), 1);
        // Give a stray broadcast a chance to land before asserting its absence.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            unchanged_client.total(),
            0,
            "a peer whose visible contract did not move must not be told to rebuild"
        );

        // The notified peer's contract is now recorded as published, so an
        // identical trigger is a no-op for everyone.
        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::new(true, false, false),
            labby_runtime::catalog_notify::SOURCE_GATEWAY_RELOAD_FULL,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            moved_client.tool_count.load(Ordering::SeqCst),
            1,
            "publishing a contract must stop it from re-notifying every trigger"
        );
        assert_eq!(unchanged_client.total(), 0);

        moved_service.cancel().await.expect("client cancels");
        unchanged_service.cancel().await.expect("client cancels");
        moved_handle.abort();
        unchanged_handle.abort();
    }

    /// A4: a burst of triggers for one net visible change must reach the client
    /// as a single `tools/list_changed`, not one per trigger.
    #[tokio::test]
    async fn scheduled_notifications_coalesce_into_one_delivery() {
        let _catalog_lock = serial_catalog();
        reset_for_test();
        let peers = Default::default();
        let (client, client_service, server_handle) = connect_peer(&peers, true).await;

        // Five emitters firing in quick succession — a reconcile plus its
        // follow-on triggers, the shape that produced duplicate notifications.
        for source in [
            labby_runtime::catalog_notify::SOURCE_GATEWAY_RELOAD_FULL,
            labby_runtime::catalog_notify::SOURCE_GATEWAY_RELOAD_SELECTIVE,
            labby_runtime::catalog_notify::SOURCE_GATEWAY_ENRICH_HINT,
            labby_runtime::catalog_notify::SOURCE_MCP_CALL_CODEMODE,
            labby_runtime::catalog_notify::SOURCE_MCP_CALL_UPSTREAM,
        ] {
            schedule_catalog_notification(
                &peers,
                CatalogNotificationChanges::new(true, false, false),
                source,
            );
        }

        client.wait_for_notifications(1).await;
        // Give any second delivery the chance to arrive before asserting it didn't.
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(
            client.tool_count.load(Ordering::SeqCst),
            1,
            "five triggers for one net change must coalesce into one notification"
        );

        client_service.cancel().await.expect("client cancels");
        server_handle.abort();
    }

    /// A4: a notification must not land while a tool call is open — that is
    /// what invalidates the binding the caller is mid-way through using.
    #[tokio::test]
    async fn scheduled_notification_defers_until_the_turn_closes() {
        let _catalog_lock = serial_catalog();
        reset_for_test();
        let peers = Default::default();
        let (client, client_service, server_handle) = connect_peer(&peers, true).await;

        let call = InFlightToolCall::enter();
        schedule_catalog_notification(
            &peers,
            CatalogNotificationChanges::new(true, false, false),
            labby_runtime::catalog_notify::SOURCE_MCP_CALL_CODEMODE,
        );

        // Well past the coalesce window: without deferral this would already
        // have been delivered into the open turn.
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(
            client.tool_count.load(Ordering::SeqCst),
            0,
            "must not notify while a tool call is in flight"
        );

        drop(call);
        client.wait_for_notifications(1).await;
        assert_eq!(
            client.tool_count.load(Ordering::SeqCst),
            1,
            "the notification must be delivered once the turn closes, not dropped"
        );

        client_service.cancel().await.expect("client cancels");
        server_handle.abort();
    }

    #[tokio::test]
    async fn scheduled_notification_delivers_at_max_hold_with_an_open_turn() {
        let _catalog_lock = serial_catalog();
        reset_for_test();
        let peers = Default::default();
        let (client, client_service, server_handle) = connect_peer(&peers, true).await;
        let call = InFlightToolCall::enter();
        let started = tokio::time::Instant::now();
        let max_hold = crate::mcp::catalog_coalesce::max_hold();
        schedule_catalog_notification(
            &peers,
            CatalogNotificationChanges::new(true, false, false),
            labby_runtime::catalog_notify::SOURCE_MCP_CALL_CODEMODE,
        );
        tokio::time::timeout(max_hold + Duration::from_secs(2), client.notify.notified())
            .await
            .expect("deliver even while this call is held open");
        assert!(started.elapsed() >= max_hold);
        assert_eq!(client.tool_count.load(Ordering::SeqCst), 1);
        drop(call);
        client_service.cancel().await.expect("client cancels");
        server_handle.abort();
    }

    /// Regression: dead sessions must not accumulate. Pruning used to happen
    /// only as a side effect of the notification fanout, so once the gateway
    /// stopped emitting spurious notifications the registry only ever grew.
    #[tokio::test]
    async fn closed_peers_are_pruned_and_live_ones_are_kept() {
        let _catalog_lock = serial_catalog();
        let peers = Default::default();
        let (_doomed_client, doomed_service, doomed_handle) = connect_peer(&peers, true).await;
        let (_live_client, live_service, live_handle) = connect_peer(&peers, true).await;
        assert_eq!(peers.read().await.len(), 2);

        // Nothing is closed yet: a sweep must not evict a live-but-idle
        // session, which would silently cost it every future notification.
        assert_eq!(prune_closed_peers(&peers).await, 0);
        assert_eq!(peers.read().await.len(), 2);

        doomed_service.cancel().await.expect("client cancels");
        doomed_handle.abort();
        // Let the server side observe the closed transport.
        tokio::time::sleep(Duration::from_millis(200)).await;

        let pruned = prune_closed_peers(&peers).await;
        assert_eq!(pruned, 1, "the closed session must be dropped");
        assert_eq!(
            peers.read().await.len(),
            1,
            "the live session must survive the sweep"
        );

        live_service.cancel().await.expect("client cancels");
        live_handle.abort();
    }
}

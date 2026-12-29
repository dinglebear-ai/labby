use std::collections::{BTreeSet, VecDeque};
use std::ops::Deref;
use std::time::Duration;

use rmcp::RoleServer;
use rmcp::service::Peer;
use rmcp::service::SubscriptionSink;
#[cfg(feature = "gateway")]
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "gateway")]
use tokio::sync::mpsc;
use tokio::sync::{Mutex, RwLock};
use tokio::time::Instant;

#[cfg(feature = "gateway")]
use crate::dispatch::gateway::types::{CatalogChangeEvent, GatewayCatalogDiff};

#[cfg(feature = "gateway")]
fn lag_reconciliation_diff() -> GatewayCatalogDiff {
    GatewayCatalogDiff {
        tools_changed: true,
        resources_changed: true,
        prompts_changed: true,
    }
}

#[cfg(feature = "gateway")]
async fn bounded_lag_reconciliation<F, T>(
    timeout: Duration,
    reconcile: F,
) -> Result<T, tokio::time::error::Elapsed>
where
    F: Future<Output = T>,
{
    tokio::time::timeout(timeout, reconcile).await
}

/// A connected peer plus what it can see and what it was last told.
///
/// `tools/list_changed` is a claim about one session's tool list, so the
/// fanout has to be able to answer "did *this* peer's contract move" — which
/// needs the peer's own scope (`contract`) and the contract it last published
/// (`last_contract`). Broadcasting one global diff instead is what let a
/// raw-exposing protected route miss its own changes.
#[derive(Clone)]
pub struct RegisteredPeer {
    /// Server-global identity. JSON-RPC request IDs are client-local, so they
    /// cannot identify a registry entry shared by all transports.
    pub(crate) registration_id: u64,
    pub(crate) target: NotificationTarget,
    pub(crate) subscription_owner: Option<String>,
    pub(crate) contract: crate::mcp::peer_contract::PeerContract,
    /// Last complete contract this peer actually received from `tools/list`,
    /// or `None` when it subscribed before completing a listing.
    pub(crate) last_contract: Option<crate::mcp::catalog::ToolCatalogSnapshot>,
    /// The `LabMcpServer::relay_session_id` of a legacy (`initialize`) session
    /// that owns this registration, so that session's later `tools/list` and
    /// `resources/subscribe` requests can find it. `None` for modern
    /// `subscriptions/listen` registrations.
    pub(crate) legacy_session: Option<u64>,
}

static PEER_REGISTRATION_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_registration_id() -> u64 {
    PEER_REGISTRATION_COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// A legacy (pre-2026-07-28) session that negotiated with `initialize` over
/// a persistent bidirectional transport (stdio), so the server can push
/// notifications on the session itself.
///
/// Legacy clients subscribe to resource updates with `resources/subscribe`,
/// so the accepted URI set is mutable for the life of the session. It is
/// shared by every clone of this target, including the one held by the
/// registry, so a subscribe on the live session is seen by the next fanout.
#[derive(Clone)]
pub(crate) struct LegacyPeerTarget {
    peer: Peer<RoleServer>,
    resource_subscriptions: Arc<std::sync::RwLock<BTreeSet<String>>>,
}

impl LegacyPeerTarget {
    pub(crate) fn new(peer: Peer<RoleServer>) -> Self {
        Self {
            peer,
            resource_subscriptions: Arc::default(),
        }
    }

    pub(crate) fn subscribe_resource(&self, uri: &str) {
        self.resource_subscriptions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(uri.to_owned());
    }

    pub(crate) fn unsubscribe_resource(&self, uri: &str) {
        self.resource_subscriptions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(uri);
    }

    fn is_subscribed(&self, uri: &str) -> bool {
        self.resource_subscriptions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(uri)
    }
}

#[derive(Clone)]
pub(crate) enum NotificationTarget {
    /// A legacy session's own peer. Every list-changed kind is wanted, because
    /// the session was told `listChanged: true` at `initialize`; resource
    /// updates only for URIs the session subscribed with `resources/subscribe`.
    LegacyPeer(LegacyPeerTarget),
    Subscription(SubscriptionSink, tokio_util::sync::CancellationToken),
}

impl NotificationTarget {
    pub(crate) fn wants_tool_list_changed(&self) -> bool {
        match self {
            Self::LegacyPeer(_) => true,
            Self::Subscription(sink, _) => sink.accepted().tools_list_changed == Some(true),
        }
    }

    pub(crate) fn wants_resource_list_changed(&self) -> bool {
        match self {
            Self::LegacyPeer(_) => true,
            Self::Subscription(sink, _) => sink.accepted().resources_list_changed == Some(true),
        }
    }

    pub(crate) fn wants_prompt_list_changed(&self) -> bool {
        match self {
            Self::LegacyPeer(_) => true,
            Self::Subscription(sink, _) => sink.accepted().prompts_list_changed == Some(true),
        }
    }

    pub(crate) fn wants_resource_update(&self, uri: &str) -> bool {
        match self {
            Self::LegacyPeer(target) => target.is_subscribed(uri),
            Self::Subscription(sink, _) => sink
                .accepted()
                .resource_subscriptions
                .as_ref()
                .is_some_and(|uris| uris.iter().any(|accepted| accepted == uri)),
        }
    }

    /// Release the registration's delivery channel. A legacy session's channel
    /// is the session itself, which Labby does not own and never closes here;
    /// dropping the registry entry is the whole release.
    pub(crate) fn cancel_subscription(&self) {
        match self {
            Self::Subscription(_, cancellation) => cancellation.cancel(),
            Self::LegacyPeer(_) => {}
        }
    }

    pub(crate) fn is_closed(&self) -> bool {
        match self {
            Self::LegacyPeer(target) => target.peer.is_transport_closed(),
            // Subscriptions are removed when `listen` returns. A failed send is
            // also pruned by the fanout path.
            Self::Subscription(_, cancelled) => cancelled.is_cancelled(),
        }
    }

    pub(crate) async fn notify_tool_list_changed(&self) -> Result<(), ()> {
        match self {
            Self::LegacyPeer(target) => {
                target.peer.notify_tool_list_changed().await.map_err(|_| ())
            }
            Self::Subscription(sink, _) => sink.notify_tool_list_changed().await.map_err(|_| ()),
        }
    }

    pub(crate) async fn notify_resource_list_changed(&self) -> Result<(), ()> {
        match self {
            Self::LegacyPeer(target) => target
                .peer
                .notify_resource_list_changed()
                .await
                .map_err(|_| ()),
            Self::Subscription(sink, _) => {
                sink.notify_resource_list_changed().await.map_err(|_| ())
            }
        }
    }

    pub(crate) async fn notify_prompt_list_changed(&self) -> Result<(), ()> {
        match self {
            Self::LegacyPeer(target) => target
                .peer
                .notify_prompt_list_changed()
                .await
                .map_err(|_| ()),
            Self::Subscription(sink, _) => sink.notify_prompt_list_changed().await.map_err(|_| ()),
        }
    }

    /// Whether this registration opted in to SEP-3415's
    /// `notifications/events/list_changed`. Only a `subscriptions/listen`
    /// stream can: Labby advertises Events on the stateless root HTTP route,
    /// which keeps no legacy session to push on.
    #[cfg(feature = "gateway")]
    pub(crate) fn wants_events_list_changed(&self) -> bool {
        match self {
            Self::LegacyPeer(_) => false,
            Self::Subscription(sink, _) => sink
                .accepted()
                .extension_enabled(crate::mcp::agent_events::EVENTS_LIST_CHANGED_FILTER),
        }
    }

    #[cfg(feature = "gateway")]
    pub(crate) async fn notify_events_list_changed(&self) -> Result<(), ()> {
        match self {
            Self::LegacyPeer(_) => Err(()),
            Self::Subscription(sink, _) => sink
                .send_extension(
                    crate::mcp::agent_events::EVENTS_LIST_CHANGED_FILTER,
                    rmcp::model::CustomNotification::new(
                        crate::mcp::agent_events::EVENTS_LIST_CHANGED,
                        None,
                    ),
                )
                .await
                .map_err(|_| ()),
        }
    }

    /// Capabilities the client declared at `initialize`, for legacy
    /// persistent sessions only. Modern subscriptions cannot carry
    /// extension notifications, so they have none here.
    #[cfg(feature = "gateway")]
    pub(crate) fn legacy_client_capabilities(&self) -> Option<rmcp::model::ClientCapabilities> {
        match self {
            Self::LegacyPeer(target) => target
                .peer
                .peer_info()
                .map(|info| info.capabilities.clone()),
            Self::Subscription(..) => None,
        }
    }

    /// Deliver an upstream extension notification on a legacy session.
    #[cfg(feature = "gateway")]
    pub(crate) async fn notify_extension(
        &self,
        notification: rmcp::model::CustomNotification,
    ) -> Result<(), ()> {
        match self {
            Self::LegacyPeer(target) => target
                .peer
                .send_notification(rmcp::model::ServerNotification::CustomNotification(
                    notification,
                ))
                .await
                .map_err(|_| ()),
            Self::Subscription(..) => Err(()),
        }
    }

    pub(crate) async fn notify_resource_updated(&self, uri: &str) -> Result<(), ()> {
        match self {
            Self::LegacyPeer(target) => target
                .peer
                .notify_resource_updated(rmcp::model::ResourceUpdatedNotificationParam::new(uri))
                .await
                .map_err(|_| ()),
            Self::Subscription(sink, _) => sink.notify_resource_updated(uri).await.map_err(|_| ()),
        }
    }
}

impl RegisteredPeer {
    pub(crate) fn from_subscription(
        sink: SubscriptionSink,
        cancellation: tokio_util::sync::CancellationToken,
        subscription_owner: Option<String>,
        contract: crate::mcp::peer_contract::PeerContract,
        last_contract: Option<crate::mcp::catalog::ToolCatalogSnapshot>,
    ) -> Self {
        Self {
            registration_id: next_registration_id(),
            target: NotificationTarget::Subscription(sink, cancellation),
            subscription_owner,
            contract,
            last_contract,
            legacy_session: None,
        }
    }

    /// Register a legacy session's own peer. `last_contract` starts empty: the
    /// session has listed nothing yet, so the first relevant change is owed,
    /// and `LabMcpServer::publish_listed_tool_contract` advances it each time
    /// this session completes a `tools/list`.
    pub(crate) fn from_legacy_peer(
        target: LegacyPeerTarget,
        subscription_owner: Option<String>,
        contract: crate::mcp::peer_contract::PeerContract,
        legacy_session: u64,
    ) -> Self {
        Self {
            registration_id: next_registration_id(),
            target: NotificationTarget::LegacyPeer(target),
            subscription_owner,
            contract,
            last_contract: None,
            legacy_session: Some(legacy_session),
        }
    }
}

const RESOURCE_UPDATE_REPLAY_WINDOW: Duration = Duration::from_secs(2);
const MAX_RECENT_RESOURCE_UPDATES: usize = 256;

#[derive(Clone)]
struct RecentResourceUpdate {
    observed_at: Instant,
    upstream: String,
    uri: String,
}

/// Registry of live sessions, plus the tiny edge-event journal needed to
/// bridge rmcp's subscription-ack -> handler-registration scheduling gap.
///
/// `subscriptions/acknowledged` is emitted before `ServerHandler::listen`
/// runs. Resource updates are edge-triggered rather than derivable catalog
/// state, so the notifier records them before fanout and a newly registered
/// peer replays matching updates from this short bounded window.
#[derive(Default)]
pub struct PeerRegistryState {
    peers: RwLock<Vec<RegisteredPeer>>,
    recent_resource_updates: Mutex<VecDeque<RecentResourceUpdate>>,
    /// The last Events list change and the upstream it named (`None` for a
    /// whole-pool swap), for the same ack-to-registration gap.
    recent_events_list_change: std::sync::Mutex<Option<(Instant, Option<String>)>>,
    /// Cancelled when the server stops, so that subscriptions end at once and
    /// the shutdown waits only for running calls.
    pub(crate) stopping: tokio_util::sync::CancellationToken,
    /// Local ownership for coalesced catalog flushes. Other direct peer
    /// notifications and external receiver processing remain unaccounted.
    catalog_drain: std::sync::OnceLock<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    pub(super) catalog_flush_tasks: tokio_util::task::TaskTracker,
    pub(super) catalog_flush_closed: std::sync::Mutex<bool>,
    pub(super) catalog_flush_cancel: tokio_util::sync::CancellationToken,
}

impl Deref for PeerRegistryState {
    type Target = RwLock<Vec<RegisteredPeer>>;

    fn deref(&self) -> &Self::Target {
        &self.peers
    }
}

impl PeerRegistryState {
    /// Install before any catalog producer starts.
    pub(crate) fn set_catalog_drain(
        &self,
        source: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    ) {
        if let Some(source) = source
            && let Err(source) = self.catalog_drain.set(source)
        {
            // A subsequent installation cannot establish prior work proof.
            source.mark_unknown();
            if let Some(previous) = self.catalog_drain.get() {
                previous.mark_unknown();
            }
        }
    }

    pub(super) fn catalog_drain(&self) -> Option<Arc<dyn labby_runtime::RuntimeDrainSource>> {
        self.catalog_drain.get().cloned()
    }

    /// The process owner first joins all catalog producers. Closing this
    /// admission and waiting on actual flush futures cannot mistake pending
    /// work behind a closed installation gate for completed notifications.
    pub(crate) async fn shutdown_catalog_flush(&self, timeout: Duration) -> bool {
        {
            let mut closed = self
                .catalog_flush_closed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *closed = true;
            self.catalog_flush_tasks.close();
        }
        if tokio::time::timeout(timeout, self.catalog_flush_tasks.wait())
            .await
            .is_ok()
        {
            return true;
        }
        if let Some(source) = self.catalog_drain() {
            source.mark_unknown();
        }
        self.catalog_flush_cancel.cancel();
        // The owner still reports unknown even if cancellation drains the
        // local tasks; no external receipt is invented by cancelling them.
        let _ = tokio::time::timeout(timeout, self.catalog_flush_tasks.wait()).await;
        false
    }

    /// Journal an Events list change before it is fanned out.
    pub(crate) fn record_events_list_change(&self, upstream: Option<&str>) {
        *self
            .recent_events_list_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((Instant::now(), upstream.map(str::to_owned)));
    }

    /// Whether `registered` may have missed an Events list change in the
    /// replay window, because it registered after the change was fanned out.
    pub(crate) fn recent_events_list_change_for(&self, registered: &RegisteredPeer) -> bool {
        let recent = self
            .recent_events_list_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        recent.is_some_and(|(observed_at, upstream)| {
            Instant::now().saturating_duration_since(observed_at) <= RESOURCE_UPDATE_REPLAY_WINDOW
                && upstream.as_deref().is_none_or(|upstream| {
                    registered.contract.route_scope.allows_upstream(upstream)
                })
        })
    }

    pub(crate) async fn record_resource_update(&self, upstream: &str, uri: &str) {
        let now = Instant::now();
        let mut updates = self.recent_resource_updates.lock().await;
        prune_recent_resource_updates(&mut updates, now);
        updates.push_back(RecentResourceUpdate {
            observed_at: now,
            upstream: upstream.to_string(),
            uri: uri.to_string(),
        });
        while updates.len() > MAX_RECENT_RESOURCE_UPDATES {
            updates.pop_front();
        }
    }

    pub(crate) async fn recent_resource_updates_for(
        &self,
        registered: &RegisteredPeer,
    ) -> Vec<(String, String)> {
        let now = Instant::now();
        let mut updates = self.recent_resource_updates.lock().await;
        prune_recent_resource_updates(&mut updates, now);
        let mut seen = BTreeSet::new();
        let mut matched = updates
            .iter()
            .rev()
            .filter(|update| {
                registered
                    .contract
                    .route_scope
                    .allows_upstream(&update.upstream)
                    && registered.target.wants_resource_update(&update.uri)
                    && seen.insert((update.upstream.clone(), update.uri.clone()))
            })
            .map(|update| (update.upstream.clone(), update.uri.clone()))
            .collect::<Vec<_>>();
        matched.reverse();
        matched
    }

    #[cfg(test)]
    async fn recent_resource_update_count(&self) -> usize {
        self.recent_resource_updates.lock().await.len()
    }
}

fn prune_recent_resource_updates(updates: &mut VecDeque<RecentResourceUpdate>, now: Instant) {
    while updates.front().is_some_and(|update| {
        now.saturating_duration_since(update.observed_at) > RESOURCE_UPDATE_REPLAY_WINDOW
    }) {
        updates.pop_front();
    }
}

/// The registered peers, each with the upstreams its caller may use now.
/// Every fanout filters this snapshot and not the registry's own entries.
pub(crate) async fn current_peers(peers: &PeerRegistry) -> Vec<RegisteredPeer> {
    #[allow(unused_mut)]
    let mut snapshot = peers.read().await.clone();
    #[cfg(feature = "gateway")]
    for registered in &mut snapshot {
        registered.contract.refresh_member_scope().await;
    }
    snapshot
}

/// Registry of live sessions, shared by every `LabMcpServer` and the notifier.
pub type PeerRegistry = Arc<PeerRegistryState>;

/// Drop peers whose transport has definitively closed, returning how many went.
///
/// Peers were previously removed only inside the notification fanout, as a side
/// effect of a send failing. That made pruning depend on notifications being
/// emitted — which was fine when the gateway emitted spurious ones constantly,
/// and stopped being fine once that was fixed: with notifications correctly
/// rare, the registry only ever grew (119 dead sessions accumulated in about a
/// day of real use).
///
/// Only `is_transport_closed()` peers are dropped. A live-but-idle session must
/// never be evicted — that would silently cost it every future notification,
/// which is a worse failure than briefly holding a dead entry.
pub(crate) async fn prune_closed_peers(peers: &PeerRegistry) -> usize {
    let mut guard = peers.write().await;
    let before = guard.len();
    guard.retain(|registered| !registered.target.is_closed());
    before - guard.len()
}

#[cfg(test)]
impl RegisteredPeer {
    /// Register a gateway-less peer whose live contract is empty, with
    /// `last_contract` supplied by the caller. A non-empty `last_contract`
    /// therefore re-derives to a *changed* contract and the peer is owed a
    /// notification; an empty one re-derives unchanged and the peer is not.
    /// Lets fanout tests drive both outcomes without standing up a gateway.
    pub(crate) fn with_last_contract_for_test(
        peer: Peer<RoleServer>,
        last_contract: crate::mcp::catalog::ToolCatalogSnapshot,
    ) -> Self {
        Self {
            registration_id: next_registration_id(),
            target: NotificationTarget::LegacyPeer(LegacyPeerTarget::new(peer)),
            subscription_owner: None,
            contract: crate::mcp::peer_contract::PeerContract {
                registry: Arc::new(crate::registry::ToolRegistry::default()),
                #[cfg(feature = "gateway")]
                gateway_manager: None,
                // Keep the empty-contract fixture independent of process-wide
                // Code Mode changes made by other tests. Root scope can expose
                // the synthetic Code Mode tools even without a gateway manager.
                route_scope: crate::mcp::route_scope::McpRouteScope::protected_subset(
                    "catalog-notification-test",
                    std::iter::empty::<&str>(),
                    std::iter::empty::<&str>(),
                    false,
                ),
                code_mode_app_state: Default::default(),
                audience: crate::mcp::peer_contract::PeerCatalogAudience {
                    code_mode_read_allowed: false,
                    ..Default::default()
                },
            },
            last_contract: Some(last_contract),
            legacy_session: None,
        }
    }

    /// A peer whose contract has moved since it was last notified.
    pub(crate) fn stale_for_test(peer: Peer<RoleServer>) -> Self {
        Self::with_last_contract_for_test(
            peer,
            crate::mcp::catalog::ToolCatalogSnapshot::from_names(
                std::iter::once("stale-tool-from-a-previous-contract".to_string()).collect(),
            ),
        )
    }

    /// A peer already in sync with what it would see now.
    pub(crate) fn current_for_test(peer: Peer<RoleServer>) -> Self {
        Self::with_last_contract_for_test(
            peer,
            crate::mcp::catalog::ToolCatalogSnapshot::from_names(BTreeSet::new()),
        )
    }
}

#[cfg(test)]
#[tokio::test]
async fn resource_update_journal_is_bounded() {
    let peers: PeerRegistry = Default::default();
    for index in 0..(MAX_RECENT_RESOURCE_UPDATES + 2) {
        peers
            .record_resource_update("leaf", &format!("fixture://resource/{index}"))
            .await;
    }
    assert_eq!(
        peers.recent_resource_update_count().await,
        MAX_RECENT_RESOURCE_UPDATES
    );
}

#[cfg(test)]
#[test]
fn resource_update_journal_prunes_expired_entries() {
    let now = Instant::now();
    let mut updates = VecDeque::from([
        RecentResourceUpdate {
            observed_at: now - RESOURCE_UPDATE_REPLAY_WINDOW - Duration::from_millis(1),
            upstream: "leaf".to_string(),
            uri: "fixture://expired".to_string(),
        },
        RecentResourceUpdate {
            observed_at: now,
            upstream: "leaf".to_string(),
            uri: "fixture://fresh".to_string(),
        },
    ]);

    prune_recent_resource_updates(&mut updates, now);
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].uri, "fixture://fresh");
}

#[cfg(test)]
#[test]
fn catalog_notification_fixture_never_exposes_code_mode() {
    let scope = crate::mcp::route_scope::McpRouteScope::protected_subset(
        "catalog-notification-test",
        std::iter::empty::<&str>(),
        std::iter::empty::<&str>(),
        false,
    );

    assert!(!scope.exposes_code_mode());
    assert!(!scope.allows_service("gateway"));
    assert!(!scope.allows_upstream("fixture"));
}

#[cfg(feature = "gateway")]
mod notifier_work;
#[cfg(feature = "gateway")]
use notifier_work::NotifierWork;

/// MCP-specific peer fanout that forwards catalog-change notifications to
/// active subscriptions whose visible contract actually changed.
///
/// This keeps `rmcp` types out of the dispatch layer while allowing
/// `GatewayManager` to notify peers when the upstream pool changes.
#[derive(Clone, Default)]
pub struct PeerNotifier {
    pub peers: PeerRegistry,
    pub(crate) code_mode_app_state: crate::mcp::catalog::CodeModeAppState,
    /// Observed inbound MCP client metadata (redacted subject, declared
    /// client name/version, transport, connect time), one entry pushed per
    /// successful discovery. Read by `gateway.clients.list` via
    /// `GatewayManager::with_client_registry`. Not index-paired with `peers`
    /// and not pruned on disconnect — see
    /// `labby_runtime::client_registry` module docs for the best-effort
    /// caveat; this deliberately does not reuse `peers`' pruning dance
    /// (would require keeping two Vecs in lockstep under concurrent
    /// connects, which is real complexity for a first pass — see bead
    /// lab-av018 follow-up).
    #[cfg(feature = "gateway")]
    pub client_registry: labby_runtime::client_registry::ClientRegistryHandle,
}

impl PeerNotifier {
    #[cfg(feature = "gateway")]
    pub async fn run_upstream_notifications(
        self,
        runtime: crate::dispatch::gateway::manager::GatewayRuntimeHandle,
    ) {
        self.run_upstream_notifications_with_cancel(
            runtime,
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
    }

    #[cfg(feature = "gateway")]
    pub(crate) async fn run_upstream_notifications_with_cancel(
        self,
        runtime: crate::dispatch::gateway::manager::GatewayRuntimeHandle,
        cancel: tokio_util::sync::CancellationToken,
    ) {
        use crate::dispatch::upstream::pool::{
            ListChangedKinds, ListChangedRefresher, UpstreamNotificationEvent,
        };

        let mut pool_changes = runtime.subscribe_pool_changes();
        let mut previous_pool: Option<Arc<crate::dispatch::upstream::pool::UpstreamPool>> = None;
        loop {
            let current = tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                current = runtime.current_pool() => current,
            };
            let Some(pool) = current else {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    changed = pool_changes.changed() => if changed.is_err() { break; },
                }
                continue;
            };
            let mut notifications = pool.subscribe_notifications();
            // A replacement pool connects its upstreams before it is
            // published, so their Events announcements went out before this
            // receiver existed. Tell opted-in listeners to re-list instead.
            if previous_pool
                .replace(Arc::clone(&pool))
                .is_some_and(|previous| !Arc::ptr_eq(&previous, &pool))
            {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    () = async {
                        let mut work = NotifierWork::admit(self.peers.catalog_drain()).await;
                        crate::mcp::agent_events::notify_events_list_changed_peers(&self.peers, None).await;
                        work.complete();
                    } => {}
                }
            }
            // Per-upstream refresh workers scoped to this pool. The consumer
            // never awaits an upstream RPC itself, so one slow or chatty
            // upstream cannot delay another upstream's events or lag the bus.
            // Dropping the refresher on a pool swap or consumer shutdown
            // aborts every in-flight re-list.
            let forwarder = self.clone();
            let refresher = ListChangedRefresher::new(
                Arc::clone(&pool),
                move |upstream: &str, kinds: ListChangedKinds| {
                    forwarder.forward_list_changed(upstream, kinds);
                },
            )
            .with_drain_source(self.peers.catalog_drain());
            // A blocked downstream resource subscriber must not hold up list
            // refreshes. The existing bounded broadcast preserves update order.
            let mut resource_events = pool.subscribe_notifications();
            let mut reconciliation = tokio::task::JoinSet::new();
            let mut stop = false;
            {
                let resource_delivery = async {
                    loop {
                        match resource_events.recv().await {
                            Ok(UpstreamNotificationEvent::ResourceUpdated { upstream, uri }) => {
                                let mut work =
                                    NotifierWork::admit(self.peers.catalog_drain()).await;
                                // Acknowledged subscribers can still be registering.
                                self.peers.record_resource_update(&upstream, &uri).await;
                                crate::mcp::catalog_notifications::notify_resource_update_peers(
                                    &self.peers,
                                    &upstream,
                                    &uri,
                                )
                                .await;
                                work.complete();
                            }
                            Ok(UpstreamNotificationEvent::Extension {
                                upstream,
                                notification,
                            }) => {
                                let mut work =
                                    NotifierWork::admit(self.peers.catalog_drain()).await;
                                if notification.method
                                    == crate::mcp::agent_events::EVENTS_LIST_CHANGED
                                {
                                    crate::mcp::agent_events::notify_events_list_changed_peers(
                                        &self.peers,
                                        Some(&upstream),
                                    )
                                    .await;
                                }
                                crate::mcp::extension_proxy::notify_extension_peers(
                                    &self.peers,
                                    &upstream,
                                    notification.into(),
                                )
                                .await;
                                work.complete();
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!(
                                    skipped,
                                    "resource delivery lagged the upstream notification stream"
                                );
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                            Ok(_) => {}
                        }
                    }
                };
                tokio::pin!(resource_delivery);
                loop {
                    tokio::select! {
                        () = cancel.cancelled() => { stop = true; break; }
                        () = &mut resource_delivery => break,
                        Some(result) = reconciliation.join_next(), if !reconciliation.is_empty() => {
                            if let Err(error) = result {
                                tracing::warn!(%error, "lag reconciliation task failed");
                                if let Some(source) = self.peers.catalog_drain() { source.mark_unknown(); }
                            }
                        }
                        changed = pool_changes.changed() => {
                            if changed.is_err() {
                                stop = true;
                            }
                            break;
                        }
                        event = notifications.recv() => {
                            match event {
                                // Both the shared subscription stream and request-scoped relay
                                // clients publish through this event bus. A list_changed only
                                // records its kind here; the upstream's worker re-lists the
                                // exact named catalog (tools, or the cache-only resources
                                // snapshot) before that upstream's downstream notification is
                                // forwarded, so peers never recompute a visible contract
                                // against a stale cache. Prompts take the same path: the
                                // worker re-lists the cached prompt source Code Mode reads,
                                // and one upstream's notifications stay ordered.
                                Ok(UpstreamNotificationEvent::ToolListChanged { upstream }) => {
                                    refresher.schedule(&upstream, ListChangedKinds::TOOLS);
                                }
                                Ok(UpstreamNotificationEvent::PromptListChanged { upstream }) => {
                                    refresher.schedule(&upstream, ListChangedKinds::PROMPTS);
                                }
                                Ok(UpstreamNotificationEvent::ResourceListChanged { upstream }) => {
                                    refresher.schedule(&upstream, ListChangedKinds::RESOURCES);
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                    if reconciliation.is_empty() {
                                        let notifier = self.clone();
                                        let pool = Arc::clone(&pool);
                                        reconciliation.spawn(async move {
                                            let mut work = NotifierWork::admit(notifier.peers.catalog_drain()).await;
                                            notifier.reconcile_after_notification_lag(&pool, skipped).await;
                                            work.complete();
                                        });
                                    }
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                                Ok(_) => {}
                            }
                        }
                    }
                }
            }
            // The resource future is dropped before nested task shutdown.
            // Abort-on-pool-swap behavior is preserved but now joined.
            reconciliation.abort_all();
            while let Some(result) = reconciliation.join_next().await {
                if result.is_err_and(|error| error.is_panic())
                    && let Some(source) = self.peers.catalog_drain()
                {
                    source.mark_unknown();
                }
            }
            refresher.shutdown().await;
            if stop {
                break;
            }
        }
    }

    #[cfg(feature = "gateway")]
    pub async fn run(self, rx: mpsc::UnboundedReceiver<CatalogChangeEvent>) {
        self.run_with_cancel(rx, tokio_util::sync::CancellationToken::new())
            .await;
    }

    #[cfg(feature = "gateway")]
    pub(crate) async fn run_with_cancel(
        self,
        mut rx: mpsc::UnboundedReceiver<CatalogChangeEvent>,
        cancel: tokio_util::sync::CancellationToken,
    ) {
        tracing::info!(
            surface = "mcp",
            service = "peers",
            action = "notifier.start",
            subsystem = "mcp_server",
            phase = "peer_notifier.start",
            "starting MCP peer catalog-change notifier"
        );
        loop {
            let event = tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                event = rx.recv() => event,
            };
            let Some(event) = event else { break };
            self.notify_catalog_changes(&event.diff, event.source).await;
        }
        tracing::info!(
            surface = "mcp",
            service = "peers",
            action = "notifier.stop",
            subsystem = "mcp_server",
            phase = "peer_notifier.stop",
            "MCP peer catalog-change notifier stopped"
        );
    }

    /// Hands the diff to the coalescer rather than fanning out immediately: a
    /// reconcile commonly produces several triggers for one net visible change,
    /// and a notification delivered into an open turn invalidates the binding
    /// that turn is using. See `catalog_coalesce`.
    #[cfg(feature = "gateway")]
    async fn notify_catalog_changes(&self, diff: &GatewayCatalogDiff, source: &'static str) {
        crate::mcp::catalog_coalesce::schedule_catalog_notification(
            &self.peers,
            diff.into(),
            source,
        );
    }

    /// Forward one upstream's completed `list_changed` refresh. Tools stay a
    /// global signal (every peer re-evaluates its own contract hash), while
    /// resources and prompts are scoped to peers whose route allows the
    /// upstream; `for_upstream` applies exactly that split, so all three kinds
    /// share one call.
    #[cfg(feature = "gateway")]
    fn forward_list_changed(
        &self,
        upstream: &str,
        kinds: crate::dispatch::upstream::pool::ListChangedKinds,
    ) {
        self.notify_upstream_catalog_change(
            kinds.tools,
            kinds.resources,
            kinds.prompts,
            upstream.to_string(),
        );
    }

    #[cfg(feature = "gateway")]
    fn notify_upstream_catalog_change(
        &self,
        tools_changed: bool,
        resources_changed: bool,
        prompts_changed: bool,
        upstream: String,
    ) {
        crate::mcp::catalog_coalesce::schedule_catalog_notification(
            &self.peers,
            crate::mcp::catalog_notifications::CatalogNotificationChanges::new(
                tools_changed,
                resources_changed,
                prompts_changed,
            )
            .for_upstream(upstream),
            labby_runtime::catalog_notify::SOURCE_UPSTREAM_SUBSCRIPTION,
        );
    }

    #[cfg(feature = "gateway")]
    async fn reconcile_after_notification_lag(
        &self,
        pool: &crate::dispatch::upstream::pool::UpstreamPool,
        skipped: u64,
    ) {
        use futures::StreamExt;

        const RECONCILE_TIMEOUT: Duration = Duration::from_secs(30);
        let started = std::time::Instant::now();
        tracing::warn!(
            surface = "mcp",
            service = "peers",
            action = "catalog.reconcile.start",
            phase = "broadcast_lag",
            skipped,
            timeout_ms = RECONCILE_TIMEOUT.as_millis(),
            "upstream notification relay lagged; reconciling authoritative catalogs"
        );

        let reconcile = async {
            let tool_names = pool
                .routable_upstream_names(
                    crate::dispatch::upstream::types::UpstreamCapability::Tools,
                )
                .await;
            let tool_refreshes =
                futures::stream::iter(tool_names)
                    .map(|upstream| async move {
                        pool.refresh_tools_after_list_changed(&upstream).await
                    })
                    .buffer_unordered(8)
                    .collect::<Vec<_>>();
            let (resources, prompts, tool_results) = tokio::join!(
                pool.list_upstream_resources(),
                pool.list_upstream_prompts(&[]),
                tool_refreshes,
            );
            let refreshed_tools = tool_results
                .into_iter()
                .filter(|refreshed| *refreshed)
                .count();
            (refreshed_tools, resources.len(), prompts.len())
        };

        match bounded_lag_reconciliation(RECONCILE_TIMEOUT, reconcile).await {
            Ok((refreshed_tools, resource_count, prompt_count)) => {
                tracing::info!(
                    surface = "mcp",
                    service = "peers",
                    action = "catalog.reconcile.finish",
                    phase = "broadcast_lag",
                    outcome = "success",
                    skipped,
                    refreshed_tools,
                    resource_count,
                    prompt_count,
                    elapsed_ms = started.elapsed().as_millis(),
                    "reconciled authoritative catalogs after notification lag"
                );
                self.notify_catalog_changes(
                    &lag_reconciliation_diff(),
                    labby_runtime::catalog_notify::SOURCE_UPSTREAM_NOTIFICATION_LAG,
                )
                .await;
            }
            Err(_) => {
                tracing::warn!(
                    surface = "mcp",
                    service = "peers",
                    action = "catalog.reconcile.finish",
                    phase = "broadcast_lag",
                    outcome = "timeout_partial_unknown",
                    convergence_scheduled = true,
                    skipped,
                    timeout_ms = RECONCILE_TIMEOUT.as_millis(),
                    elapsed_ms = started.elapsed().as_millis(),
                    "catalog reconciliation timed out after notification lag; caches may be partially refreshed"
                );
                // The refresh futures can update one cache before another one
                // reaches the outer deadline. Always signal all catalog kinds
                // after timeout so no partial mutation remains unpublished.
                self.notify_catalog_changes(
                    &lag_reconciliation_diff(),
                    labby_runtime::catalog_notify::SOURCE_UPSTREAM_NOTIFICATION_LAG,
                )
                .await;
            }
        }
    }
}

#[cfg(all(test, feature = "gateway"))]
mod lag_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{bounded_lag_reconciliation, lag_reconciliation_diff};

    #[tokio::test]
    async fn forced_broadcast_lag_requires_reconciliation_of_every_catalog_class() {
        let (tx, mut rx) = tokio::sync::broadcast::channel(1);
        tx.send("first").expect("receiver exists");
        tx.send("contract-changing-final-event")
            .expect("receiver exists");

        let error = rx.recv().await.expect_err("receiver must report lag");
        assert!(matches!(
            error,
            tokio::sync::broadcast::error::RecvError::Lagged(1)
        ));
        let recovery = lag_reconciliation_diff();
        assert!(recovery.tools_changed);
        assert!(recovery.resources_changed);
        assert!(recovery.prompts_changed);
        assert_eq!(
            rx.recv().await.expect("latest event remains available"),
            "contract-changing-final-event"
        );
    }

    #[tokio::test]
    async fn timeout_after_partial_refresh_still_requires_all_catalog_convergence() {
        let cache_mutated = Arc::new(AtomicBool::new(false));
        let mutation = Arc::clone(&cache_mutated);
        let result = bounded_lag_reconciliation(std::time::Duration::from_millis(10), async move {
            mutation.store(true, Ordering::SeqCst);
            std::future::pending::<()>().await;
        })
        .await;

        assert!(result.is_err(), "synthetic partial refresh must time out");
        assert!(
            cache_mutated.load(Ordering::SeqCst),
            "one authoritative cache changed before the timeout"
        );
        let convergence = lag_reconciliation_diff();
        assert!(convergence.tools_changed);
        assert!(convergence.resources_changed);
        assert!(convergence.prompts_changed);
    }
}

/// End-to-end regressions for the real upstream-notification consumer.
///
/// The per-upstream worker machinery is unit-tested inside `labby-gateway`.
/// What can only be proven here is the property this consumer owns: its
/// `notifications.recv()` arms never await an upstream RPC, so a blocked
/// re-list on one upstream cannot stall another upstream's events. Putting a
/// `refresh_*_after_list_changed(&upstream).await` back into this loop makes
/// these tests hang until their deadline and fail.
#[cfg(all(test, feature = "gateway", feature = "proxy-testkit"))]
mod upstream_notification_consumer_tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use labby_gateway::upstream::pool::notification_testkit::{
        SubscriptionServer, add_subscription_server,
    };
    use labby_gateway::upstream::pool::{UpstreamNotificationEvent, UpstreamPool};

    use super::PeerNotifier;

    /// Generous, for setup steps whose only failure mode is never happening.
    const DEADLINE: Duration = Duration::from_secs(30);

    /// The bound that carries the actual regression, so it cannot be generous.
    /// A blocked re-list does *not* wedge a serialized consumer forever: the
    /// listing is itself bounded by `catalog_listing_timeout` (10 s), so an
    /// inline-refresh consumer recovers after that and would satisfy any
    /// larger deadline. This must stay comfortably below that timeout while
    /// leaving room for an in-process refresh, which takes milliseconds.
    /// Measured: ~0.3 s detached, ~10 s inline.
    const UNBLOCKED_BOUND: Duration = Duration::from_secs(5);

    async fn spawn_consumer(
        notifier: PeerNotifier,
        pool: &Arc<UpstreamPool>,
    ) -> tokio::task::JoinHandle<()> {
        let runtime = crate::dispatch::gateway::manager::GatewayRuntimeHandle::default();
        runtime.swap(Some(Arc::clone(pool))).await;
        tokio::spawn(notifier.run_upstream_notifications(runtime))
    }

    /// Republish `event` until `observed`, because the consumer subscribes to
    /// the broadcast bus only once its task is first polled and the bus drops
    /// events that predate a receiver. Re-delivery is harmless: repeats for one
    /// upstream coalesce. This cannot mask the regression under test — an
    /// inline-refresh consumer is blocked on the gate and would not process a
    /// republished event either.
    async fn publish_until(
        pool: &Arc<UpstreamPool>,
        event: UpstreamNotificationEvent,
        label: &str,
        mut observed: impl FnMut() -> bool,
    ) {
        tokio::time::timeout(DEADLINE, async {
            while !observed() {
                pool.publish_notification_event(event.clone());
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{label}"));
    }

    #[tokio::test]
    async fn a_blocked_upstream_refresh_does_not_stall_another_upstreams_event() {
        let pool = Arc::new(UpstreamPool::new());
        let slow = SubscriptionServer::accepting();
        let fast = SubscriptionServer::accepting();
        add_subscription_server(&pool, "slow", slow.clone()).await;
        add_subscription_server(&pool, "fast", fast.clone()).await;
        // `slow`'s resources/list blocks indefinitely; `fast` has a new tool
        // waiting to be discovered by its own re-list.
        slow.close_resource_list_gate();
        fast.replace_tools_and_notify(&["added_after_list_changed"])
            .await;
        let consumer = spawn_consumer(PeerNotifier::default(), &pool).await;

        publish_until(
            &pool,
            UpstreamNotificationEvent::ResourceListChanged {
                upstream: "slow".to_string(),
            },
            "the slow upstream's re-list is in flight",
            || slow.resource_list_calls.load(Ordering::SeqCst) >= 1,
        )
        .await;

        // The consumer has demonstrably subscribed, so one publish suffices.
        pool.publish_notification_event(UpstreamNotificationEvent::ToolListChanged {
            upstream: "fast".to_string(),
        });
        // The consumer must dispatch this while the other upstream's RPC is
        // still outstanding. The refreshed catalog is the observable proof, and
        // it is also what the ordering guarantee promises happens before this
        // upstream's notification is forwarded.
        tokio::time::timeout(UNBLOCKED_BOUND, async {
            loop {
                let tools = pool
                    .healthy_tools_for_upstream("fast")
                    .await
                    .into_iter()
                    .map(|tool| tool.tool.name.to_string())
                    .collect::<Vec<_>>();
                if tools == ["added_after_list_changed"] {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the fast upstream is refreshed while the slow one is blocked");
        assert_eq!(
            pool.cached_upstream_resources_allowed(None).await.len(),
            0,
            "the blocked upstream published nothing while its re-list is outstanding"
        );

        slow.open_resource_list_gate();
        consumer.abort();
    }

    #[tokio::test]
    async fn resource_updates_are_journaled_while_a_refresh_is_blocked() {
        let pool = Arc::new(UpstreamPool::new());
        let slow = SubscriptionServer::accepting();
        add_subscription_server(&pool, "slow", slow.clone()).await;
        slow.close_resource_list_gate();
        let notifier = PeerNotifier::default();
        let peers = notifier.peers.clone();
        let consumer = spawn_consumer(notifier, &pool).await;

        publish_until(
            &pool,
            UpstreamNotificationEvent::ResourceListChanged {
                upstream: "slow".to_string(),
            },
            "the slow upstream's re-list is in flight",
            || slow.resource_list_calls.load(Ordering::SeqCst) >= 1,
        )
        .await;

        // A different edge event, queued on the same bus behind the blocked
        // refresh. Under an inline refresh it would wait out the whole
        // `catalog_listing_timeout`.
        pool.publish_notification_event(UpstreamNotificationEvent::ResourceUpdated {
            upstream: "other".to_string(),
            uri: "lab://upstream/other/thing".to_string(),
        });
        tokio::time::timeout(UNBLOCKED_BOUND, async {
            while peers.recent_resource_update_count().await == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("resource updates are delivered while another upstream's re-list blocks");

        slow.open_resource_list_gate();
        consumer.abort();
    }
}

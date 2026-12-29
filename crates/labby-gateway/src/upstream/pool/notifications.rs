//! Upstream notification subscriptions and the pool-level event bus.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::stream;
use rmcp::model::{ErrorCode, ProtocolVersion, ServerNotification, SubscriptionFilter};
use rmcp::service::ServiceError;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use super::super::types::UpstreamCapability;
use super::UpstreamPool;
use super::catalog_pagination;
use super::helpers::{DISCOVERY_TIMEOUT, bare_upstream_resource_uri};
use super::tools::MAX_UPSTREAM_TOOLS;

const NOTIFICATION_EVENT_CAPACITY: usize = 1024;
const SUBSCRIPTION_RECONCILE_CONCURRENCY: usize = 8;
const SUBSCRIPTION_STABLE_INTERVAL: Duration = Duration::from_secs(30);

pub(super) fn subscription_retry_delay(upstream: &str, attempt: u32) -> Duration {
    let base = labby_runtime::backoff::reprobe_backoff(attempt);
    let seed = upstream
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
        ^ u64::from(attempt);
    labby_runtime::backoff::jitter_delay(base, seed)
}

pub(super) fn next_subscription_retry_attempt(attempt: u32, established_for: Duration) -> u32 {
    if established_for >= SUBSCRIPTION_STABLE_INTERVAL {
        0
    } else {
        attempt.saturating_add(1)
    }
}

pub(super) fn subscription_listen_supported_protocol(version: &ProtocolVersion) -> bool {
    version == &ProtocolVersion::V_2026_07_28
}

pub(super) fn terminal_subscription_listen_error(error: &ServiceError, retry_attempt: u32) -> bool {
    match error {
        ServiceError::TransportClosed => true,
        ServiceError::McpError(error) if error.code == ErrorCode::METHOD_NOT_FOUND => true,
        ServiceError::McpError(error) if error.code == ErrorCode::INVALID_PARAMS => {
            retry_attempt > 0
        }
        ServiceError::McpError(error) if error.code == ErrorCode::INTERNAL_ERROR => error
            .message
            .to_ascii_lowercase()
            .contains("subscription limit reached"),
        _ => false,
    }
}

/// A notification observed on an upstream MCP connection and normalized for
/// downstream gateway consumers.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum UpstreamNotificationEvent {
    ToolListChanged {
        upstream: String,
    },
    PromptListChanged {
        upstream: String,
    },
    ResourceListChanged {
        upstream: String,
    },
    ResourceUpdated {
        upstream: String,
        uri: String,
    },
    /// An extension (or `experimental`) notification an upstream pushed
    /// outside any request, already tagged with
    /// [`super::extensions::UPSTREAM_META_KEY`]. Consumers deliver it only to
    /// sessions whose route exposes `upstream` and whose client declared the
    /// extension.
    Extension {
        upstream: String,
        notification: super::extensions::ExtensionNotification,
    },
}

impl UpstreamPool {
    pub(super) fn notification_channel() -> (
        broadcast::Sender<UpstreamNotificationEvent>,
        broadcast::Receiver<UpstreamNotificationEvent>,
    ) {
        broadcast::channel(NOTIFICATION_EVENT_CAPACITY)
    }

    /// Subscribe to normalized upstream notifications. Receivers are cheap and
    /// independent; a slow consumer cannot block upstream MCP connections.
    pub fn subscribe_notifications(&self) -> broadcast::Receiver<UpstreamNotificationEvent> {
        self.notification_tx.subscribe()
    }

    /// Publish an event onto the normalized notification bus as an upstream
    /// connection would.
    ///
    /// The bus's consumer lives in the `labby` crate, so proving that consumer
    /// never awaits an upstream RPC needs a way to put an event on the bus
    /// without racing a real subscription handshake.
    #[cfg(any(test, feature = "testkit"))]
    pub fn publish_notification_event(&self, event: UpstreamNotificationEvent) {
        drop(self.notification_tx.send(event));
    }

    /// Refresh the cached resources of one exact upstream after it reports
    /// `resources/list_changed`.
    ///
    /// Downstream resources/list reads cached snapshots, so the notification
    /// consumer must refresh the named source before forwarding list_changed.
    /// Every subject's cached catalog for the upstream is dropped first, so a
    /// subject-scoped listing re-fetches even when the upstream has no pooled
    /// connection to re-list.
    ///
    /// Returns `true` when the upstream was re-listed over its pooled
    /// connection and its resources capability is healthy afterwards. Returns
    /// `false` when it has no current pooled connection (OAuth-only or
    /// disconnected) or the listing failed; a failed listing removes the
    /// cached source, so cached listings withhold that upstream's rows until
    /// the next successful re-list rather than serving stale ones. An HTTP 429
    /// is no failure: the rows and their health stay as they were.
    pub async fn refresh_resources_after_list_changed(&self, upstream: &str) -> bool {
        let cleared = self.invalidate_subject_resource_catalogs(upstream).await;
        let allowed = BTreeSet::from([upstream.to_string()]);
        if self
            .observe_connection_catalog_entry(upstream)
            .await
            .is_none()
        {
            tracing::debug!(
                upstream,
                subject_catalogs_cleared = cleared,
                "resources/list_changed for an upstream without a pooled connection; nothing to re-list"
            );
            return false;
        }
        self.refresh_resource_snapshots_allowed(Some(&allowed))
            .await;
        self.catalog
            .read()
            .await
            .get(upstream)
            .is_some_and(|entry| {
                entry.resource_health.is_routable() && entry.resource_last_error.is_none()
            })
    }

    /// Re-list one exact upstream after it reports tools/list_changed and
    /// atomically replace only that upstream's cached tools. Returns `true`
    /// when the replacement was published, `false` when the upstream has no
    /// current pooled connection or the listing failed.
    ///
    /// The notification event bus has two producers: the shared
    /// subscriptions/listen connection and request-scoped relay connections.
    /// Its consumer calls this method before evaluating downstream catalog
    /// contracts so both paths observe the updated tools without bypassing the
    /// visible-contract suppression invariant.
    pub async fn refresh_tools_after_list_changed(&self, upstream: &str) -> bool {
        let Some(observed) = self.observe_connection_catalog_entry(upstream).await else {
            return false;
        };
        let tools = match catalog_pagination::list_tools(
            &observed.peer,
            DISCOVERY_TIMEOUT,
            MAX_UPSTREAM_TOOLS,
        )
        .await
        {
            Ok(tools) => tools,
            Err(error) => {
                let kind = error.kind();
                let rate_limited = error.is_rate_limit();
                let error = format!(
                    "tool-list refresh after list-changed signal failed: {}",
                    error.bounded_text()
                );
                if rate_limited {
                    self.hold_observed_after_call_rate_limit(&observed, &error)
                        .await;
                } else {
                    self.apply_to_observed_entry(&observed, |entry| {
                        super::health::record_failure_on_entry(
                            upstream,
                            entry,
                            UpstreamCapability::Tools,
                            error.clone(),
                        );
                    })
                    .await;
                }
                tracing::warn!(upstream, kind, error = %error, "upstream tool-list refresh failed");
                return false;
            }
        };
        let tool_count = tools.len();
        if !self.publish_observed_tools(&observed, tools).await {
            return false;
        }
        tracing::debug!(
            upstream,
            tool_count,
            "refreshed upstream tools after list-changed signal"
        );
        true
    }

    /// Snapshot the gateway-facing resource URIs for which an upstream has
    /// actually acknowledged notification delivery.
    pub fn subscribable_resource_uris_snapshot(&self) -> Arc<BTreeMap<String, BTreeSet<String>>> {
        self.subscribable_resource_uris.load_full()
    }

    pub(super) fn gateway_resource_uri(upstream: &str, native_uri: &str) -> String {
        if native_uri.starts_with("ui://") {
            native_uri.to_string()
        } else {
            format!(
                "lab://upstream/{upstream}/{}",
                bare_upstream_resource_uri(native_uri)
            )
        }
    }

    fn store_subscribable_resource_snapshot(&self, accepted: &HashMap<String, BTreeSet<String>>) {
        let mut snapshot = BTreeMap::<String, BTreeSet<String>>::new();
        for (upstream, uris) in accepted {
            for uri in uris {
                snapshot
                    .entry(Self::gateway_resource_uri(upstream, uri))
                    .or_default()
                    .insert(upstream.clone());
            }
        }
        self.subscribable_resource_uris.store(Arc::new(snapshot));
    }

    /// Atomically replace an upstream's active subscription generation and
    /// retire the prior generation's published acknowledgement.
    pub(super) async fn begin_subscription_generation(
        &self,
        upstream: &str,
    ) -> Arc<CancellationToken> {
        let generation = Arc::new(CancellationToken::new());
        let mut generations = self.subscription_tasks.write().await;
        // Retirement closes admission before taking this map's write lock.
        // A registration that raced ahead is visible to cancellation; a
        // registration that arrives after retirement publishes nothing.
        if self.subscription_workers.is_closed() {
            generation.cancel();
            return generation;
        }
        if let Some(previous) = generations.insert(upstream.to_string(), generation.clone()) {
            previous.cancel();
        }
        let mut resources = self.subscription_resources.write().await;
        resources.remove(upstream);
        self.store_subscribable_resource_snapshot(&resources);
        generation
    }

    /// Publish an acknowledgement only while `generation` still owns this
    /// upstream. Holding the generation read lock through the snapshot store
    /// makes ownership validation and publication one atomic state transition.
    pub(super) async fn record_subscription_resources_if_current(
        &self,
        upstream: &str,
        generation: &Arc<CancellationToken>,
        accepted: &SubscriptionFilter,
    ) -> bool {
        let generations = self.subscription_tasks.read().await;
        if !generations
            .get(upstream)
            .is_some_and(|current| Arc::ptr_eq(current, generation))
        {
            return false;
        }
        let accepted_resources = accepted
            .resource_subscriptions
            .clone()
            .unwrap_or_default()
            .into_iter()
            .collect::<BTreeSet<_>>();
        let mut resources = self.subscription_resources.write().await;
        resources.insert(upstream.to_string(), accepted_resources);
        self.store_subscribable_resource_snapshot(&resources);
        true
    }

    /// Clear an acknowledgement only while `generation` still owns this
    /// upstream, so teardown from an older task cannot erase a newer ack.
    pub(super) async fn clear_subscription_resources_if_current(
        &self,
        upstream: &str,
        generation: &Arc<CancellationToken>,
    ) -> bool {
        let generations = self.subscription_tasks.read().await;
        if !generations
            .get(upstream)
            .is_some_and(|current| Arc::ptr_eq(current, generation))
        {
            return false;
        }
        let mut resources = self.subscription_resources.write().await;
        resources.remove(upstream);
        self.store_subscribable_resource_snapshot(&resources);
        true
    }

    fn subscription_filter_is_empty(filter: &SubscriptionFilter) -> bool {
        filter.tools_list_changed != Some(true)
            && filter.prompts_list_changed != Some(true)
            && filter.resources_list_changed != Some(true)
            && filter
                .resource_subscriptions
                .as_ref()
                .is_none_or(Vec::is_empty)
            && !filter
                .extensions
                .keys()
                .any(|key| filter.extension_enabled(key))
    }

    /// Start or replace the long-lived subscriptions/listen consumer for one
    /// shared upstream connection. The requested filter is rebuilt from the
    /// current catalog each time so newly discovered resource URIs become
    /// deliverable without restarting Labby.
    pub(super) async fn refresh_upstream_subscription(&self, upstream: &str) {
        let Some(worker) = self.subscription_workers.admit() else {
            return;
        };
        let generation = self.begin_subscription_generation(upstream).await;
        if generation.is_cancelled() {
            return;
        }

        let connection = {
            let connections = self.connections.read().await;
            connections
                .get(upstream)
                .map(|connection| (connection.peer.clone(), connection.incarnation))
        };
        let Some((peer, incarnation)) = connection else {
            return;
        };
        let Some(server_info) = peer.peer_info() else {
            return;
        };
        if !subscription_listen_supported_protocol(&server_info.protocol_version) {
            // A legacy upstream sends list_changed on the pooled connection
            // itself (see `legacy_client::PooledLegacyEvents`); resource
            // updates need a `resources/subscribe` per URI first.
            tracing::debug!(
                upstream,
                protocol_version = %server_info.protocol_version,
                "using legacy resources/subscribe instead of subscriptions/listen"
            );
            let capabilities = server_info.capabilities.clone();
            self.refresh_legacy_resource_subscriptions(
                upstream,
                incarnation,
                generation,
                peer,
                &capabilities,
                worker,
            )
            .await;
            return;
        }

        let resource_uris = {
            let catalog = self.catalog.read().await;
            catalog
                .get(upstream)
                .filter(|entry| entry.proxy_resources)
                .map(|entry| entry.resource_uris.clone())
                .unwrap_or_default()
        };
        let mut requested = SubscriptionFilter::builder()
            .tools_list_changed()
            .prompts_list_changed()
            .resources_list_changed()
            .resource_subscriptions(resource_uris)
            .build()
            .supported_by(&server_info.capabilities);
        if super::events::server_announces_events_list_changed(&server_info.capabilities) {
            requested.extensions.insert(
                super::events::EVENTS_LIST_CHANGED_FILTER.to_owned(),
                serde_json::Value::Bool(true),
            );
        }
        if Self::subscription_filter_is_empty(&requested) {
            return;
        }

        // Publish the initial acknowledgement before discovery returns. An
        // outer Labby may immediately open its own subscription after listing
        // resources; deferring this handshake to the background creates a
        // multi-hop race where the middle gateway temporarily rejects an exact
        // resource URI that its leaf has already accepted.
        let initial_established = tokio::select! {
            biased;
            () = generation.cancelled() => return,
            result = async {
                // A real remote subscription has a long-lived outcome
                // outside the ordinary request/answer settlement scope.
                // Do not withdraw for an empty/cancelled filter.
                if let Some(source) = &self.rolling_source {
                    source.mark_unknown();
                }
                tokio::time::timeout(DISCOVERY_TIMEOUT, peer.listen(requested.clone())).await
            } => result,
        };
        let initial_subscription = match initial_established {
            Ok(Ok(mut subscription)) => {
                if !self
                    .record_subscription_resources_if_current(
                        upstream,
                        &generation,
                        subscription.acknowledged(),
                    )
                    .await
                {
                    drop(tokio::time::timeout(DISCOVERY_TIMEOUT, subscription.cancel()).await);
                    return;
                }
                Some(subscription)
            }
            Ok(Err(error)) => {
                if terminal_subscription_listen_error(&error, 0) {
                    tracing::warn!(
                        upstream,
                        error = %error,
                        "upstream does not support a usable subscriptions/listen stream; retries suppressed"
                    );
                    return;
                }
                tracing::warn!(
                    upstream,
                    error = %error,
                    "failed to establish initial upstream subscriptions/listen stream"
                );
                None
            }
            Err(_) => {
                tracing::warn!(
                    upstream,
                    timeout_secs = DISCOVERY_TIMEOUT.as_secs(),
                    "timed out establishing initial upstream subscriptions/listen stream"
                );
                None
            }
        };

        let pool = self.clone();
        let upstream = upstream.to_string();
        tokio::spawn(async move {
            let _worker = worker;
            let mut initial_subscription = initial_subscription;
            let mut retry_attempt = 0_u32;
            if initial_subscription.is_none() {
                let delay = subscription_retry_delay(&upstream, retry_attempt);
                retry_attempt = retry_attempt.saturating_add(1);
                tracing::warn!(
                    surface = "dispatch",
                    service = "upstream.pool",
                    action = "subscription.listen",
                    phase = "retry_wait",
                    upstream = %upstream,
                    retry_attempt,
                    delay_ms = delay.as_millis(),
                    "upstream subscription reconnect scheduled"
                );
                tokio::select! {
                    biased;
                    () = generation.cancelled() => return,
                    () = tokio::time::sleep(delay) => {}
                }
            }
            loop {
                let (mut subscription, publish_acknowledgement) = match initial_subscription.take()
                {
                    Some(subscription) => (subscription, false),
                    None => {
                        let established = tokio::select! {
                            biased;
                            () = generation.cancelled() => break,
                            result = tokio::time::timeout(
                                DISCOVERY_TIMEOUT,
                                peer.listen(requested.clone()),
                            ) => result,
                        };
                        let subscription = match established {
                            Ok(Ok(subscription)) => subscription,
                            Ok(Err(error)) => {
                                if terminal_subscription_listen_error(&error, retry_attempt) {
                                    tracing::warn!(
                                        upstream = %upstream,
                                        error = %error,
                                        retry_attempt,
                                        "upstream subscriptions/listen failure is not retryable on this connection; retries suppressed"
                                    );
                                    let _ = pool
                                        .clear_subscription_resources_if_current(
                                            &upstream,
                                            &generation,
                                        )
                                        .await;
                                    return;
                                }
                                tracing::warn!(
                                    upstream = %upstream,
                                    error = %error,
                                    retry_attempt,
                                    "failed to establish upstream subscriptions/listen stream"
                                );
                                if !pool
                                    .clear_subscription_resources_if_current(&upstream, &generation)
                                    .await
                                {
                                    return;
                                }
                                let delay = subscription_retry_delay(&upstream, retry_attempt);
                                retry_attempt = retry_attempt.saturating_add(1);
                                tracing::warn!(
                                    surface = "dispatch",
                                    service = "upstream.pool",
                                    action = "subscription.listen",
                                    phase = "retry_wait",
                                    upstream = %upstream,
                                    retry_attempt,
                                    delay_ms = delay.as_millis(),
                                    "upstream subscription reconnect scheduled"
                                );
                                tokio::select! {
                                    biased;
                                    () = generation.cancelled() => break,
                                    () = tokio::time::sleep(delay) => continue,
                                }
                            }
                            Err(_) => {
                                tracing::warn!(
                                    upstream = %upstream,
                                    retry_attempt,
                                    timeout_ms = DISCOVERY_TIMEOUT.as_millis(),
                                    "timed out establishing upstream subscriptions/listen stream"
                                );
                                if !pool
                                    .clear_subscription_resources_if_current(&upstream, &generation)
                                    .await
                                {
                                    return;
                                }
                                let delay = subscription_retry_delay(&upstream, retry_attempt);
                                retry_attempt = retry_attempt.saturating_add(1);
                                tracing::warn!(
                                    surface = "dispatch",
                                    service = "upstream.pool",
                                    action = "subscription.listen",
                                    phase = "retry_wait",
                                    upstream = %upstream,
                                    retry_attempt,
                                    delay_ms = delay.as_millis(),
                                    "upstream subscription reconnect scheduled"
                                );
                                tokio::select! {
                                    biased;
                                    () = generation.cancelled() => break,
                                    () = tokio::time::sleep(delay) => continue,
                                }
                            }
                        };
                        (subscription, true)
                    }
                };

                let established_at = tokio::time::Instant::now();

                if publish_acknowledgement {
                    if !pool
                        .record_subscription_resources_if_current(
                            &upstream,
                            &generation,
                            subscription.acknowledged(),
                        )
                        .await
                    {
                        drop(tokio::time::timeout(DISCOVERY_TIMEOUT, subscription.cancel()).await);
                        return;
                    }
                }

                loop {
                    let next = tokio::select! {
                        biased;
                        () = generation.cancelled() => {
                            drop(tokio::time::timeout(DISCOVERY_TIMEOUT, subscription.cancel()).await);
                            let _ = pool.clear_subscription_resources_if_current(
                                &upstream,
                                &generation,
                            ).await;
                            return;
                        }
                        result = subscription.next() => result,
                    };
                    match next {
                        Ok(Some(ServerNotification::ToolListChangedNotification(_))) => {
                            drop(pool.notification_tx.send(
                                UpstreamNotificationEvent::ToolListChanged {
                                    upstream: upstream.clone(),
                                },
                            ));
                        }
                        Ok(Some(ServerNotification::PromptListChangedNotification(_))) => {
                            drop(pool.notification_tx.send(
                                UpstreamNotificationEvent::PromptListChanged {
                                    upstream: upstream.clone(),
                                },
                            ));
                        }
                        Ok(Some(ServerNotification::ResourceListChangedNotification(_))) => {
                            drop(pool.notification_tx.send(
                                UpstreamNotificationEvent::ResourceListChanged {
                                    upstream: upstream.clone(),
                                },
                            ));
                        }
                        Ok(Some(ServerNotification::ResourceUpdatedNotification(notification))) => {
                            let uri =
                                Self::gateway_resource_uri(&upstream, &notification.params.uri);
                            drop(pool.notification_tx.send(
                                UpstreamNotificationEvent::ResourceUpdated {
                                    upstream: upstream.clone(),
                                    uri,
                                },
                            ));
                        }
                        Ok(Some(ServerNotification::CustomNotification(mut notification)))
                            if !super::extensions::is_core_method(
                                notification.method.trim_start_matches("notifications/"),
                            ) =>
                        {
                            super::extensions::attribute_notification(&mut notification, &upstream);
                            drop(
                                pool.notification_tx
                                    .send(UpstreamNotificationEvent::Extension {
                                        upstream: upstream.clone(),
                                        notification: notification.into(),
                                    }),
                            );
                        }
                        Ok(Some(other)) => {
                            tracing::debug!(
                                upstream = %upstream,
                                notification = ?other,
                                "ignoring non-subscription notification on listen stream"
                            );
                        }
                        Ok(None) => break,
                        Err(error) => {
                            tracing::warn!(
                                upstream = %upstream,
                                error = %error,
                                "upstream notification subscription ended with error"
                            );
                            break;
                        }
                    }
                }

                if !pool
                    .clear_subscription_resources_if_current(&upstream, &generation)
                    .await
                {
                    return;
                }
                retry_attempt =
                    next_subscription_retry_attempt(retry_attempt, established_at.elapsed());
                let delay = subscription_retry_delay(&upstream, retry_attempt);
                tokio::select! {
                    biased;
                    () = generation.cancelled() => break,
                    () = tokio::time::sleep(delay) => {}
                }
            }
            let _ = pool
                .clear_subscription_resources_if_current(&upstream, &generation)
                .await;
        });
    }

    /// Refresh multiple upstream acknowledgements in parallel. Each refresh
    /// still completes its initial handshake before this batch returns, while
    /// independent 15-second deadlines no longer accumulate serially.
    pub(super) async fn refresh_upstream_subscriptions_concurrently(&self, upstreams: Vec<String>) {
        stream::iter(upstreams.into_iter().collect::<BTreeSet<_>>())
            .for_each_concurrent(
                Some(SUBSCRIPTION_RECONCILE_CONCURRENCY),
                |upstream| async move {
                    self.refresh_upstream_subscription(&upstream).await;
                },
            )
            .await;
    }

    pub(super) async fn cancel_all_upstream_subscriptions(&self) {
        self.subscription_workers.close();
        self.subscription_reconcile_cancel.cancel();
        let tasks = {
            let mut generations = self.subscription_tasks.write().await;
            let tasks = generations
                .drain()
                .map(|(_, token)| token)
                .collect::<Vec<_>>();
            let mut resources = self.subscription_resources.write().await;
            resources.clear();
            self.store_subscribable_resource_snapshot(&resources);
            tasks
        };
        for token in tasks {
            token.cancel();
        }
        // Includes admitted setup and queued batches, not just listeners whose
        // generation had already been published. A local join is not remote
        // cancellation acknowledgement.
        self.subscription_workers.wait().await;
    }

    #[cfg(test)]
    pub(super) async fn set_subscription_resources_for_test(
        &self,
        values: HashMap<String, BTreeSet<String>>,
    ) {
        let mut resources = self.subscription_resources.write().await;
        *resources = values;
        self.store_subscribable_resource_snapshot(&resources);
    }
}

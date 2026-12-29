//! Resource subscriptions on a pooled legacy upstream connection.
//!
//! A 2026-07-28 upstream delivers `notifications/resources/updated` on
//! `subscriptions/listen`. A legacy (`initialize`) upstream that declared
//! `resources.subscribe` delivers it on the connection itself, after a
//! `resources/subscribe` for each URI. Labby subscribes to every resource URI
//! in the upstream's catalog over the shared pooled connection, records the
//! accepted URIs exactly as an acknowledged listen filter would, and the
//! pooled connection's handler publishes the updates
//! (see [`super::legacy_client::PooledLegacyEvents`]).

// `resources/subscribe` is legacy-only by design; this module exists for it.
#![allow(deprecated)]

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt;
use futures::stream;
use rmcp::RoleClient;
use rmcp::model::{
    ServerCapabilities, SubscribeRequestParams, SubscriptionFilter, UnsubscribeRequestParams,
};
use rmcp::service::Peer;
use tokio_util::sync::CancellationToken;
use tokio_util::task::task_tracker::TaskTrackerToken;

use super::UpstreamPool;
use super::helpers::DISCOVERY_TIMEOUT;
use super::incarnation::ConnectionIncarnation;

/// Below the per-upstream call limit, because each subscribe holds a call
/// permit: a slow upstream must still have room for tool calls.
const LEGACY_SUBSCRIBE_CONCURRENCY: usize = 4;
const _: () =
    assert!(LEGACY_SUBSCRIBE_CONCURRENCY < super::helpers::DEFAULT_UPSTREAM_CALL_CONCURRENCY);

/// Live generations holding each subscribed URI on one connection.
type HeldUris = Arc<tokio::sync::Mutex<HashMap<String, usize>>>;
/// One upstream connection: its name and incarnation.
type ConnectionKey = (String, Option<ConnectionIncarnation>);

/// A legacy subscription belongs to the connection and URI, not to a catalog
/// generation: a replacement generation keeps the URIs it shares with the
/// live one without subscribing them again, and the old generation's teardown
/// must not unsubscribe them. Each connection's lock is held across the wire
/// calls, so a URI is unsubscribed only when no live generation holds it.
#[derive(Clone, Default)]
pub(super) struct LegacySubscriptions(Arc<std::sync::Mutex<HashMap<ConnectionKey, HeldUris>>>);

impl LegacySubscriptions {
    pub(super) fn connection(&self, key: &ConnectionKey) -> HeldUris {
        let mut connections = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(connections.entry(key.clone()).or_default())
    }

    /// Forget KEY once no generation holds any of its URIs. Clones are only
    /// taken under the map lock, so a count of two (the map's and HELD) means
    /// no other generation can be using it.
    fn forget_if_unused(&self, key: &ConnectionKey, held: &HeldUris) {
        let mut connections = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if connections
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, held))
            && Arc::strong_count(held) == 2
            && held.try_lock().is_ok_and(|counts| counts.is_empty())
        {
            connections.remove(key);
        }
    }
}
const LEGACY_UNSUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Whether a legacy upstream accepts `resources/subscribe`.
pub(super) fn legacy_resources_subscribable(capabilities: &ServerCapabilities) -> bool {
    capabilities
        .resources
        .as_ref()
        .is_some_and(|resources| resources.subscribe == Some(true))
}

impl UpstreamPool {
    /// Subscribe a pooled legacy connection to its catalog's resource URIs
    /// for `generation`, and unsubscribe when that generation ends. URIs a
    /// live generation already holds on this connection are not subscribed
    /// again. Each subscribe takes the upstream's call permit, and a 429
    /// holds the upstream and stops the rest.
    pub(super) async fn refresh_legacy_resource_subscriptions(
        &self,
        upstream: &str,
        incarnation: Option<ConnectionIncarnation>,
        generation: Arc<CancellationToken>,
        peer: Peer<RoleClient>,
        capabilities: &ServerCapabilities,
        worker: TaskTrackerToken,
    ) {
        if !legacy_resources_subscribable(capabilities) {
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
        if resource_uris.is_empty() {
            return;
        }
        let key = (upstream.to_owned(), incarnation);
        let held = self.legacy_subscriptions.connection(&key);
        let mut counts = held.lock().await;
        if generation.is_cancelled() {
            drop(counts);
            self.legacy_subscriptions.forget_if_unused(&key, &held);
            return;
        }
        let upstream_name = upstream.to_owned();
        let (kept, to_subscribe): (Vec<_>, Vec<_>) = resource_uris
            .into_iter()
            .partition(|uri| counts.get(uri).is_some_and(|count| *count > 0));
        let hold_epoch = self.rate_limit_holds.epoch(upstream);
        // While held, keep what this connection already holds and send nothing.
        let rate_limited = AtomicBool::new(self.rate_limit_holds.remaining(upstream, "").is_some());
        let rate_limited = &rate_limited;
        let subscribe_all = stream::iter(to_subscribe)
            .map(|uri| {
                let peer = peer.clone();
                async move {
                    if rate_limited.load(Ordering::Acquire) {
                        return None;
                    }
                    let _permit = self.acquire_upstream_call_permit(upstream).await.ok()?;
                    if rate_limited.load(Ordering::Acquire) {
                        return None;
                    }
                    // The gate admitted this real wire operation; a live
                    // subscription is not a finite request/answer receipt.
                    if let Some(source) = &self.rolling_source {
                        source.mark_unknown();
                    }
                    match peer
                        .subscribe(SubscribeRequestParams::new(uri.clone()))
                        .await
                    {
                        Ok(()) => Some(uri),
                        Err(error) => {
                            if super::capability_call::service_error_is_rate_limit(&error) {
                                rate_limited.store(true, Ordering::Release);
                                self.hold_after_call_rate_limit(
                                    upstream,
                                    "",
                                    &error.to_string(),
                                    hold_epoch,
                                );
                            }
                            tracing::debug!(
                                surface = "dispatch",
                                service = "upstream.pool",
                                action = "resources.subscribe",
                                error = %error,
                                "legacy upstream refused a resource subscription"
                            );
                            None
                        }
                    }
                }
            })
            .buffer_unordered(LEGACY_SUBSCRIBE_CONCURRENCY)
            .filter_map(std::future::ready);
        // Keep every acknowledgement that arrives before the deadline or the
        // generation's end: those URIs are subscribed upstream either way, so
        // they are counted, and published or torn down below.
        let stop = {
            let generation = Arc::clone(&generation);
            async move {
                tokio::select! {
                    () = generation.cancelled() => {}
                    () = tokio::time::sleep(DISCOVERY_TIMEOUT) => {
                        tracing::warn!(
                            upstream = %upstream_name,
                            timeout_secs = DISCOVERY_TIMEOUT.as_secs(),
                            "timed out subscribing to some of a legacy upstream's resources"
                        );
                    }
                }
            }
        };
        let mut accepted = subscribe_all.take_until(stop).collect::<Vec<_>>().await;
        accepted.extend(kept);
        if accepted.is_empty() {
            drop(counts);
            self.legacy_subscriptions.forget_if_unused(&key, &held);
            return;
        }
        for uri in &accepted {
            *counts.entry(uri.clone()).or_default() += 1;
        }
        drop(counts);
        let acknowledged = SubscriptionFilter::builder()
            .resource_subscriptions(accepted.clone())
            .build();
        let current = self
            .record_subscription_resources_if_current(upstream, &generation, &acknowledged)
            .await;
        tracing::info!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "resources.subscribe",
            upstream,
            resource_count = accepted.len(),
            "subscribed to a legacy upstream's resources over its pooled connection"
        );
        let subscriptions = self.legacy_subscriptions.clone();
        tokio::spawn(async move {
            let _worker = worker;
            if current {
                generation.cancelled().await;
            }
            let mut counts = held.lock().await;
            let released = accepted
                .into_iter()
                .filter(|uri| {
                    let Some(count) = counts.get_mut(uri) else {
                        return false;
                    };
                    *count = count.saturating_sub(1);
                    // A newer generation may still hold this URI.
                    let released = *count == 0;
                    if released {
                        counts.remove(uri);
                    }
                    released
                })
                .collect::<Vec<_>>();
            // One bound for the whole teardown, held under the lock so a
            // replacement's subscribes stay ordered after these unsubscribes.
            let unsubscribe_all = stream::iter(released)
                .map(|uri| {
                    let peer = peer.clone();
                    async move {
                        drop(peer.unsubscribe(UnsubscribeRequestParams::new(uri)).await);
                    }
                })
                .buffer_unordered(LEGACY_SUBSCRIBE_CONCURRENCY)
                .collect::<()>();
            drop(tokio::time::timeout(LEGACY_UNSUBSCRIBE_TIMEOUT, unsubscribe_all).await);
            drop(counts);
            subscriptions.forget_if_unused(&key, &held);
        });
    }
}

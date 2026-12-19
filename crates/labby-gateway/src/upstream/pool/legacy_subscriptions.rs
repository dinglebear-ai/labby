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
use std::time::Duration;

use futures::StreamExt;
use futures::stream;
use rmcp::RoleClient;
use rmcp::model::{
    ServerCapabilities, SubscribeRequestParams, SubscriptionFilter, UnsubscribeRequestParams,
};
use rmcp::service::Peer;
use tokio_util::sync::CancellationToken;

use super::UpstreamPool;
use super::helpers::DISCOVERY_TIMEOUT;

const LEGACY_SUBSCRIBE_CONCURRENCY: usize = 8;

/// A legacy subscription belongs to the connection and URI, not to a catalog
/// generation: a replacement generation re-subscribes the URIs it keeps, and
/// the old generation's teardown must not unsubscribe them. Each upstream's
/// lock is held across the wire calls, so a URI is unsubscribed only when no
/// live generation holds it.
#[derive(Clone, Default)]
pub(super) struct LegacySubscriptions(
    Arc<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<HashMap<String, usize>>>>>>,
);

impl LegacySubscriptions {
    fn upstream(&self, upstream: &str) -> Arc<tokio::sync::Mutex<HashMap<String, usize>>> {
        let mut upstreams = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(upstreams.entry(upstream.to_owned()).or_default())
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
    /// for `generation`, and unsubscribe when that generation ends.
    pub(super) async fn refresh_legacy_resource_subscriptions(
        &self,
        upstream: &str,
        generation: Arc<CancellationToken>,
        peer: Peer<RoleClient>,
        capabilities: &ServerCapabilities,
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
        let held = self.legacy_subscriptions.upstream(upstream);
        let mut counts = held.lock().await;
        let upstream_name = upstream.to_owned();
        let subscribe_all = stream::iter(resource_uris)
            .map(|uri| {
                let peer = peer.clone();
                async move {
                    match peer
                        .subscribe(SubscribeRequestParams::new(uri.clone()))
                        .await
                    {
                        Ok(()) => Some(uri),
                        Err(error) => {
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
        let accepted = subscribe_all.take_until(stop).collect::<Vec<_>>().await;
        if accepted.is_empty() {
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
        tokio::spawn(async move {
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
        });
    }
}

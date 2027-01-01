//! How long the lists of connected servers stay fresh.
//!
//! A server may say so with `ttlMs` on each page of a list. Labby keeps the
//! moment that time runs out, so that its own merged list can carry what is
//! left of it. This only describes lists that Labby already has: it is no
//! response cache, and nothing here answers a request or a health check.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use rmcp::service::{Peer, ServiceRole};
use rmcp::{ClientHandler, RoleClient};

use super::super::types::UpstreamCapability;
use super::helpers::SUBJECT_CONN_IDLE_TTL;
use super::{UpstreamConnection, UpstreamPool};

/// Longest freshness kept from a server, so that no value overflows a clock.
const MAX_FRESHNESS: Duration = Duration::from_hours(24);
/// Longest time Labby lets an app keep a merged list. Exposure, sign-in and the
/// set of servers can change what Labby lists without any server knowing.
pub const MAX_LIST_TTL_MS: u64 = 30_000;

/// A list that connected servers contribute to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpstreamListing {
    Tools,
    Prompts,
    Resources,
    ResourceTemplates,
}

/// The freshness of one listing, gathered page by page.
#[derive(Debug, Default)]
pub(super) struct PageFreshness(Mutex<Pages>);

#[derive(Debug, Default, Clone, Copy)]
enum Pages {
    #[default]
    None,
    /// Every page so far said how long it stays fresh.
    Until(Instant),
    /// A page did not say.
    Unknown,
}

impl PageFreshness {
    pub(super) fn note(&self, ttl_ms: Option<u64>) {
        let mut pages = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *pages = match (*pages, ttl_ms) {
            (Pages::Unknown, _) | (_, None) => Pages::Unknown,
            (seen, Some(ttl_ms)) => {
                let until = Instant::now() + Duration::from_millis(ttl_ms).min(MAX_FRESHNESS);
                match seen {
                    Pages::Until(earlier) => Pages::Until(earlier.min(until)),
                    _ => Pages::Until(until),
                }
            }
        };
    }

    pub(super) fn until(&self) -> Option<Instant> {
        match *self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Pages::Until(until) => Some(until),
            _ => None,
        }
    }
}

/// Upstream, the person whose sign-in listed it (if any), and the list.
type Key = (String, Option<String>, UpstreamListing);

/// A deadline, and the handshake of the connection that set it. A handshake
/// belongs to one connection, so a reconnect or a new sign-in ends it.
#[derive(Debug, Clone)]
struct Fresh {
    until: Instant,
    handshake: Weak<<RoleClient as ServiceRole>::PeerInfo>,
}

#[derive(Debug, Default)]
pub(super) struct CatalogFreshness(Mutex<HashMap<Key, Fresh>>);

impl<H: ClientHandler> UpstreamConnection<H> {
    /// Keep what the listing done while connecting said about its freshness.
    pub(super) fn with_tools_freshness(mut self, pages: &PageFreshness) -> Self {
        self.tools_fresh_until = pages.until();
        self
    }
}

impl UpstreamPool {
    /// Keep what a successful listing over PEER said, replacing what the one
    /// before said.
    pub(super) fn record_list_freshness(
        &self,
        upstream: &str,
        subject: Option<&str>,
        peer: &Peer<RoleClient>,
        listing: UpstreamListing,
        pages: &PageFreshness,
    ) {
        self.store_list_freshness(upstream, subject, Some(peer), listing, pages.until());
    }

    /// What Labby lists may lack this server's rows, or have older ones. Call
    /// it before a listing that may fail on the way.
    pub(super) fn forget_list_freshness(
        &self,
        upstream: &str,
        subject: Option<&str>,
        listing: UpstreamListing,
    ) {
        self.store_list_freshness(upstream, subject, None, listing, None);
    }

    /// The server has no such list, so it adds nothing and must not stop the
    /// other servers' freshness from counting.
    pub(super) fn record_list_absent(
        &self,
        upstream: &str,
        subject: Option<&str>,
        peer: &Peer<RoleClient>,
        listing: UpstreamListing,
    ) {
        let until = Some(Instant::now() + MAX_FRESHNESS);
        self.store_list_freshness(upstream, subject, Some(peer), listing, until);
    }

    /// Keep what the tools listed while connecting said.
    pub(super) fn record_connected_tools(
        &self,
        upstream: &str,
        subject: Option<&str>,
        connection: &UpstreamConnection,
    ) {
        self.store_list_freshness(
            upstream,
            subject,
            Some(&connection.peer),
            UpstreamListing::Tools,
            connection.tools_fresh_until,
        );
    }

    fn store_list_freshness(
        &self,
        upstream: &str,
        subject: Option<&str>,
        peer: Option<&Peer<RoleClient>>,
        listing: UpstreamListing,
        until: Option<Instant>,
    ) {
        let key = (upstream.to_owned(), subject.map(str::to_owned), listing);
        let fresh = until
            .zip(peer.and_then(Peer::peer_info))
            .map(|(until, info)| Fresh {
                until,
                handshake: Arc::downgrade(&info),
            });
        let mut kept = self.kept_freshness();
        let now = Instant::now();
        kept.retain(|_, fresh| fresh.until > now && fresh.handshake.strong_count() > 0);
        match fresh {
            Some(fresh) => kept.insert(key, fresh),
            None => kept.remove(&key),
        };
    }

    fn kept_freshness(&self) -> std::sync::MutexGuard<'_, HashMap<Key, Fresh>> {
        self.catalog_freshness
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The connection whose rows Labby lists now. `None` while it leaves the
    /// server out: not connected, failing, or idle for too long.
    async fn listed_connection(
        &self,
        upstream: &str,
        subject: Option<&str>,
        listing: UpstreamListing,
    ) -> Option<Peer<RoleClient>> {
        if let Some(subject) = subject {
            let cache = self.subject_connections.read().await;
            let entry = cache.get(&(upstream.to_owned(), subject.to_owned()))?;
            return (entry.last_used.elapsed() < SUBJECT_CONN_IDLE_TTL
                && !entry.peer.is_transport_closed())
            .then(|| entry.peer.clone());
        }
        let capability = match listing {
            UpstreamListing::Tools => UpstreamCapability::Tools,
            UpstreamListing::Prompts => UpstreamCapability::Prompts,
            UpstreamListing::Resources | UpstreamListing::ResourceTemplates => {
                UpstreamCapability::Resources
            }
        };
        let observed = self.observe_connection_catalog_entry(upstream).await?;
        self.catalog
            .read()
            .await
            .get(upstream)?
            .health_for(capability)
            .is_routable()
            .then_some(observed.peer)
    }

    /// `ttlMs` for a list merged from SOURCES, each an upstream and the person
    /// whose sign-in listed it. Zero unless Labby has the rows of every one of
    /// them and each said they are still fresh.
    pub async fn merged_list_ttl_ms(
        &self,
        listing: UpstreamListing,
        sources: &[(String, Option<String>)],
    ) -> u64 {
        let mut ttl: Option<u64> = None;
        for source in sources {
            let (upstream, subject) = source;
            let fresh = self
                .kept_freshness()
                .get(&(upstream.clone(), subject.clone(), listing))
                .cloned();
            let Some(fresh) = fresh else { return 0 };
            let listed = self
                .listed_connection(upstream, subject.as_deref(), listing)
                .await
                .and_then(|peer| peer.peer_info());
            let same = listed
                .zip(fresh.handshake.upgrade())
                .is_some_and(|(listed, recorded)| Arc::ptr_eq(&listed, &recorded));
            if !same {
                return 0;
            }
            let left = fresh.until.saturating_duration_since(Instant::now());
            let left = u64::try_from(left.as_millis()).unwrap_or(u64::MAX);
            ttl = Some(ttl.map_or(left, |ttl| ttl.min(left)));
        }
        ttl.map_or(0, |ttl| ttl.min(MAX_LIST_TTL_MS))
    }
}

#[cfg(test)]
#[path = "catalog_freshness_tests.rs"]
mod tests;

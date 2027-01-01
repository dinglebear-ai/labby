//! Extensions of connected servers that people sign in to one by one.
//!
//! What such a server declares can depend on who signed in, so a declaration is
//! kept per `(upstream, person)` and never joins
//! [`UpstreamPool::upstream_extension_declarations`], which every caller reads.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rmcp::service::Peer;
use tokio::time::Instant;

use labby_runtime::gateway_config::UpstreamConfig;

use super::super::types::UpstreamCapability;
use super::extensions::{UpstreamExtensionDeclaration, lasting_declaration, passed_through};
use super::helpers::SUBJECT_CONN_MAX_ENTRIES;
use super::notifications::subscription_listen_supported_protocol;
use super::{SubjectScopedConnection, UpstreamPool};

type SubjectKey = (String, String);

enum Known {
    /// What the server declared, `None` for nothing.
    Declared(Option<UpstreamExtensionDeclaration>),
    /// The server could not be connected to find out. Not tried again on
    /// Labby's own initiative before `retry`.
    Failed { attempt: u32, retry: Instant },
}

/// What each person's own connection to a server declared. Kept after an idle
/// connection closes, so that the person's next request finds the server again;
/// dropped with their sign-in.
#[derive(Default)]
pub(super) struct SubjectExtensions(Mutex<HashMap<SubjectKey, Entry>>);

struct Entry {
    known: Known,
    /// When it was last of use. The oldest goes first when there are too many.
    used: Instant,
}

/// How long after the first failed connect a server is asked again what it
/// offers. Doubles with each further failure.
const LEARN_RETRY: Duration = Duration::from_secs(30);
const LEARN_RETRY_MAX: Duration = Duration::from_secs(600);

impl SubjectExtensions {
    fn with<T>(&self, act: impl FnOnce(&mut HashMap<SubjectKey, Entry>) -> T) -> T {
        act(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Call this while publishing CONNECTION, under the same locks.
    pub(super) fn record(
        &self,
        key: &SubjectKey,
        connection: &Peer<rmcp::RoleClient>,
        cache: &HashMap<SubjectKey, SubjectScopedConnection>,
    ) {
        let declared = connection
            .peer_info()
            .and_then(|info| lasting_declaration(&key.0, &info.capabilities));
        self.insert(key.clone(), Known::Declared(declared), |key| {
            cache.contains_key(key)
        });
    }

    /// Insert one entry. When there are too many, the oldest without a
    /// connection that is IN_USE goes.
    fn insert(&self, key: SubjectKey, known: Known, in_use: impl Fn(&SubjectKey) -> bool) {
        let used = Instant::now();
        self.with(|entries| {
            entries.insert(key.clone(), Entry { known, used });
            if entries.len() > SUBJECT_CONN_MAX_ENTRIES
                && let Some(oldest) = entries
                    .iter()
                    .filter(|(other, _)| **other != key && !in_use(other))
                    .min_by_key(|(_, entry)| entry.used)
                    .map(|(other, _)| other.clone())
            {
                entries.remove(&oldest);
            }
        });
    }

    /// Remember that KEY's server could not be connected, unless something is
    /// known about it already.
    fn record_failure(&self, key: SubjectKey) {
        let attempt = self.with(
            |entries| match entries.get(&key).map(|entry| &entry.known) {
                Some(Known::Declared(_)) => None,
                Some(Known::Failed { attempt, .. }) => Some(attempt.saturating_add(1)),
                None => Some(0),
            },
        );
        let Some(attempt) = attempt else {
            return;
        };
        let wait = LEARN_RETRY
            .saturating_mul(2_u32.saturating_pow(attempt))
            .min(LEARN_RETRY_MAX);
        let retry = Instant::now() + wait;
        self.insert(key, Known::Failed { attempt, retry }, |_| false);
    }

    pub(super) fn forget(&self, upstream: &str, subject: &str) {
        self.with(|known| known.remove(&(upstream.to_owned(), subject.to_owned())));
    }

    pub(super) fn forget_upstream(&self, upstream: &str) {
        self.with(|known| known.retain(|(name, _), _| name != upstream));
    }

    pub(super) fn clear(&self) {
        self.with(HashMap::clear);
    }
}

impl UpstreamPool {
    /// What SUBJECT's own connections to CONFIGS declared, and the servers worth
    /// asking because that is not known yet.
    pub fn subject_extension_declarations<'a>(
        &self,
        configs: &'a [UpstreamConfig],
        subject: &str,
    ) -> (Vec<UpstreamExtensionDeclaration>, Vec<&'a UpstreamConfig>) {
        let mut declared = Vec::new();
        let mut unknown = Vec::new();
        self.subject_extensions.with(|known| {
            for config in configs {
                match known
                    .get(&(config.name.clone(), subject.to_owned()))
                    .map(|entry| &entry.known)
                {
                    Some(Known::Declared(entry)) => {
                        declared.extend(entry.clone().and_then(passed_through));
                    }
                    Some(Known::Failed { retry, .. }) if *retry > Instant::now() => {}
                    Some(Known::Failed { .. }) | None => unknown.push(config),
                }
            }
        });
        (declared, unknown)
    }

    /// Whether it is known that UPSTREAM declares an extension toward SUBJECT.
    /// No longer true once their sign-in is gone.
    pub fn knows_subject_extensions(&self, upstream: &str, subject: &str) -> bool {
        self.subject_extensions.with(|entries| {
            entries
                .get_mut(&(upstream.to_owned(), subject.to_owned()))
                .is_some_and(|entry| {
                    entry.used = Instant::now();
                    matches!(entry.known, Known::Declared(Some(_)))
                })
        })
    }

    /// Connect SUBJECT to CONFIG's server to learn what it offers, which nobody
    /// asked for: it happens only with a sign-in they already have, never opens
    /// a browser, and a server that fails is left alone for a while.
    pub async fn learn_subject_extensions(
        &self,
        config: &UpstreamConfig,
        subject: &str,
    ) -> Option<UpstreamExtensionDeclaration> {
        if !self.signed_in(config, subject).await {
            return None;
        }
        let epoch = self.oauth_lifecycle_epoch(&config.name, subject);
        if self.acquire_subject_peer(config, subject).await.is_err()
            && epoch.is_none_or(|epoch| epoch.is_current())
        {
            self.subject_extensions
                .record_failure((config.name.clone(), subject.to_owned()));
        }
        self.subject_extension_declarations(std::slice::from_ref(config), subject)
            .0
            .pop()
    }

    /// An open stream doesn't count as use of the connection it runs on, which
    /// would be closed as idle.
    pub(super) async fn keep_subject_connection(&self, upstream: &str, subject: &str) {
        let key = (upstream.to_owned(), subject.to_owned());
        if let Some(connection) = self.subject_connections.write().await.get_mut(&key) {
            connection.last_used = std::time::Instant::now();
        }
    }

    pub(super) async fn signed_in(&self, config: &UpstreamConfig, subject: &str) -> bool {
        match &self.oauth_client_cache {
            Some(cache) => cache.authorizes_unprompted(config, subject).await,
            None => false,
        }
    }

    /// The extensions and `experimental` keys that CONFIG's server declares
    /// toward SUBJECT, connecting it if needed. Unlike the declarations that
    /// Labby passes on, this keeps the keys of optional extensions that Labby
    /// implements itself. `None` when the server can't be reached, declares
    /// nothing, or needs a sign-in and there is no SUBJECT.
    pub async fn declared_extensions_of(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
    ) -> Option<UpstreamExtensionDeclaration> {
        if !config.enabled {
            return None;
        }
        let peer = if config.oauth.is_some() {
            self.acquire_subject_peer(config, subject?).await.ok()?
        } else {
            self.acquire_request_peer(
                &config.name,
                UpstreamCapability::Tools,
                "extension.declared",
            )
            .await?
            .ok()?
        };
        lasting_declaration(&config.name, &peer.peer_info()?.capabilities)
    }

    /// [`Self::declared_extensions_of`] without the keys that Labby implements
    /// itself: what may be asked of the server on this person's behalf.
    pub async fn passed_on_extensions_of(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
    ) -> Option<UpstreamExtensionDeclaration> {
        self.declared_extensions_of(config, subject)
            .await
            .and_then(passed_through)
    }

    /// Whether UPSTREAM's shared connection speaks a protocol version that has
    /// no `subscriptions/listen`, so that it pushes its notices unasked.
    pub async fn lacks_listen(&self, upstream: &str) -> bool {
        self.connections
            .read()
            .await
            .get(upstream)
            .and_then(|connection| connection.peer.peer_info())
            .is_some_and(|info| !subscription_listen_supported_protocol(&info.protocol_version))
    }

    /// Whether a shared server that VISIBLE admits declared an extension Labby
    /// passes on. For synchronous callers: while the connections are changing
    /// it answers yes.
    pub fn passes_extensions_on(&self, visible: impl Fn(&str) -> bool) -> bool {
        self.connections.try_read().map_or(true, |connections| {
            connections.iter().any(|(name, connection)| {
                visible(name)
                    && connection.peer.peer_info().is_some_and(|info| {
                        super::extensions::declaration_from_capabilities(name, &info.capabilities)
                            .is_some()
                    })
            })
        })
    }

    /// Whether the shared server UPSTREAM is connected. For synchronous callers:
    /// while the connections are changing it answers no.
    pub fn is_connected_now(&self, upstream: &str) -> bool {
        self.connections
            .try_read()
            .is_ok_and(|connections| connections.contains_key(upstream))
    }
}

#[cfg(test)]
#[path = "extension_subjects_tests.rs"]
mod tests;

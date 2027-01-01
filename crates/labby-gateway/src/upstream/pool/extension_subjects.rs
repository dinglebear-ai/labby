//! Extensions of connected servers that people sign in to one by one, and the
//! notices of any extension a listening client asked for.
//!
//! What such a server declares can depend on who signed in, so a declaration is
//! kept per `(upstream, person)` and never joins
//! [`UpstreamPool::upstream_extension_declarations`], which every caller reads.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rmcp::RoleServer;
use rmcp::model::{ClientCapabilities, CustomNotification, ServerNotification, SubscriptionFilter};
use rmcp::service::{Peer, Subscription};
use serde_json::{Map, Value};
use tokio::time::Instant;

use labby_runtime::gateway_config::UpstreamConfig;

use super::super::types::UpstreamCapability;
use super::extensions::{
    MAX_PASSTHROUGH_KEY_BYTES, UpstreamExtensionDeclaration, lasting_declaration, passed_through,
};
use super::helpers::{DISCOVERY_TIMEOUT, SUBJECT_CONN_MAX_ENTRIES};
use super::notifications::{
    next_subscription_retry_attempt, subscription_listen_supported_protocol,
    subscription_retry_delay, terminal_subscription_listen_error,
};
use super::relay_cache::capability_fingerprint;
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

/// Most unknown fields of a `subscriptions/listen` filter that Labby passes on.
const MAX_LISTEN_FIELDS: usize = 32;

/// Filter fields of extensions that Labby implements itself. Labby does not
/// send what these ask for, so it must not accept them for a connected server.
const OWN_LISTEN_FIELDS: &[&str] = &[super::events::EVENTS_LIST_CHANGED_FILTER, "taskIds"];

/// The fields of a `subscriptions/listen` filter that may belong to an
/// extension Labby doesn't know, within bounds. Only fields set to `true`: the
/// SDK can confirm and serve no other kind.
pub fn passthrough_listen_fields(requested: &Map<String, Value>) -> BTreeSet<String> {
    requested
        .iter()
        .filter(|(field, value)| {
            !OWN_LISTEN_FIELDS.contains(&field.as_str())
                && **value == Value::Bool(true)
                && field.len() <= MAX_PASSTHROUGH_KEY_BYTES
        })
        .take(MAX_LISTEN_FIELDS)
        .map(|(field, _)| field.clone())
        .collect()
}

/// The accepted field that asks for METHOD on a server that has no
/// `subscriptions/listen` of its own: `fooListChanged` for
/// `notifications/foo/list_changed`, as the specification and its extensions
/// name them, or a field named like the whole extension.
pub fn listen_field_for<'a>(
    method: &str,
    fields: impl IntoIterator<Item = &'a String>,
) -> Option<&'a str> {
    let rest = method.strip_prefix("notifications/")?;
    let mut camel = String::new();
    for (index, word) in rest
        .split(['/', '_', '-', '.'])
        .filter(|word| !word.is_empty())
        .enumerate()
    {
        let mut letters = word.chars();
        if index > 0
            && let Some(first) = letters.next()
        {
            camel.extend(first.to_uppercase());
        }
        camel.extend(letters);
    }
    fields
        .into_iter()
        .map(String::as_str)
        .find(|field| *field == camel || super::extensions::notification_belongs_to(method, field))
}

/// Who a listening client is toward one connected server.
pub struct ExtensionListener<'a> {
    pub config: &'a UpstreamConfig,
    /// Whose client it is, to share connections out fairly.
    pub person: &'a str,
    /// The person whose sign-in to use, for a server that needs one.
    pub subject: Option<&'a str>,
    pub fields: &'a BTreeSet<String>,
    pub capabilities: &'a ClientCapabilities,
    pub downstream: &'a Peer<RoleServer>,
    pub session_id: u64,
    /// Whether the server may get a connection of its own for this client.
    pub own_connection: bool,
}

/// Where the notices for one listening client go.
pub trait ExtensionNotices: Sync {
    /// Whether the client may still hear this server.
    fn current(&self) -> impl Future<Output = bool> + Send;

    /// Pass NOTIFICATION on under the accepted filter FIELD. `false` when the
    /// client is gone.
    fn deliver(
        &self,
        field: &str,
        notification: CustomNotification,
    ) -> impl Future<Output = bool> + Send;
}

struct OpenListen {
    subscription: Subscription,
    // Keeps the relay connection from being swept as idle, and counted.
    _relay: Option<(Arc<()>, ListenerRelay)>,
}

enum ListenFailure {
    /// The server doesn't serve this stream as it is now.
    Refused,
    Retry,
}

/// How long a server that refused the stream is left alone. It may have been
/// updated, or the person may have signed in again.
const REFUSED_RETRY: Duration = Duration::from_secs(300);

/// How often an open or refused stream looks whether the client may still hear
/// the server.
const CHECK: Duration = Duration::from_secs(30);

/// Most connections that listening clients may hold for themselves, in total and
/// for one person. They share the relay cache with everybody's requests and
/// never become idle, so they must not fill it. Past this, a client hears a
/// server on a shared connection.
const MAX_LISTENER_RELAYS: usize = 64;
const MAX_LISTENER_RELAYS_EACH: usize = 16;

/// How many connections each person's listening clients hold for themselves.
#[derive(Default)]
pub(super) struct ListenerRelays(Mutex<HashMap<String, usize>>);

struct ListenerRelay {
    all: Arc<ListenerRelays>,
    person: String,
}

impl ListenerRelays {
    fn take(self: &Arc<Self>, person: &str) -> Option<ListenerRelay> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if held.values().sum::<usize>() >= MAX_LISTENER_RELAYS
            || held
                .get(person)
                .is_some_and(|own| *own >= MAX_LISTENER_RELAYS_EACH)
        {
            return None;
        }
        *held.entry(person.to_owned()).or_default() += 1;
        Some(ListenerRelay {
            all: Arc::clone(self),
            person: person.to_owned(),
        })
    }
}

impl Drop for ListenerRelay {
    fn drop(&mut self) {
        let mut held = self.all.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(own) = held.get_mut(&self.person) {
            *own -= 1;
            if *own == 0 {
                held.remove(&self.person);
            }
        }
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
    async fn keep_subject_connection(&self, upstream: &str, subject: &str) {
        let key = (upstream.to_owned(), subject.to_owned());
        if let Some(connection) = self.subject_connections.write().await.get_mut(&key) {
            connection.last_used = std::time::Instant::now();
        }
    }

    async fn signed_in(&self, config: &UpstreamConfig, subject: &str) -> bool {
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

    /// [`Self::lacks_listen`] for the connection LISTENER's requests use.
    async fn listener_lacks_listen(&self, listener: &ExtensionListener<'_>) -> bool {
        let Some(subject) = listener.subject else {
            return self.lacks_listen(&listener.config.name).await;
        };
        self.subject_connections
            .read()
            .await
            .get(&(listener.config.name.clone(), subject.to_owned()))
            .and_then(|connection| connection.peer.peer_info())
            .is_some_and(|info| !subscription_listen_supported_protocol(&info.protocol_version))
    }

    async fn open_extension_listen(
        &self,
        listener: &ExtensionListener<'_>,
        attempt: u32,
    ) -> Result<OpenListen, ListenFailure> {
        let config = listener.config;
        if let Some(subject) = listener.subject
            && !self.signed_in(config, subject).await
        {
            return Err(ListenFailure::Refused);
        }
        // Each connect would only find this out again.
        if self.listener_lacks_listen(listener).await {
            return Err(ListenFailure::Refused);
        }
        // A process that only this client uses would not see what others do, so
        // a local server is heard on the connection that everyone shares.
        let permit = if listener.own_connection && config.url.is_some() {
            let permit = self.listener_relays.take(listener.person);
            if permit.is_none() {
                tracing::info!(
                    surface = "dispatch",
                    service = "upstream.pool",
                    action = "extension.listen",
                    upstream = %config.name,
                    limit = MAX_LISTENER_RELAYS,
                    limit_each = MAX_LISTENER_RELAYS_EACH,
                    "too many listening clients have their own connection; using a shared one"
                );
            }
            permit
        } else {
            None
        };
        let (peer, relay, key) = if let Some(permit) = permit {
            let capabilities = super::pooled_client_capabilities(listener.capabilities.clone());
            let key = (
                config.name.clone(),
                listener.session_id,
                listener.subject.map(str::to_owned),
                capability_fingerprint(&capabilities),
            );
            let (peer, _, _, _, active) = self
                .acquire_or_connect_relay(
                    config,
                    listener.subject,
                    listener.downstream.clone(),
                    listener.session_id,
                    capabilities,
                )
                .await
                .map_err(|_| ListenFailure::Retry)?;
            (peer, Some((active, permit)), Some(key))
        } else {
            let peer = match listener.subject {
                Some(subject) => self
                    .acquire_subject_peer(config, subject)
                    .await
                    .map_err(|_| ListenFailure::Retry)?,
                None => self
                    .acquire_request_peer(
                        &config.name,
                        UpstreamCapability::Tools,
                        "extension.listen",
                    )
                    .await
                    .and_then(Result::ok)
                    .ok_or(ListenFailure::Retry)?,
            };
            (peer, None, None)
        };
        let modern = peer
            .peer_info()
            .is_some_and(|info| subscription_listen_supported_protocol(&info.protocol_version));
        let failure = if modern {
            let mut filter = SubscriptionFilter::default();
            filter.extensions.extend(
                listener
                    .fields
                    .iter()
                    .map(|field| (field.clone(), Value::Bool(true))),
            );
            match tokio::time::timeout(DISCOVERY_TIMEOUT, peer.listen(filter)).await {
                Ok(Ok(mut subscription)) => {
                    if !subscription.acknowledged().extensions.is_empty() {
                        return Ok(OpenListen {
                            subscription,
                            _relay: relay,
                        });
                    }
                    drop(subscription.cancel().await);
                    ListenFailure::Refused
                }
                // The connection is opened again, so a closed one is no reason
                // to give up.
                Ok(Err(rmcp::service::ServiceError::TransportClosed)) | Err(_) => {
                    ListenFailure::Retry
                }
                Ok(Err(error)) if terminal_subscription_listen_error(&error, attempt) => {
                    ListenFailure::Refused
                }
                Ok(Err(_)) => ListenFailure::Retry,
            }
        } else {
            ListenFailure::Refused
        };
        if let Some(key) = key {
            self.evict_relay_connection(&key).await;
        }
        Err(failure)
    }

    /// Hold one stream of extension notices from a connected server open for a
    /// listening client, and give NOTICES each one with an accepted field it
    /// may be sent under. Returns when the client may no longer hear it or is
    /// gone.
    pub async fn relay_extension_notices(
        &self,
        listener: ExtensionListener<'_>,
        notices: &impl ExtensionNotices,
    ) {
        let upstream = listener.config.name.as_str();
        let mut attempt = 0_u32;
        while notices.current().await {
            let mut open = match self.open_extension_listen(&listener, attempt).await {
                Ok(open) => open,
                Err(ListenFailure::Refused) => {
                    let again = Instant::now() + REFUSED_RETRY;
                    while Instant::now() < again {
                        tokio::time::sleep(CHECK).await;
                        if !notices.current().await {
                            return;
                        }
                    }
                    continue;
                }
                Err(ListenFailure::Retry) => {
                    tokio::time::sleep(subscription_retry_delay(upstream, attempt)).await;
                    attempt = attempt.saturating_add(1);
                    continue;
                }
            };
            let since = Instant::now();
            let mut check = tokio::time::interval(CHECK);
            loop {
                let notification = tokio::select! {
                    next = open.subscription.next() => match next {
                        Ok(Some(notification)) => notification,
                        _ => break,
                    },
                    _ = check.tick() => {
                        if let Some(subject) = listener.subject {
                            self.keep_subject_connection(upstream, subject).await;
                        }
                        if !notices.current().await {
                            drop(open.subscription.cancel().await);
                            return;
                        }
                        continue;
                    }
                };
                let ServerNotification::CustomNotification(notification) = notification else {
                    continue;
                };
                let fields = &open.subscription.acknowledged().extensions;
                let Some(field) = listen_field_for(&notification.method, fields.keys())
                    .or_else(|| fields.keys().next().map(String::as_str))
                else {
                    continue;
                };
                if !notices.current().await || !notices.deliver(field, notification).await {
                    drop(open.subscription.cancel().await);
                    return;
                }
            }
            drop(open);
            let delay: Duration = subscription_retry_delay(upstream, attempt);
            attempt = next_subscription_retry_attempt(attempt, since.elapsed());
            tokio::time::sleep(delay).await;
        }
    }
}

#[cfg(test)]
#[path = "extension_subjects_tests.rs"]
mod tests;

//! Notices of any extension a listening client asked for, heard from the
//! connected servers that send them.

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
use super::UpstreamPool;
use super::extensions::MAX_PASSTHROUGH_KEY_BYTES;
use super::helpers::DISCOVERY_TIMEOUT;
use super::notifications::{
    next_subscription_retry_attempt, subscription_listen_supported_protocol,
    subscription_retry_delay, terminal_subscription_listen_error,
};
use super::relay_cache::capability_fingerprint;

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
#[path = "extension_listen_tests.rs"]
mod tests;

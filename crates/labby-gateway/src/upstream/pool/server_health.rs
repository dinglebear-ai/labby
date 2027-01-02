//! What the pool knows about whether each server answers, for alerts.
//!
//! [`UpstreamPool::server_health`] only reads what connects, heartbeats and
//! calls already recorded. With `gateway.auto_reconnect` a shared server has a
//! probe task that keeps this current; without it, which is the default,
//! [`UpstreamPool::recheck_shared`] does. A server with per-person sign-in is
//! known only per subject, and [`UpstreamPool::recheck_subject`] asks again.

use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use labby_runtime::gateway_config::{UpstreamConfig, UpstreamTransport};

use super::super::types::{CIRCUIT_BREAKER_THRESHOLD, UpstreamCapability, UpstreamHealth};
use super::UpstreamPool;
use super::catalog_pagination;
use super::helpers::upstream_tool_limit;
use super::helpers::{
    DISCOVERY_TIMEOUT, SUBJECT_CONN_IDLE_TTL, auth_error_should_backoff_aggressively,
    classify_upstream_error,
};
use super::incarnation::ConnectionIncarnation;

/// Whether a server answers, as far as the pool has seen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerHealth {
    Up,
    /// It does not answer. `reason` is a stable error kind, never error text.
    Down {
        reason: &'static str,
    },
    /// Not contacted, or in doubt: nothing new to conclude.
    Unknown,
    /// This person's sign-in does not work, so whether the server answers
    /// cannot be told with it.
    SignInNeeded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerHealthObservation {
    pub server: String,
    /// Whose connection this is about; `None` for a shared one.
    pub subject: Option<String>,
    pub health: ServerHealth,
    /// How old the newest evidence for this is.
    pub age: Duration,
}

/// What one check of a shared server found.
pub(super) struct SharedCheck {
    /// The connection it used. It says nothing about a later one.
    connection: Option<ConnectionIncarnation>,
    at: Instant,
    /// A stable error kind, if the server did not answer.
    failed: Option<&'static str>,
}

/// How long a check counts. Checks end when nobody follows alerts any more.
const CHECK_COUNTS_FOR: Duration = Duration::from_mins(3);

impl UpstreamPool {
    /// The health of every enabled server in `configs`. A server with
    /// per-person sign-in is listed once per subject that used it lately.
    pub async fn server_health(&self, configs: &[UpstreamConfig]) -> Vec<ServerHealthObservation> {
        let mut observed = Vec::new();
        for config in configs.iter().filter(|config| config.enabled) {
            if config.oauth.is_some() {
                self.observe_subjects(config, &mut observed).await;
            } else {
                let (health, age) = match self.shared_check(&config.name).await {
                    Some(checked) => checked,
                    None => (
                        self.shared_server_health(config).await,
                        self.shared_evidence_age(config).await,
                    ),
                };
                observed.push(ServerHealthObservation {
                    server: config.name.clone(),
                    subject: None,
                    health,
                    age,
                });
            }
        }
        observed
    }

    /// What the last check of this connection found, unless it is long ago. A
    /// failure then leaves doubt: nothing else notices a dead connection.
    async fn shared_check(&self, upstream: &str) -> Option<(ServerHealth, Duration)> {
        if self.is_probed() {
            return None;
        }
        let connection = self.connections.read().await.get(upstream)?.incarnation;
        let checks = self
            .shared_checks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let check = checks.get(upstream)?;
        let age = check.at.elapsed();
        if check.connection != connection {
            return None;
        }
        let recent = age < CHECK_COUNTS_FOR;
        match check.failed {
            Some(reason) if recent => Some((ServerHealth::Down { reason }, age)),
            Some(_) => Some((ServerHealth::Unknown, age)),
            None => recent.then_some((ServerHealth::Up, age)),
        }
    }

    async fn shared_server_health(&self, config: &UpstreamConfig) -> ServerHealth {
        let name = config.name.as_str();
        let closed = {
            let connections = self.connections.read().await;
            connections
                .get(name)
                .map(|connection| connection.peer.is_transport_closed())
        };
        let connected = closed.is_some();
        let catalog = self.catalog.read().await;
        let Some(entry) = catalog.get(name) else {
            return ServerHealth::Unknown;
        };
        match entry.health_for(UpstreamCapability::Tools) {
            UpstreamHealth::Healthy if closed == Some(false) => ServerHealth::Up,
            UpstreamHealth::Healthy => ServerHealth::Unknown,
            // A failed call on a live connection can be the call's own fault,
            // and a busy server is not probed. Its circuit decides, until a
            // check of this connection says whether the server answers.
            health @ UpstreamHealth::Unhealthy { .. } if connected && !health.is_open() => {
                ServerHealth::Unknown
            }
            // A server that says "too many requests" answers. That is not
            // recorded as a failure, so an older one may still stand here.
            UpstreamHealth::Unhealthy { .. } if self.rate_limited(name, "") => ServerHealth::Up,
            UpstreamHealth::Unhealthy { .. } => ServerHealth::Down {
                reason: entry
                    .last_error_for(UpstreamCapability::Tools)
                    .map_or("connection_error", classify_upstream_error),
            },
        }
    }

    /// A failure is as old as the attempt that found it.
    async fn shared_evidence_age(&self, config: &UpstreamConfig) -> Duration {
        self.catalog
            .read()
            .await
            .get(&config.name)
            .and_then(|entry| entry.unhealthy_since_for(UpstreamCapability::Tools))
            .filter(|_| !self.rate_limited(&config.name, ""))
            .map_or(Duration::ZERO, |since| since.elapsed())
    }

    /// Whether shared servers have a probe task, which then knows best.
    fn is_probed(&self) -> bool {
        self.auto_reconnect
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn rate_limited(&self, upstream: &str, subject: &str) -> bool {
        self.rate_limit_holds.remaining(upstream, subject).is_some()
    }

    async fn observe_subjects(
        &self,
        config: &UpstreamConfig,
        observed: &mut Vec<ServerHealthObservation>,
    ) {
        let name = config.name.as_str();
        let connected = self.subject_connections.read().await;
        let errors = self.subject_connect_errors.read().await;
        let observation = |subject: &str, health, age| ServerHealthObservation {
            server: name.to_owned(),
            subject: Some(subject.to_owned()),
            health,
            age,
        };
        for (key, connection) in connected.iter().filter(|(key, _)| key.0 == name) {
            // One that closed since is in doubt until it is used again.
            if !connection.peer.is_transport_closed() && !errors.contains_key(key) {
                let age = connection.last_used.elapsed();
                observed.push(observation(&key.1, ServerHealth::Up, age));
            }
        }
        // An error beside a connection is that of its last tool listing. A
        // failed tool call is none: it closes the connection and leaves no error.
        for ((_, subject), error) in errors.iter().filter(|(key, _)| key.0 == name) {
            let health = if self.rate_limited(name, subject)
                || Self::connect_rate_limit_applies(config, &error.message)
            {
                ServerHealth::Up
            } else {
                failed_with_sign_in(&error.message)
            };
            observed.push(observation(subject, health, error.recorded_at.elapsed()));
        }
    }

    /// Whose relayed requests to a server failed lately. Those have connections
    /// of their own, which no health covers. The failure can be the request's
    /// fault, so it is no evidence, only a reason for [`Self::recheck_subject`].
    #[must_use]
    pub fn subjects_in_doubt(&self) -> Vec<(String, String)> {
        let failures = self
            .relay_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let recent = failures
            .iter()
            .filter(|(_, at)| at.elapsed() < SUBJECT_CONN_IDLE_TTL);
        recent.map(|(key, _)| key.clone()).collect()
    }

    pub(super) fn note_relay_failure(&self, upstream: &str, subject: &str, error: &str) {
        // A 429 is an answer, and a refused sign-in says nothing of the server.
        if super::rate_limit::is_rate_limited(error) {
            return;
        }
        if !matches!(failed_with_sign_in(error), ServerHealth::Down { .. }) {
            return;
        }
        let mut failures = self
            .relay_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        failures.retain(|_, at| at.elapsed() < SUBJECT_CONN_IDLE_TTL);
        failures.insert((upstream.to_owned(), subject.to_owned()), Instant::now());
    }

    pub(super) fn forget_relay_failure(&self, upstream: &str, subject: &str) {
        self.relay_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&(upstream.to_owned(), subject.to_owned()));
    }

    /// Ask a shared server that has been used whether it still answers, unless
    /// its probe task does. `known` is for one announced as down.
    ///
    /// Nobody asked Labby to keep connections alive here, so this leaves calls
    /// alone: it waits for a moment without any, and what it finds changes
    /// neither the connection nor whether calls are let through. Only once an
    /// outage was announced, or where there is no connection left, does it try
    /// to connect, and never by starting a local process.
    pub async fn recheck_shared(&self, config: &UpstreamConfig, known: bool) {
        let name = config.name.as_str();
        if !config.enabled
            || config.oauth.is_some()
            || !self.upstream_config_matches(config)
            || self.rate_limited(name, "")
            || self.is_probed()
        {
            return;
        }
        let stdio = config.effective_transport() == Some(UpstreamTransport::Stdio);
        if let Some(observed) = self.observe_connection_catalog_entry(name).await {
            if !self.has_no_calls(name).await {
                return;
            }
            let peer = &observed.peer;
            let failed = if peer.is_transport_closed() {
                Some("connection_error")
            } else {
                let listed =
                    catalog_pagination::list_tools(peer, DISCOVERY_TIMEOUT, upstream_tool_limit())
                        .await;
                match listed.map_err(|error| error.bounded_text()) {
                    Ok(_) => None,
                    // It answers, and wants to be left alone for a while.
                    Err(error) if Self::connect_rate_limit_applies(config, &error) => {
                        self.hold_observed_after_rate_limit(&observed, config, &error)
                            .await;
                        None
                    }
                    Err(error) => Some(classify_upstream_error(&error)),
                }
            };
            // A call that came meanwhile may be what kept the server busy.
            if failed.is_some() && !self.has_no_calls(name).await {
                return;
            }
            let check = SharedCheck {
                connection: Some(observed.incarnation()),
                at: Instant::now(),
                failed,
            };
            self.shared_checks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(name.to_owned(), check);
            if failed.is_none() || !known || stdio {
                return;
            }
        } else {
            let failed = self.catalog.read().await.get(name).is_some_and(|entry| {
                entry.health_for(UpstreamCapability::Tools) != UpstreamHealth::Healthy
            });
            if stdio || !(failed || known) {
                return;
            }
        }
        // The outcome is recorded where `server_health` reads it.
        let before = self.tool_failures(name).await;
        if let Err(error) = self.reprobe_upstream(config, None, None).await {
            self.limit_tool_failures(name, before.max(CIRCUIT_BREAKER_THRESHOLD))
                .await;
            tracing::debug!(
                upstream = %config.name,
                kind = classify_upstream_error(&error.to_string()),
                "upstream does not answer"
            );
        }
    }

    async fn tool_failures(&self, upstream: &str) -> u32 {
        match self.upstream_tool_health(upstream).await {
            Some(UpstreamHealth::Unhealthy {
                consecutive_failures,
            }) => consecutive_failures,
            _ => 0,
        }
    }

    /// Calls are refused for longer after every failure. Failures of checks may
    /// not add to that, or a server that was down overnight would stay refused
    /// for half an hour after its return.
    async fn limit_tool_failures(&self, upstream: &str, limit: u32) {
        let mut catalog = self.catalog_health_write(upstream).await;
        if let Some(entry) = catalog.get_mut(upstream)
            && let UpstreamHealth::Unhealthy {
                consecutive_failures,
            } = entry.health_for(UpstreamCapability::Tools)
            && consecutive_failures > limit
        {
            let health = UpstreamHealth::Unhealthy {
                consecutive_failures: limit,
            };
            entry.set_health_for(UpstreamCapability::Tools, health);
        }
    }

    async fn has_no_calls(&self, upstream: &str) -> bool {
        matches!(
            self.try_acquire_upstream_reconnect_permit(upstream).await,
            Ok(Some(_))
        )
    }

    /// Ask a server that did not answer `subject` once more, with a real
    /// request, so that an alert does not rest on one failure or one connect.
    /// With `reconnect`, a kept connection that fails is replaced: it may not
    /// outlive the outage, and after one there is no call left on it to lose.
    pub async fn recheck_subject(&self, config: &UpstreamConfig, subject: &str, reconnect: bool) {
        if !config.enabled || config.oauth.is_none() {
            return;
        }
        let key = (config.name.clone(), subject.to_owned());
        let measured = self
            .subject_connections
            .read()
            .await
            .get(&key)
            .map(|connection| connection.peer.clone());
        // The outcome is recorded where `server_health` reads it.
        let mut asked = self
            .reprobe_tools_for_upstream_as(config, Some(subject), None)
            .await;
        if asked.is_err()
            && reconnect
            && let Some(measured) = measured
            && self.evict_measured_connection(&key, &measured).await
        {
            asked = self
                .reprobe_tools_for_upstream_as(config, Some(subject), None)
                .await;
        }
        // Without an outcome, as when the connection closed meanwhile, the next
        // check has to ask again.
        if asked.is_ok() || self.subject_connect_errors.read().await.contains_key(&key) {
            self.forget_relay_failure(&config.name, subject);
        }
        if let Err(error) = asked {
            tracing::debug!(
                upstream = %config.name,
                kind = classify_upstream_error(&error.to_string()),
                "upstream still does not answer"
            );
        }
    }

    /// Drop the connection of KEY that a check used, but not one that replaced
    /// it meanwhile, such as after the person signed in again.
    async fn evict_measured_connection(
        &self,
        key: &(String, String),
        measured: &rmcp::service::Peer<rmcp::RoleClient>,
    ) -> bool {
        let mut connections = self.subject_connections.write().await;
        let current = connections.get(key).map(|entry| entry.peer.peer_info());
        let same = match (current.flatten(), measured.peer_info()) {
            (Some(current), Some(measured)) => Arc::ptr_eq(&current, &measured),
            _ => false,
        };
        if same {
            connections.remove(key);
            self.subject_connect_errors.write().await.remove(key);
        }
        same
    }
}

/// What a failed connect says about a server with per-person sign-in.
///
/// Before the connect, Labby gets this person's sign-in ready, which can need
/// the server or its sign-in provider. That part's errors start with
/// `oauth_required:` and the kind of [`OauthError`], which tells a provider
/// that cannot be reached from a sign-in that is missing or refused.
///
/// [`OauthError`]: labby_auth::upstream::types::OauthError
fn failed_with_sign_in(message: &str) -> ServerHealth {
    if let Some((_, error)) = message.split_once("oauth_required: ") {
        let (kind, detail) = error.split_once(": ").unwrap_or((error, ""));
        let detail = detail.to_ascii_lowercase();
        let says = |words: &[&str]| words.iter().any(|word| detail.contains(word));
        let reason = match kind {
            "timeout" => "timeout",
            "dns_error" => "dns_error",
            "network_error" | "upstream_error" => "connection_error",
            "internal_error" if says(&["timed out", "timeout"]) => "timeout",
            "internal_error" if says(&["connection refused"]) => "connection_refused",
            "internal_error" if says(&["error sending request", "connection reset"]) => {
                "connection_error"
            }
            "oauth_needs_reauth"
            | "oauth_scope_upgrade_required"
            | "oauth_account_ambiguous"
            | "oauth_client_mismatch" => return ServerHealth::SignInNeeded,
            _ => return ServerHealth::Unknown,
        };
        return ServerHealth::Down { reason };
    }
    let reason = classify_upstream_error(message);
    if auth_error_should_backoff_aggressively(reason) {
        ServerHealth::SignInNeeded
    } else {
        ServerHealth::Down { reason }
    }
}

#[cfg(test)]
#[path = "server_health_tests.rs"]
mod tests;

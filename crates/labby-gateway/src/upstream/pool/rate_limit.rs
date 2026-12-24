//! Connect holds after an upstream answers HTTP 429.
//!
//! A rate limit is the upstream saying "slow down", not a broken peer. Without
//! a hold, every caller that finds no live connection opens a new one, and each
//! new `initialize`/`discover` is another request against the same limit, so a
//! burst of Code Mode runs keeps the upstream limited and every run fails at
//! catalog refresh. A hold makes those callers fail at once, with the wait, and
//! sends nothing until it ends.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// First wait after a 429 that names none.
const FIRST_HOLD: Duration = Duration::from_secs(15);
/// Longest wait this gateway picks itself (doubling from `FIRST_HOLD`).
const LONGEST_HOLD: Duration = Duration::from_mins(5);
/// Longest wait an upstream's own `Retry-After` may set.
const LONGEST_NAMED_HOLD: Duration = Duration::from_mins(15);
/// Most `(upstream, subject)` holds kept at once; expired ones go first.
const MOST_HOLDS: usize = 1024;

/// Whether ERROR text is an upstream rate limit: the `HTTP 429` status the
/// HTTP transport writes, or a hold's own `held_message`. Callers only pass
/// errors from HTTP upstreams (see `hold_after_connect_rate_limit`), so a
/// stdio child's stderr is never read as one. The status must follow the
/// transport's `unexpected server response:` prefix: an upstream's JSON-RPC
/// error message is free text, so "HTTP 429" elsewhere is not a 429.
pub(super) fn is_rate_limited(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("unexpected server response: http 429")
        || lower.contains(&HELD_PHRASE.to_ascii_lowercase())
}

/// The kind to report for failed connects, each LIMITED when its error is a 429
/// or a hold (`connect_rate_limit_applies`): `rate_limited` when all are, so
/// callers back off instead of retrying at once, else `upstream_connect_error`.
pub(crate) fn connect_failure_kind(limited: impl IntoIterator<Item = bool>) -> &'static str {
    let mut limited = limited.into_iter().peekable();
    if limited.peek().is_some() && limited.all(|limited| limited) {
        "rate_limited"
    } else {
        "upstream_connect_error"
    }
}

/// The wait an upstream named in ERROR text (`retry after N s`), if any.
pub(super) fn named_wait(error: &str) -> Option<Duration> {
    let lower = error.to_ascii_lowercase();
    let rest = &lower[lower.find("retry after ")? + "retry after ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u64>().ok().map(Duration::from_secs)
}

/// What `held_message` says after the upstream's name, and what
/// `is_rate_limited` recognizes it by.
const HELD_PHRASE: &str = "is rate limiting this gateway (HTTP 429";

/// The message a held caller gets: names the upstream, the 429 and the wait,
/// in the `retry after N s` form callers (and `named_wait`) read.
pub(super) fn held_message(upstream: &str, wait: Duration) -> String {
    format!(
        "{upstream} {HELD_PHRASE} Too Many Requests); retry after {} s",
        // Rounded up: a caller that waits as told must not find it held.
        (wait.as_secs() + u64::from(wait.subsec_nanos() > 0)).max(1)
    )
}

/// The wait after a 429 that names none, when STRIKES came before it.
fn unnamed_wait(strikes: u32) -> Duration {
    FIRST_HOLD
        .saturating_mul(1_u32 << strikes.min(16))
        .min(LONGEST_HOLD)
}

#[derive(Clone, Copy)]
struct Hold {
    until: Instant,
    strikes: u32,
}

/// Holds by `(upstream, subject)`; the shared pool uses an empty subject.
#[derive(Default)]
pub(super) struct RateLimitHolds {
    holds: Mutex<HashMap<(String, String), Hold>>,
    /// Bumped each time an upstream's holds are cleared for a changed or
    /// removed definition. A call reads it before it sends its request and
    /// records its 429 only if it is unchanged, so a late 429 from a replaced
    /// connection can't hold the replacement. Locked before `holds`.
    epochs: Mutex<HashMap<String, u64>>,
}

impl RateLimitHolds {
    /// The time left on KEY's hold, or `None` when nothing holds it.
    pub(super) fn remaining(&self, upstream: &str, subject: &str) -> Option<Duration> {
        let holds = self
            .holds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let hold = holds.get(&(upstream.to_owned(), subject.to_owned()))?;
        hold.until
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
    }

    /// Hold KEY after a 429 whose text is ERROR. The wait is the one the
    /// upstream named, else `FIRST_HOLD`, doubled for each hold since the last
    /// successful connect. A 429 during a hold goes to `extend`.
    pub(super) fn record(&self, upstream: &str, subject: &str, error: &str) -> Duration {
        let mut holds = self
            .holds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        let key = (upstream.to_owned(), subject.to_owned());
        let strikes = holds.get(&key).map_or(0, |hold| hold.strikes);
        let wait = named_wait(error).map_or_else(
            || unnamed_wait(strikes),
            |named| named.min(LONGEST_NAMED_HOLD),
        );
        if holds.len() >= MOST_HOLDS && !holds.contains_key(&key) {
            holds.retain(|_, hold| hold.until > now);
            if holds.len() >= MOST_HOLDS
                && let Some(oldest) = holds
                    .iter()
                    .min_by_key(|(_, hold)| hold.until)
                    .map(|(key, _)| key.clone())
            {
                holds.remove(&oldest);
            }
        }
        holds.insert(
            key,
            Hold {
                until: now + wait,
                strikes: strikes.saturating_add(1),
            },
        );
        wait
    }

    /// A 429 whose text is ERROR while KEY is already held: part of the same
    /// limit (parallel calls, or calls on a kept connection), so not another
    /// strike. A wait the upstream named replaces the one before; without one
    /// the hold may move out but never in. `None` when nothing holds KEY.
    fn extend(&self, upstream: &str, subject: &str, error: &str) -> Option<Duration> {
        let mut holds = self
            .holds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        let hold = holds
            .get_mut(&(upstream.to_owned(), subject.to_owned()))
            .filter(|hold| hold.until > now)?;
        hold.until = match named_wait(error) {
            Some(named) => now + named.min(LONGEST_NAMED_HOLD),
            None => hold
                .until
                .max(now + unnamed_wait(hold.strikes.saturating_sub(1))),
        };
        Some(hold.until - now)
    }

    /// UPSTREAM's current clear epoch; see `record_if_current`.
    pub(super) fn epoch(&self, upstream: &str) -> u64 {
        self.epochs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(upstream)
            .copied()
            .unwrap_or(0)
    }

    /// `record`, or `extend` during a hold, unless UPSTREAM's holds were
    /// cleared since EPOCH was read: the 429 then came from a connection that
    /// has been replaced.
    pub(super) fn record_if_current(
        &self,
        upstream: &str,
        subject: &str,
        error: &str,
        epoch: u64,
    ) -> Option<Duration> {
        let epochs = self
            .epochs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if epochs.get(upstream).copied().unwrap_or(0) != epoch {
            return None;
        }
        let wait = self
            .extend(upstream, subject, error)
            .unwrap_or_else(|| self.record(upstream, subject, error));
        drop(epochs);
        Some(wait)
    }

    /// `clear`, for a connect that read EPOCH before it started, unless
    /// UPSTREAM was replaced meanwhile: the hold then belongs to the
    /// replacement's own attempts and stays.
    pub(super) fn clear_if_current(&self, upstream: &str, subject: &str, epoch: u64) {
        let epochs = self
            .epochs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if epochs.get(upstream).copied().unwrap_or(0) == epoch {
            self.clear(upstream, subject);
        }
        drop(epochs);
    }

    /// A connect for KEY succeeded: forget its hold and its strikes.
    pub(super) fn clear(&self, upstream: &str, subject: &str) {
        self.holds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&(upstream.to_owned(), subject.to_owned()));
    }

    /// UPSTREAM's definition changed or went away: forget every hold on it,
    /// for every subject. A new URL or transport starts with a clean slate.
    pub(super) fn clear_upstream(&self, upstream: &str) {
        let mut epochs = self
            .epochs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let epoch = epochs.entry(upstream.to_owned()).or_insert(0);
        *epoch = epoch.wrapping_add(1);
        self.holds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(held, _), _| held != upstream);
    }

    /// The pool is shutting down: forget every hold.
    pub(super) fn clear_all(&self) {
        self.holds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

impl super::UpstreamPool {
    /// Whether ERROR, a failed connect or probe of CONFIG, is a 429 that
    /// should hold connects. Only an upstream spoken to over streamable HTTP
    /// (by URL or over a Unix socket) answers with a status: a stdio
    /// upstream's connect error quotes its child's stderr, which may merely
    /// mention one.
    pub(crate) fn connect_rate_limit_applies(
        config: &labby_runtime::gateway_config::UpstreamConfig,
        error: &str,
    ) -> bool {
        use labby_runtime::gateway_config::UpstreamTransport;
        matches!(
            config.effective_transport(),
            Some(UpstreamTransport::Http | UpstreamTransport::UnixSocket)
        ) && is_rate_limited(error)
    }

    /// Before a connect of UPSTREAM for SUBJECT (empty for the shared pool):
    /// the held message while a 429 hold lasts, so nothing is sent, or else
    /// the epoch to pass to `settle_held_connect`. Called before connecting:
    /// a 429 from an endpoint replaced meanwhile then holds nothing.
    pub(super) fn begin_held_connect(&self, upstream: &str, subject: &str) -> Result<u64, String> {
        if let Some(wait) = self.rate_limit_holds.remaining(upstream, subject) {
            return Err(held_message(upstream, wait));
        }
        Ok(self.rate_limit_holds.epoch(upstream))
    }

    /// After that connect, ERROR `None` for a success: a success clears the
    /// hold, a 429 records one. Returns whether a failure counts toward the
    /// circuit breaker. A 429 does not, even when a replaced endpoint's 429
    /// records nothing: it is the upstream asking for fewer requests.
    pub(super) fn settle_held_connect(
        &self,
        config: &labby_runtime::gateway_config::UpstreamConfig,
        subject: &str,
        epoch: u64,
        error: Option<&str>,
    ) -> bool {
        let Some(error) = error else {
            self.rate_limit_holds
                .clear_if_current(&config.name, subject, epoch);
            return false;
        };
        if !Self::connect_rate_limit_applies(config, error) {
            return true;
        }
        self.hold_after_call_rate_limit(&config.name, subject, error, epoch);
        false
    }

    /// ERROR, a failed connect of CONFIG for SUBJECT, as what its caller is
    /// told when the reason is a 429 or a hold; `None` for any other failure.
    /// Read from the error itself, so a hold that ended or was never recorded
    /// (a zero `Retry-After`, a replaced endpoint) changes nothing.
    pub(super) fn rate_limited_connect_error(
        &self,
        config: &labby_runtime::gateway_config::UpstreamConfig,
        subject: &str,
        error: &str,
    ) -> Option<super::CapabilityCallError> {
        if !Self::connect_rate_limit_applies(config, error) {
            return None;
        }
        let wait = self
            .rate_limit_holds
            .remaining(&config.name, subject)
            .or_else(|| named_wait(error).map(|named| named.min(LONGEST_NAMED_HOLD)))
            .unwrap_or_default();
        Some(super::CapabilityCallError::RateLimited {
            message: held_message(&config.name, wait),
        })
    }

    /// Why a pooled call found no connection to UPSTREAM, when a 429 holds
    /// connects of the shared pool: it is rate limited, not disconnected.
    pub(super) fn held_pool_error(&self, upstream: &str) -> Option<super::CapabilityCallError> {
        self.rate_limit_holds.remaining(upstream, "").map(|wait| {
            super::CapabilityCallError::RateLimited {
                message: held_message(upstream, wait),
            }
        })
    }

    /// Whether PEER, UPSTREAM's shared connection, has closed while a 429
    /// holds its replacement. A request on it would not be sent, so its caller
    /// is held, not failed by the transport.
    pub(super) fn closed_while_held(
        &self,
        upstream: &str,
        peer: &rmcp::service::Peer<rmcp::RoleClient>,
    ) -> bool {
        peer.is_transport_closed() && self.rate_limit_holds.remaining(upstream, "").is_some()
    }

    /// Hold connects after a failed connect of CONFIG, when
    /// `connect_rate_limit_applies`. EPOCH is `rate_limit_holds.epoch` read
    /// before the connect started: if CONFIG was replaced meanwhile, the 429
    /// came from the old endpoint and holds nothing.
    pub(super) fn hold_after_connect_rate_limit(
        &self,
        config: &labby_runtime::gateway_config::UpstreamConfig,
        subject: &str,
        error: &str,
        epoch: u64,
    ) -> Option<Duration> {
        if !Self::connect_rate_limit_applies(config, error) {
            return None;
        }
        self.hold_after_call_rate_limit(&config.name, subject, error, epoch)
    }

    /// `hold_after_connect_rate_limit` for a 429 seen on OBSERVED, recorded
    /// only while OBSERVED is still the live incarnation. The check runs under
    /// the lock that replacement takes, so a late 429 from a replaced endpoint
    /// never holds its replacement.
    pub(super) async fn hold_observed_after_rate_limit(
        &self,
        observed: &super::incarnation::ObservedConnectionCatalogEntry,
        config: &labby_runtime::gateway_config::UpstreamConfig,
        error: &str,
    ) -> Option<Duration> {
        self.apply_to_observed_entry(observed, |_| {
            let epoch = self.rate_limit_holds.epoch(&config.name);
            self.hold_after_connect_rate_limit(config, "", error, epoch)
        })
        .await
        .flatten()
    }

    /// Hold connects after a request on OBSERVED's kept connection answered a
    /// 429 whose text is ERROR, unless that connection was replaced meanwhile.
    pub(super) async fn hold_observed_after_call_rate_limit(
        &self,
        observed: &super::incarnation::ObservedConnectionCatalogEntry,
        error: &str,
    ) {
        self.apply_to_observed_entry(observed, |_| {
            let upstream = observed.upstream();
            let epoch = self.rate_limit_holds.epoch(upstream);
            self.hold_after_call_rate_limit(upstream, "", error, epoch);
        })
        .await;
    }

    /// When ERROR, a call's transport failure on UPSTREAM, is a 429, hold new
    /// connects for SUBJECT (empty for the shared pool) and return the wait;
    /// otherwise `None`. EPOCH is `rate_limit_holds.epoch(UPSTREAM)` read
    /// before the request was sent: a 429 from a connection replaced since
    /// then holds nothing.
    pub(super) fn hold_after_call_rate_limit(
        &self,
        upstream: &str,
        subject: &str,
        error: &str,
        epoch: u64,
    ) -> Option<Duration> {
        if !is_rate_limited(error) {
            return None;
        }
        let wait = self
            .rate_limit_holds
            .record_if_current(upstream, subject, error, epoch)?;
        Self::log_rate_limit_hold(upstream, subject, wait);
        Some(wait)
    }

    /// `hold_after_call_rate_limit` when ERROR itself is a 429, and not an MCP
    /// error that quotes one. MESSAGE is ERROR's bounded text.
    pub(super) fn hold_after_service_error(
        &self,
        upstream: &str,
        subject: Option<&str>,
        error: &rmcp::ServiceError,
        message: &str,
        epoch: u64,
    ) {
        if super::capability_call::service_error_is_rate_limit(error) {
            self.hold_after_call_rate_limit(upstream, subject.unwrap_or(""), message, epoch);
        }
    }

    fn log_rate_limit_hold(upstream: &str, subject: &str, wait: Duration) {
        tracing::warn!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "upstream.rate_limit",
            event = "held",
            upstream = %upstream,
            subject_scoped = !subject.is_empty(),
            kind = "rate_limited",
            hold_ms = wait.as_millis(),
            "upstream answered HTTP 429; new connects held"
        );
    }
}

#[cfg(test)]
#[path = "rate_limit_tests.rs"]
mod tests;

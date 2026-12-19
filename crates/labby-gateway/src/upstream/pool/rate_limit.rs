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
/// HTTP transport writes. Callers only pass errors from HTTP upstreams (see
/// `hold_after_rate_limit`), so a stdio child's stderr is never read as one.
pub(crate) fn is_rate_limited(error: &str) -> bool {
    error.to_ascii_lowercase().contains("http 429")
}

/// The wait an upstream named in ERROR text (`retry after N s`), if any.
pub(super) fn named_wait(error: &str) -> Option<Duration> {
    let lower = error.to_ascii_lowercase();
    let rest = &lower[lower.find("retry after ")? + "retry after ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u64>().ok().map(Duration::from_secs)
}

/// The message a held caller gets: names the upstream, the 429 and the wait,
/// in the `retry after N s` form callers (and `named_wait`) read.
pub(super) fn held_message(upstream: &str, wait: Duration) -> String {
    format!(
        "{upstream} is rate limiting this gateway (HTTP 429 Too Many Requests); retry after {} s",
        wait.as_secs().max(1)
    )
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
    /// upstream named, else `FIRST_HOLD` doubling per 429 in a row.
    pub(super) fn record(&self, upstream: &str, subject: &str, error: &str) -> Duration {
        let mut holds = self
            .holds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        let key = (upstream.to_owned(), subject.to_owned());
        let strikes = holds.get(&key).map_or(0, |hold| hold.strikes);
        let wait = named_wait(error).map_or_else(
            || {
                FIRST_HOLD
                    .saturating_mul(1_u32 << strikes.min(16))
                    .min(LONGEST_HOLD)
            },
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

    /// UPSTREAM's current clear epoch; see `record_if_current`.
    pub(super) fn epoch(&self, upstream: &str) -> u64 {
        self.epochs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(upstream)
            .copied()
            .unwrap_or(0)
    }

    /// `record`, unless UPSTREAM's holds were cleared since EPOCH was read:
    /// the 429 then came from a connection that has been replaced.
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
        let wait = self.record(upstream, subject, error);
        drop(epochs);
        Some(wait)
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
    pub(super) fn connect_rate_limit_applies(
        config: &labby_runtime::gateway_config::UpstreamConfig,
        error: &str,
    ) -> bool {
        use labby_runtime::gateway_config::UpstreamTransport;
        matches!(
            config.effective_transport(),
            Some(UpstreamTransport::Http | UpstreamTransport::UnixSocket)
        ) && is_rate_limited(error)
    }

    /// `hold_after_rate_limit` for a failed connect of CONFIG, when
    /// `connect_rate_limit_applies`.
    pub(super) fn hold_after_connect_rate_limit(
        &self,
        config: &labby_runtime::gateway_config::UpstreamConfig,
        subject: &str,
        error: &str,
    ) -> Option<Duration> {
        if !Self::connect_rate_limit_applies(config, error) {
            return None;
        }
        self.hold_after_rate_limit(&config.name, subject, error)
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
            self.hold_after_connect_rate_limit(config, "", error)
        })
        .await
        .flatten()
    }

    /// When ERROR, a call's transport failure on a live UPSTREAM session, is
    /// a 429 from UPSTREAM, hold new connects for SUBJECT (empty
    /// for the shared pool) and return the wait; otherwise `None`.
    pub(super) fn hold_after_rate_limit(
        &self,
        upstream: &str,
        subject: &str,
        error: &str,
    ) -> Option<Duration> {
        if !is_rate_limited(error) {
            return None;
        }
        let wait = self.rate_limit_holds.record(upstream, subject, error);
        Self::log_rate_limit_hold(upstream, subject, wait);
        Some(wait)
    }

    /// `hold_after_rate_limit` for a call whose request was sent after
    /// `rate_limit_holds.epoch(UPSTREAM)` returned EPOCH. A 429 from a
    /// connection replaced since then holds nothing.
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
mod tests {
    use super::*;

    #[test]
    fn recognizes_429_text_from_the_transport() {
        assert!(is_rate_limited(
            "Send message error Transport [x] error: unexpected server response: HTTP 429 Too Many Requests, when send discover request"
        ));
        assert!(!is_rate_limited("HTTP 503 Service Unavailable"));
        assert!(!is_rate_limited("issue U8-429 not found"));
    }

    #[test]
    fn reads_the_wait_an_upstream_named() {
        assert_eq!(
            named_wait("HTTP 429 Too Many Requests; retry after 42 s"),
            Some(Duration::from_secs(42))
        );
        assert_eq!(named_wait("HTTP 429 Too Many Requests"), None);
    }

    #[test]
    fn doubles_from_fifteen_seconds_up_to_five_minutes() {
        let holds = RateLimitHolds::default();
        let waits: Vec<u64> = (0..7)
            .map(|_| holds.record("linear", "sub", "HTTP 429").as_secs())
            .collect();
        assert_eq!(waits, vec![15, 30, 60, 120, 240, 300, 300]);
    }

    #[test]
    fn keeps_a_named_wait_up_to_fifteen_minutes() {
        let holds = RateLimitHolds::default();
        assert_eq!(
            holds.record("linear", "sub", "HTTP 429; retry after 90 s"),
            Duration::from_secs(90)
        );
        assert_eq!(
            holds.record("linear", "sub", "HTTP 429; retry after 7200 s"),
            Duration::from_mins(15)
        );
    }

    #[test]
    fn holds_one_pair_until_a_connect_succeeds() {
        let holds = RateLimitHolds::default();
        assert_eq!(holds.remaining("linear", "sub"), None);
        holds.record("linear", "sub", "HTTP 429");
        let left = holds.remaining("linear", "sub").expect("held");
        assert!(left <= Duration::from_secs(15) && left > Duration::from_secs(14));
        assert_eq!(holds.remaining("linear", "other"), None);
        assert_eq!(holds.remaining("github", "sub"), None);
        holds.clear("linear", "sub");
        assert_eq!(holds.remaining("linear", "sub"), None);
        assert_eq!(
            holds.record("linear", "sub", "HTTP 429"),
            Duration::from_secs(15)
        );
    }

    #[test]
    fn a_changed_definition_drops_every_hold_on_that_upstream() {
        let holds = RateLimitHolds::default();
        holds.record("linear", "", "HTTP 429");
        holds.record("linear", "sub", "HTTP 429");
        holds.record("github", "sub", "HTTP 429");
        holds.clear_upstream("linear");
        assert_eq!(holds.remaining("linear", ""), None);
        assert_eq!(holds.remaining("linear", "sub"), None);
        assert!(holds.remaining("github", "sub").is_some());
        // Strikes went too: the next 429 starts again at fifteen seconds.
        assert_eq!(
            holds.record("linear", "", "HTTP 429"),
            Duration::from_secs(15)
        );
        holds.clear_all();
        assert_eq!(holds.remaining("github", "sub"), None);
    }

    #[test]
    fn held_message_says_the_wait_in_the_form_it_reads() {
        let message = held_message("linear", Duration::from_millis(29_400));
        assert_eq!(
            message,
            "linear is rate limiting this gateway (HTTP 429 Too Many Requests); retry after 29 s"
        );
        assert!(is_rate_limited(&message));
        assert_eq!(named_wait(&message), Some(Duration::from_secs(29)));
    }

    /// The bug: after a 429, every Code Mode run opened another session
    /// against the same limit. Now the first 429 holds the pair, and the next
    /// connect is refused with the wait without sending anything.
    #[tokio::test]
    async fn a_429_on_connect_holds_the_next_connect_without_a_request() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "40"))
            .mount(&server)
            .await;
        let config = labby_runtime::gateway_config::UpstreamConfig {
            name: "made-up-tracker".into(),
            url: Some(format!("{}/mcp", server.uri())),
            command: None,
            ..super::super::testsupport::test_upstream_config()
        };
        let pool = super::super::UpstreamPool::new();
        pool.upstream_config_fingerprints.insert(
            config.name.clone(),
            crate::gateway::code_mode::catalog_cache::fingerprint(&config),
        );

        let first = pool
            .acquire_or_connect_subject(&config, "made-up-subject")
            .await
            .expect_err("the upstream answers 429")
            .to_string();
        assert!(is_rate_limited(&first), "got: {first}");
        let sent = server.received_requests().await.expect("recorded").len();
        assert!(sent > 0);

        let second = pool
            .acquire_or_connect_subject(&config, "made-up-subject")
            .await
            .expect_err("held")
            .to_string();
        assert!(
            second.starts_with(
                "made-up-tracker is rate limiting this gateway (HTTP 429 Too Many Requests); retry after "
            ),
            "got: {second}"
        );
        let left = named_wait(&second).expect("names the wait");
        assert!(left <= Duration::from_secs(40) && left >= Duration::from_secs(38));
        assert_eq!(
            server.received_requests().await.expect("recorded").len(),
            sent
        );
        // Another subject has its own limit and is not held.
        assert_eq!(
            pool.rate_limit_holds.remaining("made-up-tracker", "other"),
            None
        );
    }

    /// After a hold ends, a lazy connect that succeeds forgets the strikes, so
    /// the next 429 starts again at fifteen seconds instead of doubling on.
    #[tokio::test]
    async fn a_successful_lazy_connect_forgets_the_strikes() {
        use serde_json::json;
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &wiremock::Request| {
                let body: serde_json::Value =
                    serde_json::from_slice(&request.body).expect("JSON-RPC body");
                let result = match body["method"].as_str().unwrap_or_default() {
                    "server/discover" => json!({
                        "resultType": "complete", "supportedVersions": ["2026-07-28"],
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "made-up-tracker", "version": "1"},
                        "ttlMs": 0, "cacheScope": "private"
                    }),
                    "notifications/initialized" => return ResponseTemplate::new(202),
                    "tools/list" => json!({"tools": [{
                        "name": "made_up_read", "description": "made-up read",
                        "inputSchema": {"type": "object"}
                    }]}),
                    _ => return ResponseTemplate::new(500),
                };
                ResponseTemplate::new(200)
                    .set_body_json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result}))
            })
            .mount(&server)
            .await;
        let config = labby_runtime::gateway_config::UpstreamConfig {
            name: "made-up-tracker".into(),
            url: Some(format!("{}/mcp", server.uri())),
            command: None,
            ..super::super::testsupport::test_upstream_config()
        };
        let pool = super::super::UpstreamPool::new();
        pool.seed_lazy_upstreams(std::slice::from_ref(&config))
            .await;
        // Three 429s in a row, the last naming no wait left: not held, but
        // the strikes would make the next unnamed hold 120 s.
        for _ in 0..2 {
            pool.rate_limit_holds
                .record("made-up-tracker", "", "HTTP 429");
        }
        pool.rate_limit_holds
            .record("made-up-tracker", "", "HTTP 429; retry after 0 s");
        assert_eq!(pool.rate_limit_holds.remaining("made-up-tracker", ""), None);

        pool.ensure_tools_for_upstream(&config, None, None)
            .await
            .expect("the fixture answers");

        assert_eq!(
            pool.rate_limit_holds
                .record("made-up-tracker", "", "HTTP 429"),
            Duration::from_secs(15)
        );
    }

    /// A stdio child that logs a 429 and then fails is not an HTTP 429.
    #[test]
    fn a_stdio_connect_error_that_mentions_429_holds_nothing() {
        let pool = super::super::UpstreamPool::new();
        let stdio = super::super::testsupport::named_test_upstream_config("made-up-stdio");
        let said = "stdio upstream exited: stderr: upstream API said HTTP 429 Too Many Requests";
        assert_eq!(pool.hold_after_connect_rate_limit(&stdio, "", said), None);
        assert_eq!(pool.rate_limit_holds.remaining("made-up-stdio", ""), None);

        let http = labby_runtime::gateway_config::UpstreamConfig {
            url: Some("https://tracker.example.invalid/mcp".into()),
            command: None,
            ..super::super::testsupport::named_test_upstream_config("made-up-http")
        };
        assert_eq!(
            pool.hold_after_connect_rate_limit(
                &http,
                "",
                "unexpected server response: HTTP 429 Too Many Requests"
            ),
            Some(Duration::from_secs(15))
        );

        let socket = labby_runtime::gateway_config::UpstreamConfig {
            transport: Some(labby_runtime::gateway_config::UpstreamTransport::UnixSocket),
            socket_path: Some("/tmp/made-up-socket.sock".into()),
            url: Some("http://local.internal/mcp".into()),
            command: None,
            ..super::super::testsupport::named_test_upstream_config("made-up-socket")
        };
        assert_eq!(
            pool.hold_after_connect_rate_limit(
                &socket,
                "",
                "unexpected server response: HTTP 429 Too Many Requests"
            ),
            Some(Duration::from_secs(15))
        );
    }

    /// A 429 from a connection that has since been replaced holds nothing.
    #[tokio::test]
    async fn a_late_429_from_a_replaced_connection_holds_nothing() {
        let pool = super::super::testsupport::static_catalog_pool("made-up-tracker").await;
        let config = labby_runtime::gateway_config::UpstreamConfig {
            url: Some("https://tracker.example.invalid/mcp".into()),
            command: None,
            ..super::super::testsupport::named_test_upstream_config("made-up-tracker")
        };
        let said = "unexpected server response: HTTP 429 Too Many Requests";
        let observed = pool
            .observe_connection_catalog_entry("made-up-tracker")
            .await
            .expect("the fixture is connected");

        pool.remove_connection_catalog_entry("made-up-tracker")
            .await;
        assert_eq!(
            pool.hold_observed_after_rate_limit(&observed, &config, said)
                .await,
            None
        );
        assert_eq!(pool.rate_limit_holds.remaining("made-up-tracker", ""), None);
    }

    /// A 429 from the live connection still holds.
    #[tokio::test]
    async fn a_429_from_the_live_connection_holds() {
        let pool = super::super::testsupport::static_catalog_pool("made-up-tracker").await;
        let config = labby_runtime::gateway_config::UpstreamConfig {
            url: Some("https://tracker.example.invalid/mcp".into()),
            command: None,
            ..super::super::testsupport::named_test_upstream_config("made-up-tracker")
        };
        let observed = pool
            .observe_connection_catalog_entry("made-up-tracker")
            .await
            .expect("the fixture is connected");
        assert_eq!(
            pool.hold_observed_after_rate_limit(
                &observed,
                &config,
                "unexpected server response: HTTP 429 Too Many Requests"
            )
            .await,
            Some(Duration::from_secs(15))
        );
    }

    /// A call that read the epoch before its upstream was replaced holds
    /// nothing; one that read it after does.
    #[test]
    fn a_call_429_from_before_a_replacement_holds_nothing() {
        let pool = super::super::UpstreamPool::new();
        let said = "unexpected server response: HTTP 429 Too Many Requests";
        let before = pool.rate_limit_holds.epoch("made-up-tracker");
        pool.rate_limit_holds.clear_upstream("made-up-tracker");
        assert_eq!(
            pool.hold_after_call_rate_limit("made-up-tracker", "", said, before),
            None
        );
        assert_eq!(pool.rate_limit_holds.remaining("made-up-tracker", ""), None);

        let after = pool.rate_limit_holds.epoch("made-up-tracker");
        assert_eq!(
            pool.hold_after_call_rate_limit("made-up-tracker", "", said, after),
            Some(Duration::from_secs(15))
        );
    }
}

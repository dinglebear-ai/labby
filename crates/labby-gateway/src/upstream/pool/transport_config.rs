//! HTTP worker budgets shared by TCP, Unix-socket and relay connections.

use rmcp::transport::common::client_side_sse::SseRetryPolicy;
use std::sync::Arc;
use std::time::Duration;

use super::helpers::{DEFAULT_REQUEST_TIMEOUT, DISCOVERY_TIMEOUT, upstream_call_concurrency};
use super::relay_cancellation::CANCELLATION_DELIVERY_TIMEOUT;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;

const SSE_RECONNECT_ATTEMPTS: usize = 3;

/// Longest an upstream `ttlMs` hint may keep a list or resource read in rmcp's
/// per-connection response cache. Labby's catalog owns freshness, so this only
/// absorbs bursts; a long server hint must not hide an operator refresh.
pub(super) const UPSTREAM_RESPONSE_CACHE_MAX_TTL: Duration = Duration::from_secs(30);
const UPSTREAM_RESPONSE_CACHE_MAX_ENTRIES: usize = 256;

/// rmcp 3.12 enables a client response cache on every peer by default. Pin
/// Labby's policy explicitly: honor only short server TTLs, never cache
/// responses that omit one, and never serve a stale entry after a failed
/// re-fetch, so upstream failures stay visible in catalog diagnostics.
pub(super) fn upstream_response_cache_config() -> rmcp::ClientCacheConfig {
    rmcp::ClientCacheConfig::default()
        .with_default_ttl(Duration::ZERO)
        .with_max_ttl(UPSTREAM_RESPONSE_CACHE_MAX_TTL)
        .with_max_entries(UPSTREAM_RESPONSE_CACHE_MAX_ENTRIES)
        .with_serve_stale_on_error(false)
}

/// One immutable policy is shared by independent streams; rmcp owns each
/// stream's consecutive-failure counter and resets it after a successful GET.
struct BoundedSseReconnect {
    endpoint: Arc<str>,
    max_delay: Duration,
}

impl std::fmt::Debug for BoundedSseReconnect {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BoundedSseReconnect")
            .field("max_attempts", &SSE_RECONNECT_ATTEMPTS)
            .field("max_delay", &self.max_delay)
            .finish_non_exhaustive()
    }
}

impl SseRetryPolicy for BoundedSseReconnect {
    fn retry(&self, current_times: usize) -> Option<Duration> {
        if current_times >= SSE_RECONNECT_ATTEMPTS {
            return None;
        }
        Some(
            super::notifications::subscription_retry_delay(&self.endpoint, current_times as u32)
                .min(self.max_delay),
        )
    }

    fn retry_with_server_hint(
        &self,
        current_times: usize,
        server_hint: Option<Duration>,
    ) -> Option<Duration> {
        // A server hint is a minimum. Decline an excessive delay rather than
        // reconnecting earlier than requested or sleeping beyond our budget.
        if server_hint.is_some_and(|hint| hint > self.max_delay) {
            return None;
        }
        self.retry(current_times)
            .map(|delay| server_hint.map_or(delay, |hint| hint.max(delay)))
    }
}

#[derive(Clone, Copy)]
pub(super) struct HttpTransportBudgets {
    pub concurrency: usize,
    pub request_timeout: Duration,
}

impl HttpTransportBudgets {
    pub(super) fn config(
        self,
        uri: &str,
        max_response_bytes: usize,
    ) -> StreamableHttpClientTransportConfig {
        let mut config = StreamableHttpClientTransportConfig::with_uri(uri)
            .max_concurrent_requests(self.concurrency)
            .control_request_timeout(self.request_timeout.min(CANCELLATION_DELIVERY_TIMEOUT))
            .session_recovery_timeout(self.request_timeout.min(DISCOVERY_TIMEOUT));
        config.retry_config = Arc::new(BoundedSseReconnect {
            endpoint: Arc::clone(&config.uri),
            max_delay: (self.request_timeout / SSE_RECONNECT_ATTEMPTS as u32)
                .min(DISCOVERY_TIMEOUT),
        });
        // The underlying HTTP/Unix client and SSE decoder share one ceiling.
        config.max_sse_event_size = max_response_bytes;
        // rmcp 3.11+ also bounds buffered JSON bodies (default 16 MiB); keep
        // Labby's configured budget authoritative for both.
        config.max_json_response_size = max_response_bytes;
        config
    }
}
impl Default for HttpTransportBudgets {
    fn default() -> Self {
        Self {
            concurrency: upstream_call_concurrency(),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::helpers::DEFAULT_MAX_SKILL_RESPONSE_BYTES;
    use super::*;

    #[test]
    fn http_worker_budgets_match_the_configured_upstream_admission_limit() {
        let config = HttpTransportBudgets {
            concurrency: 3,
            request_timeout: Duration::from_secs(30),
        }
        .config("http://localhost/mcp", DEFAULT_MAX_SKILL_RESPONSE_BYTES);
        assert_eq!(config.max_concurrent_requests, 3);
        assert_eq!(
            config.control_request_timeout,
            CANCELLATION_DELIVERY_TIMEOUT
        );
        assert_eq!(config.session_recovery_timeout, DISCOVERY_TIMEOUT);
        assert_eq!(config.max_sse_event_size, DEFAULT_MAX_SKILL_RESPONSE_BYTES);
        assert_eq!(
            config.max_json_response_size,
            DEFAULT_MAX_SKILL_RESPONSE_BYTES
        );
        assert!(
            config.reinit_on_expired_session,
            "preserve SDK's session-expired-only recovery"
        );
    }

    #[test]
    fn upstream_response_cache_honors_only_short_server_hints() {
        let config = upstream_response_cache_config();
        assert!(config.enabled);
        assert_eq!(config.default_ttl, Duration::ZERO);
        assert_eq!(config.max_ttl, UPSTREAM_RESPONSE_CACHE_MAX_TTL);
        assert!(config.max_ttl < rmcp::MAX_CLIENT_CACHE_TTL);
        assert_eq!(config.max_entries, UPSTREAM_RESPONSE_CACHE_MAX_ENTRIES);
        assert!(!config.serve_stale_on_error);
        assert_eq!(config.private_partition, None);
    }

    #[test]
    fn short_request_deadlines_bound_control_and_recovery_work() {
        let timeout = Duration::from_millis(75);
        let config = HttpTransportBudgets {
            concurrency: 1,
            request_timeout: timeout,
        }
        .config("/mcp?tenant=local", 1024);
        assert_eq!(config.uri.as_ref(), "/mcp?tenant=local");
        assert_eq!(config.max_concurrent_requests, 1);
        assert_eq!(config.control_request_timeout, timeout);
        assert_eq!(config.session_recovery_timeout, timeout);
        assert_eq!(config.max_sse_event_size, 1024);
    }
}

#[cfg(test)]
#[path = "sse_retry_tests.rs"]
mod sse_retry_tests;

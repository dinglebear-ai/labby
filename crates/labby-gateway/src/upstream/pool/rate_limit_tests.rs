//! Regressions for `rate_limit.rs`: hold timing, transport eligibility and
//! fencing against a replaced upstream.

use super::*;

#[test]
fn recognizes_429_text_from_the_transport() {
    assert!(is_rate_limited(
        "Send message error Transport [x] error: unexpected server response: HTTP 429 Too Many Requests, when send discover request"
    ));
    assert!(!is_rate_limited("HTTP 503 Service Unavailable"));
    assert!(!is_rate_limited("issue U8-429 not found"));
    assert!(is_rate_limited(&held_message(
        "made-up-tracker",
        Duration::from_secs(9)
    )));
    // A Unix-socket error quotes the body after the status; an upstream's
    // JSON-RPC error message is its own text.
    assert!(!is_rate_limited(
        "unexpected server response: HTTP 500 Internal Server Error: upstream API said HTTP 429"
    ));
    assert!(!is_rate_limited(
        "JSON-RPC error: -32603: backend said HTTP 429 Too Many Requests"
    ));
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
fn connects_failed_as_rate_limited_only_when_every_one_was() {
    assert_eq!(connect_failure_kind([true, true]), "rate_limited");
    assert_eq!(
        connect_failure_kind([true, false]),
        "upstream_connect_error"
    );
    assert_eq!(connect_failure_kind([]), "upstream_connect_error");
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
    assert_eq!(
        pool.hold_after_connect_rate_limit(&stdio, "", said, 0),
        None
    );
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
            "unexpected server response: HTTP 429 Too Many Requests",
            0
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
            "unexpected server response: HTTP 429 Too Many Requests",
            0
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

/// A subject connect that started before its upstream was replaced holds
/// nothing when the old endpoint answers 429.
#[test]
fn a_connect_429_from_before_a_replacement_holds_nothing() {
    let pool = super::super::UpstreamPool::new();
    let http = labby_runtime::gateway_config::UpstreamConfig {
        url: Some("https://tracker.example.invalid/mcp".into()),
        command: None,
        ..super::super::testsupport::named_test_upstream_config("made-up-tracker")
    };
    let said = "unexpected server response: HTTP 429 Too Many Requests";
    let before = pool.rate_limit_holds.epoch("made-up-tracker");
    pool.rate_limit_holds.clear_upstream("made-up-tracker");
    assert_eq!(
        pool.hold_after_connect_rate_limit(&http, "subject-a", said, before),
        None
    );
    assert_eq!(
        pool.rate_limit_holds
            .remaining("made-up-tracker", "subject-a"),
        None
    );
}

/// A connect that started before its upstream was replaced does not clear a
/// hold the replacement's own attempt recorded.
#[test]
fn a_superseded_connect_does_not_clear_the_replacements_hold() {
    let pool = super::super::UpstreamPool::new();
    let before = pool.rate_limit_holds.epoch("made-up-tracker");
    pool.rate_limit_holds.clear_upstream("made-up-tracker");
    pool.rate_limit_holds
        .record("made-up-tracker", "subject-a", "HTTP 429 Too Many Requests");

    pool.rate_limit_holds
        .clear_if_current("made-up-tracker", "subject-a", before);
    assert!(
        pool.rate_limit_holds
            .remaining("made-up-tracker", "subject-a")
            .is_some()
    );

    let now = pool.rate_limit_holds.epoch("made-up-tracker");
    pool.rate_limit_holds
        .clear_if_current("made-up-tracker", "subject-a", now);
    assert_eq!(
        pool.rate_limit_holds
            .remaining("made-up-tracker", "subject-a"),
        None
    );
}

/// An upstream's own JSON-RPC error that quotes a 429 (say, from the API
/// behind it) is not the transport's HTTP 429: it must not hold connects,
/// and its text must not pick the wait.
#[tokio::test]
async fn a_connect_mcp_error_that_mentions_429_holds_nothing() {
    use serde_json::json;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &wiremock::Request| {
            let body: serde_json::Value =
                serde_json::from_slice(&request.body).expect("JSON-RPC body");
            ResponseTemplate::new(200).set_body_json(json!({
                "jsonrpc": "2.0", "id": body["id"],
                "error": {
                    "code": -32603,
                    "message": "backend said HTTP 429 Too Many Requests; retry after 900 s"
                }
            }))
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
    pool.upstream_config_fingerprints.insert(
        config.name.clone(),
        crate::gateway::code_mode::catalog_cache::fingerprint(&config),
    );

    let error = pool
        .acquire_or_connect_subject(&config, "made-up-subject")
        .await
        .expect_err("the upstream answers with an error")
        .to_string();
    assert_eq!(
        pool.rate_limit_holds
            .remaining("made-up-tracker", "made-up-subject"),
        None,
        "an upstream-written MCP error held connects: {error}"
    );
}

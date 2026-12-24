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
        "linear is rate limiting this gateway (HTTP 429 Too Many Requests); retry after 30 s"
    );
    assert!(is_rate_limited(&message));
    assert_eq!(named_wait(&message), Some(Duration::from_secs(30)));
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

/// The same over a Unix socket, where the 429 also carries a JSON-RPC error.
#[cfg(unix)]
#[tokio::test]
async fn a_429_over_a_unix_socket_holds_the_next_connect() {
    use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::method};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &Request| {
            let request: serde_json::Value = request.body_json().expect("JSON");
            ResponseTemplate::new(429)
                .insert_header("retry-after", "40")
                .set_body_json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": request["id"],
                    "error": {"code": -32000, "message": "slow down"}
                }))
        })
        .mount(&server)
        .await;
    let directory = tempfile::tempdir().expect("tempdir");
    let socket = directory.path().join("mcp.sock");
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
    let address = *server.address();
    let bridge = tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut tcp = tokio::net::TcpStream::connect(address).await?;
                tokio::io::copy_bidirectional(&mut client, &mut tcp).await
            });
        }
    });
    let requests = || async { server.received_requests().await.expect("recorded").len() };

    let config = labby_runtime::gateway_config::UpstreamConfig {
        name: "made-up-tracker".into(),
        transport: Some(labby_runtime::gateway_config::UpstreamTransport::UnixSocket),
        socket_path: Some(socket.to_string_lossy().into_owned()),
        url: Some("http://tracker.internal/mcp".into()),
        command: None,
        ..super::super::testsupport::test_upstream_config()
    };
    let pool = super::super::UpstreamPool::new();
    pool.upstream_config_fingerprints.insert(
        config.name.clone(),
        crate::gateway::code_mode::catalog_cache::fingerprint(&config),
    );
    let connect = || async {
        pool.acquire_or_connect_subject(&config, "made-up-subject")
            .await
            .expect_err("rate limited")
            .to_string()
    };

    let first = connect().await;
    assert!(is_rate_limited(&first), "got: {first}");
    let sent = requests().await;
    assert!(sent > 0);

    let left = named_wait(&connect().await).expect("names the wait");
    assert!(left <= Duration::from_secs(40) && left >= Duration::from_secs(38));
    assert_eq!(requests().await, sent);
    bridge.abort();
}

/// After a hold ends, a lazy connect that succeeds forgets the strikes, so
/// the next 429 starts again at fifteen seconds instead of doubling on.
#[tokio::test]
async fn a_successful_lazy_connect_forgets_the_strikes() {
    let (_server, pool, config) =
        upstream_limiting("none", |_| wiremock::ResponseTemplate::new(500)).await;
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

/// Calls on a kept connection go on during a hold. Their 429s without a
/// `Retry-After` never bring its end forward and are no further strikes; a
/// wait the upstream names is its newest word, longer or shorter.
#[test]
fn a_429_during_a_hold_is_the_same_rate_limit() {
    let holds = RateLimitHolds::default();
    let hit = |error| {
        let epoch = holds.epoch("linear");
        holds
            .record_if_current("linear", "sub", error, epoch)
            .expect("current")
    };
    for _ in 0..5 {
        let wait = hit("HTTP 429");
        assert!(wait <= Duration::from_secs(15) && wait > Duration::from_secs(14));
    }
    assert_eq!(hit("HTTP 429; retry after 600 s"), Duration::from_secs(600));
    assert!(hit("HTTP 429") > Duration::from_secs(590));
    assert_eq!(hit("HTTP 429; retry after 40 s"), Duration::from_secs(40));
    // Once the hold is over, the next 429 is the second in a row.
    assert_eq!(hit("HTTP 429; retry after 0 s"), Duration::ZERO);
    assert_eq!(hit("HTTP 429"), Duration::from_secs(30));
}

/// A caller that waits as long as it is told is not refused again.
#[test]
fn the_wait_a_held_caller_is_told_covers_the_hold() {
    for left in [1, 999, 1_000, 1_900, 29_400].map(Duration::from_millis) {
        let told = named_wait(&held_message("linear", left)).expect("names a wait");
        assert!(
            told >= left && told < left + Duration::from_secs(1),
            "told {told:?}, held {left:?}"
        );
    }
}

/// An upstream with one tool that answers METHOD with LIMITED instead.
async fn upstream_limiting(
    limited_method: &'static str,
    limited: impl Fn(&serde_json::Value) -> wiremock::ResponseTemplate + Send + Sync + 'static,
) -> (
    wiremock::MockServer,
    super::super::UpstreamPool,
    labby_runtime::gateway_config::UpstreamConfig,
) {
    use serde_json::json;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: serde_json::Value =
                serde_json::from_slice(&request.body).expect("JSON-RPC body");
            let name = body["method"].as_str().unwrap_or_default();
            if name == limited_method {
                return limited(&body["id"]);
            }
            let result = match name {
                "server/discover" => json!({
                    "resultType": "complete", "supportedVersions": ["2026-07-28"],
                    "capabilities": {
                        "tools": {}, "prompts": {}, "resources": {}, "completions": {}
                    },
                    "serverInfo": {"name": "made-up-tracker", "version": "1"},
                    "ttlMs": 0, "cacheScope": "private"
                }),
                "initialize" => json!({
                    "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                    "serverInfo": {"name": "made-up-tracker", "version": "1"}
                }),
                "tools/list" => json!({"tools": [{
                    "name": "made_up_read", "description": "made-up read",
                    "inputSchema": {"type": "object"}
                }]}),
                "prompts/list" => json!({"prompts": [{"name": "summary"}]}),
                "resources/list" => {
                    json!({"resources": [{"uri": "file:///notes", "name": "notes"}]})
                }
                other if other.starts_with("notifications/") => return ResponseTemplate::new(202),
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
    (server, pool, config)
}

fn json_rpc_429(id: &serde_json::Value) -> wiremock::ResponseTemplate {
    wiremock::ResponseTemplate::new(429)
        .insert_header("retry-after", "40")
        .set_body_json(serde_json::json!({"jsonrpc": "2.0", "id": id,
            "error": {"code": -32000, "message": "Too many requests"}}))
}

/// A 429 at any step of a connect holds and is no breaker failure, with an
/// empty body or with one that is the request's JSON-RPC error.
#[tokio::test]
async fn a_429_at_any_connect_step_holds_whatever_its_body() {
    use labby_runtime::gateway_config::UpstreamLifecycle::Initialize;
    for (step, lifecycle) in [
        ("server/discover", None),
        ("tools/list", None),
        ("initialize", Some(Initialize)),
        ("tools/list", Some(Initialize)),
    ] {
        for json_body in [false, true] {
            let (_server, pool, mut config) = upstream_limiting(step, move |id| {
                if json_body {
                    json_rpc_429(id)
                } else {
                    wiremock::ResponseTemplate::new(429).insert_header("retry-after", "40")
                }
            })
            .await;
            let case = format!("{step}, {lifecycle:?}, JSON body {json_body}");
            config.lifecycle = lifecycle;
            let error = pool
                .ensure_tools_for_upstream(&config, None, None)
                .await
                .expect_err("the upstream answers 429");
            assert!(
                pool.rate_limit_holds
                    .remaining(&config.name, "")
                    .is_some_and(|left| left > Duration::from_secs(30)),
                "{case}: {error}"
            );
            assert_eq!(
                pool.upstream_tool_last_error(&config.name).await,
                None,
                "{case}"
            );
        }
    }
}

async fn call_made_up_read(
    pool: &super::super::UpstreamPool,
) -> Option<Result<rmcp::model::CallToolResponse, super::super::CapabilityCallError>> {
    pool.call_tool_once_classified(
        "made-up-tracker",
        rmcp::model::CallToolRequestParams::new("made_up_read"),
        None,
    )
    .await
}

/// A pooled call's 429 holds when its body is a JSON-RPC error too.
#[tokio::test]
async fn a_call_429_with_a_json_rpc_body_holds() {
    let (_server, pool, config) = upstream_limiting("tools/call", json_rpc_429).await;
    pool.ensure_tools_for_upstream(&config, None, None)
        .await
        .expect("connects");
    let error = call_made_up_read(&pool)
        .await
        .expect("connected")
        .expect_err("429");
    assert!(
        pool.rate_limit_holds.remaining(&config.name, "").is_some(),
        "{error:?}"
    );
}

/// A burst of parallel calls that all meet one limit holds for the first
/// wait, not for one doubled per call.
#[tokio::test]
async fn a_parallel_burst_holds_for_the_first_wait() {
    let (_server, pool, config) = upstream_limiting("tools/call", |_| {
        wiremock::ResponseTemplate::new(429).set_delay(Duration::from_millis(200))
    })
    .await;
    pool.ensure_tools_for_upstream(&config, None, None)
        .await
        .expect("connects");
    let burst = futures::future::join_all((0..5).map(|_| call_made_up_read(&pool))).await;
    assert!(burst.iter().all(|answer| matches!(answer, Some(Err(_)))));
    let left = pool
        .rate_limit_holds
        .remaining(&config.name, "")
        .expect("held");
    assert!(left <= Duration::from_secs(15), "held for {left:?}");
}

/// A call on a connection that closed while a 429 holds its replacement is
/// never sent: it is rate limited and no breaker failure. Without a hold the
/// closed transport is still what failed.
#[tokio::test]
async fn a_call_on_a_closed_connection_names_the_hold() {
    use super::super::CapabilityCallError::RateLimited;
    use super::super::checked_call::CheckedToolCallError;

    let (server, pool, config) = upstream_limiting("tools/call", json_rpc_429).await;
    pool.ensure_tools_for_upstream(&config, None, None)
        .await
        .expect("connects");
    let peer = {
        let connections = pool.connections.read().await;
        let connection = &connections[&config.name];
        match &connection._client_service {
            super::super::UpstreamClientService::Direct(service) => {
                service.cancellation_token().cancel();
            }
            _ => unreachable!("a modern HTTP upstream is a direct service"),
        }
        connection.peer.clone()
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while !peer.is_transport_closed() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("closes");
    let sent = server.received_requests().await.expect("recorded").len();

    pool.rate_limit_holds
        .record(&config.name, "", "HTTP 429; retry after 40 s");
    let answer = call_made_up_read(&pool).await;
    assert!(
        matches!(&answer, Some(Err(RateLimited { .. }))),
        "{answer:?}"
    );
    let checked = pool
        .checked_call_tool(
            &config,
            None,
            rmcp::model::CallToolRequestParams::new("made_up_read"),
            |_| Ok(()),
        )
        .await;
    assert!(matches!(
        checked,
        Err(CheckedToolCallError::Capability(RateLimited { .. }))
    ));
    let prompts = pool.published_prompt_catalog().await.expect("catalog");
    let completion = pool
        .complete_published_reference(
            &config.name,
            super::super::CompletionCatalogGeneration::Prompt(prompts.generation()),
            rmcp::model::CompleteRequestParams::new(
                rmcp::model::Reference::for_prompt("summary"),
                rmcp::model::ArgumentInfo::new("name", "A"),
            ),
        )
        .await;
    assert!(
        matches!(&completion, Some(Err(RateLimited { .. }))),
        "{completion:?}"
    );
    assert_eq!(pool.upstream_tool_last_error(&config.name).await, None);

    pool.rate_limit_holds.clear(&config.name, "");
    let answer = call_made_up_read(&pool).await;
    assert!(
        matches!(&answer, Some(Err(error)) if !matches!(error, RateLimited { .. })),
        "{answer:?}"
    );
    assert_eq!(
        server.received_requests().await.expect("recorded").len(),
        sent
    );
}

/// Calls bound to a published catalog go around `timed_capability_call`, and
/// their 429 is a rate limit all the same.
#[tokio::test]
async fn a_429_on_a_published_call_holds_and_is_no_breaker_failure() {
    let (_server, pool, config) = upstream_limiting("tools/call", json_rpc_429).await;
    pool.ensure_tools_for_upstream(&config, None, None)
        .await
        .expect("connects");
    let generation = pool.published_tool_catalog().await.unwrap().generation();
    for _ in 0..4 {
        let result = pool
            .call_published_tool_exact(
                &config.name,
                "made_up_read",
                generation,
                rmcp::model::CallToolRequestParams::new("made_up_read"),
            )
            .await;
        assert!(result.is_err());
    }
    assert_eq!(pool.upstream_tool_last_error(&config.name).await, None);
    assert!(holds_for_the_named_wait(&pool, &config.name));
}

#[tokio::test]
async fn a_429_on_a_published_completion_holds_and_says_so() {
    use rmcp::model::{ArgumentInfo, CompleteRequestParams, Reference};
    let (_server, _, mut config) = upstream_limiting("completion/complete", json_rpc_429).await;
    config.proxy_prompts = true;
    let pool = super::super::UpstreamPool::new();
    pool.seed_lazy_upstreams(std::slice::from_ref(&config))
        .await;
    pool.ensure_tools_for_upstream(&config, None, None)
        .await
        .expect("connects");
    let prompts = pool.published_prompt_catalog().await.unwrap();
    let error = pool
        .complete_published_reference(
            &config.name,
            super::super::CompletionCatalogGeneration::Prompt(prompts.generation()),
            CompleteRequestParams::new(
                Reference::for_prompt("summary"),
                ArgumentInfo::new("name", "A"),
            ),
        )
        .await
        .expect("the prompt is published")
        .expect_err("the upstream answers 429");
    assert!(error.to_string().contains("HTTP 429"), "{error}");
    assert!(holds_for_the_named_wait(&pool, &config.name));
}

#[tokio::test]
async fn a_429_on_a_published_prompt_or_resource_holds() {
    use super::super::super::types::UpstreamCapability::{Prompts, Resources};
    for (method, capability) in [("prompts/get", Prompts), ("resources/read", Resources)] {
        let (_server, _, mut config) = upstream_limiting(method, json_rpc_429).await;
        config.proxy_prompts = true;
        config.proxy_resources = true;
        let pool = super::super::UpstreamPool::new();
        pool.seed_lazy_upstreams(std::slice::from_ref(&config))
            .await;
        pool.ensure_tools_for_upstream(&config, None, None)
            .await
            .expect("connects");
        assert!(
            pool.refresh_resources_after_list_changed(&config.name)
                .await
        );
        for _ in 0..4 {
            let failed = if method == "prompts/get" {
                let prompts = pool.published_prompt_catalog().await.unwrap();
                pool.get_published_prompt_exact(
                    &config.name,
                    "summary",
                    prompts.generation(),
                    rmcp::model::GetPromptRequestParams::new("summary"),
                )
                .await
                .map(drop)
                .map_err(|error| error.to_string())
            } else {
                let resources = pool.published_resource_catalog().await.unwrap();
                pool.read_published_resource_exact(
                    &config.name,
                    "file:///notes",
                    resources.generation(),
                    rmcp::model::ReadResourceRequestParams::new("file:///notes"),
                )
                .await
                .map(drop)
                .map_err(|error| error.to_string())
            };
            let error = failed.expect_err("the upstream answers 429");
            assert!(error.contains("failed"), "{method}: {error}");
        }
        assert!(holds_for_the_named_wait(&pool, &config.name), "{method}");
        assert_eq!(
            pool.upstream_capability_health(&config.name, capability)
                .await,
            Some(super::super::super::types::UpstreamHealth::Healthy)
        );
    }
}

/// A 429 on a catalog listing of a kept connection is a rate limit too: the
/// catalog listed before stays, and no breaker counts it.
#[tokio::test]
async fn a_429_on_a_listing_keeps_the_catalog() {
    use super::super::super::types::UpstreamCapability::{Prompts, Resources, Tools};
    use super::super::list_changed_refresh::ListChangedKinds;
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    for (method, capability, listed) in [
        (
            "tools/list",
            Tools,
            json!({"tools": [{"name": "made_up_read", "inputSchema": {"type": "object"}}]}),
        ),
        (
            "prompts/list",
            Prompts,
            json!({"prompts": [{"name": "summary"}]}),
        ),
        (
            "resources/list",
            Resources,
            json!({"resources": [{"uri": "file:///notes", "name": "notes"}]}),
        ),
        (
            "resources/templates/list",
            Resources,
            json!({"resourceTemplates": [{"uriTemplate": "file:///{made_up}", "name": "any"}]}),
        ),
    ] {
        let limiting = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&limiting);
        let (_server, _, mut config) = upstream_limiting(method, move |id| {
            if flag.load(Ordering::SeqCst) {
                return json_rpc_429(id);
            }
            wiremock::ResponseTemplate::new(200)
                .set_body_json(json!({"jsonrpc": "2.0", "id": id, "result": listed}))
        })
        .await;
        config.proxy_prompts = true;
        config.proxy_resources = true;
        let pool = super::super::UpstreamPool::new();
        pool.seed_lazy_upstreams(std::slice::from_ref(&config))
            .await;
        pool.ensure_tools_for_upstream(&config, None, None)
            .await
            .expect("connects");
        let list = async || {
            if method == "resources/templates/list" {
                pool.list_upstream_resource_templates_allowed(None).await;
            } else {
                let kinds = ListChangedKinds {
                    tools: capability == Tools,
                    prompts: capability == Prompts,
                    resources: capability == Resources,
                };
                pool.refresh_after_list_changed(&config.name, kinds).await;
            }
        };
        let catalog = async || {
            (
                pool.published_tool_catalog().await.unwrap().generation(),
                pool.published_prompt_catalog().await.unwrap().generation(),
                pool.published_resource_catalog()
                    .await
                    .unwrap()
                    .generation(),
                pool.published_resource_template_catalog()
                    .await
                    .unwrap()
                    .generation(),
            )
        };
        list().await;
        let before = catalog().await;
        limiting.store(true, Ordering::SeqCst);
        for _ in 0..4 {
            list().await;
        }
        assert!(holds_for_the_named_wait(&pool, &config.name), "{method}");
        assert_eq!(catalog().await, before, "{method}");
        assert_eq!(
            pool.upstream_capability_health(&config.name, capability)
                .await,
            Some(super::super::super::types::UpstreamHealth::Healthy),
            "{method}"
        );
    }
}

/// The wait `json_rpc_429` names.
fn holds_for_the_named_wait(pool: &super::super::UpstreamPool, upstream: &str) -> bool {
    pool.rate_limit_holds
        .remaining(upstream, "")
        .is_some_and(|left| left > Duration::from_secs(30))
}

use std::sync::Arc;
use std::time::Instant;

use super::super::SubjectConnectErrorEntry;
use super::super::testsupport::{
    close_global_transport_for_tests, move_connection_to_subject_cache_with_tools,
    named_test_upstream_config,
};
use super::*;

async fn live_pool(name: &str) -> UpstreamPool {
    let pool = UpstreamPool::new();
    pool.insert_live_tool_server_for_tests(
        name,
        Arc::new(tokio::sync::RwLock::new(vec!["echo".into()])),
    )
    .await;
    pool
}

fn http(name: &str) -> UpstreamConfig {
    UpstreamConfig {
        command: None,
        url: Some("https://upstream.example/mcp".into()),
        ..named_test_upstream_config(name)
    }
}

fn with_sign_in(name: &str) -> UpstreamConfig {
    let oauth = serde_json::from_value(serde_json::json!({
        "mode": "authorization_code_pkce",
        "registration": {"strategy": "dynamic"},
    }))
    .unwrap();
    UpstreamConfig {
        oauth: Some(oauth),
        ..http(name)
    }
}

async fn health(pool: &UpstreamPool, config: &UpstreamConfig) -> Vec<ServerHealth> {
    pool.server_health(std::slice::from_ref(config))
        .await
        .into_iter()
        .map(|observed| observed.health)
        .collect()
}

#[tokio::test]
async fn a_shared_server_is_up_down_or_in_doubt() {
    let config = http("alpha");
    assert_eq!(
        health(&UpstreamPool::new(), &config).await,
        [ServerHealth::Unknown]
    );
    let pool = live_pool("alpha").await;
    assert_eq!(health(&pool, &config).await, [ServerHealth::Up]);
    // One failed call on a live connection is not an outage. Its open circuit is.
    pool.record_failure("alpha", "connection refused").await;
    assert_eq!(health(&pool, &config).await, [ServerHealth::Unknown]);
    pool.record_failure("alpha", "connection refused").await;
    pool.record_failure("alpha", "connection refused").await;
    let down = [ServerHealth::Down {
        reason: "connection_refused",
    }];
    assert_eq!(health(&pool, &config).await, down);
    pool.record_success("alpha").await;
    assert_eq!(health(&pool, &config).await, [ServerHealth::Up]);
    // Without a connection one failure is enough.
    close_global_transport_for_tests(&pool, "alpha").await;
    drop(pool.connections.write().await.remove("alpha"));
    pool.record_failure("alpha", "connection refused").await;
    assert_eq!(health(&pool, &config).await, down);
    // A 429 is held, not recorded as a failure. The server answers again.
    pool.rate_limit_holds.record("alpha", "", "HTTP 429");
    assert_eq!(health(&pool, &config).await, [ServerHealth::Up]);
}

#[tokio::test]
async fn a_server_that_is_turned_off_is_not_listed() {
    let config = UpstreamConfig {
        enabled: false,
        ..http("alpha")
    };
    assert_eq!(health(&live_pool("alpha").await, &config).await, []);
}

#[tokio::test]
async fn a_server_with_sign_in_is_known_per_person_and_a_refused_sign_in_is_no_outage() {
    let config = with_sign_in("alpha");
    let pool = live_pool("alpha").await;
    move_connection_to_subject_cache_with_tools(&pool, "alpha", "ana", vec![]).await;
    for (subject, message) in [
        ("ben", "connection refused"),
        ("cyd", "oauth: auth required"),
        (
            "dee",
            "unexpected server response: HTTP 429 Too Many Requests",
        ),
    ] {
        pool.subject_connect_errors.write().await.insert(
            ("alpha".into(), subject.into()),
            SubjectConnectErrorEntry {
                message: message.into(),
                recorded_at: Instant::now(),
            },
        );
    }
    let mut observed = pool
        .server_health(std::slice::from_ref(&config))
        .await
        .into_iter()
        .map(|seen| (seen.subject.unwrap(), seen.health))
        .collect::<Vec<_>>();
    observed.sort_by(|a, b| a.0.cmp(&b.0));
    let down = ServerHealth::Down {
        reason: "connection_refused",
    };
    let expected = [
        ("ana", ServerHealth::Up),
        ("ben", down),
        ("cyd", ServerHealth::SignInNeeded),
        ("dee", ServerHealth::Up),
    ];
    assert_eq!(
        observed,
        expected.map(|(subject, health)| (subject.to_owned(), health))
    );
    // Ana's connection is still there, but its last listing got no answer.
    pool.subject_connect_errors.write().await.insert(
        ("alpha".into(), "ana".into()),
        SubjectConnectErrorEntry {
            message: "timeout".into(),
            recorded_at: Instant::now(),
        },
    );
    let ana = pool
        .server_health(&[config])
        .await
        .into_iter()
        .filter(|seen| seen.subject.as_deref() == Some("ana"))
        .map(|seen| seen.health)
        .collect::<Vec<_>>();
    assert_eq!(ana, [ServerHealth::Down { reason: "timeout" }]);
}

#[tokio::test]
async fn asking_again_sends_a_request_even_on_a_kept_connection() {
    let config = with_sign_in("alpha");
    let pool = live_pool("alpha").await;
    pool.register_upstream_config_for_tests(&config);
    move_connection_to_subject_cache_with_tools(&pool, "alpha", "ana", vec![]).await;
    pool.recheck_subject(&config, "ana", false).await;
    let key = ("alpha".to_owned(), "ana".to_owned());
    assert_eq!(pool.subject_connections.read().await[&key].tools.len(), 1);
    assert_eq!(health(&pool, &config).await, [ServerHealth::Up]);
}

#[test]
fn a_provider_that_cannot_be_reached_is_told_from_a_sign_in_that_does_not_work() {
    use labby_auth::upstream::types::{OAuthEgressKind, OauthError};

    let egress = |kind| OauthError::Egress {
        kind,
        message: "https://auth.example/token".into(),
    };
    let down = |reason| ServerHealth::Down { reason };
    let cases = [
        (egress(OAuthEgressKind::Timeout), down("timeout")),
        (egress(OAuthEgressKind::DnsError), down("dns_error")),
        (
            egress(OAuthEgressKind::NetworkError),
            down("connection_error"),
        ),
        (
            egress(OAuthEgressKind::UpstreamError),
            down("connection_error"),
        ),
        (egress(OAuthEgressKind::SsrfBlocked), ServerHealth::Unknown),
        (
            OauthError::Internal("discover metadata: operation timed out".into()),
            down("timeout"),
        ),
        (
            OauthError::Internal("error sending request for url (https://auth.example)".into()),
            down("connection_error"),
        ),
        (
            OauthError::Internal("parse upstream OAuth redirect URI".into()),
            ServerHealth::Unknown,
        ),
        (
            OauthError::NeedsReauth("no stored credentials".into()),
            ServerHealth::SignInNeeded,
        ),
    ];
    for (error, expected) in cases {
        // As `connect` words it and `connection` records it.
        let message = format!("subject connection failed: oauth_required: {error}");
        assert_eq!(failed_with_sign_in(&message), expected, "{message}");
    }
}

#[tokio::test]
async fn a_shared_server_that_was_used_is_asked_and_one_that_was_not_is_left_alone() {
    // Nothing listens on this port.
    let config = UpstreamConfig {
        url: Some("http://127.0.0.1:9/mcp".into()),
        ..http("alpha")
    };
    let pool = UpstreamPool::new();
    pool.register_upstream_config_for_tests(&config);
    pool.recheck_shared(&config, false).await;
    assert_eq!(health(&pool, &config).await, [ServerHealth::Unknown]);
    pool.ensure_lazy_upstream_entry(&config).await;
    pool.recheck_shared(&config, true).await;
    assert!(matches!(
        health(&pool, &config).await[..],
        [ServerHealth::Down { .. }]
    ));
}

#[tokio::test]
async fn a_process_is_asked_but_never_started_again() {
    let config = named_test_upstream_config("alpha");
    let pool = live_pool("alpha").await;
    pool.register_upstream_config_for_tests(&config);
    pool.recheck_shared(&config, false).await;
    assert_eq!(health(&pool, &config).await, [ServerHealth::Up]);
    close_global_transport_for_tests(&pool, "alpha").await;
    for _ in 0..3 {
        pool.recheck_shared(&config, true).await;
    }
    assert!(pool.connections.read().await.contains_key("alpha"));
    let down = [ServerHealth::Down {
        reason: "connection_error",
    }];
    assert_eq!(health(&pool, &config).await, down);
    // Nothing counted against the calls it gets.
    let catalog = pool.catalog.read().await;
    let tools = catalog["alpha"].health_for(UpstreamCapability::Tools);
    assert_eq!(tools, UpstreamHealth::Healthy);
    drop(catalog);
    // Once nobody asks any more, the dead connection is no sign of a return.
    let long_ago = Instant::now().checked_sub(CHECK_COUNTS_FOR).unwrap();
    pool.shared_checks
        .lock()
        .unwrap()
        .get_mut("alpha")
        .unwrap()
        .at = long_ago;
    assert_eq!(health(&pool, &config).await, [ServerHealth::Unknown]);
    // With a probe task the check no longer counts, and only the probe does.
    pool.auto_reconnect
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(health(&pool, &config).await, [ServerHealth::Unknown]);
}

#[tokio::test]
async fn checks_during_an_outage_do_not_keep_calls_refused_for_longer() {
    // Nothing listens on the discard port.
    let config = UpstreamConfig {
        url: Some("http://127.0.0.1:9/mcp".into()),
        ..http("alpha")
    };
    let pool = live_pool("alpha").await;
    pool.register_upstream_config_for_tests(&config);
    drop(pool.connections.write().await.remove("alpha"));
    pool.record_failure("alpha", "connection refused").await;
    for _ in 0..CIRCUIT_BREAKER_THRESHOLD + 2 {
        pool.expire_tool_cooldown_for_tests("alpha").await;
        pool.recheck_shared(&config, true).await;
    }
    assert_eq!(pool.tool_failures("alpha").await, CIRCUIT_BREAKER_THRESHOLD);
    assert!(matches!(
        health(&pool, &config).await[..],
        [ServerHealth::Down { .. }]
    ));
}

#[tokio::test]
async fn a_server_with_a_call_under_way_is_not_asked() {
    let config = http("alpha");
    let pool = live_pool("alpha").await;
    pool.register_upstream_config_for_tests(&config);
    close_global_transport_for_tests(&pool, "alpha").await;
    let call = pool.upstream_call_slots("alpha").await.slots;
    let call = call.acquire_owned().await.unwrap();
    pool.recheck_shared(&config, false).await;
    assert_eq!(health(&pool, &config).await, [ServerHealth::Unknown]);
    drop(call);
    pool.recheck_shared(&config, false).await;
    assert!(matches!(
        health(&pool, &config).await[..],
        [ServerHealth::Down { .. }]
    ));
    // One failure did not replace the connection.
    assert!(pool.connections.read().await.contains_key("alpha"));
}

#[tokio::test]
async fn a_failed_relayed_call_is_a_reason_to_ask_but_no_outage() {
    let config = with_sign_in("alpha");
    let pool = live_pool("alpha").await;
    pool.register_upstream_config_for_tests(&config);
    move_connection_to_subject_cache_with_tools(&pool, "alpha", "ana", vec![]).await;
    let ana = [("alpha".to_owned(), "ana".to_owned())];
    for answered in [
        "unexpected server response: HTTP 429 Too Many Requests",
        "oauth: auth required",
    ] {
        pool.note_relay_failure("alpha", "ana", answered);
        assert_eq!(pool.subjects_in_doubt().len(), 0);
    }
    pool.note_relay_failure("alpha", "ana", "connection refused");
    assert_eq!(pool.subjects_in_doubt(), ana);
    assert_eq!(health(&pool, &config).await, [ServerHealth::Up]);
    pool.forget_relay_failure("alpha", "ana");
    assert_eq!(pool.subjects_in_doubt().len(), 0);
    pool.note_relay_failure("alpha", "ana", "connection refused");
    pool.recheck_subject(&config, "ana", false).await;
    assert_eq!(pool.subjects_in_doubt().len(), 0);
    assert_eq!(health(&pool, &config).await, [ServerHealth::Up]);
}

#[tokio::test]
async fn a_check_drops_only_the_connection_it_used() {
    let pool = live_pool("alpha").await;
    move_connection_to_subject_cache_with_tools(&pool, "alpha", "ana", vec![]).await;
    let other = live_pool("alpha").await;
    move_connection_to_subject_cache_with_tools(&other, "alpha", "ana", vec![]).await;
    let key = ("alpha".to_owned(), "ana".to_owned());
    let info = async |pool: &UpstreamPool| {
        let connections = pool.subject_connections.read().await;
        connections[&key].peer.clone()
    };
    let replaced = info(&other).await;
    assert!(!pool.evict_measured_connection(&key, &replaced).await);
    assert!(pool.subject_connections.read().await.contains_key(&key));
    let used = info(&pool).await;
    assert!(pool.evict_measured_connection(&key, &used).await);
    assert!(!pool.subject_connections.read().await.contains_key(&key));
}

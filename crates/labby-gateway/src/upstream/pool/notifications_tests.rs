//! Focused regression tests for upstream notification subscription lifecycles.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use rmcp::model::{ErrorCode, ErrorData, ProtocolVersion, SubscriptionFilter};
use rmcp::service::ServiceError;

use super::UpstreamPool;
use super::notification_testkit::{
    NATIVE_RESOURCE_URI, SubscriptionServer, add_subscription_server,
};

/// Wait for the fixture's subscriptions/listen handler to be active.
async fn wait_until_listening(server: &SubscriptionServer) {
    server.wait_until_listening().await;
}

#[tokio::test]
async fn refresh_returns_after_acknowledgement_is_visible() {
    let pool = UpstreamPool::new();
    add_subscription_server(&pool, "leaf", SubscriptionServer::accepting()).await;

    pool.refresh_upstream_subscription("leaf").await;

    let expected = UpstreamPool::gateway_resource_uri("leaf", NATIVE_RESOURCE_URI);
    assert!(
        pool.subscribable_resource_uris_snapshot()
            .contains_key(&expected)
    );
}

#[tokio::test]
async fn acknowledged_ui_uri_preserves_its_upstream_owners() {
    let pool = UpstreamPool::new();
    let filter = SubscriptionFilter::builder()
        .resource_subscriptions(vec!["ui://vendor/app".to_string()])
        .build();
    for owner in ["one", "two"] {
        let generation = pool.begin_subscription_generation(owner).await;
        assert!(
            pool.record_subscription_resources_if_current(owner, &generation, &filter)
                .await
        );
    }
    let snapshot = pool.subscribable_resource_uris_snapshot();
    assert_eq!(
        snapshot["ui://vendor/app"]
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["one", "two"]
    );
}

#[tokio::test]
async fn older_generation_cannot_publish_or_clear_newer_acknowledgement() {
    let pool = UpstreamPool::new();
    let older = pool.begin_subscription_generation("leaf").await;
    let newer = pool.begin_subscription_generation("leaf").await;
    let accepted = SubscriptionFilter::builder()
        .resource_subscriptions(vec![NATIVE_RESOURCE_URI.to_string()])
        .build();

    assert!(
        !pool
            .record_subscription_resources_if_current("leaf", &older, &accepted)
            .await
    );
    assert!(
        pool.record_subscription_resources_if_current("leaf", &newer, &accepted)
            .await
    );
    assert!(
        !pool
            .clear_subscription_resources_if_current("leaf", &older)
            .await
    );

    let expected = UpstreamPool::gateway_resource_uri("leaf", NATIVE_RESOURCE_URI);
    assert!(
        pool.subscribable_resource_uris_snapshot()
            .contains_key(&expected)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn batch_refresh_waits_for_acknowledgements_concurrently() {
    let pool = UpstreamPool::new();
    let delay = Duration::from_millis(600);
    add_subscription_server(&pool, "alpha", SubscriptionServer::delayed(delay)).await;
    add_subscription_server(&pool, "bravo", SubscriptionServer::delayed(delay)).await;

    let started = Instant::now();
    pool.refresh_upstream_subscriptions_concurrently(vec!["alpha".into(), "bravo".into()])
        .await;

    // Serial execution would take 1200ms, so any ceiling below that proves the
    // two acknowledgements overlapped. Sitting just under it leaves the most
    // room for scheduler jitter while keeping the proof exact.
    assert!(
        started.elapsed() < Duration::from_millis(1_150),
        "two 600 ms acknowledgements should overlap, elapsed {:?}",
        started.elapsed()
    );
    let snapshot = pool.subscribable_resource_uris_snapshot();
    assert!(snapshot.contains_key(&UpstreamPool::gateway_resource_uri(
        "alpha",
        NATIVE_RESOURCE_URI
    )));
    assert!(snapshot.contains_key(&UpstreamPool::gateway_resource_uri(
        "bravo",
        NATIVE_RESOURCE_URI
    )));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resource_listing_does_not_wait_for_subscription_rehandshake() {
    let pool = UpstreamPool::new();
    add_subscription_server(
        &pool,
        "leaf",
        SubscriptionServer::delayed(Duration::from_millis(600)),
    )
    .await;

    let started = Instant::now();
    let resources = pool.list_upstream_resources().await;

    assert_eq!(
        resources
            .iter()
            .map(|resource| resource.uri.as_str())
            .collect::<Vec<_>>(),
        vec!["lab://upstream/leaf/file:///tmp/subscription-resource"]
    );
    // The handshake this must not wait for takes 600ms, so a ceiling below that
    // is the whole proof; 200ms was near enough to trip on scheduler jitter.
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "resources/list waited for a subscription handshake: {:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_background_subscription_refreshes_are_coalesced() {
    let pool = UpstreamPool::new();
    let server = SubscriptionServer::delayed(Duration::from_millis(100));
    let attempts = Arc::clone(&server.attempts);
    add_subscription_server(&pool, "leaf", server).await;

    pool.schedule_upstream_subscription_refreshes(vec!["leaf".to_string()])
        .await;
    pool.schedule_upstream_subscription_refreshes(vec!["leaf".to_string()])
        .await;

    tokio::time::timeout(Duration::from_secs(1), async {
        while attempts.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("subscription refresh starts");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn initial_failure_is_retried_and_eventually_published() {
    let pool = UpstreamPool::new();
    let server = SubscriptionServer::fail_then_accept();
    let attempts = Arc::clone(&server.attempts);
    add_subscription_server(&pool, "leaf", server).await;

    pool.refresh_upstream_subscription("leaf").await;

    tokio::time::timeout(Duration::from_secs(5), async {
        while attempts.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("temporary stream failure is retried before the deadline");
    let expected = UpstreamPool::gateway_resource_uri("leaf", NATIVE_RESOURCE_URI);
    assert!(
        pool.subscribable_resource_uris_snapshot()
            .contains_key(&expected)
    );
}

#[test]
fn subscription_listen_is_only_attempted_for_modern_protocol() {
    assert!(
        super::notifications::subscription_listen_supported_protocol(
            &ProtocolVersion::V_2026_07_28
        )
    );
    assert!(
        !super::notifications::subscription_listen_supported_protocol(
            &ProtocolVersion::V_2025_11_25
        )
    );
}

#[test]
fn terminal_subscription_errors_stop_unchanged_retries() {
    let method_not_found = ServiceError::McpError(ErrorData::new(
        ErrorCode::METHOD_NOT_FOUND,
        "Method not found",
        None,
    ));
    assert!(super::notifications::terminal_subscription_listen_error(
        &method_not_found,
        0
    ));

    let invalid_params = ServiceError::McpError(ErrorData::new(
        ErrorCode::INVALID_PARAMS,
        "Invalid request parameters",
        None,
    ));
    assert!(!super::notifications::terminal_subscription_listen_error(
        &invalid_params,
        0
    ));
    assert!(super::notifications::terminal_subscription_listen_error(
        &invalid_params,
        1
    ));

    let subscription_limit = ServiceError::McpError(ErrorData::new(
        ErrorCode::INTERNAL_ERROR,
        "Subscription limit reached",
        None,
    ));
    assert!(super::notifications::terminal_subscription_listen_error(
        &subscription_limit,
        0
    ));

    assert!(super::notifications::terminal_subscription_listen_error(
        &ServiceError::TransportClosed,
        9
    ));
}

#[test]
fn subscription_retry_delay_is_bounded_exponential_and_dephased() {
    let alpha = super::notifications::subscription_retry_delay("alpha", 0);
    let bravo = super::notifications::subscription_retry_delay("bravo", 0);
    assert_ne!(alpha, bravo, "upstream identity must dephase retries");
    assert!(super::notifications::subscription_retry_delay("alpha", 8) <= Duration::from_secs(72));
    assert!(super::notifications::subscription_retry_delay("alpha", 8) >= Duration::from_secs(48));
    assert!(super::notifications::subscription_retry_delay("alpha", 2) > alpha);
}

#[test]
fn subscription_backoff_resets_only_after_stable_interval() {
    assert_eq!(
        super::notifications::next_subscription_retry_attempt(4, Duration::from_secs(29)),
        5
    );
    assert_eq!(
        super::notifications::next_subscription_retry_attempt(4, Duration::from_secs(30)),
        0
    );
}

#[tokio::test(start_paused = true)]
async fn failed_subscription_reconnect_is_cancelled_during_backoff() {
    let pool = UpstreamPool::new();
    let mut server = SubscriptionServer::accepting();
    server.listen_failures_before_stable = usize::MAX;
    let attempts = Arc::clone(&server.attempts);
    add_subscription_server(&pool, "leaf", server).await;

    pool.refresh_upstream_subscription("leaf").await;
    tokio::task::yield_now().await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    pool.cancel_all_upstream_subscriptions().await;
    tokio::time::advance(Duration::from_mins(2)).await;
    tokio::task::yield_now().await;

    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn failed_subscription_reconnects_after_its_jittered_deadline() {
    let pool = UpstreamPool::new();
    let server = SubscriptionServer::fail_then_accept();
    let attempts = Arc::clone(&server.attempts);
    add_subscription_server(&pool, "leaf", server).await;

    pool.refresh_upstream_subscription("leaf").await;
    tokio::task::yield_now().await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    let delay = super::notifications::subscription_retry_delay("leaf", 1);
    tokio::time::advance(delay.saturating_sub(Duration::from_millis(1))).await;
    tokio::task::yield_now().await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    tokio::time::advance(Duration::from_millis(1)).await;
    for _ in 0..20 {
        if attempts.load(Ordering::SeqCst) >= 2 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    let expected = UpstreamPool::gateway_resource_uri("leaf", NATIVE_RESOURCE_URI);
    assert!(
        pool.subscribable_resource_uris_snapshot()
            .contains_key(&expected)
    );
}

#[tokio::test]
async fn tool_change_consumer_refreshes_the_exact_named_catalog() {
    let pool = UpstreamPool::new();
    let server = SubscriptionServer::accepting();
    add_subscription_server(&pool, "leaf", server.clone()).await;
    pool.refresh_upstream_subscription("leaf").await;
    wait_until_listening(&server).await;
    let mut notifications = pool.subscribe_notifications();

    server
        .replace_tools_and_notify(&["added_after_list_changed"])
        .await;

    let event = tokio::time::timeout(Duration::from_secs(2), notifications.recv())
        .await
        .expect("tool-list event arrives")
        .expect("notification channel stays open");
    assert!(
        matches!(
            &event,
            super::UpstreamNotificationEvent::ToolListChanged { .. }
        ),
        "expected a tool-list event, got {event:?}"
    );
    let super::UpstreamNotificationEvent::ToolListChanged { upstream } = event else {
        return;
    };
    assert!(pool.refresh_tools_after_list_changed(&upstream).await);
    let tool_names = pool
        .healthy_tools_for_upstream("leaf")
        .await
        .into_iter()
        .map(|tool| tool.tool.name.to_string())
        .collect::<Vec<_>>();
    assert_eq!(tool_names, ["added_after_list_changed"]);
}

#[tokio::test]
async fn resource_change_consumer_refreshes_the_exact_named_catalog()
-> Result<(), Box<dyn std::error::Error>> {
    let pool = UpstreamPool::new();
    let server = SubscriptionServer::accepting();
    add_subscription_server(&pool, "leaf", server.clone()).await;
    // The initial resource listing schedules the subscription refresh itself.
    // Starting another generation here would cancel the one under test.
    pool.list_upstream_resources().await;
    wait_until_listening(&server).await;
    let mut notifications = pool.subscribe_notifications();

    server
        .replace_resources_and_notify(&["file:///tmp/added-after-list-changed"])
        .await;

    let event = tokio::time::timeout(Duration::from_secs(2), notifications.recv())
        .await
        .expect("resource-list event arrives")
        .expect("notification channel stays open");
    let super::UpstreamNotificationEvent::ResourceListChanged { upstream } = event else {
        return Err("expected resource-list event".into());
    };
    assert!(pool.refresh_resources_after_list_changed(&upstream).await);
    let resources = pool.cached_upstream_resources_allowed(None).await;
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0].1.uri, "file:///tmp/added-after-list-changed");
    Ok(())
}

#[tokio::test]
async fn failed_list_changed_refresh_withholds_rows_until_the_next_warm_up() {
    let pool = Arc::new(UpstreamPool::new());
    let server = SubscriptionServer::accepting();
    add_subscription_server(&pool, "leaf", server.clone()).await;
    pool.list_upstream_resources().await;
    assert_eq!(pool.cached_upstream_resources_allowed(None).await.len(), 1);

    server.fail_list_resources.store(true, Ordering::SeqCst);
    assert!(
        !pool.refresh_resources_after_list_changed("leaf").await,
        "a failed re-list reports false"
    );
    assert!(
        pool.cached_upstream_resources_allowed(None)
            .await
            .is_empty(),
        "stale rows are withheld rather than served after a failed re-list"
    );
    let cold = pool.cold_resource_snapshots(None).await;
    assert_eq!(
        cold.missing,
        std::collections::BTreeSet::from(["leaf".to_string()]),
        "the next discovery warm-up retries the upstream"
    );

    server.fail_list_resources.store(false, Ordering::SeqCst);
    pool.warm_cold_resource_snapshots_allowed(None).await;
    assert_eq!(pool.cached_upstream_resources_allowed(None).await.len(), 1);
    assert!(pool.refresh_resources_after_list_changed("leaf").await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retired_pool_joins_scheduled_subscription_refresh_and_rejects_new_work() {
    let pool = UpstreamPool::new();
    let server = SubscriptionServer::delayed(Duration::from_millis(300));
    let attempts = Arc::clone(&server.attempts);
    add_subscription_server(&pool, "leaf", server).await;
    pool.schedule_upstream_subscription_refreshes(vec!["leaf".into()])
        .await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while attempts.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("initial handshake started");

    tokio::time::timeout(
        Duration::from_secs(2),
        pool.cancel_all_upstream_subscriptions(),
    )
    .await
    .expect("admitted batch finishes local cancellation");
    assert_eq!(pool.subscription_refresh_pending.lock().await.len(), 0);
    assert_eq!(pool.subscription_tasks.read().await.len(), 0);
    assert_eq!(pool.subscribable_resource_uris_snapshot().len(), 0);
    pool.schedule_upstream_subscription_refreshes(vec!["leaf".into()])
        .await;
    pool.refresh_upstream_subscription("leaf").await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

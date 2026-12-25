//! How long a Code Mode run waits for upstreams that do not answer.

use tokio::time::Instant;

use super::*;

/// `good` is connected and serves `ping`; `hole` accepts connections and never
/// answers. Returns a counter of the connections `hole` accepted.
async fn manager_with_silent_upstream() -> (GatewayManager, Arc<UpstreamPool>, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut hole = fixture_http_upstream("hole");
    hole.url = Some(format!("http://{}/mcp", listener.local_addr().unwrap()));
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let _open = stream;
                std::future::pending::<()>().await;
            });
        }
    });
    let upstreams = vec![fixture_http_upstream("good"), hole];
    let (manager, pool) = code_mode_manager_with_upstreams(upstreams.clone()).await;
    pool.seed_lazy_upstreams(&upstreams).await;
    pool.insert_live_tool_server_for_tests(
        "good",
        Arc::new(tokio::sync::RwLock::new(vec!["ping".to_string()])),
    )
    .await;
    pool.reprobe_tools_for_upstream(&upstreams[0])
        .await
        .expect("good answers");
    (manager, pool, accepted)
}

async fn timed_catalog(manager: &GatewayManager) -> (Vec<String>, Duration) {
    let started = Instant::now();
    let tools = manager
        .code_mode_catalog_tools(true, None, None)
        .await
        .expect("the healthy upstream is enough");
    let ids = tools
        .iter()
        .map(|tool| format!("{}::{}", tool.upstream_name, tool.tool.name))
        .collect();
    (ids, started.elapsed())
}

#[tokio::test(start_paused = true)]
async fn a_silent_upstream_delays_one_run_by_its_discovery_limit_at_most() {
    let (manager, pool, _) = manager_with_silent_upstream().await;

    let (tools, first) = timed_catalog(&manager).await;
    assert_eq!(tools, ["good::ping"]);
    assert!(first <= Duration::from_secs(31), "first run took {first:?}");
    assert!(
        pool.upstream_last_error("hole").await.is_some(),
        "status names the server that did not answer"
    );
    for _ in 0..3 {
        let (tools, later) = timed_catalog(&manager).await;
        assert_eq!(tools, ["good::ping"]);
        assert!(later <= Duration::from_secs(1), "later run took {later:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_run_given_up_by_its_client_still_settles_the_silent_upstream() {
    let (manager, pool, _) = manager_with_silent_upstream().await;
    tokio::time::timeout(Duration::from_secs(5), timed_catalog(&manager))
        .await
        .expect_err("the first contact takes longer than this client waits");

    // The check goes on without the run, and nobody waits for it again.
    let (tools, during) = timed_catalog(&manager).await;
    assert_eq!(tools, ["good::ping"]);
    assert!(during <= Duration::from_secs(1), "took {during:?}");

    tokio::time::sleep(Duration::from_secs(40)).await;
    assert!(pool.upstream_last_error("hole").await.is_some());
}

#[tokio::test(start_paused = true)]
async fn concurrent_runs_share_one_check_of_a_silent_upstream() {
    let (manager, _pool, accepted) = manager_with_silent_upstream().await;
    let runs = (0..6).map(|_| timed_catalog(&manager));
    for (tools, elapsed) in futures::future::join_all(runs).await {
        assert_eq!(tools, ["good::ping"]);
        assert!(elapsed <= Duration::from_secs(32), "took {elapsed:?}");
    }
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn an_upstream_that_keeps_failing_is_left_alone_until_it_is_due() {
    let (manager, pool, accepted) = manager_with_silent_upstream().await;
    for _ in 0..crate::upstream::types::CIRCUIT_BREAKER_THRESHOLD {
        pool.record_failure("hole", "down").await;
    }
    for _ in 0..3 {
        timed_catalog(&manager).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(accepted.load(Ordering::SeqCst), 0);

    assert!(pool.expire_tool_cooldown_for_tests("hole").await);
    let (_, elapsed) = timed_catalog(&manager).await;
    assert!(elapsed <= Duration::from_secs(1), "took {elapsed:?}");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_run_with_nothing_else_retries_an_upstream_that_is_cooling_down() {
    let upstreams = vec![fixture_http_upstream("only")];
    let (manager, pool) = code_mode_manager_with_upstreams(upstreams.clone()).await;
    pool.seed_lazy_upstreams(&upstreams).await;
    for _ in 0..crate::upstream::types::CIRCUIT_BREAKER_THRESHOLD {
        pool.record_failure("only", "down").await;
    }
    pool.insert_live_tool_server_for_tests(
        "only",
        Arc::new(tokio::sync::RwLock::new(vec!["ping".to_string()])),
    )
    .await;
    pool.record_failure("only", "down").await;
    let (tools, _) = timed_catalog(&manager).await;
    assert_eq!(tools, ["only::ping"]);
}

#[tokio::test]
async fn removing_a_silent_upstream_ends_its_check() {
    let (manager, pool, accepted) = manager_with_silent_upstream().await;
    let hole = manager.upstream_config("hole").await.unwrap();
    let checking = tokio::spawn({
        let pool = Arc::clone(&pool);
        async move { pool.reprobe_tools_for_upstream(&hole).await }
    });
    while accepted.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    tokio::time::timeout(Duration::from_secs(10), manager.remove("hole", None, None))
        .await
        .expect("the removal does not wait for the server")
        .expect("removed");
    checking.await.unwrap().expect_err("superseded");
    assert!(manager.upstream_config("hole").await.is_none());
    drop(
        tokio::time::timeout(Duration::from_secs(1), manager.acquire_config_mutation())
            .await
            .expect("other configuration changes can go on")
            .unwrap(),
    );
}

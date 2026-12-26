//! A connect that gets no answer ends by itself, and gives way at once to a
//! change of the upstream's definition.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use labby_runtime::gateway_config::UpstreamConfig;

use super::super::UpstreamPool;
use super::super::testsupport::test_upstream_config;

/// An HTTP upstream that accepts connections and never answers, reporting each
/// accepted connection.
async fn silent_upstream(name: &str) -> (UpstreamConfig, mpsc::UnboundedReceiver<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = UpstreamConfig {
        name: name.into(),
        url: Some(format!("http://{}/mcp", listener.local_addr().unwrap())),
        command: None,
        ..test_upstream_config()
    };
    let (accepted, connections) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _open = stream;
                std::future::pending::<()>().await;
            });
            if accepted.send(()).is_err() {
                break;
            }
        }
    });
    (config, connections)
}

async fn seeded_pool(config: &UpstreamConfig) -> Arc<UpstreamPool> {
    let pool = Arc::new(UpstreamPool::new());
    pool.seed_lazy_upstreams(std::slice::from_ref(config)).await;
    pool
}

#[tokio::test(start_paused = true)]
async fn every_connect_of_a_silent_upstream_ends_at_the_discovery_limit() {
    let (config, _connections) = silent_upstream("silent").await;
    let pool = seeded_pool(&config).await;

    let reprobe = pool.reprobe_tools_for_upstream(&config);
    let error = tokio::time::timeout(Duration::from_secs(45), reprobe)
        .await
        .expect("a reconnect is bounded")
        .expect_err("nothing answered");
    assert!(error.to_string().contains("after 30s"), "{error}");
    let shown = pool.upstream_last_error("silent").await;
    assert!(
        shown
            .as_deref()
            .is_some_and(|text| text.contains("after 30s")),
        "the server is shown as failed: {shown:?}"
    );
    assert!(
        pool.lazy_connect_lock("silent").await.try_lock().is_ok(),
        "the connect gate is free again"
    );

    let restart = pool.restart_upstream(&config, None, None, || async {});
    let restarted = tokio::time::timeout(Duration::from_secs(45), restart)
        .await
        .expect("a restart is bounded")
        .unwrap();
    assert!(restarted.reconnect.is_err());

    let subject = pool.acquire_or_connect_subject(&config, "made-up-subject");
    let error = tokio::time::timeout(Duration::from_secs(45), subject)
        .await
        .expect("a subject-scoped connect is bounded")
        .expect_err("nothing answered");
    assert!(error.to_string().contains("after 30s"), "{error}");
}

#[tokio::test]
async fn a_configuration_change_does_not_wait_for_a_connect_in_progress() {
    #[derive(Clone, Copy, Debug)]
    enum Route {
        Reprobe,
        Lazy,
        Restart,
    }
    for route in [Route::Reprobe, Route::Lazy, Route::Restart] {
        let (config, mut connections) = silent_upstream("silent").await;
        let pool = seeded_pool(&config).await;
        let connect = || {
            let pool = Arc::clone(&pool);
            let config = config.clone();
            tokio::spawn(async move {
                match route {
                    Route::Reprobe => pool.reprobe_tools_for_upstream(&config).await.map(drop),
                    Route::Lazy => pool
                        .ensure_tools_for_upstream(&config, None, None)
                        .await
                        .map(drop),
                    Route::Restart => pool
                        .restart_upstream(&config, None, None, || async {})
                        .await
                        .and_then(|restart| restart.reconnect),
                }
            })
        };
        let connecting = connect();
        connections
            .recv()
            .await
            .expect("the connect reached the server");
        // One more is queued behind it for the same gate.
        let queued = connect();
        tokio::time::sleep(Duration::from_millis(50)).await;

        let changed = HashSet::from(["silent".to_string()]);
        let guards = tokio::time::timeout(
            Duration::from_secs(5),
            pool.prepare_lazy_upstream_reconcile(&changed),
        )
        .await
        .unwrap_or_else(|_| panic!("{route:?}: the change waited for the connect"));
        connecting.await.unwrap().expect_err("superseded");
        assert_eq!(
            pool.upstream_last_error("silent").await,
            None,
            "{route:?}: giving way is not a failure of the server"
        );

        // A change that is abandoned leaves the upstream connectable.
        drop(guards);
        drop(queued.await.unwrap());
        while connections.try_recv().is_ok() {}
        let retry = connect();
        tokio::time::timeout(Duration::from_secs(5), connections.recv())
            .await
            .unwrap_or_else(|_| panic!("{route:?}: later connects still give way"))
            .unwrap();
        retry.abort();
    }
}

#[tokio::test(start_paused = true)]
async fn a_probe_behind_a_connect_that_fails_does_not_repeat_it() {
    let (config, mut connections) = silent_upstream("silent").await;
    let pool = seeded_pool(&config).await;
    let started = tokio::time::Instant::now();
    let (lazy, probe) = tokio::join!(
        pool.ensure_tools_for_upstream(&config, None, None),
        pool.reprobe_tools_for_upstream(&config),
    );
    assert!(lazy.is_err() && probe.is_err());
    assert!(started.elapsed() < Duration::from_secs(35), "one attempt");
    connections.recv().await.unwrap();
    assert!(connections.try_recv().is_err(), "one connection");
}

#[tokio::test]
async fn unrelated_upstreams_keep_connecting_during_a_configuration_change() {
    let (config, mut connections) = silent_upstream("silent").await;
    let pool = seeded_pool(&config).await;
    let connecting = tokio::spawn({
        let (pool, config) = (Arc::clone(&pool), config.clone());
        async move { pool.reprobe_tools_for_upstream(&config).await }
    });
    connections.recv().await.unwrap();
    let changed = HashSet::from(["other".to_string()]);
    let guards = pool.prepare_lazy_upstream_reconcile(&changed).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!connecting.is_finished());
    drop(guards);
    connecting.abort();
}

#[tokio::test]
async fn failed_probes_do_not_extend_a_cooldown_in_progress() {
    let mut config = silent_upstream("refusing").await.0;
    config.url = Some("http://127.0.0.1:9/mcp".into());
    let pool = seeded_pool(&config).await;
    for _ in 0..5 {
        pool.reprobe_tools_for_upstream(&config)
            .await
            .expect_err("connection refused");
    }
    assert_eq!(
        pool.upstream_tool_health("refusing").await,
        Some(super::super::super::types::UpstreamHealth::Unhealthy {
            consecutive_failures: super::super::super::types::CIRCUIT_BREAKER_THRESHOLD,
        }),
        "opens at the threshold and stays there until the next probe is due"
    );
    assert!(pool.expire_tool_cooldown_for_tests("refusing").await);
    pool.reprobe_tools_for_upstream(&config).await.unwrap_err();
    assert!(!pool.should_reprobe("refusing").await, "a due probe counts");
}

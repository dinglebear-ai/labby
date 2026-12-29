use super::*;

/// A pool whose upstream `alpha` owns the returned process.
#[cfg(unix)]
async fn pool_with_process() -> (std::sync::Arc<UpstreamPool>, tokio::process::Child) {
    let pool = static_catalog_pool("alpha").await;
    let child = tokio::process::Command::new("sleep")
        .arg("300")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .expect("spawn an upstream process");
    pool.connections
        .write()
        .await
        .get_mut("alpha")
        .expect("connected")
        .runtime
        .pgid = child.id();
    (pool, child)
}

#[cfg(unix)]
async fn assert_exits(mut child: tokio::process::Child) {
    tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("the upstream process is stopped")
        .expect("exit status");
}

#[cfg(unix)]
#[tokio::test]
async fn drain_for_exit_waits_for_a_running_call_only_for_a_moment() {
    let (pool, child) = pool_with_process().await;
    let config = named_test_upstream_config("alpha");
    pool.seed_lazy_upstreams(std::slice::from_ref(&config))
        .await;
    assert!(pool.upstream_config_matches(&config));
    let _running_call = pool.invocation_barrier.read().await;

    let started = std::time::Instant::now();
    pool.drain_for_exit_within(Duration::from_millis(50), Duration::from_secs(60))
        .await;

    assert!(started.elapsed() < Duration::from_secs(10));
    assert_exits(child).await;
    assert_eq!(pool.connection_count_for_tests().await, 0);
    assert!(!pool.upstream_config_matches(&config));
}

/// Work that never ends keeps the drain from reaching the connections.
#[cfg(unix)]
#[tokio::test]
async fn drain_for_exit_kills_upstream_processes_at_its_deadline() {
    let (pool, child) = pool_with_process().await;
    let config = named_test_upstream_config("alpha");
    pool.seed_lazy_upstreams(std::slice::from_ref(&config))
        .await;
    pool.lifecycle_tasks.spawn(std::future::pending::<()>());

    tokio::time::timeout(
        Duration::from_secs(5),
        pool.drain_for_exit_within(Duration::from_millis(50), Duration::from_millis(100)),
    )
    .await
    .expect("the drain is bounded");

    assert_exits(child).await;
    assert_eq!(pool.connection_count_for_tests().await, 0);
    assert!(!pool.upstream_config_matches(&config));
}

#[tokio::test]
async fn drain_for_exit_is_repeatable_and_accepts_an_empty_pool() {
    let pool = static_catalog_pool("alpha").await;
    pool.drain_for_exit().await;
    pool.drain_for_exit().await;
    assert_eq!(pool.connection_count_for_tests().await, 0);
    UpstreamPool::new().drain_for_exit().await;
}

#[derive(Default)]
struct ShutdownProof(std::sync::atomic::AtomicBool);

impl labby_runtime::RuntimeDrainSource for ShutdownProof {
    fn enter(&self) -> Option<std::sync::Arc<dyn labby_runtime::RuntimeDrainLease>> {
        None
    }

    fn mark_accounted(&self) -> bool {
        unreachable!("local shutdown never qualifies the complete source")
    }

    fn mark_unknown(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[tokio::test]
async fn clean_empty_local_shutdown_does_not_withdraw_source_proof() {
    let source = std::sync::Arc::new(ShutdownProof::default());
    let pool = UpstreamPool::new().with_rolling_source(Some(source.clone()));
    pool.drain_for_exit().await;
    assert!(!source.0.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn invocation_grace_expiry_withdraws_before_ordinary_exit() {
    let source = std::sync::Arc::new(ShutdownProof::default());
    let pool = UpstreamPool::new().with_rolling_source(Some(source.clone()));
    let _active = pool.invocation_barrier.read().await;
    pool.drain_for_exit_within(Duration::from_millis(5), Duration::from_secs(1))
        .await;
    assert!(source.0.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn pending_local_worker_at_exit_deadline_withdraws_source_proof() {
    let source = std::sync::Arc::new(ShutdownProof::default());
    let pool = UpstreamPool::new().with_rolling_source(Some(source.clone()));
    let worker = pool.lifecycle_tasks.spawn(std::future::pending::<()>());
    pool.drain_for_exit_within(Duration::from_millis(5), Duration::from_millis(20))
        .await;
    assert!(source.0.load(std::sync::atomic::Ordering::SeqCst));
    // Test-only cleanup; the ordinary exit fallback has not invented a join.
    assert!(!worker.is_finished());
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
}

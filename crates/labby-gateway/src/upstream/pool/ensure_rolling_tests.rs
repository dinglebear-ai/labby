use super::super::testsupport::named_test_upstream_config;
use super::*;
use labby_runtime::RuntimeDrainSource;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

#[derive(Default)]
struct Source {
    open: AtomicBool,
    active: Arc<AtomicUsize>,
    unknown: AtomicBool,
}

struct Lease(Arc<AtomicUsize>);

impl RuntimeDrainLease for Lease {}

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl RuntimeDrainSource for Source {
    fn enter(&self) -> Option<Arc<dyn RuntimeDrainLease>> {
        if !self.open.load(Ordering::SeqCst) {
            return None;
        }
        self.active.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(Arc::clone(&self.active))))
    }

    fn mark_accounted(&self) -> bool {
        false
    }

    fn mark_unknown(&self) {
        self.unknown.store(true, Ordering::SeqCst);
    }
}

async fn fixture() -> (
    Arc<UpstreamPool>,
    Arc<Source>,
    UpstreamConfig,
    tokio::net::TcpListener,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = UpstreamConfig {
        command: None,
        url: Some(format!("http://{}/mcp", listener.local_addr().unwrap())),
        ..named_test_upstream_config("fixture")
    };
    let source = Arc::new(Source::default());
    source.open.store(true, Ordering::SeqCst);
    let pool = Arc::new(UpstreamPool::new().with_rolling_source(Some(source.clone())));
    pool.seed_lazy_upstreams(std::slice::from_ref(&config))
        .await;
    (pool, source, config, listener)
}

#[tokio::test]
async fn cold_connect_refuses_closed_admission_before_transport() {
    let (pool, source, config, listener) = fixture().await;
    source.open.store(false, Ordering::SeqCst);
    let error = pool
        .ensure_connection_for_upstream(&config, None, None)
        .await
        .expect_err("cold connection is not admitted");
    assert!(error.to_string().contains("rolling update"));
    let error = pool
        .warm_regular_resource_connection(config)
        .await
        .expect_err("cold detached owner is not admitted");
    assert!(error.to_string().contains("rolling update"));
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err(),
        "neither refused route opened a transport"
    );
}

#[tokio::test]
async fn queued_cold_connect_holds_owner_until_local_future_is_dropped() {
    let (pool, source, config, _listener) = fixture().await;
    let lock = pool.lazy_connect_lock(&config.name).await;
    let _guard = lock.lock().await;
    let mut connect = Box::pin(pool.ensure_connection_for_upstream(&config, None, None));
    assert!(futures::poll!(&mut connect).is_pending());
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    source.open.store(false, Ordering::SeqCst);
    drop(connect);
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));
}

#[tokio::test]
async fn detached_warmup_holds_owner_after_waiter_is_cancelled() {
    let (pool, source, config, listener) = fixture().await;
    let name = config.name.clone();
    let warm = {
        let pool = Arc::clone(&pool);
        tokio::spawn(async move { pool.warm_regular_resource_connection(config).await })
    };
    // Local fixture accepts the connection but never speaks MCP.
    let (_transport, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .expect("detached cold connection reaches fixture")
        .unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    source.open.store(false, Ordering::SeqCst);
    warm.abort();
    assert!(warm.await.unwrap_err().is_cancelled());
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    // Configuration replacement explicitly supersedes the bounded connect;
    // the owner remains counted until that local detached task exits.
    let _reconcile = pool
        .pending_reconciles
        .begin(&std::collections::HashSet::from([name]));
    tokio::time::timeout(Duration::from_secs(5), async {
        while source.active.load(Ordering::SeqCst) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("reconciliation ends the actual detached local owner");
    assert!(source.unknown.load(Ordering::SeqCst));
}

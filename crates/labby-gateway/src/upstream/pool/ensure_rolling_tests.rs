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
    // One owner covers the detached cold connect and one covers the
    // actual SDK request awaiting its matching wire reply.
    assert_eq!(source.active.load(Ordering::SeqCst), 2);
    source.open.store(false, Ordering::SeqCst);
    warm.abort();
    assert!(warm.await.unwrap_err().is_cancelled());
    assert_eq!(source.active.load(Ordering::SeqCst), 2);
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

#[tokio::test]
async fn closed_reprobe_or_eager_discovery_does_not_open_transport() {
    let (pool, source, config, listener) = fixture().await;
    source.open.store(false, Ordering::SeqCst);
    assert!(!pool.reprobe_tools_for_upstream(&config).await.unwrap());
    pool.discover_all(std::slice::from_ref(&config)).await;
    assert!(!source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn typed_resource_and_prompt_fanout_honors_admission() {
    use super::super::testsupport::{StaticCatalogServer, static_catalog_pool_with_server};
    let server = StaticCatalogServer::default();
    let resource_calls = server.list_resources_count.clone();
    let prompt_calls = server.list_prompts_count.clone();
    let source = Arc::new(Source::default());
    source.open.store(true, Ordering::SeqCst);
    let pool = Arc::try_unwrap(static_catalog_pool_with_server("fixture", server).await)
        .ok()
        .expect("fixture owned")
        .with_rolling_source(Some(source.clone()));
    let resources = pool
        .list_upstream_resources_with_provenance_allowed(None)
        .await;
    assert!(!resources.is_empty());
    let prompts = pool.list_upstream_prompts(&[]).await;
    assert!(!prompts.is_empty());
    assert_eq!(resource_calls.load(Ordering::SeqCst), 1);
    assert_eq!(prompt_calls.load(Ordering::SeqCst), 1);
    tokio::time::timeout(Duration::from_secs(2), async {
        while source.active.load(Ordering::SeqCst) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("local subscription reconciliation completes");
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));

    source.open.store(false, Ordering::SeqCst);
    assert!(
        pool.list_upstream_resources_with_provenance_allowed(None)
            .await
            .is_empty()
    );
    assert!(pool.list_upstream_prompts(&[]).await.is_empty());
    assert_eq!(resource_calls.load(Ordering::SeqCst), 1);
    assert_eq!(prompt_calls.load(Ordering::SeqCst), 1);
    assert!(!source.unknown.load(Ordering::SeqCst));
}

async fn cold_snapshot_fixture() -> (
    Arc<UpstreamPool>,
    Arc<Source>,
    super::super::testsupport::StaticCatalogServer,
) {
    use super::super::testsupport::{StaticCatalogServer, static_catalog_pool_with_server};

    let server = StaticCatalogServer::default();
    let source = Arc::new(Source::default());
    let pool = Arc::try_unwrap(static_catalog_pool_with_server("fixture", server.clone()).await)
        .ok()
        .expect("fixture owned")
        .with_rolling_source(Some(source.clone()));
    (Arc::new(pool), source, server)
}

async fn wait_for_snapshot_owner_count(source: &Source, count: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while source.active.load(Ordering::SeqCst) != count {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("bounded local snapshot owner observation");
}

#[tokio::test]
async fn detached_prompt_warmup_retains_owner_and_publishes_without_readmission() {
    let (pool, source, server) = cold_snapshot_fixture().await;
    // Refused admission must not create a failure backoff or a request.
    pool.ensure_prompt_snapshots_allowed(None).await;
    assert_eq!(server.list_prompts_count.load(Ordering::SeqCst), 0);
    assert!(pool.cached_prompt_routes_allowed(None).await.is_empty());
    assert!(!source.unknown.load(Ordering::SeqCst));

    let flight = pool.prompt_snapshot_warmup.acquire("fixture").await;
    let guard = flight.lock().await;
    source.open.store(true, Ordering::SeqCst);
    let waiter = {
        let pool = Arc::clone(&pool);
        tokio::spawn(async move { pool.ensure_prompt_snapshots_allowed(None).await })
    };
    wait_for_snapshot_owner_count(&source, 1).await;
    source.open.store(false, Ordering::SeqCst);
    waiter.abort();
    drop(waiter.await);
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    assert_eq!(server.list_prompts_count.load(Ordering::SeqCst), 0);
    drop(guard);
    wait_for_snapshot_owner_count(&source, 0).await;
    assert_eq!(server.list_prompts_count.load(Ordering::SeqCst), 1);
    assert!(!pool.cached_prompt_routes_allowed(None).await.is_empty());
    assert!(!source.unknown.load(Ordering::SeqCst));
}

#[tokio::test]
async fn detached_resource_warmup_retains_owner_and_publishes_without_readmission() {
    let (pool, source, server) = cold_snapshot_fixture().await;
    let refused = pool.spawn_resource_snapshot_warmup(None).await;
    assert!(refused.task.is_none());
    assert_eq!(server.list_resources_count.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));

    let flight = pool.resource_snapshot_warmup.acquire("fixture").await;
    let guard = flight.lock().await;
    source.open.store(true, Ordering::SeqCst);
    let warmup = pool.spawn_resource_snapshot_warmup(None).await;
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    assert!(warmup.task.is_some());
    source.open.store(false, Ordering::SeqCst);
    drop(warmup.task);
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    assert_eq!(server.list_resources_count.load(Ordering::SeqCst), 0);
    drop(guard);
    wait_for_snapshot_owner_count(&source, 0).await;
    assert_eq!(server.list_resources_count.load(Ordering::SeqCst), 1);
    assert!(
        !pool
            .cached_upstream_resources_with_provenance_allowed(None)
            .await
            .is_empty()
    );
    // A downstream subscription reconciliation may separately withdraw
    // proof; only the local snapshot publication is qualified here.
}

#[tokio::test]
async fn aborted_resource_warmup_withdraws_unsettled_publication() {
    let (pool, source, server) = cold_snapshot_fixture().await;
    let flight = pool.resource_snapshot_warmup.acquire("fixture").await;
    let _guard = flight.lock().await;
    source.open.store(true, Ordering::SeqCst);
    let task = pool
        .spawn_resource_snapshot_warmup(None)
        .await
        .task
        .unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(server.list_resources_count.load(Ordering::SeqCst), 0);
}

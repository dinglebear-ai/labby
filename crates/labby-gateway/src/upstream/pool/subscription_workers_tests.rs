use super::*;
use crate::upstream::pool::UpstreamPool;
use std::time::Duration;

#[tokio::test]
async fn retirement_waits_for_preexisting_tokens_and_rejects_late_admission() {
    let workers = SubscriptionWorkers::default();
    let old = workers.admit().expect("admit before retirement");
    workers.close();
    assert!(workers.admit().is_none());
    let wait = workers.wait();
    tokio::pin!(wait);
    assert!(futures::poll!(&mut wait).is_pending());
    drop(old);
    tokio::time::timeout(Duration::from_secs(1), wait)
        .await
        .expect("owned previous worker settles");
    assert!(
        workers.admit().is_none(),
        "retired generation cannot reopen"
    );
}

#[tokio::test]
async fn old_pool_drain_joins_admitted_subscription_work_and_fences_late_generation() {
    let pool = UpstreamPool::new();
    let admitted = pool
        .subscription_workers
        .admit()
        .expect("prior subscription setup");
    let generation = pool.begin_subscription_generation("existing").await;
    let drain = pool.drain_for_swap("test.subscription_settlement");
    tokio::pin!(drain);
    assert!(futures::poll!(&mut drain).is_pending());
    assert!(generation.is_cancelled());
    assert!(pool.subscription_workers.admit().is_none());

    let late = pool.begin_subscription_generation("late").await;
    assert!(late.is_cancelled());
    assert_eq!(pool.subscription_tasks.read().await.len(), 0);
    pool.schedule_upstream_subscription_refreshes(vec!["late".into()])
        .await;
    assert_eq!(pool.subscription_refresh_pending.lock().await.len(), 0);
    drop(admitted);
    tokio::time::timeout(Duration::from_secs(1), drain)
        .await
        .expect("drain waits for the admitted worker");
    assert!(pool.subscription_workers.is_closed());
}

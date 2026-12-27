use super::*;

/// Every call slot in use says the server is busy, not that it is gone: a
/// listing would only queue behind the calls and time out.
#[tokio::test(start_paused = true)]
async fn heartbeat_skips_a_server_whose_call_slots_are_all_in_use() {
    let pool = catalog_pool_with_server("busy", SlowListToolsServer).await;
    let slots = pool.upstream_call_semaphore("busy").await;
    let calls = slots
        .acquire_many(slots.available_permits() as u32)
        .await
        .unwrap();
    let config = named_test_upstream_config("busy");
    let started = tokio::time::Instant::now();
    assert!(!pool.reprobe_tools_for_upstream(&config).await.unwrap());
    assert!(
        started.elapsed().is_zero(),
        "nothing was sent or waited for"
    );
    assert_eq!(pool.upstream_last_error("busy").await, None);
    drop(calls);
    assert!(pool.reprobe_tools_for_upstream(&config).await.unwrap());
}

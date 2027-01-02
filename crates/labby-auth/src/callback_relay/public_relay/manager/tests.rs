use super::*;

fn live_entry(machine_id: &str, target_url: &str) -> PublicRelayEntry {
    PublicRelayEntry::new(
        MachineId::parse(machine_id).unwrap(),
        target_url.to_string(),
        None,
        false,
    )
}

#[tokio::test]
async fn public_relay_manager_resolves_valid_snapshot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = PublicRelayRegistryStore::new(dir.path().join("registry.json"));
    store
        .save_entries(vec![live_entry(
            "devhost",
            "http://100.99.0.1:38935/callback/devhost",
        )])
        .await
        .unwrap();
    let manager = PublicRelayRegistryManager::load(store).await.unwrap();

    let target = manager
        .resolve(&MachineId::parse("devhost").unwrap())
        .await
        .unwrap();

    assert_eq!(target.redacted_label(), "devhost@100.99.0.1");
}

#[tokio::test]
async fn public_relay_manager_import_report_updates_live_snapshot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = PublicRelayRegistryStore::new(dir.path().join("registry.json"));
    let manager = PublicRelayRegistryManager::load(store).await.unwrap();
    let report = super::super::store::parse_registry_value(
        serde_json::to_value(vec![live_entry(
            "nashost",
            "http://100.99.0.2:38935/callback/nashost",
        )])
        .unwrap(),
    )
    .unwrap();

    manager.import_report(report).await.unwrap();

    assert_eq!(manager.count().await, 1);
    assert!(
        manager
            .resolve(&MachineId::parse("nashost").unwrap())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn probe_targets_is_bounded_before_returning_a_batch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = PublicRelayRegistryStore::new(dir.path().join("registry.json"));
    let manager = PublicRelayRegistryManager::load(store).await.unwrap();
    {
        let mut snapshot = manager.snapshot.write().await;
        for index in 0..(MAX_PROBE_TARGETS + 10) {
            let entry = live_entry(
                &format!("machine-{index}"),
                &format!("http://100.99.0.1:38935/callback/machine-{index}"),
            );
            snapshot.entries.insert(entry.machine_id.clone(), entry);
        }
    }

    let batch = manager.probe_targets().await;
    assert_eq!(batch.targets.len(), MAX_PROBE_TARGETS);
    assert!(batch.truncated);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn public_relay_manager_mutation_lock_prevents_lost_updates_under_real_concurrency() {
    // Each `upsert` does an internal read-modify-write of the full
    // entry set (read current entries -> insert -> persist), guarded by
    // `mutation_lock`. Without that lock actually serializing the whole
    // read-modify-write span (not just the final write), N concurrent
    // upserts of N distinct machines would race and lose updates: two
    // upserts could both read the same starting snapshot, each add their
    // own machine, and the second writer's save would clobber the
    // first's addition. This test races real concurrent tasks (a
    // multi-thread runtime, not pre-acquired permits or sequential
    // `.await`s) to prove that doesn't happen.
    let dir = tempfile::tempdir().expect("tempdir");
    let store = PublicRelayRegistryStore::new(dir.path().join("registry.json"));
    let manager = PublicRelayRegistryManager::load(store).await.unwrap();

    const N: usize = 6;
    let mut handles = Vec::with_capacity(N);
    for i in 0..N {
        let manager = manager.clone();
        handles.push(tokio::spawn(async move {
            manager
                .upsert(live_entry(
                    &format!("m{i}"),
                    &format!("http://100.99.0.1:38935/callback/m{i}"),
                ))
                .await
                .expect("concurrent upsert should succeed")
        }));
    }
    for handle in handles {
        handle.await.expect("upsert task should not panic");
    }

    assert_eq!(
        manager.count().await,
        N,
        "expected all {N} concurrent upserts to land in the live snapshot with no lost updates"
    );

    // The persisted registry must match too -- not just the in-memory
    // snapshot -- so a lost update can't hide behind a stale disk write.
    let persisted = manager.store().load_snapshot().await.unwrap();
    assert_eq!(
        persisted.entries.len(),
        N,
        "expected all {N} concurrent upserts to be persisted to disk"
    );
    for i in 0..N {
        let machine_id = MachineId::parse(&format!("m{i}")).unwrap();
        assert!(
            persisted.entries.contains_key(&machine_id),
            "persisted registry missing m{i}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn public_relay_manager_concurrent_remove_and_upsert_do_not_lose_updates() {
    // Mix mutation kinds (not just upsert) racing concurrently: upserts
    // of new machines interleaved with a remove of a pre-seeded one, all
    // going through the same `mutation_lock`-guarded read-modify-write.
    let dir = tempfile::tempdir().expect("tempdir");
    let store = PublicRelayRegistryStore::new(dir.path().join("registry.json"));
    store
        .save_entries(vec![live_entry(
            "seed",
            "http://100.99.0.1:38935/callback/seed",
        )])
        .await
        .unwrap();
    let manager = PublicRelayRegistryManager::load(store).await.unwrap();

    const N: usize = 6;
    let mut handles = Vec::with_capacity(N + 1);
    handles.push(tokio::spawn({
        let manager = manager.clone();
        async move {
            manager
                .remove(&MachineId::parse("seed").unwrap())
                .await
                .expect("remove should succeed");
        }
    }));
    for i in 0..N {
        let manager = manager.clone();
        handles.push(tokio::spawn(async move {
            manager
                .upsert(live_entry(
                    &format!("c{i}"),
                    &format!("http://100.99.0.1:38935/callback/c{i}"),
                ))
                .await
                .expect("concurrent upsert should succeed");
        }));
    }
    for handle in handles {
        handle.await.expect("mutation task should not panic");
    }

    assert_eq!(
        manager.count().await,
        N,
        "expected the seed machine removed and all {N} concurrent upserts present, no lost updates"
    );
    assert!(
        manager
            .resolve(&MachineId::parse("seed").unwrap())
            .await
            .is_err(),
        "seed machine should have been removed"
    );
}

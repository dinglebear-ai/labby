//! Reload / pool-lifecycle tests: lazy seeding, catalog diffing, runtime
//! and handle swaps.

use std::collections::BTreeSet;
use std::future::Future as _;
use std::task::{Context, Waker};

use crate::gateway::config::{load_gateway_config, write_gateway_config};
use crate::gateway::manager::{GatewayCatalogSnapshot, diff_catalogs};

use super::*;

#[tokio::test]
async fn reload_seeds_lazy_upstreams_without_connecting() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    write_gateway_config(
        &path,
        &GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: vec![fixture_http_upstream("alpha")],
            ..GatewayConfig::default()
        },
    )
    .expect("write config");

    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("reload");

    let pool = manager.current_pool().await.expect("pool installed");
    assert!(pool.cached_upstream_summary("alpha").await.is_some());
    assert_eq!(pool.connection_count_for_tests().await, 0);
    assert!(pool.healthy_tools_for_upstream("alpha").await.is_empty());
}

#[tokio::test]
async fn reload_arms_recovery_for_lazy_upstreams_when_enabled() {
    let upstream = "reload-auto-reconnect";
    UpstreamPool::reset_probe_task_schedule_count_for_tests(upstream);
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    write_gateway_config(
        &path,
        &GatewayConfig {
            gateway: labby_runtime::gateway_config::GatewayPreferences {
                auto_reconnect: true,
                ..Default::default()
            },
            upstream: vec![fixture_http_upstream(upstream)],
            ..GatewayConfig::default()
        },
    )
    .expect("write config");

    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("reload");

    let pool = manager.current_pool().await.expect("pool installed");
    assert_eq!(
        UpstreamPool::probe_task_schedule_count_for_tests(upstream),
        1
    );

    pool.drain_for_swap("test.reload_auto_reconnect").await;
}

#[tokio::test]
async fn reload_applies_configured_upstream_request_timeout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream_request_timeout_ms: Some(60_000),
            upstream: vec![fixture_http_upstream("alpha")],
            ..GatewayConfig::default()
        },
    )
    .expect("write config");

    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("reload");

    let pool = manager.current_pool().await.expect("pool installed");
    assert_eq!(pool.request_timeout(), Duration::from_mins(1));
}

#[tokio::test]
async fn reload_moves_a_running_pool_to_a_widened_request_timeout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let mut cfg = GatewayConfig {
        upstream: vec![fixture_http_upstream("alpha")],
        ..GatewayConfig::default()
    };
    write_gateway_config(&path, &cfg).expect("write config");
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("first reload");
    assert_eq!(
        manager
            .current_pool()
            .await
            .expect("pool")
            .request_timeout(),
        Duration::from_secs(30)
    );

    cfg.upstream_request_timeout_ms = Some(300_000);
    write_gateway_config(&path, &cfg).expect("rewrite config");
    manager
        .reload_with_origin(None, None)
        .await
        .expect("second reload");

    assert_eq!(
        manager
            .current_pool()
            .await
            .expect("pool")
            .request_timeout(),
        Duration::from_mins(5)
    );
}

#[tokio::test]
async fn reload_refuses_an_out_of_range_timeout_and_keeps_the_running_pool() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let cfg = GatewayConfig {
        upstream_request_timeout_ms: Some(60_000),
        upstream: vec![fixture_http_upstream("alpha")],
        ..GatewayConfig::default()
    };
    write_gateway_config(&path, &cfg).expect("write config");
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("first reload");

    // An edit made by hand, as SIGUSR1 would pick up; startup refuses 0.
    let raw = std::fs::read_to_string(&path).expect("read config");
    std::fs::write(
        &path,
        raw.replace(
            "upstream_request_timeout_ms = 60000",
            "upstream_request_timeout_ms = 0",
        ),
    )
    .expect("break config");
    let error = manager
        .reload_with_origin(None, None)
        .await
        .expect_err("a zero timeout must not reload");
    let message = error.to_string();
    assert!(
        message.contains("upstream_request_timeout_ms=0"),
        "{message}"
    );
    assert!(message.contains(&path.display().to_string()), "{message}");

    assert_eq!(
        manager
            .current_pool()
            .await
            .expect("pool")
            .request_timeout(),
        Duration::from_mins(1),
        "the running pool keeps its previous timeout"
    );
}

/// A dotenv file ends at its first broken line, so reloading one would leave
/// every server without its credential.
#[tokio::test]
async fn no_reload_applies_a_dotenv_file_that_does_not_parse() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let env = dir.path().join(".env");
    let cfg = GatewayConfig {
        upstream: vec![fixture_http_upstream("alpha")],
        ..GatewayConfig::default()
    };
    write_gateway_config(&path, &cfg).expect("write config");
    std::fs::write(&env, "ALPHA_TOKEN=one\n").expect("write env");
    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("first reload");
    let running = manager.current_pool().await.expect("pool");

    std::fs::write(&env, "NOTE=\"do-not-print\nALPHA_TOKEN=one\n").expect("break env");
    let by_hand = manager.reload_with_origin(Some("sigusr1"), None).await;
    let after_save = manager
        .reload_after_file_change(
            "config_watch",
            Duration::from_secs(20),
            Vec::new(),
            Box::new(TestHost::accepting()),
        )
        .await;
    for (trigger, error) in [
        ("by hand", by_hand.err()),
        ("after a save", after_save.err()),
    ] {
        assert!(error.is_some(), "a reload {trigger} applied a broken .env");
        let message = error.unwrap().to_string();
        assert!(message.contains("line 1, key `NOTE`"), "{message}");
        assert!(!message.contains("do-not-print"), "{message}");
    }
    let kept = manager.current_pool().await.expect("pool");
    assert!(Arc::ptr_eq(&running, &kept), "the servers keep running");
}

#[tokio::test]
async fn gateway_test_does_not_schedule_background_reprobes() {
    UpstreamPool::reset_probe_task_schedule_count_for_tests("ephemeral-stdio");
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = GatewayManager::new(
        dir.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
    );
    let upstream = fixture_stdio_upstream("ephemeral-stdio");

    let _runtime = manager
        .test(Ok::<&UpstreamConfig, &str>(&upstream))
        .await
        .expect("gateway test returns a runtime view");

    assert_eq!(
        UpstreamPool::probe_task_schedule_count_for_tests("ephemeral-stdio"),
        0
    );
}

#[test]
fn catalog_diff_detects_removed_tool_provider() {
    let before = GatewayCatalogSnapshot {
        tools: std::iter::once("fixture-http-echo".to_string()).collect(),
        resources: BTreeSet::new(),
        prompts: BTreeSet::new(),
    };
    let after = GatewayCatalogSnapshot::default();

    let diff = diff_catalogs(&before, &after);
    assert!(diff.tools_changed);
    assert!(!diff.resources_changed);
    assert!(!diff.prompts_changed);
}

// The HTTP dispatch surface wraps every request in a 30s TimeoutLayer that
// drops the handler future at the deadline. A reload driven directly by the
// request future is silently cancelled mid-rebuild and the pending config is
// never applied. The detached entry point must survive caller cancellation.
#[tokio::test]
async fn detached_reload_applies_config_after_caller_cancellation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![fixture_http_upstream("alpha")],
            ..GatewayConfig::default()
        },
    )
    .expect("write config");

    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("initial reload");

    let mut cfg = load_gateway_config(&path).expect("load config");
    cfg.upstream = vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("beta"),
    ];
    write_gateway_config(&path, &cfg).expect("rewrite config");

    // Simulate the timeout middleware dropping the request future after a
    // single poll: the reload must keep running in its owned task.
    //
    // Poll exactly once by hand rather than racing `timeout(Duration::ZERO, ..)`
    // against the spawned task. That form `.await`s, which hands control to the
    // runtime and lets the reload run to completion before the deadline check —
    // whether it does is poll-ordering dependent, which is what made this test
    // flaky in CI (issue #261 B1).
    //
    // One manual poll is deterministic here. `reload_with_origin_detached` runs
    // synchronously up to its `tokio::spawn` and then awaits the `JoinHandle`,
    // and `#[tokio::test]` gives a **current-thread** runtime, on which a
    // spawned task cannot make progress until the caller yields. So the task is
    // guaranteed to be spawned-but-unstarted at this point: `Poll::Pending`,
    // asserted directly instead of inferred. (Converting this test to
    // `flavor = "multi_thread"` would reintroduce the race.)
    let mut detached =
        Box::pin(manager.reload_with_origin_detached(None, None, Duration::from_secs(30)));
    let first_poll = detached
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()));
    assert!(
        first_poll.is_pending(),
        "caller future completed within one poll; cancellation was not exercised"
    );
    // The real drop — `Box::pin` owns the future, so this is the caller
    // cancelling mid-reload rather than merely releasing a borrow.
    drop(detached);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(pool) = manager.current_pool().await
            && pool.cached_upstream_summary("beta").await.is_some()
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "detached reload never applied the pending config"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn detached_reload_returns_completed_diff_within_wait_budget() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![fixture_http_upstream("alpha")],
            ..GatewayConfig::default()
        },
    )
    .expect("write config");

    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());
    let outcome = manager
        .reload_with_origin_detached(None, None, Duration::from_secs(30))
        .await
        .expect("detached reload");

    assert!(outcome.completed);
    assert!(outcome.diff.is_some());
    assert!(manager.current_pool().await.is_some());
}

#[tokio::test]
async fn runtime_handle_starts_without_pool() {
    let handle = GatewayRuntimeHandle::default();
    assert!(handle.current_pool().await.is_none());
}

#[tokio::test]
async fn runtime_handle_swaps_pool_atomically() {
    let handle = GatewayRuntimeHandle::default();
    let pool = Arc::new(UpstreamPool::new());

    handle.swap(Some(Arc::clone(&pool))).await;

    let current = handle.current_pool().await.expect("pool present");
    assert!(Arc::ptr_eq(&current, &pool));
}

/// Older configs still hold `[[virtual_servers]]` and
/// `[[quarantined_virtual_servers]]`. A reload ignores them, and a config write
/// leaves them in the file.
#[tokio::test]
async fn leftover_virtual_server_tables_load_and_survive_a_write() {
    const LEFTOVER: &str = "[[virtual_servers]]\nid = \"plex\"\nservice = \"plex\"\nenabled = true\n\n[[quarantined_virtual_servers]]\nid = \"radarr\"\nservice = \"radarr\"\nenabled = false\n\n[quarantined_virtual_servers.surfaces]\nmcp = true\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, LEFTOVER).expect("seed config");

    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("reload");
    assert!(manager.list().await.expect("list").is_empty());

    let cfg = load_gateway_config(&path).expect("load config");
    write_gateway_config(&path, &cfg).expect("write config");
    // The write interleaves its own sections, so compare the parsed tables.
    let parse = |raw: &str| toml::from_str::<toml::Table>(raw).expect("valid TOML");
    let before = parse(LEFTOVER);
    let after = parse(&std::fs::read_to_string(&path).expect("read config"));
    for key in ["virtual_servers", "quarantined_virtual_servers"] {
        assert_eq!(after.get(key), before.get(key), "{key} must be kept");
    }
}

// T7 — reload availability: unaffected upstream catalog entries and their live
// pool survive a single-upstream config change.
//
// The reconciliation property: after a reload that only adds one new upstream,
// the catalog entries for unchanged upstreams remain in the same live pool
// instead of forcing a full swap-and-drain.
//
// Why this captures the intent: `pool_lifecycle.rs` now evicts only changed
// upstream names, then lazy-seeds the updated config into the existing pool.
// If reconciliation regresses to dropping unchanged entries or rebuilding the
// whole pool, this test will fail.
#[tokio::test]
async fn reload_unaffected_upstream_catalog_entry_survives_single_upstream_change() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");

    // Start with two upstreams.
    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![
                fixture_http_upstream("alpha"),
                fixture_http_upstream("bravo"),
            ],
            ..GatewayConfig::default()
        },
    )
    .expect("write initial config");

    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("initial reload");

    // Capture the pool pointer after the first reload.
    let pool_after_first = manager
        .current_pool()
        .await
        .expect("pool after first reload");
    assert!(
        pool_after_first
            .cached_upstream_summary("alpha")
            .await
            .is_some(),
        "alpha must be seeded after initial reload"
    );
    assert!(
        pool_after_first
            .cached_upstream_summary("bravo")
            .await
            .is_some(),
        "bravo must be seeded after initial reload"
    );

    // Write a new config that adds a third upstream (charlie) — alpha and bravo
    // are unchanged.
    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![
                fixture_http_upstream("alpha"),
                fixture_http_upstream("bravo"),
                fixture_http_upstream("charlie"),
            ],
            ..GatewayConfig::default()
        },
    )
    .expect("write updated config");

    manager
        .reload_with_origin(None, None)
        .await
        .expect("second reload");

    let pool_after_second = manager
        .current_pool()
        .await
        .expect("pool after second reload");

    // The reconciliation property: alpha and bravo are still present in the
    // preserved pool even though only charlie was added.
    assert!(
        pool_after_second
            .cached_upstream_summary("alpha")
            .await
            .is_some(),
        "alpha catalog entry must survive reload of unaffected upstream"
    );
    assert!(
        pool_after_second
            .cached_upstream_summary("bravo")
            .await
            .is_some(),
        "bravo catalog entry must survive reload of unaffected upstream"
    );
    assert!(
        pool_after_second
            .cached_upstream_summary("charlie")
            .await
            .is_some(),
        "charlie must be seeded in the new pool"
    );

    assert!(
        !Arc::ptr_eq(&pool_after_first, &pool_after_second),
        "single-upstream changes must publish a privately reconciled pool"
    );
}

#[tokio::test]
async fn gateway_add_reconciles_only_changed_upstream_in_live_pool() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let initial = GatewayConfig {
        upstream: vec![
            fixture_http_upstream("alpha"),
            fixture_http_upstream("bravo"),
        ],
        ..GatewayConfig::default()
    };
    write_gateway_config(&path, &initial).expect("write initial config");

    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());
    manager.seed_config(initial.clone()).await;
    let pool_before = Arc::new(manager.new_base_pool(
        initial.upstream_request_timeout(),
        initial.upstream_relay_timeout(),
        initial.gateway.auto_reconnect,
    ));
    pool_before.seed_lazy_upstreams(&initial.upstream).await;
    manager.runtime.swap(Some(Arc::clone(&pool_before))).await;
    assert!(
        pool_before
            .upstream_tool_last_error("alpha")
            .await
            .is_none()
    );
    assert!(
        pool_before
            .upstream_tool_last_error("bravo")
            .await
            .is_none()
    );

    manager
        .add(fixture_http_upstream("charlie"), None, Some("test"), None)
        .await
        .expect("transactional gateway add");

    let pool_after = manager
        .current_pool()
        .await
        .expect("pool after gateway add");
    assert!(
        Arc::ptr_eq(&pool_before, &pool_after),
        "transactional add must preserve the live pool and reconcile only the changed upstream"
    );
    for name in ["alpha", "bravo", "charlie"] {
        assert!(
            pool_after.cached_upstream_summary(name).await.is_some(),
            "{name} must remain seeded after selective transactional add"
        );
    }
    assert!(
        pool_after.upstream_tool_last_error("alpha").await.is_none(),
        "transactional add must not probe unrelated alpha"
    );
    assert!(
        pool_after.upstream_tool_last_error("bravo").await.is_none(),
        "transactional add must not probe unrelated bravo"
    );
}

#[tokio::test]
async fn transactional_selective_probe_does_not_hold_publication_barrier() -> Result<(), String> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let initial = GatewayConfig {
        upstream: vec![fixture_http_upstream("alpha")],
        ..GatewayConfig::default()
    };
    write_gateway_config(&path, &initial).expect("write initial config");

    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());
    manager.seed_config(initial.clone()).await;
    let pool = Arc::new(manager.new_base_pool(
        initial.upstream_request_timeout(),
        initial.upstream_relay_timeout(),
        initial.gateway.auto_reconnect,
    ));
    pool.seed_lazy_upstreams(&initial.upstream).await;
    manager.runtime.swap(Some(Arc::clone(&pool))).await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    let mut charlie = fixture_http_upstream("charlie");
    charlie.url = Some(format!("http://{address}/mcp"));

    let mut adding = {
        let manager = manager.clone();
        tokio::spawn(async move { manager.add(charlie, None, Some("test"), None).await })
    };
    // Admission includes durable config publication and Windows ACL helpers.
    // Those are fixture preparation, not the publication-reader latency being
    // tested below. Surface an early mutation failure instead of hiding it
    // behind a listener timeout; keep the actual reader deadline at one second.
    let socket = tokio::select! {
        accepted = tokio::time::timeout(Duration::from_secs(30), listener.accept()) => {
            match accepted {
                Ok(Ok((socket, _))) => socket,
                failure => {
                    adding.abort();
                    drop(adding.await);
                    return Err(format!("selective probe did not reach blocking server: {failure:?}"));
                }
            }
        }
        result = &mut adding => return Err(format!("selective add ended before its probe connected: {result:?}")),
    };

    let (published, published_pool) =
        tokio::time::timeout(Duration::from_secs(1), manager.published_config_and_pool())
            .await
            .expect("publication reader must not wait for changed-upstream network I/O");
    assert!(
        published
            .upstream
            .iter()
            .any(|upstream| upstream.name == "charlie"),
        "candidate config must already be published while the changed upstream probes"
    );
    assert!(
        published_pool
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &pool)),
        "transactional selective reconcile must preserve the live pool"
    );

    drop(socket);
    drop(listener);
    tokio::time::timeout(Duration::from_secs(5), adding)
        .await
        .expect("selective add completes after blocked peer closes")
        .expect("add task")
        .expect("probe failure is health state, not transaction failure");
    Ok(())
}

#[tokio::test]
async fn transactional_selective_prepare_wait_does_not_hold_publication_barrier() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let initial = GatewayConfig {
        upstream: vec![fixture_http_upstream("alpha")],
        ..GatewayConfig::default()
    };
    write_gateway_config(&path, &initial).expect("write initial config");

    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());
    manager.seed_config(initial.clone()).await;
    let pool = Arc::new(manager.new_base_pool(
        initial.upstream_request_timeout(),
        initial.upstream_relay_timeout(),
        initial.gateway.auto_reconnect,
    ));
    pool.seed_lazy_upstreams(&initial.upstream).await;
    manager.runtime.swap(Some(Arc::clone(&pool))).await;

    let gate = pool.lazy_connect_lock_for_tests("alpha").await;
    let held = gate.lock().await;
    let updating = {
        let manager = manager.clone();
        tokio::spawn(async move {
            manager
                .update(
                    "alpha",
                    crate::gateway::params::GatewayUpdatePatch {
                        enabled: Some(false),
                        ..Default::default()
                    },
                    None,
                    None,
                    None,
                )
                .await
        })
    };

    tokio::time::sleep(Duration::from_millis(50)).await;
    let (published, published_pool) =
        tokio::time::timeout(Duration::from_secs(1), manager.published_config_and_pool())
            .await
            .expect("publication reader must not wait behind reconcile connect gate");
    assert!(published.upstream[0].enabled);
    assert!(
        published_pool
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &pool))
    );

    drop(held);
    tokio::time::timeout(Duration::from_secs(5), updating)
        .await
        .expect("update completes after gate release")
        .expect("update task")
        .expect("update succeeds");
}

#[tokio::test]
async fn transactional_selective_runtime_state_failure_restores_live_pool_and_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let initial = GatewayConfig {
        upstream: vec![fixture_http_upstream("alpha")],
        ..GatewayConfig::default()
    };
    write_gateway_config(&path, &initial).expect("write initial config");

    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager.seed_config(initial.clone()).await;
    let pool = Arc::new(manager.new_base_pool(
        initial.upstream_request_timeout(),
        initial.upstream_relay_timeout(),
        initial.gateway.auto_reconnect,
    ));
    pool.seed_lazy_upstreams(&initial.upstream).await;
    manager.runtime.swap(Some(Arc::clone(&pool))).await;

    let runtime_state_path = path.with_file_name("config.runtime.json");
    std::fs::create_dir(&runtime_state_path).expect("block runtime-state file with directory");

    manager
        .add(fixture_http_upstream("charlie"), None, Some("test"), None)
        .await
        .expect_err("runtime-state failure must fail the transaction");

    let live = manager.current_config().await;
    assert_eq!(
        live.upstream
            .iter()
            .map(|upstream| upstream.name.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha"],
        "live config must return to the prior revision"
    );
    let current_pool = manager.current_pool().await.expect("live pool");
    assert!(Arc::ptr_eq(&pool, &current_pool));
    assert!(
        current_pool
            .cached_upstream_summary("alpha")
            .await
            .is_some(),
        "prior upstream must remain in the live pool"
    );
    assert!(
        current_pool
            .cached_upstream_summary("charlie")
            .await
            .is_none(),
        "failed candidate upstream must be removed from the live pool"
    );
    let persisted = load_gateway_config(&path).expect("rollback disk config");
    assert_eq!(persisted.upstream.len(), 1);
    assert_eq!(persisted.upstream[0].name, "alpha");
}

/// Damaged runtime state fails one operation, which names the copy it moved
/// aside and commits nothing. The same operation then succeeds.
#[tokio::test]
async fn add_and_reload_succeed_on_the_attempt_after_damaged_runtime_state() {
    fn names(cfg: &GatewayConfig) -> Vec<&str> {
        cfg.upstream.iter().map(|u| u.name.as_str()).collect()
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let state_path = path.with_file_name("config.runtime.json");
    let damage = || std::fs::write(&state_path, [0xff, 0xfe, 0x00, 0x9c]).expect("damage state");
    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![fixture_http_upstream("alpha")],
            ..GatewayConfig::default()
        },
    )
    .expect("write initial config");
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());

    // Startup shape: no pool is published yet. Afterwards: a live pool.
    for _ in 0..2 {
        damage();
        let error = manager
            .reload_with_origin(None, None)
            .await
            .expect_err("damaged state is reported once");
        assert!(
            error.user_message().contains("was quarantined at"),
            "{}",
            error.user_message()
        );
        manager
            .reload_with_origin(None, None)
            .await
            .expect("next reload succeeds");
    }

    damage();
    let error = manager
        .add(fixture_http_upstream("charlie"), None, Some("test"), None)
        .await
        .expect_err("damaged state is reported once");
    assert!(
        error.user_message().contains("was quarantined at"),
        "{}",
        error.user_message()
    );
    assert_eq!(names(&manager.current_config().await), ["alpha"]);
    let on_disk = load_gateway_config(&path).expect("config after failed add");
    assert_eq!(names(&on_disk), ["alpha"]);

    manager
        .add(fixture_http_upstream("charlie"), None, Some("test"), None)
        .await
        .expect("next add succeeds");
    let on_disk = load_gateway_config(&path).expect("config after add");
    assert_eq!(names(&on_disk), ["alpha", "charlie"]);
    serde_json::from_slice::<serde_json::Value>(&std::fs::read(&state_path).expect("new state"))
        .expect("new state file is valid JSON");
}

#[tokio::test]
async fn reload_changed_upstream_rebuilds_pool_instead_of_reusing_stale_runtime() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");

    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![
                fixture_http_upstream("alpha"),
                fixture_http_upstream("bravo"),
            ],
            ..GatewayConfig::default()
        },
    )
    .expect("write initial config");

    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("initial reload");
    let pool_before = manager
        .current_pool()
        .await
        .expect("pool after first reload");

    let mut changed_alpha = fixture_http_upstream("alpha");
    changed_alpha.url = Some("http://127.0.0.1:9100".to_string());
    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![changed_alpha, fixture_http_upstream("bravo")],
            ..GatewayConfig::default()
        },
    )
    .expect("write updated config");

    manager
        .reload_with_origin(None, None)
        .await
        .expect("second reload");
    let pool_after = manager
        .current_pool()
        .await
        .expect("pool after second reload");

    assert!(
        !Arc::ptr_eq(&pool_before, &pool_after),
        "modified upstreams must rebuild the pool to avoid stale runtime state"
    );
}

#[tokio::test]
async fn cancelled_reload_keeps_old_pool_available_while_replacement_probe_is_blocked() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![fixture_http_upstream("alpha")],
            ..GatewayConfig::default()
        },
    )
    .expect("write initial config");
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("initial reload");
    let old_pool = manager.current_pool().await.expect("old pool");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    let mut changed = fixture_http_upstream("alpha");
    changed.url = Some(format!("http://{address}/mcp"));
    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![changed],
            ..GatewayConfig::default()
        },
    )
    .expect("write changed config");

    let reload_manager = manager.clone();
    let reload = tokio::spawn(async move { reload_manager.reload_with_origin(None, None).await });
    let (_socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .expect("replacement probe reached blocking server")
        .expect("accepted");
    reload.abort();
    drop(reload.await);

    let still_live = manager
        .current_pool()
        .await
        .expect("runtime remains published");
    assert!(
        Arc::ptr_eq(&old_pool, &still_live),
        "cancellation before replacement readiness must keep the old pool serving"
    );
}

#[tokio::test]
async fn publication_barrier_hides_mixed_pool_and_config_revisions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = GatewayManager::new(
        dir.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
    );
    manager.seed_config(GatewayConfig::default()).await;

    let publication = manager.publication_barrier.write().await;
    manager
        .runtime
        .swap(Some(Arc::new(UpstreamPool::new())))
        .await;

    // Pause after the first component changes. A multi-component reader must
    // not observe this mixed revision while publication is in flight.
    let reading_manager = manager.clone();
    let reader = tokio::spawn(async move { reading_manager.published_config_and_pool().await });
    tokio::task::yield_now().await;
    assert!(
        !reader.is_finished(),
        "reader must wait at deterministic mid-publication pause"
    );

    manager.config.write().await.code_mode.enabled = true;
    manager.store.set_process_code_mode_enabled(true);
    drop(publication);

    let (config, pool) = reader.await.expect("reader joins");
    assert!(config.code_mode.enabled);
    assert!(pool.is_some());
}

#[tokio::test]
async fn reload_removed_upstream_rebuilds_pool_instead_of_reusing_stale_runtime() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");

    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![
                fixture_http_upstream("alpha"),
                fixture_http_upstream("bravo"),
            ],
            ..GatewayConfig::default()
        },
    )
    .expect("write initial config");

    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("initial reload");
    let pool_before = manager
        .current_pool()
        .await
        .expect("pool after first reload");

    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![fixture_http_upstream("bravo")],
            ..GatewayConfig::default()
        },
    )
    .expect("write updated config");

    manager
        .reload_with_origin(None, None)
        .await
        .expect("second reload");
    let pool_after = manager
        .current_pool()
        .await
        .expect("pool after second reload");

    assert!(
        !Arc::ptr_eq(&pool_before, &pool_after),
        "removed upstreams must rebuild the pool to avoid stale runtime state"
    );
}

// Perf C1 regression: a true no-op reload (the on-disk config is byte-identical
// to the live in-memory config) MUST preserve the live `Arc<UpstreamPool>`. The
// fingerprint-gated short-circuit in `pool_lifecycle.rs`
// (`upstream_runtime_fingerprint` + the `pool_inputs_unchanged` branch that logs
// `pool_rebuild_skipped=true`) is what keeps lazily-spawned stdio children alive
// across unrelated reloads. Without this, every reload would tear down and
// rebuild the pool, forcing a re-handshake on next use.
//
// This is the no-op counterpart to
// `reload_unaffected_upstream_catalog_entry_survives_single_upstream_change`.
// We have no log-capture infra wired in this tree, so the `Arc::ptr_eq`
// identity assertion is the core contract: same Arc means the rebuild was
// skipped.
#[tokio::test]
async fn reload_noop_preserves_live_pool() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");

    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![
                fixture_http_upstream("alpha"),
                fixture_http_upstream("bravo"),
            ],
            ..GatewayConfig::default()
        },
    )
    .expect("write config");

    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("initial reload");

    let pool_before = manager
        .current_pool()
        .await
        .expect("pool after first reload");

    // Reload again WITHOUT changing the config on disk — the upstream set, gateway
    // spawn prefs, and code-mode settings are byte-identical, so the fingerprint
    // matches and the live pool must be preserved.
    manager
        .reload_with_origin(None, None)
        .await
        .expect("no-op reload");

    let pool_after = manager
        .current_pool()
        .await
        .expect("pool after no-op reload");

    assert!(
        Arc::ptr_eq(&pool_before, &pool_after),
        "a no-op reload must preserve the SAME live pool (fingerprint unchanged ⇒ \
         pool_rebuild_skipped); a rebuilt pool here re-regresses Perf C1"
    );
}

// Perf C1 regression: a reload that changes ONLY fields the fingerprint
// deliberately EXCLUDES (here: `protected_mcp_routes`) must also preserve the live
// pool. `upstream_runtime_fingerprint` hashes only the upstream set, gateway spawn
// prefs, code-mode config, and request timeout — protected routes,
// tombstones, and public URLs are reconciled separately and must NOT force a pool
// rebuild. If a future edit folds protected routes into the fingerprint, this test
// fails (correctly flagging the C1 regression).
#[tokio::test]
async fn reload_protected_routes_only_change_preserves_live_pool() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");

    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![
                fixture_http_upstream("alpha"),
                fixture_http_upstream("bravo"),
            ],
            ..GatewayConfig::default()
        },
    )
    .expect("write config");

    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("initial reload");

    let pool_before = manager
        .current_pool()
        .await
        .expect("pool after first reload");

    // Rewrite the config adding ONLY a protected MCP route — every upstream and all
    // pool-shaping config is untouched, so the runtime fingerprint is unchanged.
    write_gateway_config(
        &path,
        &GatewayConfig {
            upstream: vec![
                fixture_http_upstream("alpha"),
                fixture_http_upstream("bravo"),
            ],
            protected_mcp_routes: vec![fixture_protected_route("syslog")],
            ..GatewayConfig::default()
        },
    )
    .expect("write config with protected route");

    manager
        .reload_with_origin(None, None)
        .await
        .expect("protected-routes-only reload");

    let pool_after = manager
        .current_pool()
        .await
        .expect("pool after protected-routes reload");

    assert!(
        Arc::ptr_eq(&pool_before, &pool_after),
        "a reload that changes only fingerprint-excluded fields (protected routes) \
         must preserve the SAME live pool; a rebuilt pool here re-regresses Perf C1"
    );

    // The protected-routes reconciliation still happened — the in-memory config now
    // carries the new route even though the pool was preserved.
    let cfg = manager.current_config().await;
    assert_eq!(
        cfg.protected_mcp_routes.len(),
        1,
        "protected route must be applied even on the pool-preserving path"
    );
}

#[tokio::test]
async fn selective_add_keeps_staged_route_and_loadout_runtime_pinned() {
    use labby_runtime::gateway_config::{
        GatewayLoadoutConfig, ProtectedGatewaySubsetTarget, ProtectedMcpRouteTarget,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let loadout = GatewayLoadoutConfig {
        name: "ops".into(),
        ..Default::default()
    };
    let mut route = fixture_protected_route("ops-route");
    route.backend_url.clear();
    route.target = Some(ProtectedMcpRouteTarget::GatewaySubset(
        ProtectedGatewaySubsetTarget {
            loadout: Some("ops".into()),
            ..Default::default()
        },
    ));
    let initial = GatewayConfig {
        upstream: vec![fixture_http_upstream("alpha")],
        loadouts: vec![loadout.clone()],
        protected_mcp_routes: vec![route.clone()],
        ..Default::default()
    };
    write_gateway_config(&path, &initial).unwrap();
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager.seed_config(initial.clone()).await;
    let pool = Arc::new(manager.new_base_pool(
        initial.upstream_request_timeout(),
        initial.upstream_relay_timeout(),
        false,
    ));
    pool.seed_lazy_upstreams(&initial.upstream).await;
    manager.runtime.swap(Some(pool.clone())).await;
    let mut desired = initial.clone();
    desired.loadouts[0].expose_tools = false;
    desired.protected_mcp_routes[0].scopes = vec!["lab:admin".into()];
    write_gateway_config(&path, &desired).unwrap();
    manager
        .add(fixture_http_upstream("charlie"), None, Some("test"), None)
        .await
        .unwrap();
    let live = manager.current_config().await;
    assert_eq!(live.protected_mcp_routes, vec![route]);
    assert_eq!(live.loadouts, vec![loadout]);
    assert_eq!(
        manager.loadout_list_state().await.unwrap()[0]["restart_required"],
        true
    );
    let durable = load_gateway_config(&path).unwrap();
    assert!(!durable.loadouts[0].expose_tools);
    assert_eq!(durable.protected_mcp_routes[0].scopes, ["lab:admin"]);
    assert!(Arc::ptr_eq(&pool, &manager.current_pool().await.unwrap()));
    assert!(live.upstream.iter().any(|u| u.name == "charlie"));
}

/// Delegates to the filesystem store and counts `config_applied` calls.
struct AppliedCountingStore {
    path: PathBuf,
    applied: AtomicUsize,
}

impl GatewayConfigStore for AppliedCountingStore {
    fn public_urls(&self) -> ResolvedPublicUrls {
        ResolvedPublicUrls::default()
    }
    fn set_process_code_mode_enabled(&self, _enabled: bool) {}
    fn env_path(&self) -> PathBuf {
        self.path.with_file_name(".env")
    }
    fn persist(&self, cfg: &GatewayConfig) -> Result<(), labby_runtime::error::ToolError> {
        write_gateway_config(&self.path, cfg)
    }
    fn config_applied(&self, path: &std::path::Path, _applied: Option<&str>) {
        assert_eq!(path, self.path);
        self.applied.fetch_add(1, Ordering::SeqCst);
    }
    fn persist_gateway_bearer_token<'a>(
        &'a self,
        _env_name: &'a str,
        _token_value: &'a str,
    ) -> StoreFuture<'a, Result<(), labby_runtime::error::ToolError>> {
        Box::pin(async { Ok(()) })
    }
    fn persist_service_env<'a>(
        &'a self,
        _service: &'a str,
        _values: &'a BTreeMap<String, String>,
    ) -> StoreFuture<'a, Result<(), labby_runtime::error::ToolError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn file_change_reload_applies_a_hand_edit_and_reports_each_clean_apply() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let mut cfg = GatewayConfig {
        upstream: vec![fixture_http_upstream("alpha")],
        ..GatewayConfig::default()
    };
    write_gateway_config(&path, &cfg).expect("write config");
    let store = Arc::new(AppliedCountingStore {
        path: path.clone(),
        applied: AtomicUsize::new(0),
    });
    let manager =
        GatewayManager::with_store(path.clone(), GatewayRuntimeHandle::default(), store.clone());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("first reload");
    assert_eq!(store.applied.load(Ordering::SeqCst), 1);

    cfg.upstream_request_timeout_ms = Some(300_000);
    write_gateway_config(&path, &cfg).expect("rewrite config");
    let outcome = manager
        .reload_after_file_change(
            "config_watch",
            Duration::from_secs(20),
            Vec::new(),
            Box::new(TestHost::accepting()),
        )
        .await
        .expect("file-change reload");
    assert!(outcome.completed);
    assert_eq!(
        manager
            .current_pool()
            .await
            .expect("pool")
            .request_timeout(),
        Duration::from_mins(5)
    );
    assert_eq!(store.applied.load(Ordering::SeqCst), 2);

    let raw = std::fs::read_to_string(&path).expect("read config");
    std::fs::write(
        &path,
        raw.replace(
            "upstream_request_timeout_ms = 300000",
            "upstream_request_timeout_ms = 0",
        ),
    )
    .expect("break config");
    manager
        .reload_after_file_change(
            "config_watch",
            Duration::from_secs(20),
            Vec::new(),
            Box::new(TestHost::accepting()),
        )
        .await
        .expect_err("a zero timeout must not reload");
    assert_eq!(
        store.applied.load(Ordering::SeqCst),
        2,
        "a refused reload must not refresh the last-good copy"
    );
    assert_eq!(
        manager
            .current_pool()
            .await
            .expect("pool")
            .request_timeout(),
        Duration::from_mins(5)
    );
}

#[tokio::test]
async fn file_change_reload_of_an_unchanged_file_keeps_the_live_pool() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let cfg = GatewayConfig {
        upstream: vec![fixture_http_upstream("alpha")],
        ..GatewayConfig::default()
    };
    write_gateway_config(&path, &cfg).expect("write config");
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("first reload");
    let before = manager.current_pool().await.expect("pool");

    // What the watcher sees after Labby rewrites config.toml with the same settings.
    write_gateway_config(&path, &cfg).expect("rewrite config");
    manager
        .reload_after_file_change(
            "config_watch",
            Duration::from_secs(20),
            Vec::new(),
            Box::new(TestHost::accepting()),
        )
        .await
        .expect("file-change reload");

    let after = manager.current_pool().await.expect("pool");
    assert!(
        Arc::ptr_eq(&before, &after),
        "an unchanged file must not rebuild the pool"
    );
}

// Writes process-wide pool defaults, so it runs alone in a subprocess.
#[tokio::test]
async fn a_refused_reload_restores_the_previous_pool_defaults() {
    if crate::upstream::test_isolation::run(
        "gateway::manager::tests::lifecycle::a_refused_reload_restores_the_previous_pool_defaults",
        &[],
    )
    .await
    {
        return;
    }
    use crate::gateway::manager::pool_lifecycle::PublishedPoolDefaults;
    use crate::upstream::pool::{
        install_max_response_bytes_default, install_upstream_discovery_concurrency_default,
        install_upstream_stderr_level_default, install_upstream_tool_limit_default,
        published_max_response_bytes_default, published_upstream_discovery_concurrency_default,
        published_upstream_stderr_level_default, published_upstream_tool_limit_default,
    };

    install_upstream_tool_limit_default(Some(3072));
    install_max_response_bytes_default(Some(8192));
    install_upstream_stderr_level_default(Some("warn".to_string()));
    install_upstream_discovery_concurrency_default(Some(4));
    let published = PublishedPoolDefaults::capture();

    // What a reload publishes before a later step refuses it.
    install_upstream_tool_limit_default(Some(256));
    install_max_response_bytes_default(Some(4096));
    install_upstream_stderr_level_default(None);
    install_upstream_discovery_concurrency_default(Some(1));
    published.restore();

    assert_eq!(published_upstream_tool_limit_default(), Some(3072));
    assert_eq!(published_max_response_bytes_default(), Some(8192));
    assert_eq!(
        published_upstream_stderr_level_default().as_deref(),
        Some("warn")
    );
    assert_eq!(published_upstream_discovery_concurrency_default(), Some(4));

    install_upstream_tool_limit_default(None);
    install_max_response_bytes_default(None);
    install_upstream_stderr_level_default(None);
    install_upstream_discovery_concurrency_default(None);
}

#[tokio::test]
async fn file_change_reload_applies_only_the_text_the_host_validated() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let mut cfg = GatewayConfig {
        upstream: vec![fixture_http_upstream("alpha")],
        ..GatewayConfig::default()
    };
    write_gateway_config(&path, &cfg).expect("write config");
    let store = Arc::new(AppliedCountingStore {
        path: path.clone(),
        applied: AtomicUsize::new(0),
    });
    let manager =
        GatewayManager::with_store(path.clone(), GatewayRuntimeHandle::default(), store.clone());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("first reload");
    let before = manager
        .current_pool()
        .await
        .expect("pool")
        .request_timeout();

    // A gateway-valid edit the host refuses (for example alongside a broken
    // non-gateway section) must not reach the pool.
    cfg.upstream_request_timeout_ms = Some(300_000);
    write_gateway_config(&path, &cfg).expect("rewrite config");
    let seen = Arc::new(std::sync::Mutex::new(String::new()));
    let seen_by_validator = Arc::clone(&seen);
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    manager
        .reload_after_file_change(
            "config_watch",
            Duration::from_secs(20),
            Vec::new(),
            Box::new(TestHost {
                seen: Some(seen_by_validator),
                refuse: true,
                finished: Some(finished_tx),
            }),
        )
        .await
        .expect_err("a host-refused file must not reload");
    assert!(
        !finished_rx.recv().expect("finish reported"),
        "a refused reload finishes as not applied"
    );
    assert!(
        seen.lock()
            .expect("seen")
            .contains("upstream_request_timeout_ms = 300000"),
        "the validator sees the file text read under the mutation lock"
    );
    assert_eq!(
        manager
            .current_pool()
            .await
            .expect("pool")
            .request_timeout(),
        before
    );
    assert_eq!(store.applied.load(Ordering::SeqCst), 1);
}

/// A file-change host that records what it saw and how the reload ended.
struct TestHost {
    seen: Option<Arc<std::sync::Mutex<String>>>,
    refuse: bool,
    finished: Option<std::sync::mpsc::Sender<bool>>,
}

impl TestHost {
    fn accepting() -> Self {
        Self {
            seen: None,
            refuse: false,
            finished: None,
        }
    }
}

impl crate::gateway::manager::FileChangeHost for TestHost {
    fn prepare(&mut self, raw: &str) -> Result<(), String> {
        if let Some(seen) = &self.seen {
            *seen.lock().expect("seen") = raw.to_owned();
        }
        if self.refuse {
            return Err("mcp.port: invalid type".to_owned());
        }
        Ok(())
    }

    fn finish(self: Box<Self>, applied: bool) {
        if let Some(finished) = &self.finished {
            let _ = finished.send(applied);
        }
    }
}

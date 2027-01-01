//! Service config + upstream add/update persistence tests.

use std::collections::BTreeSet;

use crate::gateway::config::load_gateway_config;
use crate::gateway::config_mutation::read_env_values;

use super::*;

// CWE-532 guard for targeted secret redaction in service configuration views.
// The local fixture declares one public URL and one secret token.
#[test]
fn service_config_get_redacts_secret_values() {
    let mut values = HashMap::new();
    values.insert(
        "FIXTURE_URL".to_string(),
        "http://127.0.0.1:9999".to_string(),
    );
    values.insert("FIXTURE_TOKEN".to_string(), "super-secret".to_string());

    let config = crate::gateway::projection::service_config_view(&FIXTURE_SERVICE_META, &values);

    let secret = config
        .fields
        .iter()
        .find(|field| field.name == "FIXTURE_TOKEN")
        .expect("secret field");
    assert!(secret.present);
    assert!(secret.secret);
    assert_eq!(
        secret.value_preview, None,
        "secret values must never be echoed back in a config read (CWE-532)"
    );

    // The non-secret companion field IS previewed — redaction is targeted, not a
    // blanket suppression of every field value.
    let non_secret = config
        .fields
        .iter()
        .find(|field| field.name == "FIXTURE_URL")
        .expect("non-secret field");
    assert!(non_secret.present);
    assert!(!non_secret.secret);
    assert_eq!(
        non_secret.value_preview.as_deref(),
        Some("http://127.0.0.1:9999")
    );
}

// Re-fixtured post-gateway-pivot via `service_config_view` directly against the
// kept `acp` `PluginMeta` (see `service_config_get_redacts_secret_values` for why
// the manager end-to-end path isn't usable). An empty value for a declared field
// must be reported as not-present and never previewed.
#[test]
fn service_config_get_treats_empty_values_as_not_present() {
    let mut values = HashMap::new();
    values.insert("FIXTURE_TOKEN".to_string(), "token".to_string());
    values.insert("FIXTURE_URL".to_string(), String::new());

    let config = crate::gateway::projection::service_config_view(&FIXTURE_SERVICE_META, &values);

    let db = config
        .fields
        .iter()
        .find(|field| field.name == "FIXTURE_URL")
        .expect("db field");
    assert!(!db.present);
    assert_eq!(db.value_preview, None);
}

// CANNOT be re-fixtured without production-code changes (out of test-only scope).
// This test asserts `configured == false` when a *required* field is missing, but
// post-gateway-pivot NO surviving/kept service declares any `required_env` (acp,
// stash, deploy, setup, doctor, marketplace all have `required_env: &[]`). With no
// required fields, `service_config_view` reports `configured: true` unconditionally,
// so the assertion can never hold. Re-enabling this requires either a kept service
// that declares a required env var, or a synthetic `PluginMeta` reachable through
// `registered_service_meta` (which resolves via the static `service_meta` table) —
// both are production-code changes. Leaving ignored per the restoration spec.
#[tokio::test]
async fn service_config_get_marks_service_unconfigured_when_required_fields_are_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default())
        .with_builtin_service_registry(deploy_known_registry());

    let mut values = BTreeMap::new();
    values.insert("FIXTURE_TOKEN".to_string(), "token".to_string());

    let config = manager
        .set_service_config("fixture-service", &values)
        .await
        .expect("set service config");

    assert!(
        !config.configured,
        "gateway_alpha should remain unconfigured until every required field is present"
    );
}

// Re-fixtured post-gateway-pivot via `service_config_view` directly against the
// kept `acp` `PluginMeta`. acp declares no required env (only optional), so the
// all-required-present predicate holds and the service reports `configured == true`
// once its fields are populated. Exercises the `configured == true` branch of
// `service_config_view` for a real registered service.
#[test]
fn service_config_get_marks_service_configured_when_required_fields_are_present() {
    let mut values = HashMap::new();
    values.insert(
        "FIXTURE_URL".to_string(),
        "http://127.0.0.1:9999".to_string(),
    );
    values.insert("FIXTURE_TOKEN".to_string(), "token".to_string());

    let config = crate::gateway::projection::service_config_view(&FIXTURE_SERVICE_META, &values);

    assert!(config.configured);
}

#[tokio::test]
async fn add_with_bearer_token_value_writes_env_and_references_generated_env_var() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let env_path = dir.path().join(".env");
    let manager =
        GatewayManager::new(path, GatewayRuntimeHandle::default()).with_env_path(env_path);

    let gateway = manager
        .add(
            UpstreamConfig {
                secret_env: Default::default(),
                display_name: None,
                lifecycle: None,
                enabled: true,
                name: "github".to_string(),
                url: Some("https://api.githubcopilot.com/mcp/".to_string()),
                transport: None,
                socket_path: None,
                headers: Default::default(),
                headers_env: Default::default(),
                agent_host_url: None,
                bearer_token_env: None,
                command: None,
                args: Vec::new(),
                env: BTreeMap::new(),
                proxy_resources: false,
                proxy_prompts: false,
                expose_tools: None,
                expose_resources: None,
                expose_prompts: None,
                proxy_skills: false,
                proxy_apps: false,
                share_with_members: false,
                expose_skills: None,
                code_mode_hint: None,
                oauth: None,
                imported_from: None,
                priority: 1.0,
            },
            Some("ghp_secret".to_string()),
            None,
            None,
        )
        .await
        .expect("add gateway");

    assert_eq!(
        gateway.config.bearer_token_env.as_deref(),
        Some("LABBY_GW_GITHUB_AUTH_HEADER")
    );

    let values = read_env_values(&dir.path().join(".env")).expect("read env");
    assert_eq!(
        values
            .get("LABBY_GW_GITHUB_AUTH_HEADER")
            .map(String::as_str),
        Some("Bearer ghp_secret")
    );
}

#[tokio::test]
async fn concurrent_gateway_adds_persist_both_gateways() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());

    let first = manager.clone();
    let second = manager.clone();
    let (first_result, second_result) = tokio::join!(
        first.add(fixture_stdio_upstream("alpha"), None, None, None),
        second.add(fixture_stdio_upstream("bravo"), None, None, None),
    );

    first_result.expect("add alpha");
    second_result.expect("add bravo");

    let persisted = load_gateway_config(&path).expect("load persisted config");
    let names = persisted
        .upstream
        .iter()
        .map(|upstream| upstream.name.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(names, BTreeSet::from(["alpha", "bravo"]));
}

#[tokio::test]
async fn independent_managers_serialize_read_modify_write_across_process_boundary() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = std::fs::canonicalize(dir.path())
        .expect("canonical tempdir")
        .join("config.toml");
    let first = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    let second = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    let mut alpha = fixture_stdio_upstream("alpha");
    alpha.enabled = false;
    let mut bravo = fixture_stdio_upstream("bravo");
    bravo.enabled = false;

    let (first_result, second_result) = tokio::join!(
        first.add(alpha, None, None, None),
        second.add(bravo, None, None, None),
    );

    first_result.expect("add alpha");
    second_result.expect("add bravo");
    let persisted = load_gateway_config(&path).expect("load persisted config");
    let names = persisted
        .upstream
        .iter()
        .map(|upstream| upstream.name.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(names, BTreeSet::from(["alpha", "bravo"]));
}

#[test]
fn gateway_mutation_child_process() {
    let Ok(path) = std::env::var("LABBY_TEST_GATEWAY_MUTATION_PATH") else {
        return;
    };
    let name = std::env::var("LABBY_TEST_GATEWAY_MUTATION_NAME").expect("child mutation name");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("child runtime");
    runtime.block_on(async move {
        let manager = GatewayManager::new(PathBuf::from(path), GatewayRuntimeHandle::default());
        let mut upstream = fixture_stdio_upstream(&name);
        upstream.enabled = false;
        manager
            .add(upstream, None, None, None)
            .await
            .expect("child add");
    });
}

#[test]
fn separate_processes_preserve_both_gateway_mutations() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let executable = std::env::current_exe().expect("current test executable");
    let spawn = |name: &str| {
        std::process::Command::new(&executable)
            .args([
                "--exact",
                "gateway::manager::tests::config_ops::gateway_mutation_child_process",
                "--nocapture",
            ])
            .env("LABBY_TEST_GATEWAY_MUTATION_PATH", &path)
            .env("LABBY_TEST_GATEWAY_MUTATION_NAME", name)
            .spawn()
            .expect("spawn child mutation")
    };
    let mut alpha = spawn("alpha");
    let mut bravo = spawn("bravo");
    assert!(alpha.wait().expect("wait alpha").success());
    assert!(bravo.wait().expect("wait bravo").success());

    let persisted = load_gateway_config(&path).expect("load persisted config");
    let names = persisted
        .upstream
        .iter()
        .map(|upstream| upstream.name.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(names, BTreeSet::from(["alpha", "bravo"]));
}

#[tokio::test]
async fn failed_reload_rolls_back_disk_live_state_and_restart_truth() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let initial = GatewayConfig::default();
    crate::gateway::config::write_gateway_config(&path, &initial).expect("seed disk");
    let store = Arc::new(FaultAfterPersistStore::new(path.clone()));
    let manager =
        GatewayManager::with_store(path.clone(), GatewayRuntimeHandle::default(), store.clone());
    manager
        .seed_config_unchecked_for_tests(initial.clone())
        .await;
    store.fail_next_reload();

    manager
        .add(fixture_stdio_upstream("must-rollback"), None, None, None)
        .await
        .expect_err("reload failure must fail the mutation");

    let persisted = load_gateway_config(&path).expect("rollback restores parseable disk config");
    assert!(
        persisted.upstream.is_empty(),
        "disk must return to the previous revision"
    );
    assert!(
        manager.current_config().await.upstream.is_empty(),
        "live config must remain on the previous revision"
    );
    let backups = numbered_backups(dir.path());
    assert_eq!(
        backups.len(),
        1,
        "the pre-commit durable revision must be backed up"
    );
    let restarted = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    restarted
        .reload_with_origin(None, None)
        .await
        .expect("restart reload");
    assert!(restarted.current_config().await.upstream.is_empty());
}

fn numbered_backups(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut backups: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains("config.toml.bak."))
        .collect();
    backups.sort();
    backups
}

#[tokio::test]
async fn gateway_edits_keep_the_operator_file_and_numbered_backups() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let original = "# operator notes\n\n[code_mode]\nenabled = false # sized later\n";
    std::fs::write(&path, original).unwrap();
    let old_single_copy = path.with_file_name("config.toml.bak");
    std::fs::write(&old_single_copy, "earlier release").unwrap();
    for index in 0..10 {
        let older = path.with_file_name(format!("config.toml.bak.0{index}"));
        std::fs::write(older, "older edit").unwrap();
    }
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager.reload_with_origin(None, None).await.unwrap();

    let mut first = fixture_stdio_upstream("first");
    first.enabled = false;
    manager.add(first, None, None, None).await.expect("add");
    let added = std::fs::read_to_string(&path).unwrap();
    assert!(added.starts_with(original), "{added}");
    assert!(!added.contains("task_after_ms"), "{added}");
    manager.remove("first", None, None).await.expect("remove");

    let backups = numbered_backups(dir.path());
    assert_eq!(backups.len(), 10, "the oldest copies make room");
    assert_eq!(std::fs::read_to_string(&backups[8]).unwrap(), original);
    assert_eq!(std::fs::read_to_string(&backups[9]).unwrap(), added);
    #[cfg(unix)]
    for backup in &backups[8..] {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(backup).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .starts_with(original)
    );

    assert_eq!(
        std::fs::read_to_string(old_single_copy).unwrap(),
        "earlier release"
    );
}

#[tokio::test]
async fn edits_that_need_no_reload_also_keep_a_backup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let original = "# operator notes\n\n[code_mode]\nenabled = false\n";
    std::fs::write(&path, original).unwrap();
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager.reload_with_origin(None, None).await.unwrap();

    let mut cfg = manager.current_config().await;
    cfg.upstream_request_timeout_ms = Some(2_000);
    let guard = manager.acquire_config_mutation().await.unwrap();
    manager
        .persist_config_owned(guard, cfg.clone())
        .await
        .unwrap();
    let first = std::fs::read_to_string(&path).unwrap();
    cfg.upstream_request_timeout_ms = Some(3_000);
    let guard = manager.acquire_config_mutation().await.unwrap();
    manager
        .persist_desired_config_owned(guard, cfg)
        .await
        .unwrap();

    let backups = numbered_backups(dir.path());
    assert_eq!(backups.len(), 2);
    assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), original);
    assert_eq!(std::fs::read_to_string(&backups[1]).unwrap(), first);
}

#[tokio::test]
async fn failed_code_mode_reconcile_preserves_process_flag() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    crate::gateway::config::write_gateway_config(
        &path,
        &GatewayConfig {
            // The mutation must change the runtime regime to exercise reconciliation.
            code_mode: CodeModeConfig {
                enabled: false,
                ..CodeModeConfig::default()
            },
            ..GatewayConfig::default()
        },
    )
    .expect("seed disk");
    let store = Arc::new(FaultAfterPersistStore::new(path.clone()));
    let manager =
        GatewayManager::with_store(path.clone(), GatewayRuntimeHandle::default(), store.clone());
    manager
        .seed_config_unchecked_for_tests(load_gateway_config(&path).expect("initial config"))
        .await;
    store.fail_next_reload();
    manager
        .set_code_mode_config(
            CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            None,
            None,
        )
        .await
        .expect_err("candidate reconcile fails");
    assert!(
        !store.process_code_mode_enabled(),
        "rejected candidate must not publish the process-wide flag"
    );
}

#[tokio::test]
async fn abort_after_persist_does_not_cancel_the_owned_config_transaction() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    crate::gateway::config::write_gateway_config(&path, &GatewayConfig::default())
        .expect("seed disk");
    let persisted = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let store = Arc::new(PauseAfterPersistStore {
        path: path.clone(),
        persisted: Arc::clone(&persisted),
        release: Arc::clone(&release),
    });
    let manager = GatewayManager::with_store(path.clone(), GatewayRuntimeHandle::default(), store);
    let worker = manager.clone();
    let mut candidate = fixture_stdio_upstream("survives-abort");
    candidate.enabled = false;
    let request = tokio::spawn(async move { worker.add(candidate, None, None, None).await });

    tokio::task::spawn_blocking({
        let persisted = Arc::clone(&persisted);
        move || {
            let (lock, cv) = &*persisted;
            let mut ready = lock.lock().expect("persist lock");
            while !*ready {
                ready = cv.wait(ready).expect("persist wait");
            }
        }
    })
    .await
    .expect("persist waiter");
    request.abort();
    let (release_lock, release_cv) = &*release;
    *release_lock.lock().expect("release lock") = true;
    release_cv.notify_all();

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if manager
                .current_config()
                .await
                .upstream
                .iter()
                .any(|upstream| upstream.name == "survives-abort")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("detached transaction completes");
    assert!(
        load_gateway_config(&path)
            .expect("durable config")
            .upstream
            .iter()
            .any(|upstream| upstream.name == "survives-abort")
    );
}

#[tokio::test]
async fn abort_direct_persist_keeps_durable_and_live_config_coherent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    crate::gateway::config::write_gateway_config(&path, &GatewayConfig::default())
        .expect("seed disk");
    let persisted = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let manager = GatewayManager::with_store(
        path.clone(),
        GatewayRuntimeHandle::default(),
        Arc::new(PauseAfterPersistStore {
            path: path.clone(),
            persisted: Arc::clone(&persisted),
            release: Arc::clone(&release),
        }),
    );
    let worker = manager.clone();
    let request = tokio::spawn(async move {
        let guard = worker.acquire_config_mutation().await?;
        let mut candidate = worker.load_config_for_mutation().await?;
        candidate.code_mode.mcp_ui_enabled = true;
        worker.persist_config_owned(guard, candidate).await
    });
    tokio::task::spawn_blocking({
        let persisted = Arc::clone(&persisted);
        move || {
            let (lock, cv) = &*persisted;
            let mut ready = lock.lock().expect("persist lock");
            while !*ready {
                ready = cv.wait(ready).expect("persist wait");
            }
        }
    })
    .await
    .expect("persist waiter");
    request.abort();
    let (release_lock, release_cv) = &*release;
    *release_lock.lock().expect("release lock") = true;
    release_cv.notify_all();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !manager.current_config().await.code_mode.mcp_ui_enabled {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("owned direct persist completes");
    assert!(load_gateway_config(&path).unwrap().code_mode.mcp_ui_enabled);
}

#[tokio::test]
async fn abort_staged_persist_finishes_durable_write_without_publishing_live_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    crate::gateway::config::write_gateway_config(&path, &GatewayConfig::default())
        .expect("seed disk");
    let persisted = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let manager = GatewayManager::with_store(
        path.clone(),
        GatewayRuntimeHandle::default(),
        Arc::new(PauseAfterPersistStore {
            path: path.clone(),
            persisted: Arc::clone(&persisted),
            release: Arc::clone(&release),
        }),
    );
    let live_before = manager.current_config().await.code_mode.mcp_ui_enabled;
    let desired_value = !live_before;
    let worker = manager.clone();
    let request = tokio::spawn(async move {
        let guard = worker.acquire_config_mutation().await?;
        let mut candidate = worker.load_config_for_mutation().await?;
        candidate.code_mode.mcp_ui_enabled = desired_value;
        worker.persist_desired_config_owned(guard, candidate).await
    });
    tokio::task::spawn_blocking({
        let persisted = Arc::clone(&persisted);
        move || {
            let (lock, cv) = &*persisted;
            let mut ready = lock.lock().expect("persist lock");
            while !*ready {
                ready = cv.wait(ready).expect("persist wait");
            }
        }
    })
    .await
    .expect("persist waiter");
    request.abort();
    let (release_lock, release_cv) = &*release;
    *release_lock.lock().expect("release lock") = true;
    release_cv.notify_all();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if load_gateway_config(&path)
                .expect("durable config")
                .code_mode
                .mcp_ui_enabled
                == desired_value
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("owned staged persist completes");
    assert_eq!(
        load_gateway_config(&path).unwrap().code_mode.mcp_ui_enabled,
        desired_value
    );
    assert_eq!(
        manager.current_config().await.code_mode.mcp_ui_enabled,
        live_before
    );
}

#[tokio::test]
async fn reload_rollback_covers_batch_update_remove_and_code_mode_mutations() {
    // batch-add
    let batch_dir = tempfile::tempdir().expect("batch tempdir");
    let batch_path = batch_dir.path().join("config.toml");
    crate::gateway::config::write_gateway_config(&batch_path, &GatewayConfig::default())
        .expect("seed batch disk");
    let batch_store = Arc::new(FaultAfterPersistStore::new(batch_path.clone()));
    let batch = GatewayManager::with_store(
        batch_path.clone(),
        GatewayRuntimeHandle::default(),
        batch_store.clone(),
    );
    batch_store.fail_next_reload();
    batch
        .batch_add(
            vec![
                fixture_stdio_upstream("alpha"),
                fixture_stdio_upstream("bravo"),
            ],
            None,
            None,
        )
        .await
        .expect_err("batch reload failure");
    assert!(
        load_gateway_config(&batch_path)
            .unwrap()
            .upstream
            .is_empty()
    );

    // update and remove each start from one disabled durable upstream, avoiding
    // any real transport connection while exercising the full reload path.
    for operation in ["update", "remove"] {
        let dir = tempfile::tempdir().expect("mutation tempdir");
        let path = dir.path().join("config.toml");
        let mut initial = GatewayConfig::default();
        let mut upstream = fixture_stdio_upstream("alpha");
        upstream.enabled = false;
        initial.upstream.push(upstream);
        crate::gateway::config::write_gateway_config(&path, &initial).expect("seed disk");
        let store = Arc::new(FaultAfterPersistStore::new(path.clone()));
        let manager = GatewayManager::with_store(
            path.clone(),
            GatewayRuntimeHandle::default(),
            store.clone(),
        );
        manager.seed_config_unchecked_for_tests(initial).await;
        store.fail_next_reload();
        let result = if operation == "update" {
            manager
                .update(
                    "alpha",
                    crate::gateway::params::GatewayUpdatePatch {
                        enabled: Some(true),
                        ..Default::default()
                    },
                    None,
                    None,
                    None,
                )
                .await
                .map(|_| ())
        } else {
            manager.remove("alpha", None, None).await.map(|_| ())
        };
        result.expect_err("reload failure");
        let persisted = load_gateway_config(&path).expect("rollback disk");
        assert_eq!(persisted.upstream.len(), 1);
        assert!(!persisted.upstream[0].enabled);
        let live = manager.current_config().await;
        assert_eq!(live.upstream.len(), 1);
        assert!(!live.upstream[0].enabled);
    }

    // Code Mode runtime settings also require a pool reconcile and therefore
    // share the same rollback contract.
    let mode_dir = tempfile::tempdir().expect("mode tempdir");
    let mode_path = mode_dir.path().join("config.toml");
    crate::gateway::config::write_gateway_config(
        &mode_path,
        &GatewayConfig {
            // The mutation must change the runtime regime to exercise reconciliation.
            code_mode: CodeModeConfig {
                enabled: false,
                ..CodeModeConfig::default()
            },
            ..GatewayConfig::default()
        },
    )
    .expect("seed mode disk");
    let mode_store = Arc::new(FaultAfterPersistStore::new(mode_path.clone()));
    let mode = GatewayManager::with_store(
        mode_path.clone(),
        GatewayRuntimeHandle::default(),
        mode_store.clone(),
    );
    mode.seed_config_unchecked_for_tests(load_gateway_config(&mode_path).expect("initial mode"))
        .await;
    mode_store.fail_next_reload();
    mode.set_code_mode_config(
        CodeModeConfig {
            enabled: true,
            ..CodeModeConfig::default()
        },
        None,
        None,
    )
    .await
    .expect_err("code mode reload failure");
    assert!(!load_gateway_config(&mode_path).unwrap().code_mode.enabled);
    assert!(!mode.current_config().await.code_mode.enabled);
}

#[tokio::test]
async fn add_update_and_remove_reconcile_against_the_previous_live_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let runtime = GatewayRuntimeHandle::default();
    let manager = GatewayManager::new(path, runtime.clone());
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            // The mutation must change the runtime regime to exercise reconciliation.
            code_mode: CodeModeConfig {
                enabled: false,
                ..CodeModeConfig::default()
            },
            ..GatewayConfig::default()
        })
        .await;
    manager
        .set_code_mode_config(
            CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            None,
            None,
        )
        .await
        .expect("seed an initial live pool");

    let initial_pool = runtime.current_pool().await.expect("initial pool");
    assert_eq!(initial_pool.upstream_count().await, 0);

    manager
        .add(fixture_http_upstream("alpha"), None, None, None)
        .await
        .expect("add alpha to the live pool");
    let after_add = runtime.current_pool().await.expect("pool after add");
    assert!(
        Arc::ptr_eq(&initial_pool, &after_add),
        "transactional add should selectively reconcile the existing live pool"
    );
    assert_eq!(after_add.upstream_count().await, 1);
    assert_eq!(
        initial_pool.upstream_count().await,
        1,
        "the existing live pool should contain the selectively reconciled upstream"
    );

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
        .expect("disable alpha");
    let after_update = runtime.current_pool().await.expect("pool after update");
    assert!(
        Arc::ptr_eq(&after_add, &after_update),
        "transactional update should selectively reconcile the existing live pool"
    );
    assert_eq!(after_update.upstream_count().await, 0);

    // Repeating the already-applied state must not rewrite config, replace the
    // running pool, or create another transaction backup. This is a real manager.
    let config_path = dir.path().join("config.toml");
    let before = std::fs::read(&config_path).unwrap();
    let modified = std::fs::metadata(&config_path).unwrap().modified().unwrap();
    let file_names = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<BTreeSet<_>>();
    let repeated = manager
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
        .unwrap();
    assert!(!repeated.config.enabled);
    assert_eq!(std::fs::read(&config_path).unwrap(), before);
    assert_eq!(
        std::fs::metadata(&config_path).unwrap().modified().unwrap(),
        modified,
        "idempotent update rewrote the configuration"
    );
    assert_eq!(
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<BTreeSet<_>>(),
        file_names
    );
    assert!(Arc::ptr_eq(
        &after_update,
        &runtime.current_pool().await.unwrap()
    ));
    assert_eq!(after_update.upstream_count().await, 0);

    manager
        .update(
            "alpha",
            crate::gateway::params::GatewayUpdatePatch {
                enabled: Some(true),
                ..Default::default()
            },
            None,
            None,
            None,
        )
        .await
        .expect("re-enable alpha");
    let before_remove = runtime.current_pool().await.expect("pool before remove");
    assert_eq!(before_remove.upstream_count().await, 1);

    manager
        .remove("alpha", None, None)
        .await
        .expect("remove alpha");
    let after_remove = runtime.current_pool().await.expect("pool after remove");
    assert!(
        Arc::ptr_eq(&before_remove, &after_remove),
        "transactional remove should selectively reconcile the existing live pool"
    );
    assert_eq!(after_remove.upstream_count().await, 0);
}

#[tokio::test]
async fn batch_add_returns_successful_views_and_preserves_errors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());

    let outcome = manager
        .batch_add(
            vec![
                fixture_stdio_upstream("alpha"),
                fixture_stdio_upstream("bravo"),
                fixture_stdio_upstream("bad name"),
            ],
            None,
            None,
        )
        .await
        .expect("partial batch succeeds");

    let imported = outcome
        .views
        .iter()
        .map(|view| view.config.name.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(imported, BTreeSet::from(["alpha", "bravo"]));
    assert_eq!(outcome.errors.len(), 1);
    assert_eq!(outcome.errors[0].0, "bad name");
}

// A concurrent root config mutation and an upstream mutation both persist.
#[tokio::test]
async fn concurrent_root_and_upstream_mutations_both_persist() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());

    let root = manager.clone();
    let upstream = manager.clone();
    let (root_result, upstream_result) = tokio::join!(
        root.set_code_mode_config(
            CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            None,
            None,
        ),
        upstream.add(fixture_stdio_upstream("alpha"), None, None, None),
    );

    root_result.expect("set root code mode config");
    upstream_result.expect("add upstream");

    let persisted = load_gateway_config(&path).expect("load persisted config");
    assert!(persisted.code_mode.enabled);
    assert!(persisted.upstream.iter().any(|item| item.name == "alpha"));
}

#[tokio::test]
async fn code_mode_mcp_ui_setting_persists_notifies_and_skips_pool_rebuild() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let runtime = GatewayRuntimeHandle::default();
    let mut manager = GatewayManager::new(path.clone(), runtime.clone());
    let (notify_tx, mut notify_rx) = tokio::sync::mpsc::unbounded_channel();
    manager.set_notifier(crate::gateway::types::CatalogChangeNotifier::new(notify_tx));
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            // Change only app visibility; keep the runtime regime unchanged.
            code_mode: CodeModeConfig {
                mcp_ui_enabled: false,
                ..CodeModeConfig::default()
            },
            ..GatewayConfig::default()
        })
        .await;
    assert!(runtime.current_pool().await.is_none());

    let updated = manager
        .set_code_mode_config(
            CodeModeConfig {
                mcp_ui_enabled: true,
                ..CodeModeConfig::default()
            },
            Some(labby_runtime::catalog_notify::SOURCE_MCP_CALL_MCP_APP),
            None,
        )
        .await
        .expect("persist Code Mode MCP UI setting");

    assert!(updated.mcp_ui_enabled);
    assert!(manager.code_mode_app_state().is_enabled());
    assert!(
        runtime.current_pool().await.is_none(),
        "a UI-only setting must not create or rebuild the upstream pool"
    );
    let event = tokio::time::timeout(Duration::from_secs(1), notify_rx.recv())
        .await
        .expect("MCP UI catalog notification timed out")
        .expect("MCP UI catalog notification channel closed");
    assert!(event.diff.tools_changed);
    assert!(event.diff.resources_changed);
    assert!(!event.diff.prompts_changed);
    assert_eq!(
        event.source,
        labby_runtime::catalog_notify::SOURCE_MCP_CALL_MCP_APP
    );
    assert!(
        notify_rx.try_recv().is_err(),
        "a UI-only toggle should emit exactly one catalog event"
    );

    let persisted = load_gateway_config(&path).expect("load persisted config");
    assert!(persisted.code_mode.mcp_ui_enabled);

    let restarted = GatewayManager::new(path, GatewayRuntimeHandle::default());
    restarted.seed_config_unchecked_for_tests(persisted).await;
    assert!(restarted.code_mode_app_state().is_enabled());
}

#[tokio::test]
async fn mcp_app_visibility_setting_persists_notifies_and_skips_pool_rebuild() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let runtime = GatewayRuntimeHandle::default();
    let mut manager = GatewayManager::new(path.clone(), runtime.clone());
    let (notify_tx, mut notify_rx) = tokio::sync::mpsc::unbounded_channel();
    manager.set_notifier(crate::gateway::types::CatalogChangeNotifier::new(notify_tx));
    let mut initial = GatewayConfig::default();
    initial.code_mode.mcp_ui_enabled = true;
    initial.mcp_apps.manager = true;
    initial.mcp_apps.skill_library = true;
    initial.mcp_apps.gateway_status = true;
    initial.mcp_apps.server_logs = true;
    initial.mcp_apps.add_server = true;
    initial.mcp_apps.settings = true;
    std::fs::write(
        &path,
        toml::to_string(&initial).expect("serialize initial config"),
    )
    .expect("persist explicit enabled app visibility");
    manager.seed_config_unchecked_for_tests(initial).await;
    assert!(runtime.current_pool().await.is_none());

    let updated = manager
        .set_mcp_app_visibility(
            "all",
            false,
            Some(labby_runtime::catalog_notify::SOURCE_MCP_CALL_MCP_APP),
        )
        .await
        .expect("persist MCP App visibility");

    assert!(!updated.mcp_apps.manager);
    assert!(!updated.code_mode.mcp_ui_enabled);
    assert!(!updated.mcp_apps.skill_library);
    assert!(!updated.mcp_apps.gateway_status);
    assert!(!updated.mcp_apps.server_logs);
    assert!(!updated.mcp_apps.add_server);
    assert!(!updated.mcp_apps.settings);
    assert!(!manager.code_mode_app_state().is_enabled());
    assert!(
        runtime.current_pool().await.is_none(),
        "app-only settings must not create or rebuild the upstream pool"
    );

    let event = tokio::time::timeout(Duration::from_secs(1), notify_rx.recv())
        .await
        .expect("MCP App catalog notification timed out")
        .expect("MCP App catalog notification channel closed");
    assert!(event.diff.tools_changed);
    assert!(event.diff.resources_changed);
    assert!(!event.diff.prompts_changed);
    assert_eq!(
        event.source,
        labby_runtime::catalog_notify::SOURCE_MCP_CALL_MCP_APP
    );
    assert!(
        notify_rx.try_recv().is_err(),
        "a bulk visibility change should emit exactly one catalog event"
    );

    let persisted = load_gateway_config(&path).expect("load persisted config");
    assert!(!persisted.mcp_apps.manager);
    assert!(!persisted.code_mode.mcp_ui_enabled);
    assert!(!persisted.mcp_apps.skill_library);
    assert!(!persisted.mcp_apps.gateway_status);
    assert!(!persisted.mcp_apps.server_logs);
    assert!(!persisted.mcp_apps.add_server);
    assert!(!persisted.mcp_apps.settings);

    let restarted = GatewayManager::new(path, GatewayRuntimeHandle::default());
    restarted.seed_config_unchecked_for_tests(persisted).await;
    assert!(!restarted.code_mode_app_state().is_enabled());
    let restarted_apps = restarted.mcp_apps_config().await;
    assert!(!restarted_apps.manager);
    assert!(!restarted_apps.skill_library);
    assert!(!restarted_apps.gateway_status);
    assert!(!restarted_apps.server_logs);
    assert!(!restarted_apps.add_server);
    assert!(!restarted_apps.settings);
}

#[tokio::test]
async fn code_mode_runtime_change_notifies_from_the_previous_regime() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let runtime = GatewayRuntimeHandle::default();
    let mut manager = GatewayManager::new(path, runtime.clone());
    let (notify_tx, mut notify_rx) = tokio::sync::mpsc::unbounded_channel();
    manager.set_notifier(crate::gateway::types::CatalogChangeNotifier::new(notify_tx));
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            // The mutation must change the runtime regime to exercise reconciliation.
            code_mode: CodeModeConfig {
                enabled: false,
                ..CodeModeConfig::default()
            },
            ..GatewayConfig::default()
        })
        .await;

    let updated = manager
        .set_code_mode_config(
            CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            None,
            None,
        )
        .await
        .expect("enable Code Mode");

    assert!(updated.enabled);
    assert!(runtime.current_pool().await.is_some());
    let event = tokio::time::timeout(Duration::from_secs(1), notify_rx.recv())
        .await
        .expect("Code Mode regime catalog notification timed out")
        .expect("Code Mode regime catalog notification channel closed");
    assert!(event.diff.tools_changed);
    assert_eq!(
        event.source,
        labby_runtime::catalog_notify::SOURCE_GATEWAY_RELOAD_FULL
    );
}

// Store-seam env persistence guard (rewritten in the gateway extraction).
//
// The host-owned service-client cache + `refresh_count()` instrumentation moved
// out of `labby-gateway` into `lab`'s `LabConfigStore`, so the manager no longer
// exposes `with_service_clients`. The credential-write half of that contract is
// now owned by the `GatewayConfigStore` seam: env vars are persisted through
// `store.persist_*`, exercised here against the default `FsGatewayConfigStore`
// (injected via `with_env_path`). This asserts a real env-credential write lands
// in the backing `.env` file through the store seam.
#[tokio::test]
async fn bearer_token_credential_write_persists_through_store_seam() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let env_path = dir.path().join(".env");
    let manager =
        GatewayManager::new(path, GatewayRuntimeHandle::default()).with_env_path(env_path.clone());

    manager
        .add(
            fixture_stdio_upstream("gateway-alpha"),
            Some("gateway_alpha-token".to_string()),
            None,
            None,
        )
        .await
        .expect("add gateway with bearer token");

    let values = read_env_values(&env_path).expect("read env values written via store seam");
    assert_eq!(
        values
            .get("LABBY_GW_GATEWAY_ALPHA_AUTH_HEADER")
            .map(String::as_str),
        Some("Bearer gateway_alpha-token"),
        "bearer credential must be persisted to the .env file through the store seam"
    );
}

async fn patch_observes_latest_loadout_after_waiting_for_writer(staged: bool) {
    use crate::gateway::params::GatewayLoadoutPatch;
    use labby_runtime::gateway_config::{
        GatewayLoadoutConfig, ProtectedGatewaySubsetTarget, ProtectedMcpRouteTarget,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut initial = GatewayConfig {
        loadouts: vec![GatewayLoadoutConfig {
            name: "ops".into(),
            expose_skills: false,
            ..Default::default()
        }],
        ..Default::default()
    };
    if staged {
        let mut route = fixture_protected_route("ops-route");
        route.backend_url.clear();
        route.target = Some(ProtectedMcpRouteTarget::GatewaySubset(
            ProtectedGatewaySubsetTarget {
                loadout: Some("ops".into()),
                ..Default::default()
            },
        ));
        initial.protected_mcp_routes.push(route);
    }
    crate::gateway::config::write_gateway_config(&path, &initial).unwrap();
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager.seed_config(initial.clone()).await;
    let writer = manager.acquire_config_mutation().await.unwrap();
    let waiting =
        crate::gateway::manager::config_transaction::test_gates::next_mutation_wait(&path);
    let requester = manager.clone();
    let request = tokio::spawn(async move {
        let patch: GatewayLoadoutPatch =
            serde_json::from_value(serde_json::json!({"expose_tools": false})).unwrap();
        if staged {
            requester
                .loadout_stage_patch("ops", patch)
                .await
                .map(|_| ())
        } else {
            requester.loadout_patch("ops", patch).await.map(|_| ())
        }
    });
    tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("patch reaches writer lease")
        .unwrap();
    let mut latest = initial;
    latest.loadouts[0].expose_resources = false;
    crate::gateway::config::write_gateway_config(&path, &latest).unwrap();
    drop(writer);
    request.await.unwrap().unwrap();
    let desired = manager.loadout_get("ops").await.unwrap();
    assert!(!desired.expose_tools, "requested patch persists");
    assert!(
        !desired.expose_resources,
        "independent writer patch must survive"
    );
}

#[tokio::test]
async fn hot_loadout_patch_merges_after_writer_lease() {
    patch_observes_latest_loadout_after_waiting_for_writer(false).await;
}
#[tokio::test]
async fn staged_loadout_patch_merges_after_writer_lease() {
    patch_observes_latest_loadout_after_waiting_for_writer(true).await;
}

#[tokio::test]
async fn loadout_patch_clears_the_description_with_null_and_keeps_an_omitted_one() {
    use labby_runtime::gateway_config::GatewayLoadoutConfig;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let cfg = GatewayConfig {
        loadouts: vec![GatewayLoadoutConfig {
            name: "ops".into(),
            description: Some("old".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    crate::gateway::config::write_gateway_config(&path, &cfg).unwrap();
    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());
    manager.seed_config(cfg).await;
    for (patch, expected) in [
        (serde_json::json!({"expose_tools": false}), Some("old")),
        (serde_json::json!({"description": null}), None),
    ] {
        manager
            .loadout_patch("ops", serde_json::from_value(patch.clone()).unwrap())
            .await
            .unwrap();
        let saved = manager.loadout_get("ops").await.unwrap();
        assert_eq!(saved.description.as_deref(), expected, "{patch}");
    }
}

struct FailBearerReconcileStore {
    inner: crate::gateway::config_store::FsGatewayConfigStore,
    path: PathBuf,
    fail_once: std::sync::atomic::AtomicBool,
}
impl GatewayConfigStore for FailBearerReconcileStore {
    fn public_urls(&self) -> ResolvedPublicUrls {
        self.inner.public_urls()
    }
    fn set_process_code_mode_enabled(&self, enabled: bool) {
        self.inner.set_process_code_mode_enabled(enabled);
    }
    fn env_path(&self) -> PathBuf {
        self.inner.env_path()
    }
    fn persist(&self, cfg: &GatewayConfig) -> Result<(), labby_runtime::error::ToolError> {
        self.inner.persist(cfg)?;
        if self.fail_once.swap(false, Ordering::SeqCst) {
            // A different writer changes an unrelated key after the credential
            // write. Compensation must restore one key, not an old whole file.
            use std::io::Write as _;
            std::fs::OpenOptions::new()
                .append(true)
                .open(self.inner.env_path())
                .unwrap()
                .write_all(b"UNRELATED_NEW=survives\n")
                .unwrap();
            std::fs::write(&self.path, "invalid config = [").unwrap();
        }
        Ok(())
    }
    fn persist_gateway_bearer_token<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
    ) -> StoreFuture<'a, Result<(), labby_runtime::error::ToolError>> {
        self.inner.persist_gateway_bearer_token(key, value)
    }
    fn restore_gateway_bearer_token<'a>(
        &'a self,
        key: &'a str,
        previous: Option<&'a str>,
    ) -> StoreFuture<'a, Result<(), labby_runtime::error::ToolError>> {
        self.inner.restore_gateway_bearer_token(key, previous)
    }
    fn persist_service_env<'a>(
        &'a self,
        service: &'a str,
        values: &'a BTreeMap<String, String>,
    ) -> StoreFuture<'a, Result<(), labby_runtime::error::ToolError>> {
        self.inner.persist_service_env(service, values)
    }
}
async fn failed_bearer_mutation_restores_one_key(previous_token: Option<&str>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut upstream = fixture_http_upstream("rollback-token");
    upstream.enabled = false;
    upstream.bearer_token_env = Some("ROLLBACK_FIXTURE_TOKEN".into());
    let initial = GatewayConfig {
        upstream: vec![upstream],
        ..Default::default()
    };
    crate::gateway::config::write_gateway_config(&path, &initial).unwrap();
    std::fs::write(
        dir.path().join(".env"),
        match previous_token {
            Some(value) => format!("UNRELATED=unchanged\nexport ROLLBACK_FIXTURE_TOKEN={}\nROLLBACK_FIXTURE_TOKEN=stale-duplicate\n", serde_json::to_string(value).unwrap()),
            None => "UNRELATED=unchanged\n".into(),
        },
    )
    .unwrap();
    let store = Arc::new(FailBearerReconcileStore {
        inner: crate::gateway::config_store::FsGatewayConfigStore::new(path.clone()),
        path: path.clone(),
        fail_once: std::sync::atomic::AtomicBool::new(true),
    });
    let manager = GatewayManager::with_store(path.clone(), GatewayRuntimeHandle::default(), store);
    manager.seed_config(initial.clone()).await;
    manager
        .update(
            "rollback-token",
            crate::gateway::params::GatewayUpdatePatch::default(),
            Some("replacement".into()),
            None,
            None,
        )
        .await
        .expect_err("forced reload error");
    let env = read_env_values(&dir.path().join(".env")).unwrap();
    assert_eq!(
        env.get("ROLLBACK_FIXTURE_TOKEN").map(String::as_str),
        previous_token,
        "failed config transaction must restore the previous credential key"
    );
    assert_eq!(env.get("UNRELATED").map(String::as_str), Some("unchanged"));
    assert_eq!(
        env.get("UNRELATED_NEW").map(String::as_str),
        Some("survives")
    );
    assert_eq!(
        serde_json::to_value(load_gateway_config(&path).unwrap().upstream).unwrap(),
        serde_json::to_value(&initial.upstream).unwrap()
    );
}
#[tokio::test]
async fn bearer_rollback_restores_existing_key_without_losing_unrelated_write() {
    failed_bearer_mutation_restores_one_key(Some("Bearer original")).await;
}
#[tokio::test]
async fn bearer_rollback_removes_new_key_without_losing_unrelated_write() {
    failed_bearer_mutation_restores_one_key(None).await;
}

#[tokio::test]
async fn token_only_update_detaches_preexisting_live_peer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut upstream = fixture_http_upstream("token-rotation");
    upstream.bearer_token_env = Some("TOKEN_ROTATION_FIXTURE_KEY".into());
    let initial = GatewayConfig {
        upstream: vec![upstream],
        ..Default::default()
    };
    crate::gateway::config::write_gateway_config(&path, &initial).unwrap();
    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());
    manager.seed_config(initial.clone()).await;
    let pool = Arc::new(manager.new_base_pool(
        initial.upstream_request_timeout(),
        initial.upstream_relay_timeout(),
        false,
    ));
    pool.seed_lazy_upstreams(&initial.upstream).await;
    pool.insert_live_tool_server_for_tests(
        "token-rotation",
        Arc::new(tokio::sync::RwLock::new(vec!["old-peer-tool".into()])),
    )
    .await;
    assert!(
        pool.refresh_tools_after_list_changed("token-rotation")
            .await
    );
    assert_eq!(
        pool.cached_upstream_summary("token-rotation")
            .await
            .unwrap()
            .discovered_tool_count,
        1
    );
    manager.runtime.swap(Some(pool.clone())).await;
    manager
        .update(
            "token-rotation",
            crate::gateway::params::GatewayUpdatePatch::default(),
            Some("replacement".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let current = manager.current_pool().await.unwrap();
    assert_eq!(
        current
            .cached_upstream_summary("token-rotation")
            .await
            .unwrap()
            .discovered_tool_count,
        0,
        "token-only rotation must detach the previously authenticated peer and its old catalog"
    );
    assert_eq!(
        serde_json::to_value(manager.current_config().await.upstream).unwrap(),
        serde_json::to_value(&initial.upstream).unwrap()
    );
    current.drain_for_swap("test.token_rotation").await;
}

#[tokio::test]
async fn atomic_route_validation_failure_preserves_private_oauth_spec() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let mut upstream = fixture_http_upstream("private-oauth");
    upstream.oauth = Some(UpstreamOauthConfig {
        mode: UpstreamOauthMode::AuthorizationCodePkce,
        registration: UpstreamOauthRegistration::Preregistered {
            client_id: "synthetic-private-client".into(),
            client_secret_env: Some("SYNTHETIC_CLIENT_SECRET".into()),
        },
        scopes: Some(vec!["synthetic.read".into()]),
        credential: Default::default(),
        additional_endpoint_origins: vec![],
        prefer_client_metadata_document: None,
    });
    let initial = GatewayConfig {
        upstream: vec![upstream],
        ..GatewayConfig::default()
    };
    crate::gateway::config::write_gateway_config(&path, &initial).expect("seed disk");
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager
        .seed_config_unchecked_for_tests(initial.clone())
        .await;
    let mut invalid_route = fixture_protected_route("invalid-route");
    invalid_route.public_path = "not-an-absolute-path".into();
    let error = crate::gateway::dispatch::dispatch_with_manager(
        &manager,
        "gateway.update",
        serde_json::json!({
            "name": "private-oauth", "patch": { "oauth": null },
            "protected_route": { "operation": "upsert", "route": invalid_route }
        }),
    )
    .await
    .expect_err("route validation must reject the entire save");
    assert_eq!(error.kind(), "invalid_param");
    for cfg in [
        load_gateway_config(&path).expect("durable"),
        manager.current_config().await,
    ] {
        assert_eq!(
            serde_json::to_value(cfg.upstream[0].oauth.as_ref()).unwrap(),
            serde_json::to_value(initial.upstream[0].oauth.as_ref()).unwrap()
        );
        assert_eq!(
            cfg.protected_mcp_routes,
            Vec::<ProtectedMcpRouteConfig>::new()
        );
    }
}

#[tokio::test]
async fn atomic_route_reconcile_failure_restores_private_oauth_and_route_state() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let mut upstream = fixture_http_upstream("private-oauth");
    upstream.oauth = Some(UpstreamOauthConfig {
        mode: UpstreamOauthMode::AuthorizationCodePkce,
        registration: UpstreamOauthRegistration::Preregistered {
            client_id: "synthetic-private-client".into(),
            client_secret_env: Some("SYNTHETIC_CLIENT_SECRET".into()),
        },
        scopes: Some(vec!["synthetic.read".into()]),
        credential: Default::default(),
        additional_endpoint_origins: vec![],
        prefer_client_metadata_document: None,
    });
    let initial = GatewayConfig {
        upstream: vec![upstream],
        ..GatewayConfig::default()
    };
    crate::gateway::config::write_gateway_config(&path, &initial).expect("seed disk");
    let store = Arc::new(FaultAfterPersistStore::new(path.clone()));
    let manager =
        GatewayManager::with_store(path.clone(), GatewayRuntimeHandle::default(), store.clone());
    manager
        .seed_config_unchecked_for_tests(initial.clone())
        .await;
    store.fail_next_reload();
    crate::gateway::dispatch::dispatch_with_manager(&manager, "gateway.update", serde_json::json!({
        "name": "private-oauth", "patch": { "oauth": null },
        "protected_route": { "operation": "upsert", "route": fixture_protected_route("new-route") }
    })).await.expect_err("reconcile failure must reject the entire save");
    for cfg in [
        load_gateway_config(&path).expect("durable"),
        manager.current_config().await,
    ] {
        assert_eq!(
            serde_json::to_value(cfg.upstream[0].oauth.as_ref()).unwrap(),
            serde_json::to_value(initial.upstream[0].oauth.as_ref()).unwrap()
        );
        assert_eq!(
            cfg.protected_mcp_routes,
            Vec::<ProtectedMcpRouteConfig>::new()
        );
    }
    assert!(
        manager
            .resolve_protected_route("mcp.example.com", "/syslog")
            .await
            .is_none()
    );
}

#[tokio::test]
async fn atomic_route_add_validation_failure_does_not_install_gateway_or_credential() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    crate::gateway::config::write_gateway_config(&path, &GatewayConfig::default())
        .expect("seed disk");
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    let mut route = fixture_protected_route("invalid-route");
    route.public_path = "/v1/reserved".into();
    crate::gateway::dispatch::dispatch_with_manager(
        &manager,
        "gateway.add",
        serde_json::json!({
            "spec": fixture_http_upstream("new-gateway"), "bearer_token_value": "synthetic-token",
            "protected_route": { "operation": "upsert", "route": route }
        }),
    )
    .await
    .expect_err("invalid route must precede credential persistence");
    assert!(
        load_gateway_config(&path)
            .expect("durable")
            .upstream
            .is_empty()
    );
    assert!(manager.current_config().await.upstream.is_empty());
    assert!(!path.with_file_name(".env").exists());
}

#[tokio::test]
async fn atomic_route_save_commits_rename_and_route_then_remove_without_disclosing_oauth() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let mut upstream = fixture_http_upstream("before");
    upstream.oauth = Some(UpstreamOauthConfig {
        registration: UpstreamOauthRegistration::Preregistered {
            client_id: "synthetic-private-client".into(),
            client_secret_env: None,
        },
        mode: UpstreamOauthMode::AuthorizationCodePkce,
        scopes: Some(vec!["synthetic.read".into()]),
        credential: Default::default(),
        additional_endpoint_origins: vec![],
        prefer_client_metadata_document: None,
    });
    let initial = GatewayConfig {
        upstream: vec![upstream],
        ..GatewayConfig::default()
    };
    crate::gateway::config::write_gateway_config(&path, &initial).expect("seed disk");
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager.seed_config_unchecked_for_tests(initial).await;
    let mut route = fixture_protected_route("published");
    route.upstream = Some("after".into());
    route.backend_url.clear();
    let saved = crate::gateway::dispatch::dispatch_with_manager(
        &manager,
        "gateway.update",
        serde_json::json!({
            "name": "before", "patch": { "name": "after" },
            "protected_route": { "operation": "upsert", "route": route }
        }),
    )
    .await
    .expect("atomic save");
    assert_eq!(saved["config"]["name"], "after");
    assert_eq!(saved["config"]["oauth_enabled"], true);
    assert!(saved["config"].get("oauth").is_none());
    assert!(!saved.to_string().contains("synthetic-private-client"));
    let durable = load_gateway_config(&path).expect("durable");
    assert_eq!(durable.upstream[0].name, "after");
    assert_eq!(
        durable.protected_mcp_routes[0].upstream.as_deref(),
        Some("after")
    );
    assert!(
        manager
            .resolve_protected_route("mcp.example.com", "/syslog")
            .await
            .is_some()
    );
    crate::gateway::dispatch::dispatch_with_manager(
        &manager,
        "gateway.update",
        serde_json::json!({
            "name": "after", "patch": { "oauth": null },
            "protected_route": { "operation": "remove", "name": "published" }
        }),
    )
    .await
    .expect("atomic remove route and clear OAuth");
    let durable = load_gateway_config(&path).expect("durable");
    assert!(durable.upstream[0].oauth.is_none());
    assert_eq!(
        durable.protected_mcp_routes,
        Vec::<ProtectedMcpRouteConfig>::new()
    );
    assert!(
        manager
            .resolve_protected_route("mcp.example.com", "/syslog")
            .await
            .is_none()
    );
}

#[tokio::test]
async fn atomic_route_save_rejects_team_qualified_routes_before_gateway_write() {
    for (existing_name, replacement_name) in [
        (None, "team:alpha:route"),
        (None, " team:alpha:route "),
        (Some("installation-route"), " team:alpha:renamed "),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let initial = GatewayConfig {
            upstream: vec![fixture_http_upstream("installation")],
            protected_mcp_routes: vec![fixture_protected_route("installation-route")],
            ..GatewayConfig::default()
        };
        crate::gateway::config::write_gateway_config(&path, &initial).expect("seed disk");
        let initial = load_gateway_config(&path).expect("canonical seed");
        let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
        manager
            .seed_config_unchecked_for_tests(initial.clone())
            .await;
        let mut replacement = fixture_protected_route(replacement_name);
        replacement.public_path = "/team-attempt".into();
        crate::gateway::dispatch::dispatch_with_manager(&manager, "gateway.update", serde_json::json!({
            "name": "installation", "patch": { "display_name": "must-not-commit" },
            "protected_route": { "operation": "upsert", "name": existing_name, "route": replacement }
        })).await.expect_err("installation action must not bypass Team policy after route-name normalization");
        let persisted = load_gateway_config(&path).expect("durable");
        assert!(persisted.upstream[0].display_name.is_none());
        assert_eq!(persisted.protected_mcp_routes, initial.protected_mcp_routes);
        assert_eq!(
            manager.current_config().await.protected_mcp_routes,
            initial.protected_mcp_routes
        );
    }
}

#[tokio::test]
async fn reload_publishes_kernel_budgets_only_for_an_accepted_config() {
    // Each process owns these environment/config fallbacks. Isolate the
    // production reload from other gateway managers in a parallel test run.
    const CHILD: &str = "LABBY_TEST_GATEWAY_KERNEL_BUDGET_RELOAD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "gateway::manager::tests::config_ops::reload_publishes_kernel_budgets_only_for_an_accepted_config"])
            .env(CHILD, "1")
            .env_remove("LABBY_CODE_MODE_MAX_CALLS_PER_RUN")
            .env_remove("LABBY_CODE_MODE_ARTIFACT_MAX_STORE_MIB")
            .output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    let mut config = GatewayConfig::default();
    for value in [3, 7] {
        config.code_mode.max_calls_per_run = Some(value);
        config.code_mode.artifact_max_store_mib = Some(value);
        crate::gateway::config::write_gateway_config(&path, &config).unwrap();
        manager.reload_with_origin(None, None).await.unwrap();
        let limits = labby_codemode::effective_storage_limits();
        assert_eq!(limits["max_calls_per_run"], value);
        assert_eq!(limits["artifact_max_store_bytes"], value * 1024 * 1024);
    }
    std::fs::write(&path, "[code_mode").unwrap();
    assert!(manager.reload_with_origin(None, None).await.is_err());
    assert_eq!(
        labby_codemode::effective_storage_limits()["max_calls_per_run"],
        7
    );
}

/// What clients see follows the allowlists at once, so they must be told, also
/// where Code Mode hides the tools from the main route.
#[tokio::test]
async fn an_exposure_edit_announces_the_lists_it_changes() {
    use crate::gateway::params::GatewayUpdatePatch;

    let hide = || Some(Some(vec!["nothing".to_string()]));
    let patch = GatewayUpdatePatch::default;
    let edits = [
        (
            "tools",
            GatewayUpdatePatch {
                expose_tools: hide(),
                ..patch()
            },
            (true, false, false),
        ),
        (
            "resources",
            GatewayUpdatePatch {
                expose_resources: hide(),
                ..patch()
            },
            (false, true, false),
        ),
        (
            "prompts",
            GatewayUpdatePatch {
                expose_prompts: hide(),
                ..patch()
            },
            (false, false, true),
        ),
        (
            "prompts switch",
            GatewayUpdatePatch {
                proxy_prompts: Some(true),
                ..patch()
            },
            (false, false, true),
        ),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let mut manager = GatewayManager::new(
        dir.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
    );
    manager
        .add(fixture_http_upstream("alpha"), None, None, None)
        .await
        .expect("add");
    let (notify_tx, mut notify_rx) = tokio::sync::mpsc::unbounded_channel();
    manager.set_notifier(crate::gateway::types::CatalogChangeNotifier::new(notify_tx));
    assert!(manager.code_mode_enabled().await);

    for (edit, patch, expected) in edits {
        manager
            .update("alpha", patch, None, None, None)
            .await
            .expect("update");
        let diff = notify_rx.try_recv().map(|event| event.diff);
        let told = diff.map(|diff| {
            (
                diff.tools_changed,
                diff.resources_changed,
                diff.prompts_changed,
            )
        });
        assert_eq!(told, Ok(expected), "{edit}");
    }
}

#[tokio::test]
async fn a_new_prompt_menu_is_announced_and_an_unchanged_one_is_not() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let write = |menu: &str| {
        std::fs::write(&path, format!("[gateway]\nprompt_menu = [{menu}]\n")).expect("config");
    };
    write("");
    let mut manager = GatewayManager::new(path.clone(), GatewayRuntimeHandle::default());
    manager
        .reload_with_origin(None, None)
        .await
        .expect("first load");
    let (notify_tx, mut notify_rx) = tokio::sync::mpsc::unbounded_channel();
    manager.set_notifier(crate::gateway::types::CatalogChangeNotifier::new(notify_tx));
    let pool = manager.current_pool().await.expect("pool");

    for (menu, announced) in [
        ("\"skill:review-pr\"", true),
        ("\"skill:review-pr\"", false),
        ("", true),
    ] {
        write(menu);
        manager
            .reload_with_origin(None, None)
            .await
            .expect("reload");
        let told = notify_rx
            .try_recv()
            .is_ok_and(|event| event.diff.prompts_changed);
        assert_eq!(told, announced, "{menu:?}");
        let now = manager.current_pool().await.expect("pool");
        assert!(Arc::ptr_eq(&pool, &now), "connections stay: {menu:?}");
    }
}

use super::*;

/// Accounts were set up here and their store is gone: that is not the
/// normal state of an installation that never enabled access control.
#[tokio::test]
async fn ready_reports_an_access_store_that_went_missing() {
    let directory = crate::access::test_support::secure_tempdir();
    let path = directory.path().canonicalize().unwrap().join("access.db");
    let owner = || {
        let identity = labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            "static-bearer:primary",
        )
        .unwrap();
        crate::access::BootstrapOwnerInput::new(identity, "Local", "Default").unwrap()
    };
    let start = || async { Arc::new(crate::access::AccessRuntime::initialize(path.clone()).await) };
    let ready_with = |runtime: &Arc<crate::access::AccessRuntime>| {
        ready_body(ready_state_without_stash().with_access_runtime(Arc::clone(runtime)))
    };

    // Any number of starts without accounts stays plain ready.
    for _ in 0..2 {
        assert_eq!(ready_with(&start().await).await.1["status"], "ready");
    }
    let runtime = start().await;
    runtime.bootstrap_owner(owner()).await.unwrap();
    assert_eq!(ready_with(&runtime).await.1["status"], "ready");
    drop(runtime);
    for suffix in ["", "-wal", "-shm"] {
        drop(std::fs::remove_file(format!("{}{suffix}", path.display())));
    }

    let runtime = start().await;
    let (status, body) = ready_with(&runtime).await;
    assert_eq!(status, StatusCode::OK, "degraded keeps serving");
    assert_eq!(
        body,
        serde_json::json!({"status": "degraded", "degraded": ["access_setup_pending"]})
    );
    assert!(!path.exists(), "a start must not create the store");

    // Setting up accounts again ends the state without a restart.
    runtime.bootstrap_owner(owner()).await.unwrap();
    assert_eq!(ready_with(&runtime).await.1["status"], "ready");
}

#[tokio::test]
async fn ready_reports_an_enabled_blocked_stash_as_degraded() {
    // The static registry lets every host exercise the enabled-service
    // contract; production omits Stash on unsupported platforms. The
    // default runtime is blocked.
    for recorded_at_startup in [false, true] {
        let health = Arc::new(crate::runtime_health::SubsystemHealth::default());
        if recorded_at_startup {
            health.record_degraded(
                crate::runtime_health::FILE_STASH_UNAVAILABLE,
                "blocked".into(),
            );
        }
        let state = AppState::from_registry(crate::registry::build_docs_registry())
            .with_subsystem_health(health);
        assert!(state.registry.service("stash").is_some());
        let (status, body) = ready_body(state).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["status"], "degraded");
        assert_eq!(
            body["degraded"],
            serde_json::json!(["file_stash_unavailable", "access_blocked"])
        );
    }
}

#[tokio::test]
async fn ready_ignores_a_blocked_stash_that_is_not_enabled() {
    let (_, body) = ready_body(ready_state_without_stash()).await;
    assert_eq!(body["degraded"], serde_json::json!(["access_blocked"]));
}

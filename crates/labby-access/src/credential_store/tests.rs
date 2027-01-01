use labby_auth::{Authenticator, VerifiedIdentity};

use super::*;

async fn store() -> (tempfile::TempDir, AccessStore) {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let store = AccessStore::open(directory.path().canonicalize().unwrap().join("access.db"))
        .await
        .unwrap();
    (directory, store)
}

fn activation() -> ActivateProofInput {
    ActivateProofInput {
        proof_id: "proof-1".into(),
        prepare_id: "prepare-1".into(),
        installation_id: "installation-1".into(),
        installation_generation: 1,
        proof_digest: [1; 32],
        manifest_digest: [2; 32],
        request_digest: [3; 32],
        idempotency_digest: [4; 32],
        credential_id: "credential-1".into(),
        credential_digest: [5; 32],
        proof_generation: 1,
        created_at: 10,
        expires_at: 100,
    }
}

fn consumption() -> ConsumeBootstrapInput {
    let identity = VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        "operator-1",
    )
    .unwrap();
    ConsumeBootstrapInput {
        proof_id: "proof-1".into(),
        proof_digest: [1; 32],
        request_digest: [3; 32],
        idempotency_digest: [4; 32],
        organization_name: "Local".into(),
        project_name: "Default".into(),
        canonical_issuer: "https://accounts.google.com".into(),
        subject: "operator-1".into(),
        identity_fingerprint: identity.safe_fingerprint(),
        loadout_id: "production".into(),
        loadout_generation: 1,
        catalog_generation: 1,
        loadout_policy_fingerprint: [6; 32],
        route_id: "root".into(),
        route_generation: 1,
        resource: "http://127.0.0.1/mcp".into(),
        audience: "http://127.0.0.1/mcp".into(),
        scopes_json: r#"["lab:read"]"#.into(),
        now: 20,
        credential_expires_at: 90,
    }
}

#[tokio::test]
async fn activation_and_consume_are_exactly_idempotent() {
    let (_directory, store) = store().await;
    assert_eq!(
        store.activate_bootstrap_proof(activation()).await.unwrap(),
        MutationOutcome::Created
    );
    assert_eq!(
        store.activate_bootstrap_proof(activation()).await.unwrap(),
        MutationOutcome::AlreadyApplied
    );
    assert_eq!(
        store.consume_bootstrap_proof(consumption()).await.unwrap(),
        MutationOutcome::Created
    );
    assert_eq!(
        store.consume_bootstrap_proof(consumption()).await.unwrap(),
        MutationOutcome::AlreadyApplied
    );
    assert!(
        store
            .introspect_project_credential("credential-1".into(), 1, 21)
            .await
            .unwrap()
            .is_some()
    );
}

/// AR-H3: a store seeded by proof consumption shares the reserved-row
/// writer with the browser path and passes integrity validation on reopen.
#[tokio::test]
async fn proof_seeded_store_reopens_with_valid_bootstrap_integrity() {
    let (directory, store) = store().await;
    store.activate_bootstrap_proof(activation()).await.unwrap();
    store.consume_bootstrap_proof(consumption()).await.unwrap();
    drop(store);

    let path = directory.path().canonicalize().unwrap().join("access.db");
    let reopened = AccessStore::open_existing_current(path).await.unwrap();
    assert_eq!(reopened.bootstrap_metadata_for_test().await.unwrap().0, 1);
}

/// SEC-L1: proof consumption uses the same guarded metadata CAS as the
/// browser path, so a store whose revision already moved cannot be seeded.
#[tokio::test]
async fn proof_consume_refuses_a_store_whose_revision_moved() {
    let (_directory, store) = store().await;
    store.activate_bootstrap_proof(activation()).await.unwrap();
    store
        .execute_test_statement("UPDATE access_metadata SET global_revision=5 WHERE singleton=1;")
        .await
        .unwrap();
    assert!(matches!(
        store.consume_bootstrap_proof(consumption()).await,
        Err(AccessStoreError::BootstrapConflict)
    ));
    assert_eq!(store.bootstrap_metadata_for_test().await.unwrap().0, 0);
}

#[tokio::test]
async fn concurrent_activation_has_one_commit_and_one_exact_replay() {
    let (_directory, store) = store().await;
    let (left, right) = tokio::join!(
        store.activate_bootstrap_proof(activation()),
        store.activate_bootstrap_proof(activation())
    );
    let outcomes = [left.unwrap(), right.unwrap()];
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == MutationOutcome::Created)
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == MutationOutcome::AlreadyApplied)
            .count(),
        1
    );
}

#[tokio::test]
async fn policy_epoch_is_restart_stable_and_never_reuses_an_a_b_a_epoch() {
    let (directory, store) = store().await;
    assert_eq!(
        store
            .reconcile_project_policy(PROJECT_ID.into(), [1; 32], 10)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .reconcile_project_policy(PROJECT_ID.into(), [1; 32], 11)
            .await
            .unwrap(),
        1
    );
    let path = directory.path().canonicalize().unwrap().join("access.db");
    drop(store);
    let reopened = AccessStore::open(path).await.unwrap();
    assert_eq!(
        reopened
            .reconcile_project_policy(PROJECT_ID.into(), [2; 32], 12)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        reopened
            .reconcile_project_policy(PROJECT_ID.into(), [1; 32], 13)
            .await
            .unwrap(),
        3
    );
}

#[tokio::test]
async fn wrong_proof_secret_never_burns_semantic_attempts_but_correct_secret_exhausts_at_eight() {
    let (_directory, store) = store().await;
    store.activate_bootstrap_proof(activation()).await.unwrap();
    assert!(matches!(
        store
            .record_bootstrap_semantic_failure("proof-1".into(), [9; 32], 20)
            .await,
        Err(AccessStoreError::NotAuthorized)
    ));
    for expected in 1..=8 {
        assert_eq!(
            store
                .record_bootstrap_semantic_failure("proof-1".into(), [1; 32], 20 + expected)
                .await
                .unwrap(),
            expected
        );
    }
    assert!(matches!(
        store
            .record_bootstrap_semantic_failure("proof-1".into(), [1; 32], 40)
            .await,
        Err(AccessStoreError::NotAuthorized)
    ));
}

#[tokio::test]
async fn admission_windows_and_redacted_events_are_durable_and_bounded() {
    let (directory, store) = store().await;
    assert!(
        store
            .admit_security_operation("proof_peer".into(), [7; 32], 10, 60, 2)
            .await
            .unwrap()
    );
    assert!(
        store
            .admit_security_operation("proof_peer".into(), [7; 32], 11, 60, 2)
            .await
            .unwrap()
    );
    assert!(
        !store
            .admit_security_operation("proof_peer".into(), [7; 32], 12, 60, 2)
            .await
            .unwrap()
    );
    store
        .record_security_event(
            "proof".into(),
            "deny".into(),
            "rate_limited".into(),
            [8; 32],
            Some([7; 32]),
            12,
        )
        .await
        .unwrap();
    let path = directory.path().canonicalize().unwrap().join("access.db");
    drop(store);
    let reopened = AccessStore::open(path).await.unwrap();
    assert!(
        !reopened
            .admit_security_operation("proof_peer".into(), [7; 32], 13, 60, 2)
            .await
            .unwrap()
    );
    let event:(String,String,i64)=reopened.with_connection(|connection| connection.query_row("SELECT decision,reason_code,length(target_fingerprint) FROM access_security_events",[],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).map_err(map_sqlite_error)).await.unwrap();
    assert_eq!(event, ("deny".into(), "rate_limited".into(), 32));
}

#[tokio::test]
async fn allow_floods_cannot_evict_denial_evidence_and_both_stay_bounded() {
    let (_directory, store) = store().await;
    store
            .with_connection(|connection| {
                connection
                    .execute_batch(
                        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<4096)
                         INSERT INTO access_security_events(event_id,occurred_at,event_kind,decision,reason_code,target_fingerprint,peer_fingerprint,metadata_json)
                         SELECT printf('deny-%05d',x),x,'credential_verify','deny','credential_denied',zeroblob(32),NULL,'{}' FROM n;
                         WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<4096)
                         INSERT INTO access_security_events(event_id,occurred_at,event_kind,decision,reason_code,target_fingerprint,peer_fingerprint,metadata_json)
                         SELECT printf('allow-%05d',x),10000+x,'credential_verify','allow','verified',zeroblob(32),NULL,'{}' FROM n;",
                    )
                    .map_err(map_sqlite_error)
            })
            .await
            .unwrap();
    let counts = |store: AccessStore| async move {
        store
                .with_connection(|connection| {
                    connection
                        .query_row(
                            "SELECT (SELECT count(*) FROM access_security_events WHERE decision='allow'),
                                    (SELECT count(*) FROM access_security_events WHERE decision='deny'),
                                    (SELECT count(*) FROM access_security_events WHERE event_id='deny-00001')",
                            [],
                            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)),
                        )
                        .map_err(map_sqlite_error)
                })
                .await
                .unwrap()
    };
    // A flood of newer allow events rotates only the allow budget.
    for offset in 0..8 {
        store
            .record_security_event(
                "credential_verify".into(),
                "allow".into(),
                "verified".into(),
                [1; 32],
                None,
                20_000 + offset,
            )
            .await
            .unwrap();
    }
    assert_eq!(
        counts(store.clone()).await,
        (
            SECURITY_EVENT_ALLOW_RETENTION,
            SECURITY_EVENT_DENY_RETENTION,
            1
        ),
        "allow events must not evict the oldest denial"
    );
    // Denials remain bounded by their own budget.
    store
        .record_security_event(
            "credential_verify".into(),
            "deny".into(),
            "rate_limited".into(),
            [2; 32],
            None,
            30_000,
        )
        .await
        .unwrap();
    assert_eq!(
        counts(store).await,
        (
            SECURITY_EVENT_ALLOW_RETENTION,
            SECURITY_EVENT_DENY_RETENTION,
            0
        )
    );
}

#[tokio::test]
async fn issue_and_revoke_are_generation_bound_and_terminal() {
    let (_directory, store) = store().await;
    store.activate_bootstrap_proof(activation()).await.unwrap();
    store.consume_bootstrap_proof(consumption()).await.unwrap();
    let issue = IssueCredentialInput {
        actor_credential_id: "credential-1".into(),
        actor_credential_generation: 1,
        credential_id: "credential-2".into(),
        credential_digest: [7; 32],
        credential_generation: 1,
        scopes_json: r#"["lab:read"]"#.into(),
        issued_at: 30,
        expires_at: 80,
        idempotency_digest: [8; 32],
        request_digest: [9; 32],
    };
    assert_eq!(
        store.issue_project_credential(issue.clone()).await.unwrap(),
        MutationOutcome::Created
    );
    assert_eq!(
        store.issue_project_credential(issue).await.unwrap(),
        MutationOutcome::AlreadyApplied
    );
    assert_eq!(
        store
            .revoke_project_credential("credential-1".into(), 1, "credential-2".into(), 40,)
            .await
            .unwrap(),
        MutationOutcome::Created
    );
    assert!(
        store
            .introspect_project_credential("credential-2".into(), 1, 41)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn batch_tombstones_roll_back_together_and_retry_exactly() {
    let (_directory, store) = store().await;
    store.activate_bootstrap_proof(activation()).await.unwrap();
    store.consume_bootstrap_proof(consumption()).await.unwrap();
    store
            .with_connection(|connection| {
                connection
                    .execute_batch(
                        "CREATE TEMP TRIGGER fail_proof_tombstone BEFORE INSERT ON access_tombstones WHEN NEW.artifact_kind='proof' BEGIN SELECT RAISE(ABORT, 'injected proof failure'); END;",
                    )
                    .map_err(map_sqlite_error)
            })
            .await
            .unwrap();
    let artifacts = vec![
        ("credential".into(), "credential-1".into(), [5; 32], 1),
        ("proof".into(), "proof-1".into(), [3; 32], 1),
        ("prepare".into(), "prepare-1".into(), [8; 32], 1),
    ];
    assert!(
        store
            .tombstone_access_artifacts(
                "installation-1".into(),
                artifacts.clone(),
                "cleanup".into(),
                50,
            )
            .await
            .is_err()
    );
    let count: i64 = store
        .with_connection(|connection| {
            connection
                .query_row("SELECT count(*) FROM access_tombstones", [], |row| {
                    row.get(0)
                })
                .map_err(map_sqlite_error)
        })
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "a failed batch must not retain an early tombstone"
    );
    store
        .with_connection(|connection| {
            connection
                .execute_batch("DROP TRIGGER fail_proof_tombstone")
                .map_err(map_sqlite_error)
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .tombstone_access_artifacts(
                "installation-1".into(),
                artifacts.clone(),
                "cleanup".into(),
                50,
            )
            .await
            .unwrap(),
        MutationOutcome::Created
    );
    assert_eq!(
        store
            .tombstone_access_artifacts("installation-1".into(), artifacts, "cleanup".into(), 50,)
            .await
            .unwrap(),
        MutationOutcome::AlreadyApplied
    );
}

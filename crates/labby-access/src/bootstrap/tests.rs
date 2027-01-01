use labby_auth::{Authenticator, PrincipalLink, VerifiedIdentity};

use super::*;
use crate::store::AccessStore;

fn secure_tempdir() -> tempfile::TempDir {
    super::super::test_support::secure_tempdir()
}

fn input(identity: VerifiedIdentity) -> BootstrapOwnerInput {
    BootstrapOwnerInput::new(identity, "Local", "Default").unwrap()
}

#[test]
fn owner_names_are_normalized_and_validated_at_the_domain_boundary() {
    let identity =
        VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer:primary")
            .unwrap();
    let normalized =
        BootstrapOwnerInput::new(identity.clone(), " Local ", " Default ").expect("valid names");
    assert_eq!(normalized.organization_name, "Local");
    assert_eq!(normalized.project_name, "Default");
    assert!(matches!(
        BootstrapOwnerInput::new(identity.clone(), "", "Default"),
        Err(AccessStoreError::InvalidBootstrapInput)
    ));
    assert!(matches!(
        BootstrapOwnerInput::new(identity.clone(), "Local", "bad\nname"),
        Err(AccessStoreError::InvalidBootstrapInput)
    ));
    assert!(matches!(
        BootstrapOwnerInput::new(identity, "Local", "x".repeat(129)),
        Err(AccessStoreError::InvalidBootstrapInput)
    ));
}

#[tokio::test]
async fn bootstrap_is_atomic_and_idempotent() {
    let directory = secure_tempdir();
    let path = directory.path().join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    let owner = input(
        VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer:primary")
            .unwrap(),
    );

    assert_eq!(
        store.bootstrap_owner(owner.clone()).await.unwrap(),
        BootstrapOutcome::Created
    );
    assert_eq!(
        store.bootstrap_owner(owner).await.unwrap(),
        BootstrapOutcome::AlreadyApplied
    );
    drop(store);

    let reopened = AccessStore::open(path).await.unwrap();
    assert_eq!(
        reopened.bootstrap_counts_for_test().await.unwrap(),
        (1, 1, 1, 1, 1, 3)
    );
    assert_eq!(reopened.bootstrap_metadata_for_test().await.unwrap().0, 1);
}

/// AR-H3: a store seeded by the browser owner-bootstrap path passes
/// integrity validation on reopen. The proof path's counterpart lives in
/// `credential_store` tests next to its fixtures.
#[tokio::test]
async fn browser_seeded_store_reopens_with_valid_bootstrap_integrity() {
    let directory = secure_tempdir();
    let path = directory.path().join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    let owner = input(
        VerifiedIdentity::external(
            Authenticator::BrowserSession,
            "https://accounts.google.com",
            "operator-1",
        )
        .unwrap(),
    );
    store.bootstrap_owner(owner.clone()).await.unwrap();
    drop(store);

    let reopened = AccessStore::open_existing_current(path).await.unwrap();
    assert_eq!(reopened.bootstrap_metadata_for_test().await.unwrap().0, 1);
    assert_eq!(
        reopened.bootstrap_owner(owner).await.unwrap(),
        BootstrapOutcome::AlreadyApplied
    );
}

#[tokio::test]
async fn identity_or_configuration_drift_fails_closed() {
    let directory = secure_tempdir();
    let store = AccessStore::open(directory.path().join("access.db"))
        .await
        .unwrap();
    store
        .bootstrap_owner(input(
            VerifiedIdentity::local_credential(
                Authenticator::StaticBearer,
                "static-bearer:primary",
            )
            .unwrap(),
        ))
        .await
        .unwrap();

    let other = input(
        VerifiedIdentity::local_credential(Authenticator::UnixPeer, "unix-peer:uid=1000:gid=1000")
            .unwrap(),
    );
    assert!(matches!(
        store.bootstrap_owner(other).await,
        Err(AccessStoreError::BootstrapConflict)
    ));
    let renamed = BootstrapOwnerInput::new(
        VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer:primary")
            .unwrap(),
        "Renamed",
        "Default",
    )
    .unwrap();
    assert!(matches!(
        store.bootstrap_owner(renamed).await,
        Err(AccessStoreError::BootstrapConflict)
    ));
    assert_eq!(
        store.bootstrap_counts_for_test().await.unwrap(),
        (1, 1, 1, 1, 1, 3)
    );
}

#[tokio::test]
async fn external_identity_is_linked_by_canonical_issuer_and_subject() {
    let directory = secure_tempdir();
    let store = AccessStore::open(directory.path().join("access.db"))
        .await
        .unwrap();
    let identity = VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        "stable-provider-subject",
    )
    .unwrap();
    store.bootstrap_owner(input(identity)).await.unwrap();
    let linked: bool = store.with_connection(|connection| connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM principal_links WHERE link_kind='external' AND issuer='https://accounts.google.com' AND subject='stable-provider-subject' AND credential_id IS NULL)", [], |row| row.get(0)).map_err(crate::store::map_sqlite_error)).await.unwrap();
    assert!(linked);
}

#[tokio::test]
async fn persisted_enterprise_issuer_bootstrap_state_reopens() {
    let directory = secure_tempdir();
    let path = directory.path().join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    store
        .bootstrap_owner(input(
            VerifiedIdentity::local_credential(
                Authenticator::StaticBearer,
                "static-bearer:primary",
            )
            .unwrap(),
        ))
        .await
        .unwrap();
    let link = PrincipalLink::External {
        issuer: "https://login.enterprise.example/oidc".to_string(),
        subject: "enterprise-subject".to_string(),
    };
    let fingerprint = link.safe_fingerprint();
    store
            .with_connection(move |connection| {
                connection
                    .execute(
                        "UPDATE principal_links SET link_kind='external', issuer='https://login.enterprise.example/oidc', subject='enterprise-subject', credential_id=NULL WHERE link_id='bootstrap-owner-link'",
                        [],
                    )
                    .map_err(crate::store::map_sqlite_error)?;
                connection
                    .execute(
                        "UPDATE access_metadata SET bootstrap_identity_fingerprint=?1 WHERE singleton=1",
                        [&fingerprint],
                    )
                    .map_err(crate::store::map_sqlite_error)?;
                connection
                    .execute(
                        "UPDATE access_audit SET target_fingerprint=?1 WHERE event_id='bootstrap-owner-audit'",
                        [&fingerprint],
                    )
                    .map_err(crate::store::map_sqlite_error)?;
                Ok(())
            })
            .await
            .unwrap();
    drop(store);

    AccessStore::open(path).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn separate_stores_create_exactly_once_concurrently() {
    let directory = secure_tempdir();
    let path = directory.path().join("access.db");
    AccessStore::open(path.clone()).await.unwrap();
    let owner = input(
        VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer:primary")
            .unwrap(),
    );
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let path = path.clone();
        let owner = owner.clone();
        tasks.push(tokio::spawn(async move {
            AccessStore::open(path)
                .await
                .unwrap()
                .bootstrap_owner(owner)
                .await
                .unwrap()
        }));
    }
    let results = futures::future::join_all(tasks).await;
    assert!(results.iter().all(Result::is_ok));
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Ok(BootstrapOutcome::Created)))
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Ok(BootstrapOutcome::AlreadyApplied)))
            .count(),
        3
    );
}

#[tokio::test]
async fn partial_state_rolls_back_and_reopen_can_retry() {
    let directory = secure_tempdir();
    let path = directory.path().join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    store.execute_test_statement("CREATE TRIGGER fail_bootstrap BEFORE INSERT ON access_audit BEGIN SELECT RAISE(ABORT, 'forced'); END;").await.unwrap();
    assert!(
        store
            .bootstrap_owner(input(
                VerifiedIdentity::local_credential(
                    Authenticator::StaticBearer,
                    "static-bearer:primary"
                )
                .unwrap()
            ))
            .await
            .is_err()
    );
    drop(store);
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("DROP TRIGGER fail_bootstrap")
        .unwrap();
    drop(connection);
    let reopened = AccessStore::open(path).await.unwrap();
    assert_eq!(
        reopened.bootstrap_counts_for_test().await.unwrap(),
        (0, 0, 0, 0, 0, 0)
    );
    assert_eq!(
        reopened
            .bootstrap_owner(input(
                VerifiedIdentity::local_credential(
                    Authenticator::StaticBearer,
                    "static-bearer:primary"
                )
                .unwrap()
            ))
            .await
            .unwrap(),
        BootstrapOutcome::Created
    );
}

#[tokio::test]
async fn reopen_rejects_partial_bootstrap_state() {
    let directory = secure_tempdir();
    let path = directory.path().join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    store
        .bootstrap_owner(input(
            VerifiedIdentity::local_credential(
                Authenticator::StaticBearer,
                "static-bearer:primary",
            )
            .unwrap(),
        ))
        .await
        .unwrap();
    drop(store);
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "DELETE FROM authority_projection_outbox;
                 DELETE FROM access_audit;",
        )
        .unwrap();
    drop(connection);
    assert!(matches!(
        AccessStore::open(path).await,
        Err(AccessStoreError::IntegrityViolation {
            check: "bootstrap_state"
        })
    ));
}

#[tokio::test]
async fn reopen_rejects_reserved_link_substitution_even_when_fingerprints_are_unchanged() {
    let directory = secure_tempdir();
    let path = directory.path().join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    store
        .bootstrap_owner(input(
            VerifiedIdentity::local_credential(
                Authenticator::StaticBearer,
                "static-bearer:primary",
            )
            .unwrap(),
        ))
        .await
        .unwrap();
    drop(store);

    let connection = Connection::open(&path).unwrap();
    connection
            .execute(
                "UPDATE principal_links SET credential_id='static-bearer:substituted' WHERE link_id='bootstrap-owner-link'",
                [],
            )
            .unwrap();
    drop(connection);

    assert!(matches!(
        AccessStore::open(path).await,
        Err(AccessStoreError::IntegrityViolation {
            check: "bootstrap_state"
        })
    ));
}

#[tokio::test]
async fn unrelated_post_bootstrap_growth_reopens_and_remains_idempotent() {
    let directory = secure_tempdir();
    let path = directory.path().join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    let owner = input(
        VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer:primary")
            .unwrap(),
    );
    store.bootstrap_owner(owner.clone()).await.unwrap();
    store.execute_test_statement("INSERT INTO principals VALUES('extra-principal','bootstrap-local','user','active',NULL,1,1); INSERT INTO projects VALUES('extra-project','bootstrap-local','Extra','active',0,1,1); INSERT INTO project_memberships VALUES('extra-membership','bootstrap-local','extra-project','extra-principal','viewer','active','bootstrap-owner',1,1); INSERT INTO project_loadouts VALUES('bootstrap-local','extra-project','extra-loadout','bootstrap-owner',1,1); INSERT INTO access_audit VALUES('extra-audit',1,NULL,'bootstrap-owner','bootstrap-local','extra-project','extra.action','project','extra','allow','test',0,'{}');").await.unwrap();
    drop(store);
    let reopened = AccessStore::open(path).await.unwrap();
    assert_eq!(
        reopened.bootstrap_owner(owner).await.unwrap(),
        BootstrapOutcome::AlreadyApplied
    );
}

#[tokio::test]
async fn generation_zero_allows_unrelated_data_but_bootstrap_requires_pristine_store() {
    let directory = secure_tempdir();
    let path = directory.path().join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    store
        .execute_test_statement(
            "INSERT INTO organizations VALUES('existing-org','Existing','active',0,1,1);",
        )
        .await
        .unwrap();
    drop(store);
    let reopened = AccessStore::open(path).await.unwrap();
    let owner = input(
        VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer:primary")
            .unwrap(),
    );
    assert!(matches!(
        reopened.bootstrap_owner(owner).await,
        Err(AccessStoreError::BootstrapConflict)
    ));
}

#[path = "regressions.rs"]
mod regressions;

use super::*;

use labby_auth::{Authenticator, VerifiedIdentity};
use labby_primitives::access::{Capability, OwnerScope, TeamId};

#[test]
fn team_admission_preserves_denial_vs_store_failure() {
    assert_eq!(
        TeamMemberProvisionError::from(AccessStoreError::NotAuthorized),
        TeamMemberProvisionError::NotAuthorized
    );
    for error in [
        AccessStoreError::Locked,
        AccessStoreError::DiskFull,
        AccessStoreError::ReadOnly,
        AccessStoreError::Corrupt,
    ] {
        assert_eq!(
            TeamMemberProvisionError::from(error),
            TeamMemberProvisionError::Unavailable
        );
    }
}

fn secure_test_path(directory: &tempfile::TempDir) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    directory.path().join("access.db")
}

fn input() -> BootstrapOwnerInput {
    BootstrapOwnerInput::new(
        VerifiedIdentity::local_credential(
            Authenticator::StaticBearer,
            "static-bearer:runtime-test",
        )
        .unwrap(),
        "Local",
        "Default",
    )
    .unwrap()
}

#[tokio::test]
async fn credential_admission_waits_for_concurrent_writer_without_bypassing_limits() {
    let directory = super::super::test_support::secure_tempdir();
    let path = directory.path().join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    store.bootstrap_owner(input()).await.unwrap();
    drop(store);
    let runtime = AccessRuntime::initialize(path).await;
    let writer = runtime.acquire_bootstrap_writer().await.unwrap();
    let pending = runtime.admit_security_operation("credential_peer".into(), [7; 32], 100, 60, 1);
    let release = async {
        tokio::time::sleep(BOOTSTRAP_WRITER_DEADLINE * 2).await;
        drop(writer);
    };
    let (admitted, ()) = tokio::join!(pending, release);
    assert!(admitted.unwrap());
    assert!(
        !runtime
            .admit_security_operation("credential_peer".into(), [7; 32], 100, 60, 1)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn initialization_is_observational_for_missing_store() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap().join("access.db");

    let runtime = AccessRuntime::initialize(path.clone()).await;

    assert_eq!(
        runtime.status().await,
        AccessRuntimeStatus::SetupRequired(AccessSetupReason::Missing)
    );
    assert!(!path.exists());
}

#[tokio::test]
async fn current_but_unbootstrapped_store_requires_setup_without_mutation() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let store = AccessStore::open(path.clone()).await.unwrap();
    let before = store.metadata_for_test().await.unwrap();
    drop(store);

    let runtime = AccessRuntime::initialize(path.clone()).await;

    assert_eq!(
        runtime.status().await,
        AccessRuntimeStatus::SetupRequired(AccessSetupReason::Uninitialized)
    );
    let store = AccessStore::open(path).await.unwrap();
    assert_eq!(store.metadata_for_test().await.unwrap(), before);
}

/// AR-H2: the offer is classified exactly as `bootstrap_owner_owned`
/// branches, so it is `Available` only where bootstrap is accepted.
#[tokio::test]
async fn owner_bootstrap_offer_tracks_the_lifecycle_state() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let runtime = AccessRuntime::initialize(path.clone()).await;
    assert_eq!(
        runtime.owner_bootstrap_offer().await,
        OwnerBootstrapOffer::Available
    );
    assert!(!path.exists(), "observing the offer never creates a store");
    runtime
        .bootstrap_owner(
            BootstrapOwnerInput::new(
                VerifiedIdentity::local_credential(
                    Authenticator::StaticBearer,
                    "static-bearer:primary",
                )
                .unwrap(),
                "Local",
                "Default",
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        runtime.owner_bootstrap_offer().await,
        OwnerBootstrapOffer::AlreadyOwned
    );

    let prepared_directory = super::super::test_support::secure_tempdir();
    let prepared_path = secure_test_path(&prepared_directory);
    let store = AccessStore::open(prepared_path.clone()).await.unwrap();
    store
        .activate_bootstrap_proof(super::super::ActivateProofInput {
            proof_id: "proof".into(),
            prepare_id: "prepare".into(),
            installation_id: "installation".into(),
            installation_generation: 1,
            proof_digest: [1; 32],
            manifest_digest: [2; 32],
            request_digest: [3; 32],
            idempotency_digest: [4; 32],
            credential_id: "credential".into(),
            credential_digest: [5; 32],
            proof_generation: 1,
            created_at: 10,
            expires_at: i64::MAX,
        })
        .await
        .unwrap();
    drop(store);
    assert_eq!(
        AccessRuntime::initialize(prepared_path)
            .await
            .owner_bootstrap_offer()
            .await,
        OwnerBootstrapOffer::ProofPending
    );

    assert_eq!(
        AccessRuntime::blocked_unavailable()
            .owner_bootstrap_offer()
            .await,
        OwnerBootstrapOffer::NotLifecycleOwner
    );
    assert_eq!(
        AccessRuntime::blocked_for_test(AccessBlockedReason::Corrupt)
            .owner_bootstrap_offer()
            .await,
        OwnerBootstrapOffer::Blocked(AccessBlockedReason::Corrupt)
    );
}

#[tokio::test]
async fn prepared_store_is_consume_only_and_general_access_stays_denied() {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = directory.path().canonicalize().unwrap().join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    store
        .activate_bootstrap_proof(super::super::ActivateProofInput {
            proof_id: "proof".into(),
            prepare_id: "prepare".into(),
            installation_id: "installation".into(),
            installation_generation: 1,
            proof_digest: [1; 32],
            manifest_digest: [2; 32],
            request_digest: [3; 32],
            idempotency_digest: [4; 32],
            credential_id: "credential".into(),
            credential_digest: [5; 32],
            proof_generation: 1,
            created_at: 10,
            expires_at: 100,
        })
        .await
        .unwrap();
    drop(store);

    let runtime = AccessRuntime::initialize(path).await;
    // A pending proof is not an uninitialized store: both `labby setup`
    // and browser owner setup refuse it, so it carries its own reason.
    assert_eq!(
        runtime.status().await,
        AccessRuntimeStatus::SetupRequired(AccessSetupReason::ProofPending)
    );
    assert!(matches!(
        runtime.store().await,
        Err(AccessRuntimeError::SetupRequired(
            AccessSetupReason::ProofPending
        ))
    ));
    assert!(matches!(
        runtime.credential_reads().await,
        Err(AccessRuntimeError::SetupRequired(
            AccessSetupReason::ProofPending
        ))
    ));
}

#[tokio::test]
async fn canonical_v1_is_not_migrated_until_explicit_bootstrap() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch(super::super::migrations::V1_METADATA_SCHEMA)
        .unwrap();
    connection
        .execute_batch(super::super::migrations::DOMAIN_SCHEMA)
        .unwrap();
    connection
            .execute(
                "INSERT INTO access_metadata(singleton,schema_version,schema_fingerprint,global_revision,updated_at) VALUES(1,?1,?2,0,123)",
                rusqlite::params![
                    super::super::migrations::V1_SCHEMA_VERSION,
                    super::super::migrations::V1_SCHEMA_FINGERPRINT
                ],
            )
            .unwrap();
    connection
        .pragma_update(
            None,
            "application_id",
            super::super::migrations::APPLICATION_ID,
        )
        .unwrap();
    connection
        .pragma_update(
            None,
            "user_version",
            super::super::migrations::V1_SCHEMA_VERSION,
        )
        .unwrap();
    drop(connection);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    let runtime = AccessRuntime::initialize(path.clone()).await;
    assert_eq!(
        runtime.status().await,
        AccessRuntimeStatus::SetupRequired(AccessSetupReason::MigrationRequired {
            found: super::super::migrations::V1_SCHEMA_VERSION
        })
    );
    // Owner setup would be refused here, so it is not offered either.
    assert_eq!(
        runtime.owner_bootstrap_offer().await,
        OwnerBootstrapOffer::MigrationRequired
    );
    let connection = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        super::super::migrations::V1_SCHEMA_VERSION
    );
    drop(connection);

    // A legacy schema is never crossed implicitly, not even by bootstrap:
    // the operator must supply LABBY_ACCESS_MIGRATION_EVIDENCE first.
    assert!(runtime.bootstrap_owner(input()).await.is_err());
    let connection = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        super::super::migrations::V1_SCHEMA_VERSION
    );
}

#[tokio::test]
async fn explicit_bootstrap_promotes_runtime_and_restart_is_ready() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let runtime = AccessRuntime::initialize(path.clone()).await;

    assert_eq!(
        runtime.bootstrap_owner(input()).await.unwrap(),
        BootstrapOutcome::Created
    );
    assert_eq!(runtime.status().await, AccessRuntimeStatus::Ready);
    assert!(runtime.store().await.is_ok());

    let restarted = AccessRuntime::initialize(path).await;
    assert_eq!(restarted.status().await, AccessRuntimeStatus::Ready);
}

#[tokio::test]
async fn concurrent_bootstrap_is_serialized_and_idempotent() {
    let directory = super::super::test_support::secure_tempdir();
    let runtime = AccessRuntime::initialize(secure_test_path(&directory)).await;
    let first = runtime.clone();
    let second = runtime.clone();
    let (first, second) = tokio::join!(
        first.bootstrap_owner(input()),
        second.bootstrap_owner(input())
    );

    let mut outcomes = [first.unwrap(), second.unwrap()];
    outcomes.sort_by_key(|outcome| match outcome {
        BootstrapOutcome::Created => 0,
        BootstrapOutcome::AlreadyApplied => 1,
    });
    assert_eq!(
        outcomes,
        [BootstrapOutcome::Created, BootstrapOutcome::AlreadyApplied]
    );
    assert_eq!(runtime.status().await, AccessRuntimeStatus::Ready);
}

#[tokio::test]
async fn cancelling_request_does_not_cancel_lifecycle_promotion() {
    let directory = super::super::test_support::secure_tempdir();
    let runtime = AccessRuntime::initialize(secure_test_path(&directory)).await;
    let request_runtime = runtime.clone();
    let request = tokio::spawn(async move { request_runtime.bootstrap_owner(input()).await });
    tokio::task::yield_now().await;
    request.abort();

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if runtime.status().await == AccessRuntimeStatus::Ready {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(runtime.store().await.is_ok());
}

#[cfg(unix)]
#[tokio::test]
async fn insecure_store_is_typed_blocked_and_not_changed() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    std::fs::write(&path, []).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let runtime = AccessRuntime::initialize(path.clone()).await;

    assert_eq!(
        runtime.status().await,
        AccessRuntimeStatus::Blocked(AccessBlockedReason::Insecure)
    );
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o644
    );
}

#[tokio::test]
async fn corrupt_and_newer_stores_are_typed_blocked() {
    let corrupt_directory = super::super::test_support::secure_tempdir();
    let corrupt_path = secure_test_path(&corrupt_directory);
    std::fs::write(&corrupt_path, b"not sqlite").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&corrupt_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let corrupt = AccessRuntime::initialize(corrupt_path).await;
    assert_eq!(
        corrupt.status().await,
        AccessRuntimeStatus::Blocked(AccessBlockedReason::Corrupt)
    );

    let newer_directory = super::super::test_support::secure_tempdir();
    let newer_path = secure_test_path(&newer_directory);
    let connection = rusqlite::Connection::open(&newer_path).unwrap();
    connection
        .pragma_update(
            None,
            "user_version",
            super::super::migrations::SCHEMA_VERSION + 1,
        )
        .unwrap();
    drop(connection);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&newer_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let newer = AccessRuntime::initialize(newer_path).await;
    assert_eq!(
        newer.status().await,
        AccessRuntimeStatus::Blocked(AccessBlockedReason::NewerSchema)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn read_only_store_is_typed_blocked() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let store = AccessStore::open(path.clone()).await.unwrap();
    store.bootstrap_owner(input()).await.unwrap();
    drop(store);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();

    let runtime = AccessRuntime::initialize(path).await;
    assert_eq!(
        runtime.status().await,
        AccessRuntimeStatus::Blocked(AccessBlockedReason::ReadOnly)
    );
}

#[tokio::test]
async fn delete_journal_mode_is_rejected_as_corrupt() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let store = AccessStore::open(path.clone()).await.unwrap();
    store.bootstrap_owner(input()).await.unwrap();
    drop(store);
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .pragma_update(None, "journal_mode", "DELETE")
        .unwrap();
    drop(connection);

    let runtime = AccessRuntime::initialize(path).await;
    assert_eq!(
        runtime.status().await,
        AccessRuntimeStatus::Blocked(AccessBlockedReason::Corrupt)
    );
}

#[tokio::test]
async fn rollback_journal_is_typed_locked() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let store = AccessStore::open(path.clone()).await.unwrap();
    store.bootstrap_owner(input()).await.unwrap();
    drop(store);
    let journal = super::super::store::sidecar_path(&path, "-journal");
    std::fs::write(&journal, []).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&journal, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    let runtime = AccessRuntime::initialize(path).await;
    assert_eq!(
        runtime.status().await,
        AccessRuntimeStatus::Blocked(AccessBlockedReason::Locked)
    );
}

#[tokio::test]
async fn file_stash_resolution_distinguishes_unmapped_identity() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let store = AccessStore::open(path.clone()).await.unwrap();
    store.bootstrap_owner(input()).await.unwrap();
    drop(store);
    let runtime = AccessRuntime::initialize(path).await;
    let missing =
        VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer:not-mapped")
            .unwrap();
    assert!(matches!(
        runtime.resolve_file_stash_principal(missing).await,
        Err(FileStashPrincipalResolutionError::IdentityUnavailable)
    ));
}

#[tokio::test]
async fn file_stash_resolution_preserves_blocked_runtime_reason() {
    let runtime = AccessRuntime::blocked_unavailable();
    let identity =
        VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer:any")
            .unwrap();
    assert!(matches!(
        runtime.resolve_file_stash_principal(identity).await,
        Err(FileStashPrincipalResolutionError::Runtime(
            AccessRuntimeError::Blocked(AccessBlockedReason::Unavailable)
        ))
    ));
}

#[tokio::test]
async fn team_stash_rechecks_membership_while_an_open_handle_and_personal_scope_survive() {
    use crate::{AddTeamMemberInput, CreateTeamInput, TeamMembershipInput, TeamRole};
    use rusqlite::params;
    use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let runtime = AccessRuntime::initialize(path).await;
    let owner = VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        "owner",
    )
    .unwrap();
    runtime
        .bootstrap_owner(BootstrapOwnerInput::new(owner.clone(), "Local", "Default").unwrap())
        .await
        .unwrap();
    let store = runtime.store().await.unwrap();
    let member = VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        "member",
    )
    .unwrap();
    store
            .with_connection(|connection| {
                connection.execute(
                    "INSERT INTO principals(principal_id,organization_id,kind,status,display_name,created_at,updated_at) VALUES('member-principal','bootstrap-local','user','active',NULL,2,2)",
                    [],
                ).map_err(super::super::store::map_sqlite_error)?;
                connection.execute(
                    "INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES('member-link','member-principal','external','https://accounts.google.com',?1,NULL,'active',1,1,2,2)",
                    params!["member"],
                ).map_err(super::super::store::map_sqlite_error)?;
                Ok(())
            })
            .await
            .unwrap();
    store
        .create_team(CreateTeamInput::new(owner.clone(), "stash-team", "Stash Team").unwrap())
        .await
        .unwrap();
    store
        .add_team_member(
            AddTeamMemberInput::new(
                owner.clone(),
                "stash-team",
                "member-principal",
                TeamRole::Member,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let team = OwnerScope::Team(TeamId::new("stash-team").unwrap());
    let ceiling = crate::AuthorityCeiling::trusted_local();
    // Every member acts as the Team, so its files have one owner whoever
    // uploaded them.
    for identity in [&member, &owner] {
        let principal = runtime
            .resolve_file_stash_owner(
                identity.clone(),
                ceiling.clone(),
                team.clone(),
                "stash.list",
                Capability::ScopeRead,
                10,
            )
            .await
            .unwrap();
        assert_eq!(principal.as_str(), "team:stash-team");
    }
    assert!(
        runtime
            .resolve_file_stash_owner(
                member.clone(),
                ceiling.clone(),
                team.clone(),
                "stash.rename",
                Capability::ScopeManage,
                10
            )
            .await
            .is_err()
    );

    store
        .set_team_member_role(
            AddTeamMemberInput::new(
                owner.clone(),
                "stash-team",
                "member-principal",
                TeamRole::Admin,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let issued_at = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let admitted = runtime
        .authorize_file_stash_owner(
            member.clone(),
            ceiling.clone(),
            team.clone(),
            "stash.rename",
            Capability::ScopeManage,
            issued_at,
        )
        .await
        .unwrap();
    admitted.validate_before_commit().await.unwrap();

    let blob_path = directory.path().join("already-open");
    tokio::fs::write(&blob_path, b"finish me").await.unwrap();
    let mut already_open = tokio::fs::File::open(&blob_path).await.unwrap();
    store
        .remove_team_member(
            TeamMembershipInput::new(owner, "stash-team", "member-principal").unwrap(),
        )
        .await
        .unwrap();
    assert!(
        admitted.validate_before_commit().await.is_err(),
        "a retained Team Stash binding must observe revocation before commit"
    );
    assert!(
        runtime
            .resolve_file_stash_owner(
                member.clone(),
                ceiling,
                team,
                "stash.list",
                Capability::ScopeRead,
                12
            )
            .await
            .is_err()
    );
    let personal = runtime.resolve_file_stash_principal(member).await;
    assert!(
        personal.is_ok(),
        "team removal must not remove personal storage"
    );
    already_open.rewind().await.unwrap();
    let mut bytes = Vec::new();
    already_open.read_to_end(&mut bytes).await.unwrap();
    assert_eq!(bytes, b"finish me", "an admitted open may finish");
}

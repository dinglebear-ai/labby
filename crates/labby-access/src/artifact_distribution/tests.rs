use labby_auth::Authenticator;

use super::*;

fn durable_identity_json() -> String {
    let identity = VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        "artifact-owner",
    )
    .unwrap();
    serde_json::to_string(&crate::DurableIdentityReference::capture(&identity)).unwrap()
}

fn transferable() -> (ArtifactPublication, ArtifactLicenseState) {
    let publication = ArtifactPublication {
        state: PublicationState::Published,
        distribution: Distribution::Bytes,
        ..ArtifactPublication::default()
    };
    let license = ArtifactLicenseState {
        redistribution: Redistribution::Forkable,
        ..ArtifactLicenseState::default()
    };
    (publication, license)
}

fn open_ceiling() -> ArtifactDistributionCeiling {
    ArtifactDistributionCeiling {
        sync: true,
        follow: true,
        fork: true,
        export: true,
        reshare: true,
    }
}

fn all_grants() -> ArtifactDistributionGrants {
    ArtifactDistributionGrants {
        use_remote: true,
        sync: true,
        follow: true,
        fork: true,
        export: true,
        reshare: true,
    }
}

fn facts<'a>(
    publication: &'a ArtifactPublication,
    license: &'a ArtifactLicenseState,
) -> ArtifactTransferFacts<'a> {
    ArtifactTransferFacts {
        grants: all_grants(),
        publisher: open_ceiling(),
        assignment: Some(open_ceiling()),
        publication,
        license,
        destination: Some(ArtifactDestinationPolicy {
            active: true,
            pin: true,
            follow: true,
            fork: true,
            reshare: true,
        }),
    }
}

#[test]
fn artifact_permission_wire_names_are_frozen() {
    assert_eq!(
        ArtifactDistributionPermission::Use.as_wire(),
        "artifact.use"
    );
    assert_eq!(
        ArtifactDistributionPermission::Sync.as_wire(),
        "artifact.sync"
    );
    assert_eq!(
        ArtifactDistributionPermission::Follow.as_wire(),
        "artifact.follow"
    );
    assert_eq!(
        ArtifactDistributionPermission::Fork.as_wire(),
        "artifact.fork"
    );
    assert_eq!(
        ArtifactDistributionPermission::Export.as_wire(),
        "artifact.export"
    );
    assert_eq!(
        ArtifactDistributionPermission::Reshare.as_wire(),
        "artifact.reshare"
    );
}

#[test]
fn use_without_sync_only_allows_remote_use() {
    let (publication, license) = transferable();
    let mut input = facts(&publication, &license);
    input.grants = ArtifactDistributionGrants {
        use_remote: true,
        ..ArtifactDistributionGrants::default()
    };
    let options = evaluate_transfer_options(input);
    assert!(options.allows(ArtifactTransferMode::UseRemote));
    assert!(!options.allows(ArtifactTransferMode::Pin));
    assert!(!options.allows(ArtifactTransferMode::Follow));
    assert!(!options.allows(ArtifactTransferMode::Fork));
    assert!(!options.allows(ArtifactTransferMode::Export));
    assert!(!options.allows(ArtifactTransferMode::Reshare));
}

#[test]
fn sync_without_fork_never_creates_detached_fork() {
    let (publication, license) = transferable();
    let mut input = facts(&publication, &license);
    input.grants.fork = false;
    let options = evaluate_transfer_options(input);
    assert!(options.allows(ArtifactTransferMode::Pin));
    assert!(!options.allows(ArtifactTransferMode::Fork));
    assert_eq!(
        options.decision(ArtifactTransferMode::Fork).denied_by,
        Some(ArtifactTransferDenyReason::CallerPermission)
    );
}

#[test]
fn follow_requires_both_follow_and_sync_permission() {
    let (publication, license) = transferable();
    let mut input = facts(&publication, &license);
    input.grants.sync = false;
    let options = evaluate_transfer_options(input);
    assert!(!options.allows(ArtifactTransferMode::Follow));
    assert_eq!(
        options.decision(ArtifactTransferMode::Follow).denied_by,
        Some(ArtifactTransferDenyReason::CallerPermission)
    );
}

#[test]
fn absent_assignment_policy_fails_closed_for_byte_movement() {
    let (publication, license) = transferable();
    let mut input = facts(&publication, &license);
    input.assignment = None;
    let options = evaluate_transfer_options(input);
    assert!(options.allows(ArtifactTransferMode::UseRemote));
    for mode in [
        ArtifactTransferMode::Pin,
        ArtifactTransferMode::Follow,
        ArtifactTransferMode::Fork,
        ArtifactTransferMode::Export,
        ArtifactTransferMode::Reshare,
    ] {
        assert!(!options.allows(mode));
        assert_eq!(
            options.decision(mode).denied_by,
            Some(ArtifactTransferDenyReason::AssignmentPolicy)
        );
    }
}

#[test]
fn unknown_redistribution_blocks_all_byte_transfer() {
    let (publication, mut license) = transferable();
    license.redistribution = Redistribution::Unknown;
    let options = evaluate_transfer_options(facts(&publication, &license));
    for mode in [
        ArtifactTransferMode::Pin,
        ArtifactTransferMode::Follow,
        ArtifactTransferMode::Fork,
        ArtifactTransferMode::Export,
        ArtifactTransferMode::Reshare,
    ] {
        assert!(!options.allows(mode));
        assert_eq!(
            options.decision(mode).denied_by,
            Some(ArtifactTransferDenyReason::LicensePolicy)
        );
    }
}

#[test]
fn redistributable_is_not_implicitly_forkable() {
    let (publication, mut license) = transferable();
    license.redistribution = Redistribution::Redistributable;
    let options = evaluate_transfer_options(facts(&publication, &license));
    assert!(options.allows(ArtifactTransferMode::Pin));
    assert!(options.allows(ArtifactTransferMode::Export));
    assert!(!options.allows(ArtifactTransferMode::Fork));
    assert_eq!(
        options.decision(ArtifactTransferMode::Fork).denied_by,
        Some(ArtifactTransferDenyReason::LicensePolicy)
    );
}

#[test]
fn restricted_takedown_wins_over_every_other_allow() {
    let (publication, mut license) = transferable();
    license.takedown_state = TakedownState::Restricted;
    let options = evaluate_transfer_options(facts(&publication, &license));
    for mode in ArtifactTransferMode::ALL {
        assert!(!options.allows(mode));
        assert_eq!(
            options.decision(mode).denied_by,
            Some(ArtifactTransferDenyReason::Takedown)
        );
    }
}

#[test]
fn withdrawn_artifact_cannot_be_used_or_transferred() {
    let (mut publication, license) = transferable();
    publication.state = PublicationState::Withdrawn;
    let options = evaluate_transfer_options(facts(&publication, &license));
    for mode in ArtifactTransferMode::ALL {
        assert!(!options.allows(mode));
        assert_eq!(
            options.decision(mode).denied_by,
            Some(ArtifactTransferDenyReason::PublicationState)
        );
    }
}

#[test]
fn destination_capability_can_narrow_an_otherwise_allowed_transfer() {
    let (publication, license) = transferable();
    let mut input = facts(&publication, &license);
    input.destination = Some(ArtifactDestinationPolicy {
        active: true,
        pin: true,
        follow: false,
        fork: true,
        reshare: true,
    });
    let options = evaluate_transfer_options(input);
    assert!(options.allows(ArtifactTransferMode::Pin));
    assert!(!options.allows(ArtifactTransferMode::Follow));
    assert_eq!(
        options.decision(ArtifactTransferMode::Follow).denied_by,
        Some(ArtifactTransferDenyReason::DestinationPolicy)
    );
}

async fn bootstrapped_store() -> (tempfile::TempDir, AccessStore) {
    use labby_auth::{Authenticator, VerifiedIdentity};

    let directory = crate::test_support::secure_tempdir();
    let store = AccessStore::open(directory.path().join("access.db"))
        .await
        .unwrap();
    let identity = VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        "artifact-owner",
    )
    .unwrap();
    store
        .bootstrap_owner(crate::BootstrapOwnerInput::new(identity, "Local", "Default").unwrap())
        .await
        .unwrap();
    (directory, store)
}

fn personal_owner() -> OwnerScope {
    OwnerScope::Personal(PrincipalId::new("bootstrap-owner").unwrap())
}

fn external_identity(subject: &str) -> VerifiedIdentity {
    VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        subject,
    )
    .unwrap()
}

async fn install_distribution_role_fixture(store: &AccessStore) {
    store
            .execute_test_statement(
                "INSERT INTO principals VALUES('distribution-user','bootstrap-local','user','active','Distribution User',30,30);
                 INSERT INTO principal_links VALUES('distribution-user-link','distribution-user','external','https://accounts.google.com','distribution-user',NULL,'active',1,1,30,30);
                 INSERT INTO projects VALUES
                   ('distribution-admin','bootstrap-local','Distribution Admin','active',0,30,30),
                   ('distribution-member','bootstrap-local','Distribution Member','active',0,30,30),
                   ('distribution-viewer','bootstrap-local','Distribution Viewer','active',0,30,30);
                 INSERT INTO project_memberships VALUES
                   ('distribution-admin-membership','bootstrap-local','distribution-admin','distribution-user','admin','active','bootstrap-owner',30,30),
                   ('distribution-member-membership','bootstrap-local','distribution-member','distribution-user','member','active','bootstrap-owner',30,30),
                   ('distribution-viewer-membership','bootstrap-local','distribution-viewer','distribution-user','viewer','active','bootstrap-owner',30,30);
                 INSERT INTO project_loadouts VALUES
                   ('bootstrap-local','distribution-admin','production','bootstrap-owner',30,30),
                   ('bootstrap-local','distribution-member','production','bootstrap-owner',30,30),
                   ('bootstrap-local','distribution-viewer','production','bootstrap-owner',30,30);",
            )
            .await
            .unwrap();
}

#[tokio::test]
async fn distribution_grants_are_derived_from_current_project_authority() {
    let (_directory, store) = bootstrapped_store().await;
    install_distribution_role_fixture(&store).await;
    let identity = external_identity("distribution-user");

    let admin = store
        .artifact_distribution_authority(identity.clone(), "distribution-admin".into(), None)
        .await
        .unwrap();
    assert_eq!(
        admin.grants,
        ArtifactDistributionGrants {
            use_remote: true,
            sync: true,
            follow: true,
            fork: true,
            export: false,
            reshare: false,
        }
    );

    let member = store
        .artifact_distribution_authority(identity.clone(), "distribution-member".into(), None)
        .await
        .unwrap();
    assert_eq!(
        member.grants,
        ArtifactDistributionGrants {
            use_remote: true,
            ..ArtifactDistributionGrants::default()
        }
    );

    let viewer = store
        .artifact_distribution_authority(identity.clone(), "distribution-viewer".into(), None)
        .await
        .unwrap();
    assert_eq!(viewer.grants, ArtifactDistributionGrants::default());

    assert!(matches!(
        store
            .artifact_distribution_authority(
                identity,
                "distribution-admin".into(),
                Some("not-my-team".into()),
            )
            .await,
        Err(AccessStoreError::NotAuthorized)
    ));
}

async fn install_source_policy(store: &AccessStore) {
    store
        .put_artifact_source_policy(ArtifactSourcePolicyRecord {
            provider_authority: "depot".into(),
            artifact_id: "artifact-a".into(),
            source_scope: personal_owner(),
            policy_epoch: 1,
            ceiling: open_ceiling(),
            updated_at: 11,
        })
        .await
        .unwrap();
}

async fn current_policy_epoch(store: &AccessStore) -> u64 {
    store
        .artifact_distribution_authority(
            external_identity("artifact-owner"),
            "bootstrap-default".into(),
            None,
        )
        .await
        .unwrap()
        .global_revision
}

async fn install_assignment(store: &AccessStore) {
    store
        .put_artifact_assignment_distribution(ArtifactAssignmentDistributionRecord {
            assignment_id: "assignment-a".into(),
            provider_authority: "depot".into(),
            artifact_id: "artifact-a".into(),
            source_scope: personal_owner(),
            policy_epoch: 1,
            ceiling: open_ceiling(),
            active: true,
            created_at: 12,
            updated_at: 12,
        })
        .await
        .unwrap();
}

fn stage_input(
    mirror_id: &str,
    operation_id: &str,
    mode: ManagedArtifactMirrorMode,
    policy_epoch: u64,
) -> StageManagedArtifactMirror {
    StageManagedArtifactMirror {
        mirror_id: mirror_id.into(),
        operation_id: operation_id.into(),
        owner_principal_id: "bootstrap-owner".into(),
        identity_ref_json: durable_identity_json(),
        authorization_project_id: "bootstrap-default".into(),
        authorization_team_id: None,
        destination_id: None,
        source_provider_authority: "depot".into(),
        source_assignment_id: "assignment-a".into(),
        source_scope: personal_owner(),
        source_artifact_id: "artifact-a".into(),
        source_revision_id: "revision-a".into(),
        local_artifact_id: "artifact-a".into(),
        mode,
        last_authorized_policy_epoch: policy_epoch,
        now: 20,
    }
}

/// A store with `count` followed mirrors that are due for a check, all of
/// one assignment that has since been revoked.
pub async fn revoked_mirrors(count: usize) -> (tempfile::TempDir, AccessStore) {
    let (directory, store) = bootstrapped_store().await;
    install_source_policy(&store).await;
    install_assignment(&store).await;
    let policy_epoch = current_policy_epoch(&store).await;
    for index in 0..count {
        let id = format!("mirror-{index:03}");
        let operation = format!("operation-{index:03}");
        store
            .stage_managed_artifact_mirror(stage_input(
                &id,
                &operation,
                ManagedArtifactMirrorMode::Pinned,
                policy_epoch,
            ))
            .await
            .unwrap();
        store
            .mark_managed_artifact_mirror_committing(id, operation, 21)
            .await
            .unwrap();
    }
    store.execute_test_statement("UPDATE artifact_assignment_distributions SET status='revoked' WHERE assignment_id='assignment-a'").await.unwrap();
    (directory, store)
}

#[tokio::test]
async fn persisted_transfer_policy_defaults_assignment_distribution_to_deny() {
    let (_directory, store) = bootstrapped_store().await;
    install_source_policy(&store).await;
    let (publication, license) = transferable();

    let before = store
        .artifact_transfer_options(
            "depot".into(),
            "artifact-a".into(),
            Some("assignment-a".into()),
            all_grants(),
            publication.clone(),
            license.clone(),
            Some(ArtifactDestinationPolicy::local_personal()),
        )
        .await
        .unwrap();
    assert!(!before.allows(ArtifactTransferMode::Pin));
    assert_eq!(
        before.decision(ArtifactTransferMode::Pin).denied_by,
        Some(ArtifactTransferDenyReason::AssignmentPolicy)
    );

    install_assignment(&store).await;
    let after = store
        .artifact_transfer_options(
            "depot".into(),
            "artifact-a".into(),
            Some("assignment-a".into()),
            all_grants(),
            publication,
            license,
            Some(ArtifactDestinationPolicy::local_personal()),
        )
        .await
        .unwrap();
    assert!(after.allows(ArtifactTransferMode::Pin));
    assert!(after.allows(ArtifactTransferMode::Follow));
}

#[tokio::test]
async fn source_policy_scope_is_immutable_and_policy_epoch_never_regresses() {
    let (_directory, store) = bootstrapped_store().await;
    install_source_policy(&store).await;

    let changed_scope = store
        .put_artifact_source_policy(ArtifactSourcePolicyRecord {
            provider_authority: "depot".into(),
            artifact_id: "artifact-a".into(),
            source_scope: OwnerScope::Project(ProjectId::new("bootstrap-default").unwrap()),
            policy_epoch: 2,
            ceiling: open_ceiling(),
            updated_at: 13,
        })
        .await;
    assert!(matches!(
        changed_scope,
        Err(AccessStoreError::ArtifactDistributionConflict)
    ));

    let regressed = store
        .put_artifact_source_policy(ArtifactSourcePolicyRecord {
            provider_authority: "depot".into(),
            artifact_id: "artifact-a".into(),
            source_scope: personal_owner(),
            policy_epoch: 0,
            ceiling: open_ceiling(),
            updated_at: 13,
        })
        .await;
    assert!(matches!(
        regressed,
        Err(AccessStoreError::InvalidArtifactDistributionInput)
    ));
}

#[tokio::test]
async fn local_artifact_authority_is_a_reconciled_exact_epoch_saga() {
    let (_directory, store) = bootstrapped_store().await;
    let policy_epoch = current_policy_epoch(&store).await;
    let input = StageArtifactAuthority {
        artifact_id: "local-artifact-a".into(),
        operation_id: "authority-operation-a".into(),
        owner: personal_owner(),
        policy_epoch,
        now: 14,
    };
    let staged = store.stage_artifact_authority(input.clone()).await.unwrap();
    assert_eq!(staged.status, ArtifactAuthorityStatus::Pending);
    assert_eq!(store.stage_artifact_authority(input).await.unwrap(), staged);

    let committing = store
        .mark_artifact_authority_committing(
            "local-artifact-a".into(),
            "authority-operation-a".into(),
            15,
        )
        .await
        .unwrap();
    assert_eq!(committing.status, ArtifactAuthorityStatus::Committing);

    let active = store
        .activate_artifact_authority(
            "local-artifact-a".into(),
            "authority-operation-a".into(),
            policy_epoch,
            16,
        )
        .await
        .unwrap();
    assert_eq!(active.status, ArtifactAuthorityStatus::Active);
    assert_eq!(active.owner, personal_owner());
    assert_eq!(
        store
            .activate_artifact_authority(
                "local-artifact-a".into(),
                "authority-operation-a".into(),
                policy_epoch,
                17,
            )
            .await
            .unwrap(),
        active
    );
}

#[tokio::test]
async fn local_artifact_authority_activation_fails_after_policy_drift() {
    let (_directory, store) = bootstrapped_store().await;
    let policy_epoch = current_policy_epoch(&store).await;
    store
        .stage_artifact_authority(StageArtifactAuthority {
            artifact_id: "local-artifact-drift".into(),
            operation_id: "authority-operation-drift".into(),
            owner: personal_owner(),
            policy_epoch,
            now: 18,
        })
        .await
        .unwrap();
    store
        .mark_artifact_authority_committing(
            "local-artifact-drift".into(),
            "authority-operation-drift".into(),
            19,
        )
        .await
        .unwrap();
    store
        .put_artifact_source_policy(ArtifactSourcePolicyRecord {
            provider_authority: "depot:drift".into(),
            artifact_id: "other-artifact".into(),
            source_scope: personal_owner(),
            policy_epoch: 1,
            ceiling: open_ceiling(),
            updated_at: 20,
        })
        .await
        .unwrap();
    assert!(matches!(
        store
            .activate_artifact_authority(
                "local-artifact-drift".into(),
                "authority-operation-drift".into(),
                policy_epoch,
                21,
            )
            .await,
        Err(AccessStoreError::NotAuthorized)
    ));
    assert_eq!(
        store
            .artifact_authority("local-artifact-drift".into())
            .await
            .unwrap()
            .unwrap()
            .status,
        ArtifactAuthorityStatus::Committing
    );
}

#[tokio::test]
async fn managed_mirror_state_machine_is_idempotent_and_cannot_reactivate_revoked_state() {
    let (_directory, store) = bootstrapped_store().await;
    install_source_policy(&store).await;
    install_assignment(&store).await;
    let policy_epoch = current_policy_epoch(&store).await;

    let input = stage_input(
        "mirror-a",
        "operation-a",
        ManagedArtifactMirrorMode::Pinned,
        policy_epoch,
    );
    let staged = store
        .stage_managed_artifact_mirror(input.clone())
        .await
        .unwrap();
    assert_eq!(staged.status, ManagedArtifactMirrorStatus::Pending);
    assert_eq!(
        store.stage_managed_artifact_mirror(input).await.unwrap(),
        staged
    );

    let conflicting = store
        .stage_managed_artifact_mirror(stage_input(
            "mirror-b",
            "operation-a",
            ManagedArtifactMirrorMode::Pinned,
            policy_epoch,
        ))
        .await;
    assert!(matches!(
        conflicting,
        Err(AccessStoreError::ArtifactDistributionConflict)
    ));

    let committing = store
        .mark_managed_artifact_mirror_committing("mirror-a".into(), "operation-a".into(), 21)
        .await
        .unwrap();
    assert_eq!(committing.status, ManagedArtifactMirrorStatus::Committing);

    let active = store
        .activate_managed_artifact_mirror(
            "mirror-a".into(),
            "operation-a".into(),
            "revision-a".into(),
            policy_epoch,
            22,
        )
        .await
        .unwrap();
    assert_eq!(active.status, ManagedArtifactMirrorStatus::Active);
    assert_eq!(active.local_revision_id.as_deref(), Some("revision-a"));

    let revoked = store
        .restrict_managed_artifact_mirror(
            "mirror-a".into(),
            "operation-a".into(),
            ManagedArtifactMirrorStatus::AccessRevoked,
            23,
        )
        .await
        .unwrap();
    assert_eq!(revoked.status, ManagedArtifactMirrorStatus::AccessRevoked);
    let reactivation = store
        .activate_managed_artifact_mirror(
            "mirror-a".into(),
            "operation-a".into(),
            "revision-a".into(),
            policy_epoch,
            24,
        )
        .await;
    assert!(matches!(
        reactivation,
        Err(AccessStoreError::ArtifactMirrorStateConflict)
    ));
}

#[tokio::test]
async fn followed_mirror_update_enters_committing_and_is_idempotent() {
    let (_directory, store) = bootstrapped_store().await;
    install_source_policy(&store).await;
    install_assignment(&store).await;
    let policy_epoch = current_policy_epoch(&store).await;

    store
        .stage_managed_artifact_mirror(stage_input(
            "mirror-update",
            "operation-initial",
            ManagedArtifactMirrorMode::Followed,
            policy_epoch,
        ))
        .await
        .unwrap();
    store
        .mark_managed_artifact_mirror_committing(
            "mirror-update".into(),
            "operation-initial".into(),
            21,
        )
        .await
        .unwrap();
    store
        .activate_managed_artifact_mirror(
            "mirror-update".into(),
            "operation-initial".into(),
            "revision-a".into(),
            policy_epoch,
            22,
        )
        .await
        .unwrap();

    let input = BeginManagedArtifactMirrorUpdate {
        mirror_id: "mirror-update".into(),
        operation_id: "operation-update-b".into(),
        source_revision_id: "revision-b".into(),
        expected_local_revision_id: "revision-a".into(),
        policy_epoch,
        now: 23,
    };
    let committing = store
        .begin_managed_artifact_mirror_update(input.clone())
        .await
        .unwrap();
    assert_eq!(committing.status, ManagedArtifactMirrorStatus::Committing);
    assert_eq!(committing.operation_id, "operation-update-b");
    assert_eq!(committing.source_revision_id, "revision-b");
    assert_eq!(committing.local_revision_id.as_deref(), Some("revision-a"));
    assert_eq!(committing.last_authorized_policy_epoch, policy_epoch);
    assert_eq!(
        store
            .begin_managed_artifact_mirror_update(input)
            .await
            .unwrap(),
        committing
    );

    let conflicting = store
        .begin_managed_artifact_mirror_update(BeginManagedArtifactMirrorUpdate {
            mirror_id: "mirror-update".into(),
            operation_id: "operation-update-c".into(),
            source_revision_id: "revision-c".into(),
            expected_local_revision_id: "revision-a".into(),
            policy_epoch,
            now: 24,
        })
        .await;
    assert!(matches!(
        conflicting,
        Err(AccessStoreError::ArtifactMirrorStateConflict)
    ));

    let active = store
        .activate_managed_artifact_mirror(
            "mirror-update".into(),
            "operation-update-b".into(),
            "revision-b".into(),
            policy_epoch,
            25,
        )
        .await
        .unwrap();
    assert_eq!(active.status, ManagedArtifactMirrorStatus::Active);
    assert_eq!(active.source_revision_id, "revision-b");
    assert_eq!(active.local_revision_id.as_deref(), Some("revision-b"));
}

#[tokio::test]
async fn follow_subscription_requires_an_active_followed_mirror() {
    let (_directory, store) = bootstrapped_store().await;
    install_source_policy(&store).await;
    install_assignment(&store).await;
    let policy_epoch = current_policy_epoch(&store).await;

    store
        .stage_managed_artifact_mirror(stage_input(
            "mirror-follow",
            "operation-follow",
            ManagedArtifactMirrorMode::Followed,
            policy_epoch,
        ))
        .await
        .unwrap();
    store
        .mark_managed_artifact_mirror_committing(
            "mirror-follow".into(),
            "operation-follow".into(),
            21,
        )
        .await
        .unwrap();
    store
        .activate_managed_artifact_mirror(
            "mirror-follow".into(),
            "operation-follow".into(),
            "revision-a".into(),
            policy_epoch,
            22,
        )
        .await
        .unwrap();

    let subscription = ManagedArtifactSubscription {
        mirror_id: "mirror-follow".into(),
        update_policy: ArtifactSubscriptionUpdatePolicy::Notify,
        last_observed_revision_id: Some("revision-b".into()),
        last_applied_revision_id: Some("revision-a".into()),
        last_checked_at: Some(23),
        active: true,
        updated_at: 23,
    };
    assert_eq!(
        store
            .put_artifact_subscription(subscription.clone())
            .await
            .unwrap(),
        subscription
    );
    assert_eq!(
        store
            .artifact_subscription("mirror-follow".into())
            .await
            .unwrap(),
        Some(subscription)
    );

    store
        .stage_managed_artifact_mirror(stage_input(
            "mirror-pin",
            "operation-pin",
            ManagedArtifactMirrorMode::Pinned,
            policy_epoch,
        ))
        .await
        .unwrap();
    store
        .mark_managed_artifact_mirror_committing("mirror-pin".into(), "operation-pin".into(), 24)
        .await
        .unwrap();
    store
        .activate_managed_artifact_mirror(
            "mirror-pin".into(),
            "operation-pin".into(),
            "revision-a".into(),
            policy_epoch,
            25,
        )
        .await
        .unwrap();
    let invalid = store
        .put_artifact_subscription(ManagedArtifactSubscription {
            mirror_id: "mirror-pin".into(),
            update_policy: ArtifactSubscriptionUpdatePolicy::AutoApproved,
            last_observed_revision_id: None,
            last_applied_revision_id: None,
            last_checked_at: None,
            active: true,
            updated_at: 26,
        })
        .await;
    assert!(matches!(
        invalid,
        Err(AccessStoreError::ArtifactMirrorStateConflict)
    ));
}

#[tokio::test]
async fn mirror_due_scan_is_bounded_and_covers_every_policy_and_committing_work() {
    let (_directory, store) = bootstrapped_store().await;
    install_source_policy(&store).await;
    install_assignment(&store).await;
    let policy_epoch = current_policy_epoch(&store).await;

    for (mirror_id, operation_id, policy) in [
        (
            "mirror-auto-active",
            "operation-auto-active",
            ArtifactSubscriptionUpdatePolicy::AutoApproved,
        ),
        (
            "mirror-notify",
            "operation-notify",
            ArtifactSubscriptionUpdatePolicy::Notify,
        ),
        (
            "mirror-auto-recover",
            "operation-auto-recover",
            ArtifactSubscriptionUpdatePolicy::AutoApproved,
        ),
    ] {
        store
            .stage_managed_artifact_mirror(stage_input(
                mirror_id,
                operation_id,
                ManagedArtifactMirrorMode::Followed,
                policy_epoch,
            ))
            .await
            .unwrap();
        store
            .mark_managed_artifact_mirror_committing(mirror_id.into(), operation_id.into(), 21)
            .await
            .unwrap();
        store
            .activate_managed_artifact_mirror(
                mirror_id.into(),
                operation_id.into(),
                "revision-a".into(),
                policy_epoch,
                22,
            )
            .await
            .unwrap();
        store
            .put_artifact_subscription(ManagedArtifactSubscription {
                mirror_id: mirror_id.into(),
                update_policy: policy,
                last_observed_revision_id: Some("revision-a".into()),
                last_applied_revision_id: Some("revision-a".into()),
                last_checked_at: Some(5),
                active: true,
                updated_at: 5,
            })
            .await
            .unwrap();
    }

    store
        .stage_managed_artifact_mirror(stage_input(
            "mirror-pin-reconcile",
            "operation-pin-reconcile",
            ManagedArtifactMirrorMode::Pinned,
            policy_epoch,
        ))
        .await
        .unwrap();
    store
        .mark_managed_artifact_mirror_committing(
            "mirror-pin-reconcile".into(),
            "operation-pin-reconcile".into(),
            21,
        )
        .await
        .unwrap();
    store
        .activate_managed_artifact_mirror(
            "mirror-pin-reconcile".into(),
            "operation-pin-reconcile".into(),
            "revision-a".into(),
            policy_epoch,
            22,
        )
        .await
        .unwrap();

    store
        .begin_managed_artifact_mirror_update(BeginManagedArtifactMirrorUpdate {
            mirror_id: "mirror-auto-recover".into(),
            operation_id: "operation-auto-recover-b".into(),
            source_revision_id: "revision-b".into(),
            expected_local_revision_id: "revision-a".into(),
            policy_epoch,
            now: 23,
        })
        .await
        .unwrap();

    let mirrors = store
        .managed_artifact_mirrors_for_reconciliation(10, 64)
        .await
        .unwrap();
    assert_eq!(mirrors.len(), 4);
    for expected in [
        "mirror-auto-active",
        "mirror-notify",
        "mirror-auto-recover",
        "mirror-pin-reconcile",
    ] {
        assert!(mirrors.iter().any(|mirror| mirror.mirror_id == expected));
    }
    assert!(mirrors.iter().all(|mirror| {
        mirror.authorization_project_id == "bootstrap-default"
            && mirror.authorization_team_id.is_none()
            && !mirror.identity_ref_json.is_empty()
            && mirror.last_checked_at.is_none()
    }));
    let checked_pin = store
        .mark_managed_artifact_mirror_checked("mirror-pin-reconcile".into(), 30)
        .await
        .unwrap();
    assert_eq!(checked_pin.last_checked_at, Some(30));
    let remaining_due = store
        .managed_artifact_mirrors_for_reconciliation(10, 64)
        .await
        .unwrap();
    assert_eq!(remaining_due.len(), 3);
    assert!(
        remaining_due
            .iter()
            .all(|mirror| mirror.mirror_id != "mirror-pin-reconcile")
    );
    assert!(matches!(
        store
            .managed_artifact_mirrors_for_reconciliation(10, 0)
            .await,
        Err(AccessStoreError::InvalidArtifactDistributionInput)
    ));
    assert!(matches!(
        store
            .managed_artifact_mirrors_for_reconciliation(10, 65)
            .await,
        Err(AccessStoreError::InvalidArtifactDistributionInput)
    ));
}

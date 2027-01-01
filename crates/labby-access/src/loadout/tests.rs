use labby_auth::{Authenticator, VerifiedIdentity};

use crate::{BootstrapOwnerInput, store::AccessStore};

use super::{AccessStoreError, AssignProjectLoadoutInput, AssignProjectLoadoutOutcome};

fn secure_tempdir() -> tempfile::TempDir {
    super::super::test_support::secure_tempdir()
}

fn identity(credential: &str) -> VerifiedIdentity {
    VerifiedIdentity::local_credential(Authenticator::StaticBearer, credential).unwrap()
}

async fn bootstrapped() -> (tempfile::TempDir, AccessStore, VerifiedIdentity) {
    let directory = secure_tempdir();
    let owner = identity("static-bearer:owner");
    let store = AccessStore::open(directory.path().join("access.db"))
        .await
        .unwrap();
    store
        .bootstrap_owner(BootstrapOwnerInput::new(owner.clone(), "Local", "Default").unwrap())
        .await
        .unwrap();
    (directory, store, owner)
}

#[test]
fn loadout_assignment_requires_a_canonical_validated_name() {
    let owner = identity("static-bearer:owner");
    assert!(AssignProjectLoadoutInput::new(owner.clone(), "project", "production").is_ok());
    assert!(AssignProjectLoadoutInput::new(owner.clone(), "project", " production").is_err());
    assert!(AssignProjectLoadoutInput::new(owner.clone(), "project", "bad\nname").is_err());
    assert!(AssignProjectLoadoutInput::new(owner, "", "production").is_err());
    assert!(
        AssignProjectLoadoutInput::new(
            identity("static-bearer:owner"),
            "x".repeat(129),
            "production"
        )
        .is_err()
    );
}

#[tokio::test]
async fn owner_and_admin_can_assign_but_member_and_viewer_cannot() {
    let (_directory, store, _owner) = bootstrapped().await;
    store.seed_loadout_roles_for_test().await.unwrap();

    for (credential, project, allowed) in [
        ("static-bearer:owner", "bootstrap-default", true),
        ("static-bearer:admin", "admin-project", true),
        ("static-bearer:member", "member-project", false),
        ("static-bearer:viewer", "viewer-project", false),
    ] {
        let result = store
            .assign_project_loadout(
                AssignProjectLoadoutInput::new(identity(credential), project, "production")
                    .unwrap(),
            )
            .await;
        if allowed {
            assert_eq!(result.unwrap(), AssignProjectLoadoutOutcome::Assigned);
        } else {
            assert!(matches!(
                result,
                Err(AccessStoreError::ProjectAccessUnavailable)
            ));
        }
    }
}

#[tokio::test]
async fn missing_and_cross_organization_projects_fail_without_writes() {
    let (_directory, store, owner) = bootstrapped().await;
    store.seed_loadout_roles_for_test().await.unwrap();
    let before = store.loadout_state_for_test().await.unwrap();

    for project in ["missing-project", "other-project"] {
        assert!(matches!(
            store
                .assign_project_loadout(
                    AssignProjectLoadoutInput::new(owner.clone(), project, "production").unwrap()
                )
                .await,
            Err(AccessStoreError::ProjectAccessUnavailable)
        ));
    }
    assert_eq!(store.loadout_state_for_test().await.unwrap(), before);
}

#[tokio::test]
async fn same_assignment_is_no_write_idempotent_and_a_different_name_conflicts() {
    let (_directory, store, owner) = bootstrapped().await;
    let input =
        AssignProjectLoadoutInput::new(owner.clone(), "bootstrap-default", "production").unwrap();
    assert_eq!(
        store.assign_project_loadout(input.clone()).await.unwrap(),
        AssignProjectLoadoutOutcome::Assigned
    );
    let after_first = store.loadout_state_for_test().await.unwrap();
    assert_eq!(
        store.assign_project_loadout(input).await.unwrap(),
        AssignProjectLoadoutOutcome::AlreadyApplied
    );
    assert_eq!(store.loadout_state_for_test().await.unwrap(), after_first);
    assert!(matches!(
        store
            .assign_project_loadout(
                AssignProjectLoadoutInput::new(owner, "bootstrap-default", "staging").unwrap()
            )
            .await,
        Err(AccessStoreError::ProjectLoadoutConflict)
    ));
    assert_eq!(store.loadout_state_for_test().await.unwrap(), after_first);
}

#[tokio::test]
async fn malformed_persisted_loadout_name_fails_as_corrupt_vocabulary() {
    let (_directory, store, owner) = bootstrapped().await;
    store
            .execute_test_statement(
                "INSERT INTO project_loadouts VALUES('bootstrap-local','bootstrap-default','bad\nname','bootstrap-owner',2,2)",
            )
            .await
            .unwrap();

    assert!(matches!(
        store
            .assign_project_loadout(
                AssignProjectLoadoutInput::new(owner, "bootstrap-default", "production",).unwrap(),
            )
            .await,
        Err(AccessStoreError::MalformedVocabulary)
    ));
}

#[tokio::test]
async fn assignment_increments_all_epochs_and_writes_one_redacted_audit_record() {
    let (_directory, store, owner) = bootstrapped().await;
    store
        .assign_project_loadout(
            AssignProjectLoadoutInput::new(owner, "bootstrap-default", "production").unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        store.loadout_state_for_test().await.unwrap(),
        (1, 2, 1, 1, 4)
    );
    let audit = store.loadout_audit_for_test().await.unwrap();
    assert_eq!(audit.0, "access.project_loadout.assign");
    assert_eq!(audit.1, "allow");
    assert_eq!(audit.2, "project_manage");
    assert_eq!(audit.3, 1);
    assert!(!audit.4.contains("production"));
}

#[tokio::test]
async fn assigned_mapping_is_immediately_visible_to_project_selection() {
    let (_directory, store, owner) = bootstrapped().await;
    store
        .assign_project_loadout(
            AssignProjectLoadoutInput::new(owner.clone(), "bootstrap-default", "production")
                .unwrap(),
        )
        .await
        .unwrap();

    let selected = store
        .select_project(owner, "bootstrap-default".to_owned())
        .await
        .unwrap();
    assert_eq!(selected.loadout_name, "production");
    assert_eq!(selected.global_revision, 2);
}

#[tokio::test]
async fn audit_failure_rolls_back_mapping_and_revisions() {
    let (_directory, store, owner) = bootstrapped().await;
    store
        .install_loadout_audit_failure_for_test()
        .await
        .unwrap();
    let before = store.loadout_state_for_test().await.unwrap();
    assert!(
        store
            .assign_project_loadout(
                AssignProjectLoadoutInput::new(owner, "bootstrap-default", "production").unwrap(),
            )
            .await
            .is_err()
    );
    assert_eq!(store.loadout_state_for_test().await.unwrap(), before);
}

#[tokio::test]
async fn concurrent_identical_assignments_create_exactly_one_change() {
    let (directory, first, owner) = bootstrapped().await;
    let second = AccessStore::open_existing_current(directory.path().join("access.db"))
        .await
        .unwrap();
    let input = AssignProjectLoadoutInput::new(owner, "bootstrap-default", "production").unwrap();
    let (left, right) = tokio::join!(
        first.assign_project_loadout(input.clone()),
        second.assign_project_loadout(input),
    );
    let mut outcomes = [left.unwrap(), right.unwrap()];
    outcomes.sort_by_key(|outcome| match outcome {
        AssignProjectLoadoutOutcome::Assigned => 0,
        AssignProjectLoadoutOutcome::AlreadyApplied => 1,
    });
    assert_eq!(
        outcomes,
        [
            AssignProjectLoadoutOutcome::Assigned,
            AssignProjectLoadoutOutcome::AlreadyApplied
        ]
    );
    assert_eq!(
        first.loadout_state_for_test().await.unwrap(),
        (1, 2, 1, 1, 4)
    );
}

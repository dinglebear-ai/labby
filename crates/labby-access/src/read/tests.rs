use labby_auth::{Authenticator, VerifiedIdentity};

use super::*;
use crate::{BootstrapOwnerInput, store::AccessStore};

fn secure_tempdir() -> tempfile::TempDir {
    super::super::test_support::secure_tempdir()
}

fn external(authenticator: Authenticator) -> VerifiedIdentity {
    VerifiedIdentity::external(authenticator, "https://accounts.google.com", "subject-1").unwrap()
}

async fn bootstrapped(identity: VerifiedIdentity) -> (tempfile::TempDir, AccessStore) {
    let directory = secure_tempdir();
    let store = AccessStore::open(directory.path().join("access.db"))
        .await
        .unwrap();
    store
        .bootstrap_owner(BootstrapOwnerInput::new(identity, "Local", "Default").unwrap())
        .await
        .unwrap();
    (directory, store)
}

#[tokio::test]
async fn provider_transports_converge_and_email_is_not_an_input() {
    let (_directory, store) = bootstrapped(external(Authenticator::BrowserSession)).await;
    store
            .execute_test_statement(
                "INSERT INTO projects VALUES('z-project','bootstrap-local','Z','active',0,2,2),('a-project','bootstrap-local','A','active',0,2,2);
                 INSERT INTO project_memberships VALUES('z-membership','bootstrap-local','z-project','bootstrap-owner','viewer','active','bootstrap-owner',2,2),('a-membership','bootstrap-local','a-project','bootstrap-owner','member','active','bootstrap-owner',2,2);",
            )
            .await
            .unwrap();
    let browser = store
        .list_accessible_projects(external(Authenticator::BrowserSession))
        .await
        .unwrap();
    let bearer = store
        .list_accessible_projects(external(Authenticator::OauthBearer))
        .await
        .unwrap();
    assert_eq!(browser, bearer);
    assert_eq!(
        browser
            .iter()
            .map(|project| project.project_id.as_str())
            .collect::<Vec<_>>(),
        ["a-project", "bootstrap-default", "z-project"]
    );
}

#[tokio::test]
async fn exact_local_credential_id_resolves_without_prefix_matching() {
    let identity =
        VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer:primary")
            .unwrap();
    let (_directory, store) = bootstrapped(identity).await;
    let near = VerifiedIdentity::local_credential(
        Authenticator::StaticBearer,
        "static-bearer:primary-extra",
    )
    .unwrap();
    assert!(matches!(
        store.list_accessible_projects(near).await,
        Err(AccessStoreError::IdentityUnavailable)
    ));
}

#[tokio::test]
async fn session_authority_is_an_atomic_durable_projection() {
    let identity = external(Authenticator::BrowserSession);
    let (_directory, store) = bootstrapped(identity.clone()).await;
    let snapshot = store.session_authority(identity).await.unwrap();
    assert_eq!(snapshot.principal_id, "bootstrap-owner");
    assert_eq!(snapshot.organization_id, "bootstrap-local");
    assert!(snapshot.platform_administrator);
    assert!(
        snapshot
            .teams
            .iter()
            .any(|(id, role, _, _)| id == "bootstrap-initial-team" && *role == TeamRole::Owner)
    );
    assert!(
        snapshot
            .projects
            .iter()
            .any(|(id, role)| id == "bootstrap-default" && *role == ProjectRole::Owner)
    );
    assert!(snapshot.capabilities.contains(&Capability::PlatformManage));
    assert!(snapshot.authority_generation > 0);
}

#[tokio::test]
async fn revoked_link_and_disabled_principal_fail_closed() {
    for sql in [
        "UPDATE principal_links SET status='revoked'",
        "UPDATE principals SET status='disabled'",
    ] {
        let (_directory, store) = bootstrapped(external(Authenticator::BrowserSession)).await;
        store.execute_test_statement(sql).await.unwrap();
        assert!(matches!(
            store
                .list_accessible_projects(external(Authenticator::BrowserSession))
                .await,
            Err(AccessStoreError::IdentityUnavailable)
        ));
    }
}

#[tokio::test]
async fn stale_persisted_identity_vocabulary_fails_as_malformed() {
    let (_directory, store) = bootstrapped(external(Authenticator::BrowserSession)).await;
    store
        .execute_test_statement("UPDATE principal_links SET verification_generation=2")
        .await
        .unwrap();
    assert!(matches!(
        store
            .list_accessible_projects(external(Authenticator::BrowserSession))
            .await,
        Err(AccessStoreError::MalformedVocabulary)
    ));
}

#[tokio::test]
async fn inactive_membership_project_and_organization_are_not_accessible() {
    for sql in [
        "UPDATE project_memberships SET status='suspended'",
        "UPDATE projects SET status='disabled'",
    ] {
        let (_directory, store) = bootstrapped(external(Authenticator::BrowserSession)).await;
        store.execute_test_statement(sql).await.unwrap();
        let result = store
            .select_project(
                external(Authenticator::BrowserSession),
                "bootstrap-default".into(),
            )
            .await;
        assert!(matches!(
            result,
            Err(AccessStoreError::ProjectAccessUnavailable)
        ));
    }

    let (_directory, store) = bootstrapped(external(Authenticator::BrowserSession)).await;
    store
        .execute_test_statement("UPDATE organizations SET status='suspended'")
        .await
        .unwrap();
    assert!(matches!(
        store
            .select_project(
                external(Authenticator::BrowserSession),
                "bootstrap-default".into(),
            )
            .await,
        Err(AccessStoreError::IdentityUnavailable)
    ));
}

#[tokio::test]
async fn other_organization_projects_never_contribute_authority() {
    let (_directory, store) = bootstrapped(external(Authenticator::BrowserSession)).await;
    store
            .execute_test_statement(
                "INSERT INTO organizations VALUES('other-org','Other','active',0,3,3);
                 INSERT INTO principals VALUES('other-principal','other-org','user','active',NULL,3,3);
                 INSERT INTO principal_links VALUES('other-link','other-principal','external','https://accounts.google.com','subject-2',NULL,'active',1,1,3,3);
                 INSERT INTO projects VALUES('other-project','other-org','Other Project','active',0,3,3);
                 INSERT INTO project_memberships VALUES('other-membership','other-org','other-project','other-principal','owner','active','other-principal',3,3);
                 INSERT INTO project_loadouts VALUES('other-org','other-project','Other Loadout','other-principal',3,3);",
            )
            .await
            .unwrap();

    let listed = store
        .list_accessible_projects(external(Authenticator::BrowserSession))
        .await
        .unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|project| project.project_id.as_str())
            .collect::<Vec<_>>(),
        vec!["bootstrap-default"]
    );
    assert!(matches!(
        store
            .select_project(
                external(Authenticator::BrowserSession),
                "other-project".into(),
            )
            .await,
        Err(AccessStoreError::ProjectAccessUnavailable)
    ));
}

#[tokio::test]
async fn list_exposes_missing_loadout_but_selection_denies_it_non_enumerating() {
    let (_directory, store) = bootstrapped(external(Authenticator::BrowserSession)).await;
    let listed = store
        .list_accessible_projects(external(Authenticator::BrowserSession))
        .await
        .unwrap();
    assert_eq!(listed[0].loadout_name, None);
    for project_id in ["bootstrap-default", "does-not-exist"] {
        assert!(matches!(
            store
                .select_project(
                    external(Authenticator::BrowserSession),
                    project_id.to_owned(),
                )
                .await,
            Err(AccessStoreError::ProjectAccessUnavailable)
        ));
    }
}

#[tokio::test]
async fn selection_returns_exact_loadout_and_revision_across_restart() {
    let directory = secure_tempdir();
    let path = directory.path().join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    store
        .bootstrap_owner(
            BootstrapOwnerInput::new(external(Authenticator::BrowserSession), "Local", "Default")
                .unwrap(),
        )
        .await
        .unwrap();
    store
            .execute_test_statement(
                "INSERT INTO project_loadouts VALUES('bootstrap-local','bootstrap-default','Exact Loadout','bootstrap-owner',2,2); UPDATE access_metadata SET global_revision=9 WHERE singleton=1;",
            )
            .await
            .unwrap();
    drop(store);
    let reopened = AccessStore::open(path).await.unwrap();
    let selected = reopened
        .select_project(
            external(Authenticator::OauthBearer),
            "bootstrap-default".into(),
        )
        .await
        .unwrap();
    assert_eq!(selected.loadout_name, "Exact Loadout");
    assert_eq!(selected.global_revision, 9);
    assert_eq!(selected.role, ProjectRole::Owner);
}

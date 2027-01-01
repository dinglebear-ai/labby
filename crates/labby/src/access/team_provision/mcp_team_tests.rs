use super::*;
use crate::access::{
    AccessStore,
    domain::{ProjectRole, TeamRole},
    team::{AddTeamMemberInput, AssignTeamProjectInput, CreateTeamInput},
    test_support::fixture,
};

fn member(name: &str) -> VerifiedIdentity {
    let config = labby_auth::config::AuthConfig {
        mode: labby_auth::config::AuthMode::OAuth,
        inbound_provider: Some(labby_auth::config::InboundProviderKind::McpTeam),
        mcp_team: Some(
            serde_json::from_value(serde_json::json!({
                "mcp":{"upstream":"fixture","url":"https://login.example.test/mcp/team"},
                "issuer_url":"https://login.example.test/"
            }))
            .unwrap(),
        ),
        ..Default::default()
    };
    labby_auth::verified_browser_session_identity(
        "https://login.example.test",
        &format!("mcp-team:https://login.example.test/mcp/team:{name}"),
        &config,
    )
    .unwrap()
}

fn allowed() -> AllowlistAdmission {
    AllowlistAdmission::AllowlistEntry {
        added_by_fingerprint: "fixture-operator".into(),
    }
}

async fn grant(
    store: &AccessStore,
    identity: VerifiedIdentity,
    team_id: &str,
) -> AccessStoreResult<TeamMemberProvisionOutcome> {
    store
        .provision_mcp_team_member(
            identity,
            "member@example.test".into(),
            team_id.into(),
            allowed(),
        )
        .await
}

#[tokio::test]
async fn new_member_joins_only_the_selected_team_and_its_projects() {
    let (_dir, store, owner) = fixture().await;
    store
        .create_team(CreateTeamInput::new(owner.clone(), "selected", "Selected").unwrap())
        .await
        .unwrap();
    store
        .assign_team_project(
            AssignTeamProjectInput::new(
                owner,
                "selected",
                bootstrap::PROJECT_ID,
                ProjectRole::Viewer,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let identity = member("new");
    assert_eq!(
        grant(&store, identity.clone(), "selected").await.unwrap(),
        TeamMemberProvisionOutcome::Created
    );
    let snapshot = store.session_authority(identity.clone()).await.unwrap();
    assert!(is_onboarded_principal(&snapshot.principal_id));
    assert_eq!(snapshot.teams.len(), 1);
    assert_eq!(snapshot.teams[0].0, "selected");
    assert_eq!(snapshot.teams[0].1, TeamRole::Member);
    assert_eq!(
        snapshot.projects,
        vec![(bootstrap::PROJECT_ID.into(), ProjectRole::Viewer)]
    );
    assert!(!snapshot.platform_administrator);
    let direct_count: i64 = store.with_connection(|conn| conn.query_row(
        "SELECT count(*) FROM project_memberships WHERE principal_id LIKE 'mcp-team-onboarded-%'", [], |row| row.get(0)).map_err(map_sqlite_error)).await.unwrap();
    assert_eq!(direct_count, 0);
    assert!(grant(&store, identity.clone(), "selected").await.is_err());
    assert_eq!(store.session_authority(identity).await.unwrap(), snapshot);
}

#[tokio::test]
async fn missing_suspended_or_elevated_team_refuses_without_writes() {
    let (_dir, store, owner) = fixture().await;
    store
        .create_team(CreateTeamInput::new(owner.clone(), "suspended", "Suspended").unwrap())
        .await
        .unwrap();
    store
        .suspend_team(owner.clone(), "suspended".into())
        .await
        .unwrap();
    store
        .create_team(CreateTeamInput::new(owner.clone(), "elevated", "Elevated").unwrap())
        .await
        .unwrap();
    store
        .assign_team_project(
            AssignTeamProjectInput::new(
                owner,
                "elevated",
                bootstrap::PROJECT_ID,
                ProjectRole::Admin,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    for (name, team) in [("a", "missing"), ("b", "suspended"), ("c", "elevated")] {
        let identity = member(name);
        assert!(matches!(
            grant(&store, identity.clone(), team).await,
            Err(AccessStoreError::NotAuthorized)
        ));
        assert!(matches!(
            store.session_authority(identity).await,
            Err(AccessStoreError::IdentityUnavailable)
        ));
    }
    let count: i64 = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT count(*) FROM principals WHERE principal_id LIKE 'mcp-team-onboarded-%'",
                [],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)
        })
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn allowlist_removal_revokes_only_automatic_grant_and_not_manual_grants() {
    let (_dir, store, owner) = fixture().await;
    store
        .create_team(CreateTeamInput::new(owner.clone(), "selected", "Selected").unwrap())
        .await
        .unwrap();
    store
        .create_team(CreateTeamInput::new(owner.clone(), "manual", "Manual").unwrap())
        .await
        .unwrap();
    let identity = member("new");
    grant(&store, identity.clone(), "selected").await.unwrap();
    let principal = store
        .session_authority(identity.clone())
        .await
        .unwrap()
        .principal_id;
    store
        .add_team_member(
            AddTeamMemberInput::new(owner, "manual", principal, TeamRole::Admin).unwrap(),
        )
        .await
        .unwrap();
    let outcome = store
        .revoke_allowlisted(identity.clone(), "fixture".into())
        .await
        .unwrap();
    assert!(outcome.team_membership);
    assert!(!outcome.project_membership && !outcome.platform_administrator);
    let snapshot = store.session_authority(identity.clone()).await.unwrap();
    assert_eq!(snapshot.teams.len(), 1);
    assert_eq!(snapshot.teams[0].0, "manual");
    assert_eq!(snapshot.teams[0].1, TeamRole::Admin);
    assert!(
        !store
            .revoke_allowlisted(identity.clone(), "fixture".into())
            .await
            .unwrap()
            .revoked_anything()
    );
    assert!(grant(&store, identity, "selected").await.is_err());
}

#[tokio::test]
async fn manually_changed_role_is_no_longer_automatic_even_if_returned_to_member() {
    let (_dir, store, owner) = fixture().await;
    store
        .create_team(CreateTeamInput::new(owner.clone(), "selected", "Selected").unwrap())
        .await
        .unwrap();
    let identity = member("new");
    grant(&store, identity.clone(), "selected").await.unwrap();
    let principal = store
        .session_authority(identity.clone())
        .await
        .unwrap()
        .principal_id;
    for role in [TeamRole::Admin, TeamRole::Member] {
        store
            .set_team_member_role(
                AddTeamMemberInput::new(owner.clone(), "selected", principal.clone(), role)
                    .unwrap(),
            )
            .await
            .unwrap();
    }
    assert!(
        !store
            .revoke_allowlisted(identity.clone(), "fixture".into())
            .await
            .unwrap()
            .revoked_anything()
    );
    assert_eq!(
        store.session_authority(identity).await.unwrap().teams[0].1,
        TeamRole::Member
    );
}

#[tokio::test]
async fn existing_account_and_configured_admin_are_not_onboarded() {
    let (_dir, store, owner) = fixture().await;
    store
        .create_team(CreateTeamInput::new(owner.clone(), "selected", "Selected").unwrap())
        .await
        .unwrap();
    let original = store.session_authority(owner.clone()).await.unwrap();
    assert!(grant(&store, owner.clone(), "selected").await.is_err());
    assert_eq!(store.session_authority(owner).await.unwrap(), original);
    assert!(
        store
            .provision_mcp_team_member(
                member("admin"),
                "admin@example.test".into(),
                "selected".into(),
                AllowlistAdmission::ConfiguredAdminEmail
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn removed_member_cannot_return_under_another_subject_with_same_address() {
    let (_dir, store, owner) = fixture().await;
    store
        .create_team(CreateTeamInput::new(owner, "selected", "Selected").unwrap())
        .await
        .unwrap();
    let identity = member("former");
    grant(&store, identity.clone(), "selected").await.unwrap();
    assert!(
        store
            .revoke_allowlisted(identity, "fixture".into())
            .await
            .unwrap()
            .team_membership
    );
    let new_identity = member("replacement");
    assert!(matches!(
        grant(&store, new_identity.clone(), "selected").await,
        Err(AccessStoreError::NotAuthorized)
    ));
    assert!(matches!(
        store.session_authority(new_identity).await,
        Err(AccessStoreError::IdentityUnavailable)
    ));
}

#[tokio::test]
async fn allowlist_removal_ends_default_project_and_platform_grants() {
    let (_dir, store, owner) = fixture().await;
    store
        .create_team(CreateTeamInput::new(owner.clone(), "selected", "Selected").unwrap())
        .await
        .unwrap();
    let identity = member("new");
    grant(&store, identity.clone(), "selected").await.unwrap();
    let principal = store
        .session_authority(identity.clone())
        .await
        .unwrap()
        .principal_id;
    store
        .grant_platform_administrator(
            team::PlatformAdministratorInput::new(owner, principal.clone()).unwrap(),
        )
        .await
        .unwrap();
    store.with_connection(move |conn| {
        conn.execute("INSERT INTO project_memberships(membership_id,organization_id,project_id,principal_id,role,status,created_by,created_at,updated_at)
            VALUES('independent-project-grant','bootstrap-local','bootstrap-default',?1,'viewer','active','bootstrap-owner',1,1)",[principal]).map_err(map_sqlite_error)?;
        Ok(())
    }).await.unwrap();
    let outcome = store
        .revoke_allowlisted(identity.clone(), "fixture".into())
        .await
        .unwrap();
    assert!(outcome.team_membership);
    assert!(outcome.project_membership);
    assert!(outcome.platform_administrator);
    let snapshot = store.session_authority(identity.clone()).await.unwrap();
    assert!(!snapshot.platform_administrator);
    assert_eq!(snapshot.projects, []);
    assert_eq!(snapshot.teams, []);
    // An administrator passes the sign-in gate, so an address in an allowed
    // domain could sign in again if that grant had stayed.
    let refusal = store
        .sign_in_refusal(identity, "member@example.test".into())
        .await
        .unwrap();
    assert!(refusal.is_some());
}

/// Ordinary admission can follow onboarding at the store level, and removal
/// must undo that too.
#[tokio::test]
async fn allowlist_removal_ends_an_ordinary_admission_after_onboarding() {
    let (_dir, store, owner) = fixture().await;
    store
        .create_team(CreateTeamInput::new(owner, "selected", "Selected").unwrap())
        .await
        .unwrap();
    let identity = member("new");
    grant(&store, identity.clone(), "selected").await.unwrap();
    store
        .revoke_allowlisted(identity.clone(), "fixture".into())
        .await
        .unwrap();
    store
        .provision_allowlisted(
            identity.clone(),
            "member@example.test".into(),
            AllowedUserRole::Admin,
            allowed(),
        )
        .await
        .unwrap();
    let outcome = store
        .revoke_allowlisted(identity.clone(), "fixture".into())
        .await
        .unwrap();
    assert!(outcome.team_membership);
    assert!(outcome.project_membership);
    assert!(outcome.platform_administrator);
    let snapshot = store.session_authority(identity).await.unwrap();
    assert!(!snapshot.platform_administrator);
    assert_eq!(snapshot.projects, []);
    assert_eq!(snapshot.teams, []);
}

#[tokio::test]
async fn runtime_rechecks_allowlist_under_writer_and_keeps_admin_admission_unchanged() {
    let (dir, store, owner) = fixture().await;
    store
        .create_team(CreateTeamInput::new(owner, "selected", "Selected").unwrap())
        .await
        .unwrap();
    drop(store);
    let runtime = crate::access::AccessRuntime::initialize(dir.path().join("access.db")).await;
    let absent = member("withdrawn");
    let result = runtime
        .provision_allowlisted_for_team(
            absent.clone(),
            "withdrawn@example.test".into(),
            Some("selected".into()),
            || async { None },
        )
        .await;
    assert_eq!(
        result.unwrap_err(),
        crate::access::AllowlistProvisionError::Withdrawn
    );
    let admin = member("admin");
    runtime
        .provision_allowlisted_for_team(
            admin.clone(),
            "admin@example.test".into(),
            Some("selected".into()),
            || async { Some((AllowedUserRole::Admin, allowed())) },
        )
        .await
        .unwrap();
    let store = runtime.store().await.unwrap();
    assert!(matches!(
        store.session_authority(absent).await,
        Err(AccessStoreError::IdentityUnavailable)
    ));
    let snapshot = store.session_authority(admin).await.unwrap();
    assert!(snapshot.platform_administrator);
    assert_eq!(snapshot.teams.len(), 1);
    assert_eq!(snapshot.teams[0].0, "bootstrap-initial-team");
    assert_eq!(snapshot.teams[0].1, TeamRole::Admin);
}

#[tokio::test]
async fn suspended_automatic_grant_remains_blocked_and_can_be_revoked() {
    let (_dir, store, owner) = fixture().await;
    store
        .create_team(CreateTeamInput::new(owner.clone(), "selected", "Selected").unwrap())
        .await
        .unwrap();
    let identity = member("new");
    grant(&store, identity.clone(), "selected").await.unwrap();
    let principal = store
        .session_authority(identity.clone())
        .await
        .unwrap()
        .principal_id;
    store
        .suspend_team_member(team::TeamMembershipInput::new(owner, "selected", principal).unwrap())
        .await
        .unwrap();
    let email = "member@example.test".to_owned();
    assert!(matches!(
        store
            .sign_in_refusal(identity.clone(), email.clone())
            .await
            .unwrap(),
        Some(identity_move::MoveRefusal::Blocked)
    ));
    assert!(
        store
            .revoke_allowlisted(identity.clone(), "fixture".into())
            .await
            .unwrap()
            .team_membership
    );
    assert!(matches!(
        store.sign_in_refusal(identity, email).await.unwrap(),
        Some(identity_move::MoveRefusal::Blocked)
    ));
}

#[tokio::test]
async fn local_fixture_cannot_choose_the_automatic_principal_namespace() {
    let (_dir, store, _owner) = fixture().await;
    assert!(matches!(
        store
            .provision_file_stash_recipient_fixture(
                "synthetic-owner".into(),
                format!("{PRINCIPAL_PREFIX}{}", "0".repeat(64)),
                "Synthetic".into(),
                "fixture-credential".into(),
            )
            .await,
        Err(AccessStoreError::MalformedVocabulary)
    ));
}

#[path = "regressions.rs"]
mod regressions;

use labby_auth::{Authenticator, VerifiedIdentity};

use super::*;
use crate::{BootstrapOwnerInput, store::AccessStore};

fn identity(subject: &str) -> VerifiedIdentity {
    VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        subject,
    )
    .unwrap()
}

async fn store() -> (tempfile::TempDir, AccessStore, VerifiedIdentity) {
    let directory = super::super::test_support::secure_tempdir();
    let store = AccessStore::open(directory.path().join("access.db"))
        .await
        .unwrap();
    let owner = identity("owner");
    store
        .bootstrap_owner(BootstrapOwnerInput::new(owner.clone(), "Local", "Default").unwrap())
        .await
        .unwrap();
    (directory, store, owner)
}

async fn seed_principal(store: &AccessStore, principal_id: &str, subject: &str) {
    let principal_id = principal_id.to_owned();
    let subject = subject.to_owned();
    store
            .with_connection(move |connection| {
                connection
                    .execute(
                        "INSERT INTO principals(principal_id,organization_id,kind,status,display_name,created_at,updated_at) VALUES(?1,'bootstrap-local','user','active',NULL,2,2)",
                        [&principal_id],
                    )
                    .map_err(map_sqlite_error)?;
                connection
                    .execute(
                        "INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES(?1,?2,'external','https://accounts.google.com',?3,NULL,'active',1,1,2,2)",
                        params![format!("link-{principal_id}"), principal_id, subject],
                    )
                    .map_err(map_sqlite_error)?;
                Ok(())
            })
            .await
            .unwrap();
}

/// Labby no longer creates Projects, but stores written by earlier releases
/// can hold more than the bootstrap one.
async fn seed_project(store: &AccessStore, project_id: &str) {
    let project_id = project_id.to_owned();
    store
            .with_connection(move |connection| {
                connection
                    .execute(
                        "INSERT INTO projects(project_id,organization_id,name,status,project_policy_epoch,created_at,updated_at) VALUES(?1,'bootstrap-local','Private','active',1,2,2)",
                        [&project_id],
                    )
                    .map_err(map_sqlite_error)?;
                Ok(())
            })
            .await
            .unwrap();
}

#[tokio::test]
async fn team_admin_cannot_grant_or_mutate_owner_membership() {
    let (_directory, store, owner) = store().await;
    for (id, role) in [
        ("admin", TeamRole::Admin),
        ("second-owner", TeamRole::Owner),
    ] {
        seed_principal(&store, id, id).await;
        store
            .add_team_member(
                AddTeamMemberInput::new(owner.clone(), "bootstrap-initial-team", id, role).unwrap(),
            )
            .await
            .unwrap();
    }
    seed_principal(&store, "new-owner", "new-owner").await;
    let admin = identity("admin");
    assert!(matches!(
        store
            .add_team_member(
                AddTeamMemberInput::new(
                    admin.clone(),
                    "bootstrap-initial-team",
                    "new-owner",
                    TeamRole::Owner
                )
                .unwrap()
            )
            .await,
        Err(AccessStoreError::NotAuthorized)
    ));
    for (target, role) in [
        ("admin", TeamRole::Owner),
        ("second-owner", TeamRole::Member),
    ] {
        assert!(matches!(
            store
                .set_team_member_role(
                    AddTeamMemberInput::new(admin.clone(), "bootstrap-initial-team", target, role)
                        .unwrap()
                )
                .await,
            Err(AccessStoreError::NotAuthorized)
        ));
    }
    for remove in [false, true] {
        let input =
            TeamMembershipInput::new(admin.clone(), "bootstrap-initial-team", "second-owner")
                .unwrap();
        let result = if remove {
            store.remove_team_member(input).await
        } else {
            store.suspend_team_member(input).await
        };
        assert!(matches!(result, Err(AccessStoreError::NotAuthorized)));
    }
    store
        .add_team_member(
            AddTeamMemberInput::new(
                admin.clone(),
                "bootstrap-initial-team",
                "new-owner",
                TeamRole::Member,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    store
        .set_team_member_role(
            AddTeamMemberInput::new(
                owner,
                "bootstrap-initial-team",
                "new-owner",
                TeamRole::Owner,
            )
            .unwrap(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn team_project_management_requires_target_project_authority() {
    let (_directory, store, owner) = store().await;
    seed_principal(&store, "admin", "admin").await;
    store
        .add_team_member(
            AddTeamMemberInput::new(
                owner.clone(),
                "bootstrap-initial-team",
                "admin",
                TeamRole::Admin,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    store
        .create_team(CreateTeamInput::new(owner.clone(), "private-team", "Private").unwrap())
        .await
        .unwrap();
    seed_project(&store, "private-project").await;
    let admin = identity("admin");
    let assign = |actor, role| {
        AssignTeamProjectInput::new(actor, "bootstrap-initial-team", "private-project", role)
            .unwrap()
    };
    assert!(matches!(
        store
            .assign_team_project(assign(admin.clone(), ProjectRole::Owner))
            .await,
        Err(AccessStoreError::NotAuthorized)
    ));
    store
        .assign_team_project(assign(owner.clone(), ProjectRole::Viewer))
        .await
        .unwrap();
    store
        .assign_team_project(assign(owner.clone(), ProjectRole::Admin))
        .await
        .unwrap();
    assert!(matches!(
        store
            .assign_team_project(assign(admin.clone(), ProjectRole::Owner))
            .await,
        Err(AccessStoreError::NotAuthorized)
    ));
    let roles = store.list_effective_projects(admin.clone()).await.unwrap();
    let private = roles
        .iter()
        .find(|project| project.project_id == "private-project")
        .unwrap();
    assert_eq!(private.role, ProjectRole::Admin);
    assert!(private.team_derived && !private.direct);
    store
        .suspend_team(owner, "bootstrap-initial-team".into())
        .await
        .unwrap();
    assert!(
        store
            .list_effective_projects(admin)
            .await
            .unwrap()
            .iter()
            .all(|project| project.project_id != "private-project"),
        "suspending the Team removes its Project role"
    );
}

#[tokio::test]
async fn verified_bootstrap_binds_explicit_platform_admin_and_initial_team() {
    let (_directory, store, owner) = store().await;
    let teams = store.list_teams(owner).await.unwrap();
    assert_eq!(teams.len(), 1);
    assert_eq!(teams[0].team_id, "bootstrap-initial-team");
    assert_eq!(teams[0].status, "active");
    assert_eq!(teams[0].policy_epoch, 1);
    assert_eq!(teams[0].membership_epoch, 1);

    let counts = store
            .with_connection(|connection| {
                connection
                    .query_row(
                        "SELECT (SELECT count(*) FROM platform_administrators WHERE status='active'),(SELECT count(*) FROM access_audit WHERE action IN ('access.platform_admin.bootstrap','access.team.bootstrap'))",
                        [],
                        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                    )
                    .map_err(map_sqlite_error)
            })
            .await
            .unwrap();
    assert_eq!(counts, (1, 2));
}

#[tokio::test]
async fn platform_admin_creates_team_and_member_lists_only_its_teams() {
    let (_directory, store, owner) = store().await;
    let member = identity("member");
    seed_principal(&store, "member-principal", "member").await;

    let created = store
        .create_team(CreateTeamInput::new(owner.clone(), "team-a", "Team A").unwrap())
        .await
        .unwrap();
    assert_eq!(created.role, Some(TeamRole::Owner));

    store
        .add_team_member(
            AddTeamMemberInput::new(owner, "team-a", "member-principal", TeamRole::Member).unwrap(),
        )
        .await
        .unwrap();

    let visible = store.list_teams(member).await.unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].team_id, "team-a");
    assert_eq!(visible[0].role, Some(TeamRole::Member));
}

#[tokio::test]
async fn regular_member_cannot_manage_team_but_team_admin_can() {
    let (_directory, store, owner) = store().await;
    let admin = identity("admin");
    let member = identity("member");
    seed_principal(&store, "admin-principal", "admin").await;
    seed_principal(&store, "member-principal", "member").await;
    store
        .create_team(CreateTeamInput::new(owner.clone(), "team-a", "Team A").unwrap())
        .await
        .unwrap();
    store
        .add_team_member(
            AddTeamMemberInput::new(owner.clone(), "team-a", "admin-principal", TeamRole::Admin)
                .unwrap(),
        )
        .await
        .unwrap();
    store
        .add_team_member(
            AddTeamMemberInput::new(owner, "team-a", "member-principal", TeamRole::Member).unwrap(),
        )
        .await
        .unwrap();

    assert!(matches!(
        store.suspend_team(member, "team-a".into()).await,
        Err(AccessStoreError::NotAuthorized)
    ));
    store.suspend_team(admin, "team-a".into()).await.unwrap();
}

#[tokio::test]
async fn serialized_transaction_protects_last_active_owner() {
    let (_directory, store, owner) = store().await;
    let demote = AddTeamMemberInput::new(
        owner,
        "bootstrap-initial-team",
        "bootstrap-owner",
        TeamRole::Admin,
    )
    .unwrap();
    assert!(matches!(
        store.set_team_member_role(demote).await,
        Err(AccessStoreError::LastActiveTeamOwner)
    ));

    let state = store
            .with_connection(|connection| {
                connection
                    .query_row(
                        "SELECT role,status,membership_epoch FROM team_memberships WHERE membership_id='bootstrap-initial-team-owner'",
                        [],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?)),
                    )
                    .map_err(map_sqlite_error)
            })
            .await
            .unwrap();
    assert_eq!(state, ("owner".into(), "active".into(), 1));
}

#[tokio::test]
async fn audit_failure_rolls_back_team_and_epoch_mutation() {
    let (_directory, store, owner) = store().await;
    store
            .with_connection(|connection| {
                connection.execute_batch("CREATE TEMP TRIGGER fail_team_audit BEFORE INSERT ON access_audit WHEN NEW.action='access.team.create' BEGIN SELECT RAISE(ABORT,'forced'); END;").map_err(map_sqlite_error)
            })
            .await
            .unwrap();

    assert!(
        store
            .create_team(CreateTeamInput::new(owner, "rolled-back", "Rolled Back").unwrap())
            .await
            .is_err()
    );
    let state = store
            .with_connection(|connection| {
                connection.query_row("SELECT (SELECT count(*) FROM groups WHERE group_id='rolled-back'),(SELECT global_revision FROM access_metadata WHERE singleton=1)",[],|row|Ok((row.get::<_,i64>(0)?,row.get::<_,i64>(1)?))).map_err(map_sqlite_error)
            })
            .await
            .unwrap();
    assert_eq!(state, (0, 1));
}

#[tokio::test]
async fn invitation_is_single_use_identity_bound_and_team_epoch_bound() {
    let (_directory, store, owner) = store().await;
    let member = identity("invited-member");
    seed_principal(&store, "invited-principal", "invited-member").await;
    let token = [7_u8; 32];

    let invitation = store
        .with_connection({
            let owner = owner.clone();
            move |connection| {
                create_invitation(
                    connection,
                    &CreateTeamInvitationInput::new(
                        owner,
                        "bootstrap-initial-team",
                        "invited-principal",
                        TeamRole::Member,
                        token,
                        600,
                    )?,
                )
            }
        })
        .await
        .unwrap();
    assert_eq!(invitation.status, "pending");
    assert_eq!(invitation.team_membership_epoch, 1);

    let accepted = store
        .with_connection({
            let member = member.clone();
            move |connection| {
                accept_invitation(connection, &AcceptTeamInvitationInput::new(member, token)?)
            }
        })
        .await
        .unwrap();
    assert_eq!(accepted.principal_id, "invited-principal");
    assert!(matches!(
        store
            .with_connection(move |connection| {
                accept_invitation(connection, &AcceptTeamInvitationInput::new(member, token)?)
            })
            .await,
        Err(AccessStoreError::TeamUnavailable)
    ));
}

#[tokio::test]
async fn invitation_rejects_wrong_identity_expiry_and_stale_team_epoch() {
    let (_directory, store, owner) = store().await;
    let invited = identity("invite-target");
    let other = identity("other-target");
    seed_principal(&store, "invite-principal", "invite-target").await;
    seed_principal(&store, "other-principal", "other-target").await;

    let expiring = [8_u8; 32];
    let invitation = store
        .with_connection({
            let owner = owner.clone();
            move |connection| {
                create_invitation(
                    connection,
                    &CreateTeamInvitationInput::new(
                        owner,
                        "bootstrap-initial-team",
                        "invite-principal",
                        TeamRole::Member,
                        expiring,
                        60,
                    )?,
                )
            }
        })
        .await
        .unwrap();
    assert!(matches!(
        store
            .with_connection({
                let other = other.clone();
                move |connection| {
                    accept_invitation(
                        connection,
                        &AcceptTeamInvitationInput::new(other, expiring)?,
                    )
                }
            })
            .await,
        Err(AccessStoreError::NotAuthorized)
    ));
    assert!(matches!(
        store
            .with_connection(move |connection| {
                accept_invitation_at(
                    connection,
                    &AcceptTeamInvitationInput::new(invited, expiring)?,
                    invitation.expires_at,
                )
            })
            .await,
        Err(AccessStoreError::TeamUnavailable)
    ));

    let stale = [9_u8; 32];
    store
        .with_connection({
            let owner = owner.clone();
            move |connection| {
                create_invitation(
                    connection,
                    &CreateTeamInvitationInput::new(
                        owner,
                        "bootstrap-initial-team",
                        "invite-principal",
                        TeamRole::Member,
                        stale,
                        600,
                    )?,
                )
            }
        })
        .await
        .unwrap();
    store
        .add_team_member(
            AddTeamMemberInput::new(
                owner,
                "bootstrap-initial-team",
                "other-principal",
                TeamRole::Member,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert!(matches!(
        store
            .with_connection(move |connection| {
                accept_invitation(
                    connection,
                    &AcceptTeamInvitationInput::new(identity("invite-target"), stale)?,
                )
            })
            .await,
        Err(AccessStoreError::TeamUnavailable)
    ));
}

#[tokio::test]
async fn effective_project_role_is_max_of_direct_and_team_derived() {
    let (_directory, store, owner) = store().await;
    let member = identity("project-member");
    seed_principal(&store, "project-principal", "project-member").await;
    store
        .add_team_member(
            AddTeamMemberInput::new(
                owner.clone(),
                "bootstrap-initial-team",
                "project-principal",
                TeamRole::Member,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    store
        .with_connection({
            let owner = owner.clone();
            move |connection| {
                assign_team_project(
                    connection,
                    &AssignTeamProjectInput::new(
                        owner,
                        "bootstrap-initial-team",
                        "bootstrap-default",
                        ProjectRole::Admin,
                    )?,
                )
            }
        })
        .await
        .unwrap();
    store
            .with_connection(|connection| {
                connection.execute("INSERT INTO project_memberships VALUES('direct-viewer','bootstrap-local','bootstrap-default','project-principal','viewer','active','bootstrap-owner',3,3)",[]).map_err(map_sqlite_error)?;
                Ok(())
            })
            .await
            .unwrap();

    let projects = store
        .with_connection(move |connection| list_effective_projects(connection, &member))
        .await
        .unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].project_id, "bootstrap-default");
    assert_eq!(projects[0].role, ProjectRole::Admin);
    assert!(projects[0].direct);
    assert!(projects[0].team_derived);
}

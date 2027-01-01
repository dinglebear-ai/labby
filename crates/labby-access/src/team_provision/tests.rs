#[path = "regressions.rs"]
mod regressions;

use labby_auth::{Authenticator, VerifiedIdentity};

use super::*;
use crate::{AccessStore, BootstrapOwnerInput, Permission};

fn identity(subject: &str) -> VerifiedIdentity {
    VerifiedIdentity::external(
        Authenticator::OauthBearer,
        "https://accounts.google.com",
        subject,
    )
    .unwrap()
}

fn allowlist_entry() -> AllowlistAdmission {
    AllowlistAdmission::AllowlistEntry {
        added_by_fingerprint: "fp-of-adding-admin".to_owned(),
    }
}

async fn fixture() -> (tempfile::TempDir, AccessStore) {
    let directory = crate::test_support::secure_tempdir();
    let store = AccessStore::open(directory.path().join("access.db"))
        .await
        .unwrap();
    let owner = VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        "owner",
    )
    .unwrap();
    store
        .bootstrap_owner(BootstrapOwnerInput::new(owner, "Team", "Team").unwrap())
        .await
        .unwrap();
    store
            .execute_test_statement(
                "INSERT INTO project_loadouts VALUES('bootstrap-local','bootstrap-default','team','bootstrap-owner',1,1);",
            )
            .await
            .unwrap();
    (directory, store)
}

async fn viewer_state(store: &AccessStore) -> (String, i64, i64, String, i64) {
    store.with_connection(|connection| {
            connection.query_row(
                "SELECT m.role,m.updated_at,a.global_revision,e.metadata_json,
                        (SELECT count(*) FROM access_audit WHERE action='access.team_member.provision')
                 FROM project_memberships m CROSS JOIN access_metadata a
                 JOIN access_audit e ON e.actor_principal_id=m.principal_id AND e.action='access.team_member.provision'
                 WHERE m.principal_id LIKE 'team-member-%'",
                [],
                |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
            ).map_err(map_sqlite_error)
        }).await.unwrap()
}

async fn membership_rows(
    store: &AccessStore,
) -> (Vec<(String, String)>, Vec<(String, String)>, i64) {
    store
            .with_connection(|connection| {
                let mut teams = connection
                    .prepare("SELECT team_id, role FROM team_memberships WHERE principal_id LIKE 'team-member-%' ORDER BY team_id")
                    .map_err(map_sqlite_error)?;
                let teams = teams
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(map_sqlite_error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(map_sqlite_error)?;
                let mut projects = connection
                    .prepare("SELECT project_id, role FROM project_memberships WHERE principal_id LIKE 'team-member-%' ORDER BY project_id")
                    .map_err(map_sqlite_error)?;
                let projects = projects
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(map_sqlite_error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(map_sqlite_error)?;
                let admins: i64 = connection
                    .query_row(
                        "SELECT count(*) FROM platform_administrators WHERE status='active' AND principal_id LIKE 'team-member-%'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(map_sqlite_error)?;
                Ok((teams, projects, admins))
            })
            .await
            .unwrap()
}

#[tokio::test]
async fn allowlisted_member_gets_team_and_project_membership_once() {
    let (_directory, store) = fixture().await;
    let eli = identity("eli");
    assert_eq!(
        store
            .provision_allowlisted(
                eli.clone(),
                "eli@corp.example".into(),
                AllowedUserRole::Member,
                allowlist_entry()
            )
            .await
            .unwrap(),
        TeamMemberProvisionOutcome::Created
    );
    let (teams, projects, admins) = membership_rows(&store).await;
    assert_eq!(
        teams,
        vec![("bootstrap-initial-team".to_owned(), "member".to_owned())]
    );
    assert_eq!(
        projects,
        vec![("bootstrap-default".to_owned(), "member".to_owned())]
    );
    assert_eq!(admins, 0);
    // Repeat sign-in is a no-op and never upgrades the role.
    assert_eq!(
        store
            .provision_allowlisted(
                eli.clone(),
                "eli@corp.example".into(),
                AllowedUserRole::Admin,
                allowlist_entry()
            )
            .await
            .unwrap(),
        TeamMemberProvisionOutcome::AlreadyActive
    );
    assert_eq!(membership_rows(&store).await, (teams, projects, 0));
    let snapshot = store.session_authority(eli).await.unwrap();
    assert!(!snapshot.platform_administrator);
}

#[tokio::test]
async fn allowlisted_admin_is_team_admin_and_platform_admin() {
    let (_directory, store) = fixture().await;
    let eli = identity("eli-admin");
    assert_eq!(
        store
            .provision_allowlisted(
                eli.clone(),
                "eli@corp.example".into(),
                AllowedUserRole::Admin,
                allowlist_entry()
            )
            .await
            .unwrap(),
        TeamMemberProvisionOutcome::Created
    );
    let (teams, projects, admins) = membership_rows(&store).await;
    assert_eq!(
        teams,
        vec![("bootstrap-initial-team".to_owned(), "admin".to_owned())]
    );
    assert_eq!(
        projects,
        vec![("bootstrap-default".to_owned(), "admin".to_owned())]
    );
    assert_eq!(admins, 1);
    // The audit row records who authorized the grant, not only the role.
    let metadata: String = store
            .with_connection(|connection| {
                connection
                    .query_row(
                        "SELECT metadata_json FROM access_audit WHERE action='access.allowlist.provision'",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(map_sqlite_error)
            })
            .await
            .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&metadata).unwrap(),
        serde_json::json!({
            "role": "admin",
            "admitted_via": "allowlist",
            "added_by_fp": "fp-of-adding-admin",
        })
    );
    let snapshot = store.session_authority(eli).await.unwrap();
    assert!(snapshot.platform_administrator);
}

async fn audit_count(store: &AccessStore, action: &'static str) -> i64 {
    store
        .with_connection(move |connection| {
            connection
                .query_row(
                    "SELECT count(*) FROM access_audit WHERE action=?1",
                    [action],
                    |row| row.get(0),
                )
                .map_err(map_sqlite_error)
        })
        .await
        .unwrap()
}

/// Removing the allowlist entry revokes exactly what admission granted, in
/// one audited step; repeating it changes nothing, and the revoked Initial
/// Team membership keeps a later allowlist entry from re-admitting the
/// identity or restoring platform administration.
#[tokio::test]
async fn allowlist_revocation_revokes_admin_grants_once_and_blocks_readmission() {
    let (_directory, store) = fixture().await;
    let eli = identity("eli-revoked");
    store
        .provision_allowlisted(
            eli.clone(),
            "eli@corp.example".into(),
            AllowedUserRole::Admin,
            allowlist_entry(),
        )
        .await
        .unwrap();
    let outcome = store
        .revoke_allowlisted(eli.clone(), "fp-of-removing-admin".into())
        .await
        .unwrap();
    assert_eq!(
        outcome,
        AllowlistRevocationOutcome {
            team_membership: true,
            project_membership: true,
            platform_administrator: true,
        }
    );
    let (teams, projects, admins) = membership_rows(&store).await;
    assert_eq!(
        teams,
        vec![("bootstrap-initial-team".to_owned(), "admin".to_owned())],
        "the membership row is kept, only its status changes"
    );
    assert_eq!(
        projects,
        vec![("bootstrap-default".to_owned(), "admin".to_owned())]
    );
    assert_eq!(admins, 0);
    let snapshot = store.session_authority(eli.clone()).await.unwrap();
    assert!(!snapshot.platform_administrator);
    assert_eq!(
        snapshot.teams,
        Vec::<(String, crate::domain::TeamRole, u64, u64)>::new()
    );
    assert_eq!(
        snapshot.projects,
        Vec::<(String, crate::domain::ProjectRole)>::new()
    );
    let metadata: String = store
        .with_connection(|connection| {
            connection
                .query_row(
                    "SELECT metadata_json FROM access_audit WHERE action='access.allowlist.revoke'",
                    [],
                    |row| row.get(0),
                )
                .map_err(map_sqlite_error)
        })
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&metadata).unwrap(),
        serde_json::json!({
            "revoked_by_fp": "fp-of-removing-admin",
            "team_membership": true,
            "project_membership": true,
            "platform_administrator": true,
        })
    );

    // Idempotent: nothing left to revoke, no second audit row.
    assert_eq!(
        store
            .revoke_allowlisted(eli.clone(), "fp-of-removing-admin".into())
            .await
            .unwrap(),
        AllowlistRevocationOutcome::default()
    );
    assert_eq!(audit_count(&store, "access.allowlist.revoke").await, 1);

    // Re-adding the email later never re-provisions through the allowlist.
    assert_eq!(
        store
            .provision_allowlisted(
                eli.clone(),
                "eli@corp.example".into(),
                AllowedUserRole::Admin,
                allowlist_entry()
            )
            .await
            .unwrap(),
        TeamMemberProvisionOutcome::AlreadyActive
    );
    assert_eq!(membership_rows(&store).await.2, 0);
    assert!(
        !store
            .session_authority(eli)
            .await
            .unwrap()
            .platform_administrator
    );
    assert_eq!(audit_count(&store, "access.allowlist.provision").await, 1);
}

/// Allowlist removal cannot reach Team owner authority (admission never
/// grants it) and is a no-op for an identity with no Principal.
#[tokio::test]
async fn allowlist_revocation_never_touches_team_owner_or_unknown_identity() {
    let (_directory, store) = fixture().await;
    let owner = VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        "owner",
    )
    .unwrap();
    assert_eq!(
        store
            .revoke_allowlisted(owner.clone(), "fp".into())
            .await
            .unwrap(),
        AllowlistRevocationOutcome::default()
    );
    let snapshot = store.session_authority(owner).await.unwrap();
    assert!(snapshot.platform_administrator);
    assert_ne!(
        snapshot.teams,
        Vec::<(String, crate::domain::TeamRole, u64, u64)>::new()
    );
    assert_eq!(
        store
            .revoke_allowlisted(identity("never-signed-in"), "fp".into())
            .await
            .unwrap(),
        AllowlistRevocationOutcome::default()
    );
    assert_eq!(audit_count(&store, "access.allowlist.revoke").await, 0);
}

/// Two session reads racing the same first sign-in must produce one
/// Principal, one Initial Team membership, one platform grant, and one
/// audit row (the writer semaphore serializes callers in-process; this
/// covers two store handles, as two processes would open).
#[tokio::test]
async fn concurrent_allowlisted_admission_creates_one_membership_and_audit_record() {
    let (directory, store) = fixture().await;
    let second = AccessStore::open(directory.path().join("access.db"))
        .await
        .unwrap();
    let eli = identity("concurrent-allowlisted");
    let (first, second) = tokio::join!(
        store.provision_allowlisted(
            eli.clone(),
            "eli@corp.example".into(),
            AllowedUserRole::Admin,
            allowlist_entry()
        ),
        second.provision_allowlisted(
            eli.clone(),
            "eli@corp.example".into(),
            AllowedUserRole::Admin,
            allowlist_entry()
        ),
    );
    let outcomes = [first.unwrap(), second.unwrap()];
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == TeamMemberProvisionOutcome::Created)
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == TeamMemberProvisionOutcome::AlreadyActive)
            .count(),
        1
    );
    let (teams, projects, admins) = membership_rows(&store).await;
    assert_eq!(teams.len(), 1);
    assert_eq!(projects.len(), 1);
    assert_eq!(admins, 1);
    assert_eq!(audit_count(&store, "access.allowlist.provision").await, 1);
    let principals: i64 = store
        .with_connection(|connection| {
            connection
                .query_row(
                    "SELECT count(*) FROM principals WHERE principal_id LIKE 'team-member-%'",
                    [],
                    |row| row.get(0),
                )
                .map_err(map_sqlite_error)
        })
        .await
        .unwrap();
    assert_eq!(principals, 1);
}

/// A `revoked` Initial Team membership — however it was revoked — blocks
/// re-admission through the allowlist, and a later `admin` entry cannot
/// use that path to reactivate the membership or grant platform
/// administration. The gate deliberately has no status filter.
#[tokio::test]
async fn revoked_initial_team_membership_blocks_allowlist_readmission() {
    let (_directory, store) = fixture().await;
    let eli = identity("eli-revoked-by-admin");
    store
        .provision_allowlisted(
            eli.clone(),
            "eli@corp.example".into(),
            AllowedUserRole::Member,
            allowlist_entry(),
        )
        .await
        .unwrap();
    store
        .execute_test_statement(
            "UPDATE team_memberships SET status='revoked',revoked_at=unixepoch()
                 WHERE team_id='bootstrap-initial-team' AND principal_id LIKE 'team-member-%';",
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .provision_allowlisted(
                eli.clone(),
                "eli@corp.example".into(),
                AllowedUserRole::Admin,
                allowlist_entry()
            )
            .await
            .unwrap(),
        TeamMemberProvisionOutcome::AlreadyActive
    );
    let status: String = store
            .with_connection(|connection| {
                connection
                    .query_row(
                        "SELECT status FROM team_memberships WHERE team_id='bootstrap-initial-team' AND principal_id LIKE 'team-member-%'",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(map_sqlite_error)
            })
            .await
            .unwrap();
    assert_eq!(status, "revoked");
    assert_eq!(membership_rows(&store).await.2, 0);
    let snapshot = store.session_authority(eli).await.unwrap();
    assert!(!snapshot.platform_administrator);
    assert_eq!(
        snapshot.teams,
        Vec::<(String, crate::domain::TeamRole, u64, u64)>::new()
    );
    assert_eq!(audit_count(&store, "access.allowlist.provision").await, 1);
}

/// Finding 11: the admission audit id is unique per admission, not per
/// identity, so a later hard delete of a Principal cannot make its
/// re-admission collide on the audit PRIMARY KEY.
#[tokio::test]
async fn allowlist_provision_audit_event_ids_are_unique_per_admission() {
    let (_directory, store) = fixture().await;
    let eli = identity("eli-readmitted");
    store
        .provision_allowlisted(
            eli.clone(),
            "eli@corp.example".into(),
            AllowedUserRole::Member,
            allowlist_entry(),
        )
        .await
        .unwrap();
    // A hard clean-up removes the memberships and grant the admission
    // created but keeps the Principal (the audit trail references it) and
    // the audit rows; the same identity is then admitted again.
    store
        .execute_test_statement(
            "DELETE FROM team_memberships WHERE principal_id LIKE 'team-member-%';
                 DELETE FROM project_memberships WHERE principal_id LIKE 'team-member-%';
                 DELETE FROM platform_administrators WHERE principal_id LIKE 'team-member-%';",
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .provision_allowlisted(
                eli,
                "eli@corp.example".into(),
                AllowedUserRole::Member,
                allowlist_entry()
            )
            .await
            .unwrap(),
        TeamMemberProvisionOutcome::Created
    );
    let ids: Vec<String> = store
            .with_connection(|connection| {
                let mut statement = connection
                    .prepare(
                        "SELECT event_id FROM access_audit WHERE action='access.allowlist.provision' ORDER BY event_id",
                    )
                    .map_err(map_sqlite_error)?;
                let ids = statement
                    .query_map([], |row| row.get(0))
                    .map_err(map_sqlite_error)?
                    .collect::<rusqlite::Result<Vec<String>>>()
                    .map_err(map_sqlite_error)?;
                Ok(ids)
            })
            .await
            .unwrap();
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert_ne!(ids[0], ids[1]);
    for id in &ids {
        let mut parts = id
            .strip_prefix("allowlist-provision-")
            .unwrap()
            .splitn(2, '-');
        let revision: u64 = parts.next().unwrap().parse().expect("revision prefix");
        assert!(revision > 0);
        assert_eq!(parts.next().unwrap().len(), 16, "target fingerprint prefix");
    }
}

/// An identity that already holds an Initial Team membership was admitted
/// before: a later allowlist entry must not rewrite that role or grant
/// platform administration. The default-Project membership is removed so
/// the Initial Team membership is the only gate under test.
#[tokio::test]
async fn existing_team_member_is_not_upgraded_by_allowlist_admin() {
    let (_directory, store) = fixture().await;
    let eli = identity("eli-existing");
    store
        .provision_team_member(
            eli.clone(),
            "employee@example.com".into(),
            "bootstrap-default".into(),
        )
        .await
        .unwrap();
    store
            .execute_test_statement(
                "INSERT INTO team_memberships(membership_id,organization_id,team_id,principal_id,role,status,membership_epoch,created_by,created_at,updated_at,revoked_at)
                 SELECT 'seeded-team-member','bootstrap-local','bootstrap-initial-team',principal_id,'member','active',1,'bootstrap-owner',2,2,NULL
                 FROM principals WHERE principal_id LIKE 'team-member-%';
                 DELETE FROM project_memberships WHERE principal_id LIKE 'team-member-%';",
            )
            .await
            .unwrap();
    assert_eq!(
        store
            .provision_allowlisted(
                eli.clone(),
                "eli@corp.example".into(),
                AllowedUserRole::Admin,
                allowlist_entry()
            )
            .await
            .unwrap(),
        TeamMemberProvisionOutcome::AlreadyActive
    );
    let (teams, _, admins) = membership_rows(&store).await;
    assert_eq!(
        teams,
        vec![("bootstrap-initial-team".to_owned(), "member".to_owned())]
    );
    assert_eq!(admins, 0);
    let snapshot = store.session_authority(eli).await.unwrap();
    assert!(!snapshot.platform_administrator);
}

/// A failure after the Principal and Project membership are written must
/// roll the whole admission back, never leave a half-admitted identity.
#[tokio::test]
async fn failed_allowlisted_admission_leaves_no_partial_principal() {
    let (_directory, store) = fixture().await;
    store
            .execute_test_statement(
                "UPDATE groups SET status='deleted',deleted_at=unixepoch() WHERE group_id='bootstrap-initial-team';",
            )
            .await
            .unwrap();
    assert!(
        store
            .provision_allowlisted(
                identity("rollback"),
                "eli@corp.example".into(),
                AllowedUserRole::Admin,
                allowlist_entry()
            )
            .await
            .is_err()
    );
    let principals: i64 = store
        .with_connection(|connection| {
            connection
                .query_row(
                    "SELECT count(*) FROM principals WHERE principal_id LIKE 'team-member-%'",
                    [],
                    |row| row.get(0),
                )
                .map_err(map_sqlite_error)
        })
        .await
        .unwrap();
    assert_eq!(principals, 0);
    assert_eq!(membership_rows(&store).await, (vec![], vec![], 0));
}

#[tokio::test]
async fn viewer_first_and_repeat_admission_preserve_epochs_and_audit_role() {
    let (_directory, store) = fixture().await;
    let employee = identity("viewer");
    assert_eq!(
        store
            .provision_team_viewer(employee.clone(), "bootstrap-default".into())
            .await
            .unwrap(),
        TeamMemberProvisionOutcome::Created
    );
    let first = viewer_state(&store).await;
    assert_eq!(first.0, "viewer");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&first.3).unwrap(),
        serde_json::json!({"role":"viewer"})
    );
    assert_eq!(first.4, 1);
    assert_eq!(
        store
            .provision_team_viewer(employee.clone(), "bootstrap-default".into())
            .await
            .unwrap(),
        TeamMemberProvisionOutcome::AlreadyActive
    );
    // The older MCP member admission must not upgrade an existing Viewer.
    assert_eq!(
        store
            .provision_team_member(
                employee.clone(),
                "employee@example.com".into(),
                "bootstrap-default".into()
            )
            .await
            .unwrap(),
        TeamMemberProvisionOutcome::AlreadyActive
    );
    assert_eq!(viewer_state(&store).await, first);
    for permission in [Permission::AssetDiscover, Permission::ArtifactPublish] {
        assert!(
            store
                .authorize_project(crate::AuthorizeProjectInput::new(
                    employee.clone(),
                    "bootstrap-default",
                    permission
                ))
                .await
                .is_ok()
        );
    }
    for permission in [Permission::AssetUse, Permission::ProjectManage] {
        assert!(
            store
                .authorize_project(crate::AuthorizeProjectInput::new(
                    employee.clone(),
                    "bootstrap-default",
                    permission
                ))
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn concurrent_viewer_admission_creates_one_membership_and_audit_record() {
    let (directory, store) = fixture().await;
    let second = AccessStore::open(directory.path().join("access.db"))
        .await
        .unwrap();
    let employee = identity("concurrent-viewer");
    let (first, second) = tokio::join!(
        store.provision_team_viewer(employee.clone(), "bootstrap-default".into()),
        second.provision_team_viewer(employee, "bootstrap-default".into()),
    );
    let outcomes = [first.unwrap(), second.unwrap()];
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == TeamMemberProvisionOutcome::Created)
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == TeamMemberProvisionOutcome::AlreadyActive)
            .count(),
        1
    );
    assert_eq!(viewer_state(&store).await.4, 1);
}

#[tokio::test]
async fn viewer_admission_preserves_every_existing_active_role_without_mutation() {
    let (_directory, store) = fixture().await;
    let employee = identity("existing-role");
    store
        .provision_team_viewer(employee.clone(), "bootstrap-default".into())
        .await
        .unwrap();
    for statement in [
        "UPDATE project_memberships SET role='owner' WHERE principal_id LIKE 'team-member-%'",
        "UPDATE project_memberships SET role='admin' WHERE principal_id LIKE 'team-member-%'",
        "UPDATE project_memberships SET role='member' WHERE principal_id LIKE 'team-member-%'",
        "UPDATE project_memberships SET role='viewer' WHERE principal_id LIKE 'team-member-%'",
    ] {
        store.execute_test_statement(statement).await.unwrap();
        let before = viewer_state(&store).await;
        assert_eq!(
            store
                .provision_team_viewer(employee.clone(), "bootstrap-default".into())
                .await
                .unwrap(),
            TeamMemberProvisionOutcome::AlreadyActive
        );
        assert_eq!(viewer_state(&store).await, before);
    }
}

#[tokio::test]
async fn viewer_admission_never_reactivates_disabled_or_revoked_authority() {
    for statement in [
        "UPDATE project_memberships SET status='disabled' WHERE principal_id LIKE 'team-member-%'",
        "UPDATE project_memberships SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
        "UPDATE principals SET status='disabled' WHERE principal_id LIKE 'team-member-%'",
        "UPDATE principals SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
        "UPDATE principal_links SET status='revoked' WHERE principal_id LIKE 'team-member-%'",
        "UPDATE projects SET status='suspended'",
        "UPDATE organizations SET status='disabled'",
    ] {
        let (_directory, store) = fixture().await;
        let employee = identity("revoked-viewer");
        store
            .provision_team_viewer(employee.clone(), "bootstrap-default".into())
            .await
            .unwrap();
        store.execute_test_statement(statement).await.unwrap();
        let before = viewer_state(&store).await;
        assert!(
            store
                .provision_team_viewer(employee, "bootstrap-default".into())
                .await
                .is_err()
        );
        assert_eq!(viewer_state(&store).await, before);
    }
}

#[tokio::test]
async fn first_admission_is_member_and_repeat_is_idempotent_without_escalation() {
    let (_directory, store) = fixture().await;
    let employee = identity("employee");
    assert_eq!(
        store
            .provision_team_member(
                employee.clone(),
                "employee@example.com".into(),
                "bootstrap-default".into()
            )
            .await
            .unwrap(),
        TeamMemberProvisionOutcome::Created
    );
    assert_eq!(
        store
            .provision_team_member(
                employee.clone(),
                "employee@example.com".into(),
                "bootstrap-default".into()
            )
            .await
            .unwrap(),
        TeamMemberProvisionOutcome::AlreadyActive
    );
    assert!(
        store
            .authorize_skill_library(
                employee.clone(),
                "bootstrap-default".into(),
                Permission::AssetUse,
            )
            .await
            .is_ok()
    );
    assert!(
        store
            .authorize_project(crate::AuthorizeProjectInput::new(
                employee,
                "bootstrap-default",
                Permission::ProjectManage,
            ))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn disabled_membership_is_terminal_and_is_not_reactivated() {
    let (_directory, store) = fixture().await;
    let employee = identity("revoked");
    store
        .provision_team_member(
            employee.clone(),
            "employee@example.com".into(),
            "bootstrap-default".into(),
        )
        .await
        .unwrap();
    store
            .execute_test_statement(
                "UPDATE project_memberships SET status='disabled' WHERE principal_id LIKE 'team-member-%';",
            )
            .await
            .unwrap();
    assert!(
        store
            .provision_team_member(
                employee,
                "employee@example.com".into(),
                "bootstrap-default".into()
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn identity_already_bound_to_another_tenant_is_rejected() {
    let (_directory, store) = fixture().await;
    store
            .execute_test_statement(
                "INSERT INTO organizations VALUES('other','Other','active',0,2,2);
                 INSERT INTO principals VALUES('other-user','other','user','active',NULL,2,2);
                 INSERT INTO principal_links VALUES('other-link','other-user','external','https://accounts.google.com','outsider',NULL,'active',1,1,2,2);",
            )
            .await
            .unwrap();
    assert!(
        store
            .provision_team_member(
                identity("outsider"),
                "employee@example.com".into(),
                "bootstrap-default".into()
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn same_identity_can_be_provisioned_into_two_projects_without_id_collision() {
    let (_directory, store) = fixture().await;
    store
            .execute_test_statement(
                "INSERT INTO projects VALUES('second-project','bootstrap-local','Second','active',0,2,2);
                 INSERT INTO project_memberships VALUES('second-owner','bootstrap-local','second-project','bootstrap-owner','owner','active','bootstrap-owner',2,2);
                 INSERT INTO project_loadouts VALUES('bootstrap-local','second-project','team','bootstrap-owner',2,2);",
            )
            .await
            .unwrap();
    let employee = identity("two-project-employee");
    for project in ["bootstrap-default", "second-project"] {
        assert_eq!(
            store
                .provision_team_member(
                    employee.clone(),
                    "employee@example.com".into(),
                    project.into()
                )
                .await
                .unwrap(),
            TeamMemberProvisionOutcome::Created
        );
        assert!(
            store
                .authorize_skill_library(employee.clone(), project.into(), Permission::AssetUse)
                .await
                .is_ok()
        );
    }
}

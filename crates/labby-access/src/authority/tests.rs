use labby_auth::Authenticator;
use labby_primitives::access::{ActionRef, ProjectId, ResourceFamily, TeamId};
use labby_runtime::authority::{AuthorityLeaseError, AuthoritySafeBoundary};

use super::*;
use crate::BootstrapOwnerInput;

fn identity(subject: &str) -> VerifiedIdentity {
    VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        subject,
    )
    .unwrap()
}

fn action(name: &str) -> ActionRef {
    ActionRef::new("tasks", name).unwrap()
}

fn team_resource() -> ResourceRef {
    ResourceRef::new(
        OwnerScope::Team(TeamId::new("bootstrap-initial-team").unwrap()),
        ResourceFamily::Task,
        ResourceId::new("task-1").unwrap(),
    )
}

fn request(
    identity: VerifiedIdentity,
    action_name: &str,
    version: u16,
    capability: Capability,
    ceiling: AuthorityCeiling,
) -> AuthorityRequest {
    AuthorityRequest::new(
        identity,
        version,
        action(action_name),
        team_resource(),
        ceiling,
        None,
        1_000,
        vec![AuthoritySafeBoundary::BeforeDispatch],
        vec![ActionAuthoritySpec::new(
            action("read"),
            ResourceFamily::Task,
            capability,
        )],
    )
}

async fn fixture() -> (
    tempfile::TempDir,
    AccessStore,
    VerifiedIdentity,
    VerifiedIdentity,
) {
    let directory = super::super::test_support::secure_tempdir();
    let store = AccessStore::open(directory.path().join("access.db"))
        .await
        .unwrap();
    let owner = identity("owner-subject");
    store
        .bootstrap_owner(BootstrapOwnerInput::new(owner.clone(), "Local", "Default").unwrap())
        .await
        .unwrap();
    store.execute_test_statement(
            "INSERT INTO principals VALUES('member-1','bootstrap-local','user','active','Member',10,10);
             INSERT INTO principal_links VALUES('member-link','member-1','external','https://accounts.google.com','member-subject',NULL,'active',1,1,10,10);
             INSERT INTO team_memberships VALUES('member-membership','bootstrap-local','bootstrap-initial-team','member-1','member','active',2,'bootstrap-owner',10,10,NULL);"
        ).await.unwrap();
    (directory, store, owner, identity("member-subject"))
}

#[tokio::test]
async fn durable_role_and_transport_ceiling_are_both_required() {
    let (_directory, store, owner, member) = fixture().await;
    let member_lease = authorize_action(
        &store,
        request(
            member.clone(),
            "read",
            ActionAuthoritySpec::SCHEMA_VERSION,
            Capability::ScopeRead,
            AuthorityCeiling::trusted_local(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(member_lease.binding().principal_id(), "member-1");
    assert_eq!(member_lease.binding().capability(), &Capability::ScopeRead);

    let denied_by_role = authorize_action(
        &store,
        request(
            member,
            "read",
            ActionAuthoritySpec::SCHEMA_VERSION,
            Capability::ScopeManage,
            AuthorityCeiling::trusted_local(),
        ),
    )
    .await;
    assert!(matches!(
        denied_by_role,
        Err(AccessStoreError::NotAuthorized)
    ));

    let read_only_context = AuthContext {
        sub: "owner-subject".into(),
        actor_key: None,
        scopes: vec!["lab:read".into()],
        issuer: "browser-session".into(),
        via_session: true,
        csrf_token: None,
        email: None,
    };
    let denied_by_ceiling = authorize_action(
        &store,
        request(
            owner,
            "read",
            ActionAuthoritySpec::SCHEMA_VERSION,
            Capability::ScopeManage,
            AuthorityCeiling::from_auth_context(&read_only_context),
        ),
    )
    .await;
    assert!(matches!(
        denied_by_ceiling,
        Err(AccessStoreError::NotAuthorized)
    ));
}

#[tokio::test]
async fn unknown_action_and_schema_version_fail_before_authority_resolution() {
    let (_directory, store, _owner, member) = fixture().await;
    let unknown_action = authorize_action(
        &store,
        request(
            member.clone(),
            "missing",
            ActionAuthoritySpec::SCHEMA_VERSION,
            Capability::ScopeRead,
            AuthorityCeiling::trusted_local(),
        ),
    )
    .await;
    assert!(matches!(
        unknown_action,
        Err(AccessStoreError::NotAuthorized)
    ));

    let unknown_version = authorize_action(
        &store,
        request(
            member,
            "read",
            ActionAuthoritySpec::SCHEMA_VERSION + 1,
            Capability::ScopeRead,
            AuthorityCeiling::trusted_local(),
        ),
    )
    .await;
    assert!(matches!(
        unknown_version,
        Err(AccessStoreError::NotAuthorized)
    ));
}

#[tokio::test]
async fn personal_scope_is_self_only_for_regular_users() {
    let (_directory, store, owner, member) = fixture().await;
    let personal_resource = ResourceRef::new(
        OwnerScope::Personal(PrincipalId::new("member-1").unwrap()),
        ResourceFamily::Library,
        ResourceId::new("library-1").unwrap(),
    );
    let make_request = |identity, resource| {
        AuthorityRequest::new(
            identity,
            ActionAuthoritySpec::SCHEMA_VERSION,
            action("read"),
            resource,
            AuthorityCeiling::trusted_local(),
            None,
            1_000,
            vec![AuthoritySafeBoundary::BeforeDispatch],
            vec![ActionAuthoritySpec::new(
                action("read"),
                ResourceFamily::Library,
                Capability::ScopeRead,
            )],
        )
    };
    assert!(
        authorize_action(&store, make_request(member, personal_resource.clone()))
            .await
            .is_ok()
    );

    // The platform administrator may cross owner scopes; an ordinary user cannot. Removing
    // the durable platform role proves the latter without changing transport authority.
    store.execute_test_statement("UPDATE platform_administrators SET status='revoked',revoked_at=11 WHERE principal_id='bootstrap-owner';").await.unwrap();
    let denial = authorize_action(&store, make_request(owner, personal_resource)).await;
    assert!(matches!(denial, Err(AccessStoreError::NotAuthorized)));
}

fn project_request(identity: VerifiedIdentity, capability: Capability) -> AuthorityRequest {
    let action = ActionRef::new("access", "access.team_project.assign").unwrap();
    AuthorityRequest::new(
        identity,
        ActionAuthoritySpec::SCHEMA_VERSION,
        action.clone(),
        ResourceRef::new(
            OwnerScope::Project(ProjectId::new("bootstrap-default").unwrap()),
            ResourceFamily::Project,
            ResourceId::new("bootstrap-default").unwrap(),
        ),
        AuthorityCeiling::trusted_local(),
        None,
        1_000,
        vec![AuthoritySafeBoundary::BeforeDispatch],
        vec![ActionAuthoritySpec::new(
            action,
            ResourceFamily::Project,
            capability,
        )],
    )
}

#[tokio::test]
async fn team_derived_project_roles_authorize_and_bind_their_epochs() {
    let (_directory, store, _owner, member) = fixture().await;
    // The member has no direct Project membership: denied.
    assert!(matches!(
        authorize_action(
            &store,
            project_request(member.clone(), Capability::ScopeRead)
        )
        .await,
        Err(AccessStoreError::NotAuthorized)
    ));
    // Assign the Team to the Project as admin: the member now holds the
    // Team-derived admin role and may manage.
    store
            .execute_test_statement(
                "INSERT INTO team_project_assignments VALUES('assign-1','bootstrap-local','bootstrap-initial-team','bootstrap-default','admin','active',1,'bootstrap-owner',20,20,NULL);",
            )
            .await
            .unwrap();
    let lease = authorize_action(
        &store,
        project_request(member.clone(), Capability::ScopeManage),
    )
    .await
    .unwrap();
    assert_eq!(lease.binding().principal_id(), "member-1");
    let epochs = refresh_authority_epochs(
        &store,
        member.clone(),
        OwnerScope::Project(ProjectId::new("bootstrap-default").unwrap()),
        Capability::ScopeManage,
    )
    .await
    .unwrap();
    assert!(
        lease
            .validate_at(AuthoritySafeBoundary::BeforeDispatch, 1_500, &epochs)
            .is_ok()
    );
    // Downgrading the Team's assignment changes the contributing epochs
    // and both re-authorization and the outstanding lease observe it.
    store
            .execute_test_statement(
                "UPDATE team_project_assignments SET role='viewer',assignment_epoch=assignment_epoch+1 WHERE assignment_id='assign-1'; UPDATE team_memberships SET membership_epoch=membership_epoch+1 WHERE membership_id='member-membership';",
            )
            .await
            .unwrap();
    assert!(matches!(
        authorize_action(
            &store,
            project_request(member.clone(), Capability::ScopeManage)
        )
        .await,
        Err(AccessStoreError::NotAuthorized)
    ));
    let downgraded = refresh_authority_epochs(
        &store,
        member,
        OwnerScope::Project(ProjectId::new("bootstrap-default").unwrap()),
        Capability::ScopeRead,
    )
    .await
    .unwrap();
    assert_eq!(
        lease.validate_at(AuthoritySafeBoundary::BeforeDispatch, 1_500, &downgraded),
        Err(AuthorityLeaseError::AuthorityChanged)
    );
}

#[tokio::test]
async fn direct_project_role_downgrade_and_credential_revocation_invalidate_leases() {
    let (_directory, store, _owner, member) = fixture().await;
    store
            .execute_test_statement(
                "INSERT INTO project_memberships VALUES('member-project','bootstrap-local','bootstrap-default','member-1','admin','active','bootstrap-owner',20,20);",
            )
            .await
            .unwrap();
    let project = OwnerScope::Project(ProjectId::new("bootstrap-default").unwrap());
    let lease = authorize_action(
        &store,
        project_request(member.clone(), Capability::ScopeManage),
    )
    .await
    .unwrap();
    let current = refresh_authority_epochs(
        &store,
        member.clone(),
        project.clone(),
        Capability::ScopeRead,
    )
    .await
    .unwrap();
    assert_eq!(current.project_membership_epoch(), Some(1));
    assert!(
        lease
            .validate_at(AuthoritySafeBoundary::BeforeDispatch, 1_500, &current)
            .is_ok()
    );
    // A role downgrade through any statement bumps the membership epoch.
    store
        .execute_test_statement(
            "UPDATE project_memberships SET role='viewer' WHERE membership_id='member-project';",
        )
        .await
        .unwrap();
    let downgraded = refresh_authority_epochs(
        &store,
        member.clone(),
        project.clone(),
        Capability::ScopeRead,
    )
    .await
    .unwrap();
    assert_eq!(downgraded.project_membership_epoch(), Some(2));
    assert_eq!(
        lease.validate_at(AuthoritySafeBoundary::BeforeDispatch, 1_500, &downgraded),
        Err(AuthorityLeaseError::AuthorityChanged)
    );
    // Revoking the credential link behind the identity moves both the
    // principal epoch and the credential generation; the identity itself
    // no longer resolves.
    store
            .execute_test_statement(
                "UPDATE principal_links SET status='revoked',link_generation=link_generation+1 WHERE link_id='member-link';",
            )
            .await
            .unwrap();
    assert!(matches!(
        refresh_authority_epochs(&store, member, project, Capability::ScopeRead).await,
        Err(AccessStoreError::NotAuthorized)
    ));
    let epoch: i64 = store
        .with_connection(|connection| {
            connection
                .query_row(
                    "SELECT epoch FROM principal_epochs WHERE principal_id='member-1'",
                    [],
                    |row| row.get(0),
                )
                .map_err(map_sqlite_error)
        })
        .await
        .unwrap();
    assert_eq!(epoch, 2);
}

#[tokio::test]
async fn lab_scope_admits_team_management_and_only_lab_admin_admits_platform() {
    let (_directory, store, owner, _member) = fixture().await;
    let context = |scopes: &[&str]| AuthContext {
        sub: "owner-subject".into(),
        actor_key: None,
        scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        issuer: "browser-session".into(),
        via_session: true,
        csrf_token: None,
        email: None,
    };
    // A Team owner with the ordinary `lab` scope manages its Team: the
    // durable role decides, the transport only caps platform authority.
    let lab = AuthorityCeiling::from_auth_context(&context(&["lab"]));
    assert!(lab.allows(Capability::ScopeManage));
    assert!(lab.allows(Capability::MembershipManage));
    assert!(lab.allows(Capability::OwnershipTransfer));
    assert!(!lab.admits_platform());
    assert!(
        authorize_action(
            &store,
            request(
                owner.clone(),
                "read",
                ActionAuthoritySpec::SCHEMA_VERSION,
                Capability::MembershipManage,
                lab,
            ),
        )
        .await
        .is_ok()
    );
    let read_only = AuthorityCeiling::from_auth_context(&context(&["lab:read"]));
    assert!(read_only.allows(Capability::ScopeRead));
    assert!(!read_only.allows(Capability::ScopeOperate));
    let admin = AuthorityCeiling::from_auth_context(&context(&["lab", "lab:admin"]));
    assert!(admin.admits_platform());
    assert!(admin.allows(Capability::PlatformManage));
    for capability in Capability::ALL {
        assert_eq!(
            AuthorityCeiling::from_auth_context(&context(&["lab"])).allows(*capability),
            !capability.is_platform(),
            "{}",
            capability.as_wire()
        );
    }
}

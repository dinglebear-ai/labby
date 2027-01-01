use super::*;

#[test]
fn opaque_ids_reject_empty_values_without_normalizing_valid_values() {
    assert!(PrincipalId::new("").is_err());
    assert!(OrganizationId::new("  ").is_err());
    assert!(ProjectId::new("\n").is_err());
    assert!(TeamId::new("\t").is_err());

    let id = PrincipalId::new(" Principal-A ").expect("non-empty ID");
    assert_eq!(id.as_str(), " Principal-A ");
}

#[test]
fn team_and_membership_status_vocabulary_is_closed() {
    for status in [
        TeamStatus::Active,
        TeamStatus::Suspended,
        TeamStatus::DeletionPending,
    ] {
        assert_eq!(
            TeamStatus::from_persisted(status.as_persisted()),
            Some(status)
        );
    }
    assert_eq!(TeamStatus::from_persisted("deleted"), None);

    for status in [MembershipStatus::Active, MembershipStatus::Suspended] {
        assert_eq!(
            MembershipStatus::from_persisted(status.as_persisted()),
            Some(status)
        );
    }
    assert_eq!(MembershipStatus::from_persisted("removed"), None);
}

#[test]
fn teams_require_canonical_names_and_start_active_at_epoch_zero() {
    let organization = Organization::new(OrganizationId::new("org-a").unwrap());
    assert!(
        Team::new(
            TeamId::new("team-a").unwrap(),
            organization.id().clone(),
            "  "
        )
        .is_err()
    );
    assert!(
        Team::new(
            TeamId::new("team-a").unwrap(),
            organization.id().clone(),
            " Team A "
        )
        .is_err()
    );
    let team = Team::new(
        TeamId::new("team-a").unwrap(),
        organization.id().clone(),
        "Team A",
    )
    .unwrap();
    assert_eq!(team.name(), "Team A");
    assert_eq!(team.status(), TeamStatus::Active);
    assert_eq!(team.policy_epoch().get(), 0);
    assert_eq!(team.membership_epoch().get(), 0);
}

#[test]
fn authority_epochs_reject_negative_storage_and_overflow() {
    assert_eq!(AuthorityEpoch::from_persisted(-1), None);
    assert_eq!(AuthorityEpoch::from_persisted(7).unwrap().get(), 7);
    let mut exhausted = AuthorityEpoch(u64::MAX);
    assert_eq!(exhausted.advance(), Err(DomainError::EpochExhausted));
    assert_eq!(exhausted.get(), u64::MAX);
}

#[test]
fn project_membership_requires_the_principal_and_project_to_share_an_organization() {
    let org_a = Organization::new(OrganizationId::new("org-a").unwrap());
    let org_b = Organization::new(OrganizationId::new("org-b").unwrap());
    let principal = Principal::new(PrincipalId::new("alice").unwrap(), org_a.id().clone());
    let project = Project::new(ProjectId::new("phoenix").unwrap(), org_b.id().clone());

    let error = ProjectMembership::new(&principal, &project, ProjectRole::Member).unwrap_err();
    assert_eq!(error, DomainError::OrganizationMismatch);
}

#[test]
fn project_membership_retains_its_organization_identity() {
    let organization = Organization::new(OrganizationId::new("org-a").unwrap());
    let principal = Principal::new(
        PrincipalId::new("alice").unwrap(),
        organization.id().clone(),
    );
    let project = Project::new(
        ProjectId::new("phoenix").unwrap(),
        organization.id().clone(),
    );

    let membership = ProjectMembership::new(&principal, &project, ProjectRole::Member).unwrap();
    assert_eq!(membership.organization_id(), organization.id());
}

#[test]
fn team_role_vocabulary_is_closed() {
    for role in [TeamRole::Owner, TeamRole::Admin, TeamRole::Member] {
        assert_eq!(TeamRole::from_persisted(role.as_persisted()), Some(role));
    }
    assert_eq!(TeamRole::from_persisted("viewer"), None);
}

#[test]
fn project_roles_allow_upload_without_expanding_viewer_execution_or_management() {
    assert_eq!(
        ProjectRole::Owner.permissions(),
        &[
            Permission::ProjectRead,
            Permission::ProjectManage,
            Permission::AssetDiscover,
            Permission::AssetUse,
            Permission::ArtifactUse,
            Permission::ArtifactSync,
            Permission::ArtifactFollow,
            Permission::ArtifactFork,
            Permission::ArtifactPublish,
        ]
    );
    assert_eq!(
        ProjectRole::Admin.permissions(),
        &[
            Permission::ProjectRead,
            Permission::ProjectManage,
            Permission::AssetDiscover,
            Permission::AssetUse,
            Permission::ArtifactUse,
            Permission::ArtifactSync,
            Permission::ArtifactFollow,
            Permission::ArtifactFork,
            Permission::ArtifactPublish,
        ]
    );
    assert_eq!(
        ProjectRole::Member.permissions(),
        &[
            Permission::ProjectRead,
            Permission::AssetDiscover,
            Permission::AssetUse,
            Permission::ArtifactUse,
            Permission::ArtifactPublish,
        ]
    );
    assert_eq!(
        ProjectRole::Viewer.permissions(),
        &[
            Permission::ProjectRead,
            Permission::AssetDiscover,
            Permission::ArtifactPublish
        ]
    );
}

#[test]
fn project_role_precedence_is_explicit_and_stable() {
    assert_eq!(
        ProjectRole::Viewer.max(ProjectRole::Member),
        ProjectRole::Member
    );
    assert_eq!(
        ProjectRole::Member.max(ProjectRole::Admin),
        ProjectRole::Admin
    );
    assert_eq!(
        ProjectRole::Admin.max(ProjectRole::Owner),
        ProjectRole::Owner
    );
    assert_eq!(ProjectRole::Owner.as_persisted(), "owner");
}

#[test]
fn a_project_has_at_most_one_non_empty_named_loadout_mapping() {
    let organization_id = OrganizationId::new("engineering").unwrap();
    let project = Project::new(ProjectId::new("phoenix").unwrap(), organization_id.clone());
    assert_eq!(
        ProjectLoadout::new(&project, "  ").unwrap_err(),
        DomainError::EmptyLoadoutName
    );

    let mapping = ProjectLoadout::new(&project, "production").unwrap();
    assert_eq!(mapping.organization_id(), &organization_id);
    assert_eq!(mapping.project_id(), project.id());
    assert_eq!(mapping.loadout_name(), "production");
}

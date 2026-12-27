use super::*;

async fn project_access(store: &AccessStore, identity: &VerifiedIdentity) -> usize {
    let identity = identity.clone();
    store.list_effective_projects(identity).await.unwrap().len()
}

/// Default-Project access lasts exactly as long as some Team membership
/// is active, and each end of it leaves an audit row.
#[tokio::test]
async fn default_project_access_ends_with_the_last_active_team_membership() {
    use crate::access::{AddTeamMemberInput, CreateTeamInput, TeamMembershipInput, TeamRole};

    let (_directory, store) = fixture().await;
    let owner = VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        "owner",
    )
    .unwrap();
    store
        .create_team(CreateTeamInput::new(owner.clone(), "second", "Second").unwrap())
        .await
        .unwrap();
    for (subject, role) in [
        ("suspended", AllowedUserRole::Member),
        ("moved", AllowedUserRole::Admin),
    ] {
        let person = identity(subject);
        store
            .provision_allowlisted(
                person.clone(),
                format!("{subject}@corp.example"),
                role,
                allowlist_entry(),
            )
            .await
            .unwrap();
        assert_eq!(project_access(&store, &person).await, 1);
    }
    let principal = |subject: &str| {
        format!(
            "{ADMITTED_PRINCIPAL}{}",
            identity(subject).safe_fingerprint().replace(':', "-")
        )
    };
    let member = |team: &str, subject: &str| {
        TeamMembershipInput::new(owner.clone(), team, principal(subject)).unwrap()
    };
    let ended = async || {
        store
                .with_connection(|connection| {
                    connection
                        .query_row(
                            "SELECT count(*) FROM access_audit WHERE target_kind='project_membership' AND reason_code='no_active_team'",
                            [],
                            |row| row.get::<_, i64>(0),
                        )
                        .map_err(map_sqlite_error)
                })
                .await
                .unwrap()
    };

    store
        .suspend_team_member(member("bootstrap-initial-team", "suspended"))
        .await
        .unwrap();
    assert_eq!(project_access(&store, &identity("suspended")).await, 0);
    assert_eq!(ended().await, 1);
    store
        .remove_team_member(member("bootstrap-initial-team", "suspended"))
        .await
        .unwrap();
    assert_eq!(ended().await, 1, "nothing was left to end");

    // Another active Team keeps the access until it ends too.
    store
        .add_team_member(
            AddTeamMemberInput::new(
                owner.clone(),
                "second",
                principal("moved"),
                TeamRole::Member,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    store
        .remove_team_member(member("bootstrap-initial-team", "moved"))
        .await
        .unwrap();
    assert_eq!(project_access(&store, &identity("moved")).await, 1);
    store
        .remove_team_member(member("second", "moved"))
        .await
        .unwrap();
    assert_eq!(project_access(&store, &identity("moved")).await, 0);
    assert_eq!(ended().await, 2);

    // A later sign-in admits neither of them again.
    for subject in ["suspended", "moved"] {
        store
            .provision_allowlisted(
                identity(subject),
                format!("{subject}@corp.example"),
                AllowedUserRole::Member,
                allowlist_entry(),
            )
            .await
            .unwrap();
        assert_eq!(project_access(&store, &identity(subject)).await, 0);
    }
    assert_eq!(project_access(&store, &owner).await, 1);
}

/// Project access that never came with a Team outlives a Team membership:
/// a Team manager may end only what their Team carried.
#[tokio::test]
async fn leaving_another_team_keeps_an_automatic_viewer() {
    use crate::access::{AddTeamMemberInput, CreateTeamInput, TeamMembershipInput, TeamRole};

    let (_directory, store) = fixture().await;
    let owner = VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        "owner",
    )
    .unwrap();
    let viewer = identity("viewer");
    store
        .provision_team_viewer(viewer.clone(), "bootstrap-default".into())
        .await
        .unwrap();
    let principal = format!(
        "{ADMITTED_PRINCIPAL}{}",
        viewer.safe_fingerprint().replace(':', "-")
    );
    store
        .create_team(CreateTeamInput::new(owner.clone(), "second", "Second").unwrap())
        .await
        .unwrap();
    store
        .add_team_member(
            AddTeamMemberInput::new(owner.clone(), "second", principal.clone(), TeamRole::Member)
                .unwrap(),
        )
        .await
        .unwrap();
    store
        .remove_team_member(TeamMembershipInput::new(owner, "second", principal).unwrap())
        .await
        .unwrap();
    assert_eq!(project_access(&store, &viewer).await, 1);
}

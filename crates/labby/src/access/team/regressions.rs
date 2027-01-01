use super::*;

/// Everything a Team or membership mutation records: epochs, timestamps,
/// global revision, and audit rows.
async fn recorded_state(store: &AccessStore) -> Vec<String> {
    store
        .with_connection(|connection| {
            // Backdate timestamps so a rewrite within the same second still shows.
            connection
                .execute_batch(
                    "UPDATE groups SET updated_at=1;
                         UPDATE team_memberships SET updated_at=1;",
                )
                .map_err(map_sqlite_error)?;
            read_recorded_state(connection)
        })
        .await
        .unwrap()
}

fn read_recorded_state(connection: &mut Connection) -> AccessStoreResult<Vec<String>> {
    let mut statement = connection
            .prepare(
                "SELECT 'team|'||group_id||'|'||status||'|'||policy_epoch||'|'||membership_epoch||'|'||updated_at FROM groups
                 UNION ALL SELECT 'member|'||membership_id||'|'||role||'|'||status||'|'||membership_epoch||'|'||updated_at||'|'||coalesce(revoked_at,'-') FROM team_memberships
                 UNION ALL SELECT 'revision|'||global_revision FROM access_metadata
                 UNION ALL SELECT 'audit|'||count(*) FROM access_audit
                 ORDER BY 1",
            )
            .map_err(map_sqlite_error)?;
    statement
        .query_map([], |row| row.get(0))
        .map_err(map_sqlite_error)?
        .collect::<Result<_, _>>()
        .map_err(map_sqlite_error)
}

async fn set_team_status(
    store: &AccessStore,
    actor: &VerifiedIdentity,
    team_id: &str,
    status: &str,
) -> AccessStoreResult<()> {
    if status == "active" {
        store.activate_team(actor.clone(), team_id.into()).await
    } else {
        store.suspend_team(actor.clone(), team_id.into()).await
    }
}

#[tokio::test]
async fn repeated_team_status_succeeds_without_recording_a_change() {
    let (_directory, store, owner) = store().await;
    store
        .create_team(CreateTeamInput::new(owner.clone(), "team-a", "Team A").unwrap())
        .await
        .unwrap();
    // The Team starts active, so each status is asked for while already set.
    for status in ["active", "suspended", "active"] {
        set_team_status(&store, &owner, "team-a", status)
            .await
            .unwrap();
        let before = recorded_state(&store).await;
        assert!(
            before
                .iter()
                .any(|row| row.starts_with(&format!("team|team-a|{status}|")))
        );
        set_team_status(&store, &owner, "team-a", status)
            .await
            .unwrap_or_else(|error| panic!("repeated {status}: {error:?}"));
        let after = store.with_connection(read_recorded_state).await.unwrap();
        assert_eq!(after, before, "repeated {status}");
    }
}

#[tokio::test]
async fn team_status_denials_do_not_depend_on_the_current_status() {
    let (_directory, store, owner) = store().await;
    let team_owner = identity("team-owner");
    let member = identity("member");
    seed_principal(&store, "team-owner", "team-owner").await;
    seed_principal(&store, "member", "member").await;
    for team in ["team-a", "gone"] {
        store
            .create_team(CreateTeamInput::new(owner.clone(), team, team).unwrap())
            .await
            .unwrap();
    }
    for (id, role) in [
        ("team-owner", TeamRole::Owner),
        ("member", TeamRole::Member),
    ] {
        store
            .add_team_member(AddTeamMemberInput::new(owner.clone(), "team-a", id, role).unwrap())
            .await
            .unwrap();
    }
    store
            .with_connection(|connection| {
                connection
                    .execute_batch(
                        "UPDATE groups SET status='deleted',deleted_at=2 WHERE group_id='gone';
                         INSERT INTO organizations(organization_id,name,status,created_at,updated_at) VALUES('elsewhere','Elsewhere','active',2,2);
                         INSERT INTO principals(principal_id,organization_id,kind,status,display_name,created_at,updated_at) VALUES('foreign-owner','elsewhere','user','active',NULL,2,2);
                         INSERT INTO groups(group_id,organization_id,name,kind,status,policy_epoch,membership_epoch,created_by,created_at,updated_at) VALUES('foreign-active','elsewhere','A','team','active',1,1,'foreign-owner',2,2),('foreign-suspended','elsewhere','S','team','suspended',1,1,'foreign-owner',2,2);",
                    )
                    .map_err(map_sqlite_error)
            })
            .await
            .unwrap();

    let before = recorded_state(&store).await;
    for status in ["active", "suspended"] {
        for team in ["missing", "gone", "foreign-active", "foreign-suspended"] {
            let result = set_team_status(&store, &owner, team, status).await;
            assert!(
                matches!(result, Err(AccessStoreError::TeamUnavailable)),
                "{team} {status}: {result:?}"
            );
        }
        let result = set_team_status(&store, &member, "team-a", status).await;
        assert!(matches!(result, Err(AccessStoreError::NotAuthorized)));
    }
    let after = store.with_connection(read_recorded_state).await.unwrap();
    assert_eq!(after, before);

    // Suspension ends the Team owner's own authority; only a platform
    // administrator may repeat or undo it.
    set_team_status(&store, &team_owner, "team-a", "suspended")
        .await
        .unwrap();
    for status in ["suspended", "active"] {
        for actor in [&team_owner, &member] {
            let result = set_team_status(&store, actor, "team-a", status).await;
            assert!(matches!(result, Err(AccessStoreError::NotAuthorized)));
        }
    }
}

async fn change_member(
    store: &AccessStore,
    actor: &VerifiedIdentity,
    team_id: &str,
    principal_id: &str,
    change: &str,
) -> AccessStoreResult<()> {
    let membership = TeamMembershipInput::new(actor.clone(), team_id, principal_id).unwrap();
    match change {
        "suspend" => store.suspend_team_member(membership).await,
        "remove" => store.remove_team_member(membership).await,
        _ => {
            store
                .set_team_member_role(
                    AddTeamMemberInput::new(actor.clone(), team_id, principal_id, TeamRole::Admin)
                        .unwrap(),
                )
                .await
        }
    }
}

#[tokio::test]
async fn repeated_member_change_succeeds_without_recording_a_change() {
    let (_directory, store, owner) = store().await;
    let outsider = identity("outsider");
    for id in ["target", "never-joined", "outsider"] {
        seed_principal(&store, id, id).await;
    }
    for team in ["team-a", "gone"] {
        store
            .create_team(CreateTeamInput::new(owner.clone(), team, team).unwrap())
            .await
            .unwrap();
        store
            .add_team_member(
                AddTeamMemberInput::new(owner.clone(), team, "target", TeamRole::Member).unwrap(),
            )
            .await
            .unwrap();
    }
    for change in ["role", "suspend", "remove"] {
        for team in ["team-a", "gone"] {
            change_member(&store, &owner, team, "target", change)
                .await
                .unwrap();
        }
        let before = recorded_state(&store).await;
        change_member(&store, &owner, "team-a", "target", change)
            .await
            .unwrap_or_else(|error| panic!("repeated {change}: {error:?}"));

        // The same repeat stays denied without authority, for a principal
        // that never joined, and for a Team that no longer exists.
        let result = change_member(&store, &outsider, "team-a", "target", change).await;
        assert!(matches!(result, Err(AccessStoreError::NotAuthorized)));
        let set_gone = |status: &'static str| {
            store.with_connection(move |connection| {
                    connection
                        .execute("UPDATE groups SET status=?1,deleted_at=CASE WHEN ?1='deleted' THEN 2 END WHERE group_id='gone'", [status])
                        .map_err(map_sqlite_error)
                })
        };
        set_gone("deleted").await.unwrap();
        for (team, principal) in [
            ("team-a", "never-joined"),
            ("missing", "target"),
            ("gone", "target"),
        ] {
            let result = change_member(&store, &owner, team, principal, change).await;
            assert!(
                matches!(result, Err(AccessStoreError::TeamUnavailable)),
                "{team} {principal} {change}: {result:?}"
            );
        }
        set_gone("active").await.unwrap();
        let after = store.with_connection(read_recorded_state).await.unwrap();
        assert_eq!(after, before, "repeated {change}");
    }

    // A removed member has no role left to match and cannot be suspended.
    for change in ["role", "suspend"] {
        let result = change_member(&store, &owner, "team-a", "target", change).await;
        assert!(
            matches!(result, Err(AccessStoreError::TeamUnavailable)),
            "{change}: {result:?}"
        );
    }
}

#[tokio::test]
async fn repeated_member_change_keeps_the_owner_rules() {
    let (_directory, store, owner) = store().await;
    let admin = identity("admin");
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
    let set_owner = |actor: &VerifiedIdentity, target: &str| {
        store.set_team_member_role(
            AddTeamMemberInput::new(
                actor.clone(),
                "bootstrap-initial-team",
                target,
                TeamRole::Owner,
            )
            .unwrap(),
        )
    };
    let change = |actor, target, change| {
        change_member(&store, actor, "bootstrap-initial-team", target, change)
    };
    change(&owner, "second-owner", "suspend").await.unwrap();
    let before = recorded_state(&store).await;

    // One active owner is left. Naming it owner again changes nothing;
    // taking it away is still refused, however often it is asked.
    set_owner(&owner, "bootstrap-owner").await.unwrap();
    for _ in 0..2 {
        for action in ["role", "suspend", "remove"] {
            let result = change(&owner, "bootstrap-owner", action).await;
            assert!(
                matches!(result, Err(AccessStoreError::LastActiveTeamOwner)),
                "{action}: {result:?}"
            );
        }
    }
    // A suspended owner is not the last active one, so its repeat is fine.
    change(&owner, "second-owner", "suspend").await.unwrap();
    // An admin may not touch an owner, even when nothing would change.
    for result in [
        set_owner(&admin, "bootstrap-owner").await,
        change(&admin, "second-owner", "suspend").await,
    ] {
        assert!(matches!(result, Err(AccessStoreError::NotAuthorized)));
    }
    let after = store.with_connection(read_recorded_state).await.unwrap();
    assert_eq!(after, before);
}

/// The Initial Team's policy epoch, audited status changes, and status.
async fn status_changes(store: &AccessStore) -> AccessStoreResult<(i64, i64, String)> {
    store
            .with_connection(|connection| {
                connection
                    .query_row(
                        "SELECT policy_epoch,(SELECT count(*) FROM access_audit WHERE action='access.team.status'),status FROM groups WHERE group_id='bootstrap-initial-team'",
                        [],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .map_err(map_sqlite_error)
            })
            .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_team_status_changes_record_each_real_change_once() {
    let (directory, first, owner) = store().await;
    let second = AccessStore::open(directory.path().join("access.db"))
        .await
        .unwrap();
    let team = "bootstrap-initial-team";
    let suspends = (0..8).map(|index| {
        let store = if index % 2 == 0 { &first } else { &second };
        store.suspend_team(owner.clone(), team.into())
    });
    for result in futures::future::join_all(suspends).await {
        result.unwrap();
    }
    assert_eq!(
        status_changes(&first).await.unwrap(),
        (2, 1, "suspended".into())
    );

    // Mixed with the opposite change, every audit row is one epoch step and
    // the last row names the status that is stored.
    let mixed = (0..16).map(|index| {
        let store = if index % 2 == 0 { &first } else { &second };
        let status = if index % 3 == 0 {
            "active"
        } else {
            "suspended"
        };
        set_team_status(store, &owner, team, status)
    });
    for result in futures::future::join_all(mixed).await {
        result.unwrap();
    }
    let (epoch, audited, status) = status_changes(&second).await.unwrap();
    assert_eq!(epoch, audited + 1);
    let last: String = first
            .with_connection(|connection| {
                connection
                    .query_row(
                        "SELECT reason_code FROM access_audit WHERE action='access.team.status' ORDER BY policy_epoch DESC LIMIT 1",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(map_sqlite_error)
            })
            .await
            .unwrap();
    assert_eq!(last, status);
}

async fn invite(
    store: &AccessStore,
    owner: &VerifiedIdentity,
    principal_id: &'static str,
    token: [u8; 32],
) -> AccessStoreResult<TeamInvitationSnapshot> {
    let team = "bootstrap-initial-team";
    let input = CreateTeamInvitationInput::new(
        owner.clone(),
        team,
        principal_id,
        TeamRole::Member,
        token,
        600,
    )?;
    store.create_team_invitation(input).await
}

#[tokio::test]
async fn a_repeated_invitation_is_a_conflict_not_an_outage() {
    let (_directory, store, owner) = store().await;
    let guest = identity("guest");
    seed_principal(&store, "guest", "guest").await;
    let kind = |error: AccessStoreError| {
        crate::dispatch::access_errors::map_store_error("access", error, || panic!("not a denial"))
            .kind()
            .to_owned()
    };
    let accept = |token| {
        let guest = guest.clone();
        store.accept_team_invitation(AcceptTeamInvitationInput::new(guest, token).unwrap())
    };

    invite(&store, &owner, "guest", [1; 32]).await.unwrap();
    accept([1; 32]).await.unwrap();
    let same_token = invite(&store, &owner, "guest", [1; 32]).await.unwrap_err();
    assert_eq!(kind(same_token), "conflict");

    invite(&store, &owner, "guest", [2; 32]).await.unwrap();
    let already_member = accept([2; 32]).await.unwrap_err();
    assert_eq!(kind(already_member), "conflict");
}

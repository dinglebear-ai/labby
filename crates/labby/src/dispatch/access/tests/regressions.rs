use super::*;

/// Runs one access action and returns the answer or refusal exactly as sent.
async fn answer(
    store: &crate::access::AccessStore,
    identity: &VerifiedIdentity,
    action: &str,
    params: Value,
) -> String {
    let context = AccessDispatchContext {
        store: store.clone(),
        sign_ins: None,
        identity: identity.clone(),
        ceiling: AuthorityCeiling::trusted_local(),
        installation_id: "test".into(),
        #[cfg(feature = "gateway")]
        gateway_manager: None,
    };
    match dispatch(context, action, params).await {
        Ok(value) => value.to_string(),
        Err(error) => format!("{} {}", error, error.to_agent_value()),
    }
}

#[tokio::test]
async fn repeated_team_changes_answer_ok_and_every_refusal_reads_the_same() {
    use crate::access::test_support::{browser, fixture};

    let (directory, store, owner) = fixture().await;
    let (outsider, member) = (browser("outsider"), browser("member"));
    let sql = rusqlite::Connection::open(directory.path().join("access.db")).unwrap();
    sql.execute_batch(
            "INSERT INTO organizations(organization_id,name,status,created_at,updated_at) VALUES('elsewhere','Elsewhere','active',2,2);
             INSERT INTO principals(principal_id,organization_id,kind,status,display_name,created_at,updated_at) VALUES('outsider','bootstrap-local','user','active',NULL,2,2),('member','bootstrap-local','user','active',NULL,2,2),('target','bootstrap-local','user','active',NULL,2,2),('stranger','elsewhere','user','active',NULL,2,2);
             INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES('link-outsider','outsider','external','https://accounts.google.com','outsider',NULL,'active',1,1,2,2),('link-member','member','external','https://accounts.google.com','member',NULL,'active',1,1,2,2);",
        )
        .unwrap();
    for team in ["team-a", "gone", "leaving"] {
        answer(
            &store,
            &owner,
            "access.team.create",
            json!({"team_id": team, "name": team}),
        )
        .await;
        for principal in ["member", "target"] {
            answer(
                &store,
                &owner,
                "access.team.member.add",
                json!({"team_id": team, "principal_id": principal, "role": "member"}),
            )
            .await;
        }
    }
    sql.execute_batch(
            "UPDATE groups SET status='deleted',deleted_at=2 WHERE group_id='gone';
             UPDATE groups SET status='deletion_pending' WHERE group_id='leaving';
             INSERT INTO groups(group_id,organization_id,name,kind,status,policy_epoch,membership_epoch,created_by,created_at,updated_at) VALUES('foreign-active','elsewhere','A','team','active',1,1,'stranger',2,2),('foreign-suspended','elsewhere','S','team','suspended',1,1,'stranger',2,2);",
        )
        .unwrap();

    let denial = format!("{} {}", denied(), denied().to_agent_value());
    for action in [
        "access.team.member.role.set",
        "access.team.member.suspend",
        "access.team.member.remove",
        "access.team.suspend",
        "access.team.activate",
    ] {
        let params =
            |team: &str| json!({"team_id": team, "principal_id": "target", "role": "admin"});
        for attempt in ["first", "repeat"] {
            assert_eq!(
                answer(&store, &owner, action, params("team-a")).await,
                r#"{"ok":true}"#,
                "{action} {attempt}"
            );
            for caller in [&outsider, &member] {
                assert_eq!(
                    answer(&store, caller, action, params("team-a")).await,
                    denial,
                    "{action} {attempt}"
                );
            }
            for team in [
                "missing",
                "gone",
                "leaving",
                "foreign-active",
                "foreign-suspended",
            ] {
                assert_eq!(
                    answer(&store, &owner, action, params(team)).await,
                    denial,
                    "{action} {attempt} {team}"
                );
            }
        }
    }
}

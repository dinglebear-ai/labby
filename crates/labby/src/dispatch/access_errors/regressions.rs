use super::*;
use crate::access::test_support::{browser, fixture};
use crate::access::{AcceptTeamInvitationInput, CreateTeamInvitationInput, TeamRole};

/// An older-schema store keeps its users, so its guidance names the
/// migration and both versions, and never sends anyone through setup.
#[test]
fn older_schema_names_the_migration_and_not_owner_setup() {
    let mapped = map_runtime_error(
        "gateway",
        AccessRuntimeError::SetupRequired(AccessSetupReason::MigrationRequired { found: 8 }),
    );
    assert_eq!(mapped.kind(), "access_setup_required");
    let message = mapped.user_message();
    for phrase in [
        "`labby state access migrate`",
        "schema v8",
        "needs v9",
        "Do not repeat owner setup",
    ] {
        assert!(message.contains(phrase), "{phrase}: {message}");
    }
    for phrase in [
        "`labby setup`",
        "browser owner setup",
        "not been initialized",
    ] {
        assert!(!message.contains(phrase), "{phrase}: {message}");
    }
}

#[tokio::test]
async fn a_repeated_invitation_is_a_conflict_not_an_outage() {
    let (_directory, store, owner) = fixture().await;
    let guest = browser("guest");
    store
        .execute_test_statement(
            "INSERT INTO principals VALUES('guest','bootstrap-local','user','active',NULL,2,2);
             INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES('link-guest','guest','external','https://accounts.google.com','guest',NULL,'active',1,1,2,2)",
        )
        .await
        .unwrap();
    let kind = |error: AccessStoreError| {
        map_store_error("access", error, || panic!("not a denial"))
            .kind()
            .to_owned()
    };
    let invite = |token| {
        let input = CreateTeamInvitationInput::new(
            owner.clone(),
            "bootstrap-initial-team",
            "guest",
            TeamRole::Member,
            token,
            600,
        )
        .unwrap();
        store.create_team_invitation(input)
    };
    let accept = |token| {
        let guest = guest.clone();
        store.accept_team_invitation(AcceptTeamInvitationInput::new(guest, token).unwrap())
    };

    invite([1; 32]).await.unwrap();
    accept([1; 32]).await.unwrap();
    let same_token = invite([1; 32]).await.unwrap_err();
    assert_eq!(kind(same_token), "conflict");

    invite([2; 32]).await.unwrap();
    let already_member = accept([2; 32]).await.unwrap_err();
    assert_eq!(kind(already_member), "conflict");
}

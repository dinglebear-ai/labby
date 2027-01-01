use super::*;
use crate::BootstrapOwnerInput;
use labby_auth::Authenticator;

fn identity(subject: &str) -> VerifiedIdentity {
    VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        subject,
    )
    .unwrap()
}

async fn fixture() -> (tempfile::TempDir, AccessStore, OwnerLinkApproval) {
    let temp = crate::test_support::secure_tempdir();
    let store = AccessStore::open(temp.path().join("access.db"))
        .await
        .unwrap();
    store
        .bootstrap_owner(BootstrapOwnerInput::new(identity("local-owner"), "Team", "Team").unwrap())
        .await
        .unwrap();
    store.execute_test_statement("INSERT INTO project_loadouts VALUES('bootstrap-local','bootstrap-default','team-skills','bootstrap-owner',1,1)").await.unwrap();
    // Match the validator's SQLite clock and stay inside its approval
    // window; this fixture tests identity isolation, not the upper boundary.
    let now: i64 = store
        .with_connection(|connection| {
            connection
                .query_row("SELECT unixepoch()", [], |row| row.get(0))
                .map_err(map_sqlite_error)
        })
        .await
        .unwrap();
    let a = OwnerLinkApproval {
        approval_id: "consent-one".into(),
        identity_fingerprint: identity_fingerprint(&identity("google-owner")).unwrap(),
        installation_id: "installation".into(),
        principal_id: "bootstrap-owner".into(),
        organization_id: "bootstrap-local".into(),
        project_id: "bootstrap-default".into(),
        loadout_id: "team-skills".into(),
        route_id: "team-depot-publish".into(),
        resource: "https://example.test/mcp/team-depot".into(),
        expires_at: now + 300,
    };
    (temp, store, a)
}

#[tokio::test]
async fn approval_consumes_once_and_preserves_original_owner() {
    let (temp, store, a) = fixture().await;
    async fn preserved(store: &AccessStore) -> (i64, String) {
        store.with_connection(|c|c.query_row("SELECT (SELECT updated_at FROM project_memberships WHERE principal_id='bootstrap-owner'),json_object('id',link_id,'principal',principal_id,'kind',link_kind,'issuer',issuer,'subject',subject,'credential',credential_id,'status',status,'verification',verification_generation,'generation',link_generation,'created',created_at,'updated',updated_at) FROM principal_links WHERE link_id='bootstrap-owner-link'",[],|r|Ok((r.get(0)?,r.get(1)?))).map_err(map_sqlite_error)).await.unwrap()
    }
    let immutable_before = preserved(&store).await;
    let before = store.bootstrap_counts_for_test().await.unwrap();
    store.prepare_owner_link(a.clone()).await.unwrap();
    let (left, right) = tokio::join!(
        store.consume_owner_link(identity("google-owner"), a.clone()),
        store.consume_owner_link(identity("google-owner"), a.clone())
    );
    left.unwrap();
    right.unwrap();
    let after = store.bootstrap_counts_for_test().await.unwrap();
    assert_eq!(after.2, before.2 + 1);
    assert_eq!(after.4, before.4);
    assert_eq!(after.5, before.5 + 2);
    assert_eq!(preserved(&store).await, immutable_before);
    // Canonical integrity includes the original owner's immutable link.
    AccessStore::open_existing_current(temp.path().join("access.db"))
        .await
        .unwrap();
    let selected = store
        .owner_link_approval(identity("google-owner"), "installation".into())
        .await
        .unwrap();
    assert_eq!(selected, a);
}

#[tokio::test]
async fn rejects_unapproved_identity_changed_target_and_revoked_link() {
    let (_temp, store, a) = fixture().await;
    assert!(
        store
            .consume_owner_link(identity("google-owner"), a.clone())
            .await
            .is_err()
    );
    store.prepare_owner_link(a.clone()).await.unwrap();
    assert!(
        store
            .consume_owner_link(identity("other"), a.clone())
            .await
            .is_err()
    );
    let mut changed = a.clone();
    changed.route_id = "other-route".into();
    assert!(
        store
            .consume_owner_link(identity("google-owner"), changed)
            .await
            .is_err()
    );
    store
        .consume_owner_link(identity("google-owner"), a.clone())
        .await
        .unwrap();
    store
        .execute_test_statement(
            "UPDATE principal_links SET status='revoked' WHERE link_id='owner-link:consent-one'",
        )
        .await
        .unwrap();
    assert!(
        store
            .consume_owner_link(identity("google-owner"), a)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn expired_approval_and_audit_failure_do_not_link() {
    let (_temp, store, mut a) = fixture().await;
    a.expires_at = 1;
    assert!(store.prepare_owner_link(a).await.is_err());
    let (_temp, store, a) = fixture().await;
    store.prepare_owner_link(a.clone()).await.unwrap();
    store.execute_test_statement("CREATE TEMP TRIGGER owner_link_audit_fail BEFORE INSERT ON access_audit WHEN NEW.action='access.owner_link.consume' BEGIN SELECT RAISE(ABORT,'test'); END").await.unwrap();
    let before = store.bootstrap_counts_for_test().await.unwrap();
    assert!(
        store
            .consume_owner_link(identity("google-owner"), a)
            .await
            .is_err()
    );
    assert_eq!(store.bootstrap_counts_for_test().await.unwrap(), before);
}

#[tokio::test]
async fn expiry_revoked_membership_and_wrong_installation_fail_closed() {
    let (_temp, store, a) = fixture().await;
    store.prepare_owner_link(a.clone()).await.unwrap();
    assert!(
        store
            .owner_link_approval(identity("google-owner"), "other-installation".into())
            .await
            .is_err()
    );
    let mut expired = a.clone();
    expired.expires_at = 1;
    let metadata = serde_json::to_string(&expired).unwrap();
    store
        .with_connection(move |c| {
            c.execute(
                "UPDATE access_audit SET metadata_json=?1 WHERE action='access.owner_link.prepare'",
                [metadata],
            )
            .map_err(map_sqlite_error)?;
            Ok(())
        })
        .await
        .unwrap();
    let before = store.bootstrap_counts_for_test().await.unwrap();
    assert!(
        store
            .consume_owner_link(identity("google-owner"), expired)
            .await
            .is_err()
    );
    assert_eq!(store.bootstrap_counts_for_test().await.unwrap(), before);
    let (_temp, store, a) = fixture().await;
    store.prepare_owner_link(a.clone()).await.unwrap();
    store
        .execute_test_statement(
            "UPDATE project_memberships SET role='member' WHERE principal_id='bootstrap-owner'",
        )
        .await
        .unwrap();
    assert!(
        store
            .consume_owner_link(identity("google-owner"), a)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn cannot_take_over_an_identity_linked_to_another_principal() {
    let (_temp, store, a) = fixture().await;
    store.prepare_owner_link(a.clone()).await.unwrap();
    store.execute_test_statement("INSERT INTO principals VALUES('other','bootstrap-local','user','active',NULL,1,1); INSERT INTO principal_links VALUES('other-link','other','external','https://accounts.google.com','google-owner',NULL,'active',1,1,1,1)").await.unwrap();
    let before = store.bootstrap_counts_for_test().await.unwrap();
    assert!(
        store
            .consume_owner_link(identity("google-owner"), a)
            .await
            .is_err()
    );
    assert_eq!(store.bootstrap_counts_for_test().await.unwrap(), before);
}

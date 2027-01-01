use labby_auth::{Authenticator, VerifiedIdentity};

use crate::{AccessStore, BootstrapOwnerInput};

#[tokio::test]
async fn ordinary_authority_mutations_do_not_brick_the_store_on_reopen() {
    let directory = crate::test_support::secure_tempdir();
    let path = directory.path().join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    let identity = VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        "owner",
    )
    .unwrap();
    store
        .bootstrap_owner(BootstrapOwnerInput::new(identity, "Local", "Default").unwrap())
        .await
        .unwrap();
    // Member churn, a Team suspension, and a second administrator all move
    // the bootstrap rows' epochs and statuses; none of that is corruption.
    store
            .execute_test_statement(
                "INSERT INTO principals VALUES('second-admin','bootstrap-local','user','active',NULL,10,10);
                 INSERT INTO principal_links VALUES('second-link','second-admin','external','https://accounts.google.com','second',NULL,'active',1,1,10,10);
                 INSERT INTO team_memberships VALUES('second-membership','bootstrap-local','bootstrap-initial-team','second-admin','owner','active',3,'bootstrap-owner',10,10,NULL);
                 UPDATE groups SET membership_epoch=membership_epoch+4,policy_epoch=policy_epoch+2,status='suspended',updated_at=11 WHERE group_id='bootstrap-initial-team';
                 UPDATE team_memberships SET membership_epoch=membership_epoch+5,role='admin' WHERE membership_id='bootstrap-initial-team-owner';
                 INSERT INTO platform_administrators VALUES('second-admin','active',2,'bootstrap-owner',12,12,NULL);
                 UPDATE platform_administrators SET status='revoked',revoked_at=13,authority_epoch=authority_epoch+1 WHERE principal_id='bootstrap-owner';",
            )
            .await
            .unwrap();
    drop(store);
    AccessStore::open(path.clone()).await.unwrap();
    AccessStore::open_existing_current(path.clone())
        .await
        .unwrap();
    assert_eq!(
        crate::inspect_health(&path).status,
        crate::AccessHealthStatus::Ready
    );
    // Removing the last active administrator is structural, not ordinary.
    let store = AccessStore::open_existing_current(path.clone())
        .await
        .unwrap();
    store
            .execute_test_statement(
                "UPDATE platform_administrators SET status='revoked',revoked_at=14 WHERE principal_id='second-admin';",
            )
            .await
            .unwrap();
    drop(store);
    assert!(AccessStore::open_existing_current(path).await.is_err());
}

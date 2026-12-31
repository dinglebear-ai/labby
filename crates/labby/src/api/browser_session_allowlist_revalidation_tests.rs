use super::tests::AllowlistFixture;
use super::*;

#[tokio::test]
async fn allowlist_admission_rejects_changed_verified_email_after_writer_wait() {
    let fixture = AllowlistFixture::new().await;
    let writer = fixture
        .state
        .access_runtime
        .acquire_bootstrap_writer()
        .await
        .unwrap();
    // The allowlist is not withdrawn. The subject's identity evidence instead
    // changes to an unallowed address while provisioning waits.
    let session = fixture.session("eli-sub", "eli@example.com");
    let change = async {
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        fixture
            .auth_state
            .store
            .upsert_bound_verified_inbound_identity(
                "eli-sub",
                "changed@example.com",
                3,
                fixture.auth_state.inbound_provider_binding(),
            )
            .await
            .unwrap();
        drop(writer);
    };
    let (body, ()) = tokio::join!(session, change);
    assert_eq!(body["authority_state"], "unprovisioned");
    assert_eq!(fixture.provision_audit_rows(), 0);
    assert!(
        fixture
            .auth_state
            .store
            .find_allowed_user("eli@example.com")
            .await
            .unwrap()
            .is_some()
    );
    let store = fixture.state.access_runtime.store().await.unwrap();
    assert!(matches!(
        store
            .session_authority(AllowlistFixture::identity("eli-sub"))
            .await,
        Err(AccessStoreError::IdentityUnavailable)
    ));
}

#[tokio::test]
async fn allowlist_admission_requires_matching_current_subject_email_even_if_both_are_allowed() {
    let fixture = AllowlistFixture::new().await;
    let auth = &fixture.auth_state;
    let config = &fixture.auth_config;
    let issuer = auth.inbound_provider_binding().identity_issuer;
    assert!(
        revalidate_allowlist_admission(auth, config, &issuer, "eli-sub", "eli@example.com")
            .await
            .is_some()
    );
    auth.store
        .add_allowed_user("changed@example.com", "fixture-owner", "member", 3)
        .await
        .unwrap();
    auth.store
        .upsert_bound_verified_inbound_identity(
            "eli-sub",
            "changed@example.com",
            4,
            auth.inbound_provider_binding(),
        )
        .await
        .unwrap();
    assert!(
        revalidate_allowlist_admission(auth, config, &issuer, "eli-sub", "eli@example.com")
            .await
            .is_none()
    );
    assert!(
        revalidate_allowlist_admission(auth, config, &issuer, "missing", "eli@example.com")
            .await
            .is_none()
    );
    assert!(
        revalidate_allowlist_admission(auth, config, &issuer, "eli-sub", "changed@example.com")
            .await
            .is_some()
    );
}

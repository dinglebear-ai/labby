use super::*;

/// Work may outlast the lease, and others may change policy meanwhile.
/// Neither takes the caller's authority, so the outcome stays theirs.
#[tokio::test]
async fn finished_work_is_refused_only_when_authority_is_really_gone() {
    let directory = crate::access::test_support::secure_tempdir();
    let runtime = AccessRuntime::initialize(directory.path().join("access.db")).await;
    runtime
        .bootstrap_owner(
            crate::access::BootstrapOwnerInput::new(static_bearer_identity(), "Local", "Default")
                .unwrap(),
        )
        .await
        .unwrap();
    let store = runtime.store().await.unwrap();
    let admit = async |team: Option<&str>, action: &str| {
        authorize_gateway_action(
            &runtime,
            static_bearer_identity(),
            AuthorityCeiling::trusted_local(),
            None,
            team,
            action,
        )
        .await
        .unwrap()
        .unwrap()
    };
    let mut slow = admit(None, "gateway.add").await;
    let team = admit(Some("bootstrap-initial-team"), "gateway.loadout.add").await;
    let personal = admit(None, "gateway.oauth.authorize").await;

    store
        .create_team(
            crate::access::CreateTeamInput::new(static_bearer_identity(), "other", "Other")
                .unwrap(),
        )
        .await
        .unwrap();
    let epochs = crate::access::refresh_authority_epochs(
        &store,
        static_bearer_identity(),
        slow.owner.clone(),
        slow.capability,
    )
    .await
    .unwrap();
    let now = now_millis().unwrap();
    slow.lease = AuthorityLease::new(
        slow.lease.binding().clone(),
        &epochs,
        now - 60_000,
        now - 30_000,
        [AuthoritySafeBoundary::BeforeExternalEffect],
    )
    .unwrap();
    for grant in [&slow, &team, &personal] {
        grant
            .validate_after_external_effect()
            .await
            .unwrap_or_else(|error| panic!("{}: {error}", grant.action));
    }
    // Starting work still needs the unexpired, unchanged lease.
    assert_eq!(
        slow.validate_before_external_effect()
            .await
            .unwrap_err()
            .kind(),
        "forbidden"
    );

    store
        .execute_test_statement(
            "UPDATE platform_administrators SET status='revoked', revoked_at=11;
                 UPDATE groups SET status='suspended' WHERE group_id='bootstrap-initial-team';",
        )
        .await
        .unwrap();
    for grant in [&slow, &team] {
        let error = grant.validate_after_external_effect().await.unwrap_err();
        assert_eq!(error.kind(), "authority_changed", "{}", grant.action);
        assert_eq!(error.to_agent_value()["original_kind"], "forbidden");
    }
    personal.validate_after_external_effect().await.unwrap();
    store
        .execute_test_statement("UPDATE principals SET status='disabled', updated_at=12")
        .await
        .unwrap();
    assert_eq!(
        personal
            .validate_after_external_effect()
            .await
            .unwrap_err()
            .kind(),
        "authority_changed"
    );
}

/// The same sign-in may come to name another account while work runs. That
/// account's authority does not cover what the first one started.
#[tokio::test]
async fn finished_work_belongs_to_the_principal_that_started_it() {
    let directory = crate::access::test_support::secure_tempdir();
    let runtime = AccessRuntime::initialize(directory.path().join("access.db")).await;
    runtime
        .bootstrap_owner(
            crate::access::BootstrapOwnerInput::new(static_bearer_identity(), "Local", "Default")
                .unwrap(),
        )
        .await
        .unwrap();
    let grant = authorize_gateway_action(
        &runtime,
        static_bearer_identity(),
        AuthorityCeiling::trusted_local(),
        None,
        None,
        "gateway.add",
    )
    .await
    .unwrap()
    .unwrap();
    runtime
            .store()
            .await
            .unwrap()
            .execute_test_statement(
                "INSERT INTO principals(principal_id,organization_id,kind,status,display_name,created_at,updated_at)
                   VALUES('second-admin','bootstrap-local','user','active',NULL,2,2);
                 INSERT INTO platform_administrators(principal_id,status,authority_epoch,granted_by,created_at,updated_at,revoked_at)
                   VALUES('second-admin','active',1,'bootstrap-owner',2,2,NULL);
                 UPDATE principal_links SET principal_id='second-admin';",
            )
            .await
            .unwrap();
    assert_eq!(
        grant
            .validate_after_external_effect()
            .await
            .unwrap_err()
            .kind(),
        "authority_changed"
    );
}

#[test]
fn login_diagnostic_shared_upstream_denial_preserves_authority() {
    for action in ["gateway.oauth.start", "gateway.oauth.wait"] {
        let failure = map_authority_error(action, crate::access::AccessStoreError::NotAuthorized);
        assert_eq!(failure.kind(), "forbidden");
        let message = failure.user_message();
        assert!(message.contains("admitted platform administrator"));
        assert!(message.contains("selected server"));
        assert!(message.contains("labby auth status"));
        assert!(message.contains("owner recovery"));
        assert!(gateway_transport_requires_admin(action));
    }
    let failure = map_authority_error(
        "gateway.oauth.authorize",
        crate::access::AccessStoreError::NotAuthorized,
    );
    assert_eq!(
        failure.user_message(),
        "Gateway operation is not authorized"
    );
    assert!(!gateway_transport_requires_admin("gateway.oauth.authorize"));
}

/// On a gateway whose owner signs in, no account is linked to the shared token.
/// The refusal says that, and only then.
#[tokio::test]
async fn a_token_without_an_owner_is_told_to_sign_in() {
    let person = |subject: &str| {
        VerifiedIdentity::external(
            labby_auth::Authenticator::BrowserSession,
            "https://issuer.example",
            subject,
        )
        .unwrap()
    };
    let directory = crate::access::test_support::secure_tempdir();
    let runtime = AccessRuntime::initialize(directory.path().join("access.db")).await;
    runtime
        .bootstrap_owner(
            crate::access::BootstrapOwnerInput::new(person("owner"), "Local", "Default").unwrap(),
        )
        .await
        .unwrap();
    let refused = authorize_against(&runtime, "gateway.mcp.list").await;
    assert_eq!(refused.kind(), "forbidden");
    let told = refused.to_string();
    for expected in ["LABBY_MCP_HTTP_TOKEN", "no owner behind it", "Sign in"] {
        assert!(told.contains(expected), "{told}");
    }
    let stranger = authorize_gateway_action(
        &runtime,
        person("stranger"),
        AuthorityCeiling::trusted_local(),
        Some("installation"),
        None,
        "gateway.mcp.list",
    )
    .await
    .err()
    .unwrap();
    assert_eq!(
        stranger.user_message(),
        "Gateway operation is not authorized"
    );
}

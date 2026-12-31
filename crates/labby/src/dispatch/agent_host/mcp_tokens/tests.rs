use super::*;

/// The OAuth server of a Labby whose files are in `directory`.
pub(super) async fn oauth(directory: &tempfile::TempDir) -> Arc<AuthState> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let root = directory.path().canonicalize().unwrap();
    Arc::new(
        AuthState::new(labby_auth::config::AuthConfig {
            mode: labby_auth::config::AuthMode::OAuth,
            public_url: Some(url::Url::parse("https://lab.example.com").unwrap()),
            sqlite_path: root.join("auth.db"),
            key_path: root.join("auth-key.pem"),
            google: labby_auth::config::GoogleConfig {
                client_id: "client".into(),
                client_secret: "secret".into(),
                callback_url: None,
                callback_path: "/auth/google/callback".into(),
                scopes: vec!["openid".into()],
            },
            token_encryption_key: Some(
                labby_auth::at_rest::TokenEncryptionKey::from_encoded(&"11".repeat(32)).unwrap(),
            ),
            ..Default::default()
        })
        .await
        .unwrap(),
    )
}

#[tokio::test]
async fn agent_tokens_carry_no_admin_and_die_with_their_session() {
    let directory = tempfile::tempdir().unwrap();
    let auth = oauth(&directory).await;
    let tokens = AgentMcpTokens::install(Arc::clone(&auth));
    let owner = OwnerId::new("owner-test");
    let session = SessionId::new("s1");

    // No OAuth connection yet: no token, and a reason.
    assert!(tokens.issue(&owner, &session, false).is_err());
    // The subject differs from the owner once they moved to another login.
    let scopes = ["lab:admin".into(), "lab:read".into()];
    tokens.connected(&owner, "current-subject", true, &scopes);
    let endpoint = tokens.issue(&owner, &session, false).unwrap();
    let audience = labby_auth::metadata::canonical_resource_url(&auth);
    let issuer = auth
        .config
        .public_url
        .as_ref()
        .unwrap()
        .as_str()
        .trim_end_matches('/')
        .to_owned();
    let claims = auth
        .signing_keys
        .validate_access_token_with_issuer(
            endpoint.bearer.expose(),
            audience.trim_end_matches('/'),
            &issuer,
        )
        .unwrap();
    assert_eq!(claims.sub, "current-subject");
    assert_eq!(claims.scope, "lab lab:read");
    assert_eq!(claims.azp, AGENT_CLIENT_ID);
    assert!(tokens.admits(&claims));
    // The token leaves `lab:admin` out, but Labby knows whose agent it is.
    assert!(tokens.is_administrators(&claims.jti));

    // One that only reads can only read.
    let reading = tokens.issue(&owner, &session, true).unwrap();
    let reading = auth
        .signing_keys
        .validate_access_token_with_issuer(
            reading.bearer.expose(),
            audience.trim_end_matches('/'),
            &issuer,
        )
        .unwrap();
    assert_eq!(reading.scope, "lab:read");
    assert!(tokens.admits(&reading));

    // A new start replaces the old token.
    let again = tokens.issue(&owner, &session, false).unwrap();
    assert!(!tokens.admits(&claims));
    let current = auth
        .signing_keys
        .validate_access_token_with_issuer(
            again.bearer.expose(),
            audience.trim_end_matches('/'),
            &issuer,
        )
        .unwrap();
    assert!(tokens.admits(&current));
    tokens.revoke(&session);
    assert!(!tokens.admits(&current));

    // Other tokens are not this check's business.
    let mut other = current.clone();
    other.azp = "some-client".into();
    assert!(tokens.admits(&other));

    // A browser connection leaves the owner's OAuth client its tools, and
    // gives none to an owner who never used one.
    tokens.connected(&owner, "current-subject", false, &["lab:read".into()]);
    assert!(tokens.issue(&owner, &session, false).is_ok());
    let browser_only = OwnerId::new("owner-browser");
    tokens.connected(
        &browser_only,
        "browser-subject",
        false,
        &["lab:read".into()],
    );
    assert!(
        tokens
            .issue(&browser_only, &SessionId::new("s2"), false)
            .is_err()
    );

    // Forgetting who an owner signs in as ends their tokens and no one
    // else's.
    let other = OwnerId::new("owner-other");
    tokens.connected(&other, "other-subject", true, &["lab:read".into()]);
    let claims_of = |endpoint: McpEndpoint| {
        auth.signing_keys
            .validate_access_token_with_issuer(
                endpoint.bearer.expose(),
                audience.trim_end_matches('/'),
                &issuer,
            )
            .unwrap()
    };
    let mine = claims_of(tokens.issue(&owner, &session, false).unwrap());
    let theirs = claims_of(tokens.issue(&other, &SessionId::new("s3"), false).unwrap());
    tokens.forget_subject("current-subject");
    assert!(!tokens.admits(&mine));
    assert!(tokens.issue(&owner, &session, false).is_err());
    assert!(tokens.admits(&theirs));
}

#[test]
fn agents_keep_the_execute_right_admin_implies() {
    for (given, kept) in [
        (&["lab:read", "lab:admin"][..], &["lab", "lab:read"][..]),
        (&["lab:admin"], &["lab"]),
        (&["lab", "lab:admin"], &["lab"]),
        (&["lab:read"], &["lab:read"]),
    ] {
        let given: Vec<String> = given.iter().map(ToString::to_string).collect();
        assert_eq!(agent_scopes(&given), kept, "{given:?}");
    }
}

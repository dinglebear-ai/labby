use super::*;
use oauth2::{AccessToken, RefreshToken, basic::BasicTokenType};
use rmcp::transport::auth::{
    CredentialStore, OAuthTokenResponse, StoredCredentials, VendorExtraTokenFields,
};
use serde_json::json;
use url::Url;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

#[tokio::test]
async fn mcp_team_renewal_requires_the_configured_discovery_and_stored_issuer() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(dir.path().join("auth.db")).await.unwrap();
    let key = crate::linear_mcp::tests::test_key();
    let server = MockServer::start().await;
    let origin = server.uri();
    let issuer = Url::parse(&format!("{origin}/issuer")).unwrap();
    for endpoint in [
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-protected-resource",
    ] {
        Mock::given(method("GET"))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "resource":format!("{origin}/mcp"), "authorization_servers":[issuer.as_str()]
            })))
            .with_priority(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer":issuer.as_str(),"authorization_endpoint":format!("{origin}/authorize"),
            "token_endpoint":format!("{origin}/token"),"code_challenge_methods_supported":["S256"]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(401))
        .expect(0)
        .mount(&server)
        .await;
    let upstream: UpstreamConfig = serde_json::from_value(json!({
        "name":"team-fixture","url":format!("{origin}/mcp"),
        "oauth":{"mode":"authorization_code_pkce","registration":{"strategy":"dynamic"}}
    }))
    .unwrap();
    let manager = UpstreamOauthManager::new(
        sqlite.clone(),
        key.clone(),
        upstream,
        "http://127.0.0.1:12345/auth/callback".into(),
    );
    for (subject, stored_issuer) in [
        ("correct", issuer.to_string()),
        ("other", format!("{origin}/other-issuer")),
    ] {
        let mut token = OAuthTokenResponse::new(
            AccessToken::new("synthetic-access".into()),
            BasicTokenType::Bearer,
            VendorExtraTokenFields::default(),
        );
        token.set_expires_in(Some(&std::time::Duration::from_hours(1)));
        let credentials = StoredCredentials::new(
            "fixture-client".into(),
            Some(token),
            Vec::new(),
            Some(crate::util::now_unix().max(0) as u64),
        )
        .with_issuer(Some(stored_issuer));
        SqliteCredentialStore::new(sqlite.clone(), key.clone(), "team-fixture", subject)
            .save(credentials)
            .await
            .unwrap();
    }
    assert_eq!(
        manager
            .team_access_token_at_issuer("correct", &issuer)
            .await
            .unwrap(),
        "synthetic-access"
    );
    assert!(
        manager
            .team_access_token_at_issuer("other", &issuer)
            .await
            .is_err()
    );
    assert!(
        manager
            .team_access_token_at_issuer(
                "correct",
                &Url::parse(&format!("{origin}/wrong-issuer")).unwrap()
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn verified_team_grant_renews_at_its_configured_issuer() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(dir.path().join("auth.db")).await.unwrap();
    let key = crate::linear_mcp::tests::test_key();
    let server = MockServer::start().await;
    let origin = server.uri();
    let issuer = Url::parse(&format!("{origin}/issuer")).unwrap();
    for endpoint in [
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-protected-resource",
    ] {
        Mock::given(method("GET"))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "resource":format!("{origin}/mcp"), "authorization_servers":[issuer.as_str()]
            })))
            .with_priority(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer":issuer.as_str(),"authorization_endpoint":format!("{origin}/authorize"),
            "token_endpoint":format!("{origin}/token"),"code_challenge_methods_supported":["S256"]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token":"renewed-fixture-access","token_type":"Bearer","expires_in":3600,
            "refresh_token":"renewed-fixture-refresh"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let upstream: UpstreamConfig = serde_json::from_value(json!({
        "name":"team-renewal-fixture","url":format!("{origin}/mcp"),
        "oauth":{"mode":"authorization_code_pkce","registration":{"strategy":"dynamic"}}
    }))
    .unwrap();
    let manager = UpstreamOauthManager::new(
        sqlite.clone(),
        key.clone(),
        upstream,
        "http://127.0.0.1:12345/auth/callback".into(),
    );
    let mut token = OAuthTokenResponse::new(
        AccessToken::new("fixture-access".into()),
        BasicTokenType::Bearer,
        VendorExtraTokenFields::default(),
    );
    token.set_expires_in(Some(&std::time::Duration::from_hours(1)));
    token.set_refresh_token(Some(RefreshToken::new("fixture-refresh".into())));
    let credentials = StoredCredentials::new(
        "fixture-client".into(),
        Some(token),
        Vec::new(),
        Some(crate::util::now_unix().max(0) as u64),
    )
    .with_issuer(Some(issuer.to_string()));
    SqliteCredentialStore::new(
        sqlite.clone(),
        key.clone(),
        "team-renewal-fixture",
        "member",
    )
    .save(credentials)
    .await
    .unwrap();
    let token = manager
        .team_access_token_at_issuer("member", &issuer)
        .await
        .unwrap();
    assert_eq!(token, "fixture-access");
    assert!(
        manager
            .refresh_rejected_team_auth_client("member", &token, &issuer)
            .await
            .unwrap()
    );
    assert_eq!(
        manager
            .team_access_token_at_issuer("member", &issuer)
            .await
            .unwrap(),
        "renewed-fixture-access"
    );
}

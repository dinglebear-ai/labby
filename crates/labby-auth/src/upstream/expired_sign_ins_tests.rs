use super::*;

fn key(upstream: &str, subject: Option<&str>) -> SignInKey {
    (upstream.to_owned(), subject.map(str::to_owned))
}

#[test]
fn an_expiry_is_new_once_until_the_sign_in_works_again() {
    let sign_ins = ExpiredSignIns::default();
    for _ in 0..3 {
        sign_ins.expired("asana", Some("alice"));
    }
    assert_eq!(sign_ins.take_new(), [key("asana", Some("alice"))]);
    sign_ins.expired("asana", Some("alice"));
    assert_eq!(sign_ins.take_new(), [] as [(std::string::String, std::option::Option<std::string::String>); 0]);

    sign_ins.works("asana", "bob");
    assert_eq!(sign_ins.announced(), [key("asana", Some("alice"))]);
    sign_ins.works("asana", "alice");
    assert_eq!(sign_ins.announced(), [] as [(std::string::String, std::option::Option<std::string::String>); 0]);
    sign_ins.expired("asana", Some("alice"));
    assert_eq!(sign_ins.take_new(), [key("asana", Some("alice"))]);
}

#[test]
fn a_shared_credential_works_again_for_everyone_at_once() {
    let sign_ins = ExpiredSignIns::default();
    sign_ins.expired("gmail", None);
    assert_eq!(sign_ins.take_new(), [key("gmail", None)]);
    sign_ins.works("gmail", "alice");
    assert_eq!(sign_ins.announced(), [] as [(std::string::String, std::option::Option<std::string::String>); 0]);
}

#[test]
fn a_restart_does_not_announce_again() {
    let sign_ins = ExpiredSignIns::default();
    sign_ins.restore_announced([key("asana", Some("alice"))]);
    sign_ins.expired("asana", Some("alice"));
    assert_eq!(sign_ins.take_new(), [] as [(std::string::String, std::option::Option<std::string::String>); 0]);
}

/// A server whose provider refuses every refresh, and its OAuth cache.
async fn refusing_server() -> (
    tempfile::TempDir,
    wiremock::MockServer,
    super::super::store::SqliteCredentialStore,
    super::super::cache::OauthClientCache,
    labby_runtime::gateway_config::UpstreamConfig,
) {
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    drop(rustls::crypto::ring::default_provider().install_default());
    let server = MockServer::start().await;
    let uri = server.uri();
    let challenge = format!("Bearer resource_metadata=\"{uri}/metadata\"");
    let replies = [
        (
            "GET",
            "/mcp",
            ResponseTemplate::new(401).insert_header("www-authenticate", challenge),
        ),
        (
            "GET",
            "/metadata",
            ResponseTemplate::new(200).set_body_json(
                json!({"resource": format!("{uri}/mcp"), "authorization_servers": [uri]}),
            ),
        ),
        (
            "GET",
            "/.well-known/oauth-authorization-server",
            ResponseTemplate::new(200).set_body_json(json!({
                "issuer": uri,
                "authorization_endpoint": format!("{uri}/authorize"),
                "token_endpoint": format!("{uri}/token"),
                "code_challenge_methods_supported": ["S256"],
            })),
        ),
        (
            "POST",
            "/token",
            ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"})),
        ),
    ];
    for (verb, at, reply) in replies {
        Mock::given(method(verb))
            .and(path(at))
            .respond_with(reply)
            .mount(&server)
            .await;
    }
    let directory = tempfile::tempdir().unwrap();
    let passphrase = crate::at_rest::TokenEncryptionKey::from_passphrase("expiry-tests");
    let db = crate::sqlite::SqliteStore::open_with_key(
        directory.path().join("auth.db"),
        Some(passphrase),
    )
    .await
    .unwrap();
    let key =
        super::super::encryption::load_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap();
    let config: labby_runtime::gateway_config::UpstreamConfig = serde_json::from_value(json!({
        "name": "asana", "url": format!("{uri}/mcp"),
        "oauth": {"mode": "authorization_code_pkce",
            "registration": {"strategy": "preregistered", "client_id": "client"}},
    }))
    .unwrap();
    let store =
        super::super::store::SqliteCredentialStore::new(db.clone(), key.clone(), "asana", "alice");
    let managers = Arc::new(dashmap::DashMap::new());
    managers.insert(
        "asana".to_owned(),
        super::super::manager::UpstreamOauthManager::new(
            db,
            key,
            config.clone(),
            "http://127.0.0.1/callback".into(),
        ),
    );
    let cache = super::super::cache::OauthClientCache::new(managers);
    (directory, server, store, cache, config)
}

#[tokio::test]
async fn only_a_sign_in_that_was_there_can_expire() {
    use rmcp_client::transport::auth::{CredentialStore as _, StoredCredentials};

    let (_directory, server, store, cache, config) = refusing_server().await;
    // Nobody signed in yet: that is no expiry.
    assert!(cache.get_or_build(&config, "alice").await.is_err());
    assert_eq!(cache.expired_sign_ins().take_new(), [] as [(std::string::String, std::option::Option<std::string::String>); 0]);

    let token = serde_json::from_value(serde_json::json!({
        "access_token": "old", "token_type": "bearer",
        "refresh_token": "refused", "expires_in": 1,
    }))
    .unwrap();
    store
        .save(
            StoredCredentials::new("client".into(), Some(token), vec![], Some(1))
                .with_issuer(Some(server.uri())),
        )
        .await
        .unwrap();
    for _ in 0..2 {
        // The client may be built lazily; using it is what asks for a token.
        if let Ok(client) = cache.get_or_build(&config, "alice").await {
            assert!(client.get_access_token().await.is_err());
        }
    }
    assert_eq!(
        cache.expired_sign_ins().take_new(),
        [key("asana", Some("alice"))]
    );
    assert_eq!(cache.expired_sign_ins().take_new(), [] as [(std::string::String, std::option::Option<std::string::String>); 0]);
}

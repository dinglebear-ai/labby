//! Sign-in through a generic OpenID Connect issuer: who gets in, who does not,
//! and what they may ask for. All identities here are made up.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::json;
use sha2::{Digest, Sha256};
use tower::util::ServiceExt;
use url::Url;
use wiremock::MockServer;

use crate::authelia::tests::{PUBLIC_LOGIN_ISSUER, mock_public_login};
use crate::authorize::tests::test_auth_state_with_registered_client;
use crate::config::{AuthConfig, AuthConfigBuilder, GoogleConfig, InboundProviderKind, OidcConfig};
use crate::error::AuthError;
use crate::middleware::AuthLayer;
use crate::middleware::tests::principal_link_app;
use crate::oauth_provider::{InboundProvider, InboundProviderRuntime};
use crate::oidc_login::OidcProvider;
use crate::routes::router;
use crate::state::{AuthState, SignInGate};
use crate::types::{AuthorizationRequestRow, BrowserLoginStateRow, RefreshTokenRow, TokenResponse};
use crate::util::now_unix;

const STATE: &str = "login-state";
const SUBJECT: &str = "login-subject-123";

const LOGIN: &[(&str, &str)] = &[
    ("LAB_AUTH_MODE", "oauth"),
    ("LAB_AUTH_PROVIDER", "oidc"),
    ("LAB_PUBLIC_URL", "https://lab.example.test"),
    ("LAB_AUTH_ADMIN_EMAIL", "admin@corp.example"),
    ("LAB_OIDC_ISSUER_URL", PUBLIC_LOGIN_ISSUER),
    ("LAB_OIDC_CLIENT_ID", "labby"),
    (
        "LAB_TOKEN_ENCRYPTION_KEY",
        "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
    ),
];

/// `LOGIN` with `changes` applied; an empty value removes the setting.
fn config(changes: &[(&str, &str)]) -> Result<AuthConfig, AuthError> {
    AuthConfigBuilder::new().build_from_sources(
        LOGIN
            .iter()
            .filter(|(key, _)| !changes.iter().any(|(changed, _)| changed == key))
            .chain(changes)
            .map(|(key, value)| ((*key).to_string(), (*value).to_string())),
    )
}

fn refusal(changes: &[(&str, &str)]) -> String {
    config(changes).unwrap_err().to_string()
}

#[test]
fn oidc_is_configured_with_an_issuer_and_a_client_id_and_no_secret() {
    let config = config(&[]).unwrap();
    assert_eq!(
        config.selected_inbound_provider().unwrap(),
        InboundProvider::Oidc(OidcConfig {
            issuer_url: Url::parse("https://login.example.test").unwrap(),
            client_id: "labby".into(),
        })
    );
}

#[test]
fn oidc_settings_alone_never_turn_it_on() {
    let error = refusal(&[("LAB_AUTH_PROVIDER", "")]);
    assert!(error.contains("LAB_AUTH_PROVIDER=oidc"), "{error}");
}

#[test]
fn oidc_refuses_incomplete_unsafe_or_ambiguous_settings() {
    assert!(refusal(&[("LAB_OIDC_ISSUER_URL", "")]).contains("LAB_OIDC_ISSUER_URL"));
    assert!(refusal(&[("LAB_OIDC_CLIENT_ID", "")]).contains("LAB_OIDC_CLIENT_ID"));
    for issuer in [
        "http://login.example.test",
        "https://user:hunter2@login.example.test",
        "https://login.example.test/?key=hunter2",
        "https://login.example.test/#hunter2",
    ] {
        let error = refusal(&[("LAB_OIDC_ISSUER_URL", issuer)]);
        assert!(error.contains("LAB_OIDC_ISSUER_URL"), "{error}");
        assert!(!error.contains("hunter2"), "{error}");
    }
    let error = refusal(&[(
        "LAB_LINEAR_WORKSPACE_ID",
        "2a5332a8-b7a7-465e-aaae-fc59f8e65566",
    )]);
    assert!(error.contains("exactly one provider"), "{error}");
}

/// A typo in the company domain must stop the gateway, not quietly match
/// something else or nobody.
#[test]
fn oidc_refuses_a_company_domain_that_is_not_one_exact_domain() {
    assert_eq!(
        config(&[("LAB_AUTH_ALLOWED_EMAIL_DOMAINS", "corp.example")])
            .unwrap()
            .allowed_email_domains,
        ["corp.example"]
    );
    for domain in [
        "*",
        "*.corp.example",
        "example",
        "corp.example/x",
        "a@corp.example",
    ] {
        let error = refusal(&[("LAB_AUTH_ALLOWED_EMAIL_DOMAINS", domain)]);
        assert!(error.contains("LAB_AUTH_ALLOWED_EMAIL_DOMAINS"), "{error}");
    }
}

/// The login being down or unknown must not keep the gateway from starting:
/// signed-in people keep working, only new sign-ins fail.
#[tokio::test]
async fn gateway_starts_while_the_login_is_unreachable() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(&[("LAB_OIDC_ISSUER_URL", "https://login.invalid")]).unwrap();
    config.sqlite_path = dir.path().join("auth.db");
    config.key_path = dir.path().join("auth-jwt.pem");
    let state = AuthState::new(config).await.unwrap();
    assert_eq!(state.inbound_provider.kind(), InboundProviderKind::Oidc);
    let error = state
        .inbound_provider
        .authorize_url(&authorize_request())
        .await
        .unwrap_err();
    assert!(matches!(error, AuthError::Network(_)), "{error:?}");
    // Anyone can ask to sign in, so the reason is for the log only.
    assert_eq!(
        error.to_string(),
        "the sign-in service cannot be used right now; try again later"
    );
    assert!(matches!(
        &*state.inbound_provider,
        InboundProviderRuntime::Oidc(provider)
            if provider.redirect_uri.as_str() == "https://lab.example.test/login"
    ));
}

/// What was learned about the login an hour ago still works while it has an
/// outage, and longer than that.
#[tokio::test]
async fn an_outage_of_the_login_does_not_forget_what_was_known_about_it() {
    let (discovered, _server) = mock_public_login("nonce", json!({})).await;
    let provider = OidcProvider::discovered(discovered);
    provider.forget_discovery_age().await;
    for _ in 0..2 {
        provider.authorize_url(&authorize_request()).await.unwrap();
    }
}

/// A login on localhost that answers over HTTPS with a certificate of its own:
/// its issuer, which has a path, and the certificate as PEM.
async fn https_login() -> (String, String) {
    use base64::Engine;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::rustls;

    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.der().clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
    )
    .unwrap();
    let pem = format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        base64::engine::general_purpose::STANDARD.encode(cert.der())
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let issuer = format!("https://localhost:{port}/tenant");
    let document = json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"),
        "jwks_uri": format!("{issuer}/jwks"),
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none", "client_secret_basic"],
        "id_token_signing_alg_values_supported": ["RS256"],
    });
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            // A client that does not trust the certificate hangs up here.
            let Ok(mut stream) = acceptor.accept(stream).await else {
                continue;
            };
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap();
            let (status, body) = match request.split(' ').nth(1).unwrap() {
                "/tenant/.well-known/openid-configuration" => (200, document.clone()),
                "/tenant/jwks" => (200, crate::authelia::tests::test_jwks()),
                _ => (404, json!({})),
            };
            let body = body.to_string();
            let answer = format!(
                "HTTP/1.1 {status} Login\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(answer.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        }
    });
    (issuer, pem)
}

/// The discovery document and the keys, fetched the way a sign-in fetches
/// them. Only the trust in a private address and its certificate is this
/// test's: the `oidc` settings have none.
#[tokio::test]
async fn the_login_describes_itself_over_https() {
    let (issuer, pem) = https_login().await;
    let dir = tempfile::tempdir().unwrap();
    let certificate = dir.path().join("login.pem");
    std::fs::write(&certificate, pem).unwrap();
    let discover = |ca_certificate_path| {
        crate::authelia::AutheliaProvider::discover_as(
            &crate::authelia::PUBLIC_CLIENT,
            crate::config::AutheliaConfig {
                issuer_url: issuer.parse().unwrap(),
                client_id: "labby".into(),
                client_secret: String::new(),
                trusted_private_origin: Some(
                    crate::config::TrustedIssuerOrigin::new(
                        issuer.replace("/tenant", "").parse().unwrap(),
                    )
                    .unwrap(),
                ),
                ca_certificate_path,
            },
            "https://lab.example.test/login".parse().unwrap(),
        )
    };
    let login = discover(Some(certificate)).await.unwrap();
    login.probe().await.unwrap();
    assert_eq!(login.issuer(), issuer);
    let target = login.authorize_url(&authorize_request()).unwrap();
    assert!(target.as_str().starts_with(&format!("{issuer}/authorize?")));

    let untrusted = discover(None).await.unwrap_err();
    assert!(matches!(untrusted, AuthError::Network(_)), "{untrusted:?}");
}

fn authorize_request() -> crate::google::AuthorizeUrlRequest {
    crate::google::AuthorizeUrlRequest {
        state: "state".into(),
        scope: "lab".into(),
        code_challenge: "challenge".into(),
        code_challenge_method: "S256".into(),
        offline_access: false,
        force_consent: false,
    }
}

#[tokio::test]
async fn people_are_sent_to_the_login_with_pkce_a_nonce_and_no_more_than_needed() {
    let login = Login::answering(json!({})).await;
    let response = router(login.state.clone())
        .oneshot(
            Request::builder()
                .uri("/auth/login?return_to=%2F")
                .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                    [127, 0, 0, 1],
                    4000,
                ))))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    let target = Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    let query: std::collections::HashMap<_, _> = target.query_pairs().into_owned().collect();
    assert_eq!(target.path(), "/authorize");
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["client_id"], "client-id");
    assert_eq!(query["redirect_uri"], "https://lab.example.com/login");
    assert_eq!(query["scope"], "openid email profile");
    assert_eq!(query["code_challenge_method"], "S256");
    let kept = login
        .state
        .store
        .take_browser_login_state(&query["state"])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(query["code_challenge"], {
        use base64::Engine;
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(kept.provider_code_verifier.as_bytes()))
    });
    assert_eq!(
        query["nonce"],
        crate::util::oauth_provider_nonce(&query["state"])
    );
}

/// Logins often publish keys for other algorithms next to the one they sign
/// with.
#[tokio::test]
async fn keys_of_other_kinds_do_not_get_in_the_way() {
    use wiremock::matchers::path;
    let login = Login::answering(json!({})).await;
    let mut keys = crate::authelia::tests::test_jwks();
    keys["keys"].as_array_mut().unwrap().extend([
        json!({"kty": "EC", "crv": "P-256", "kid": "ec", "use": "sig", "x": "eA", "y": "eQ"}),
        json!({"kty": "RSA", "kid": "encryption", "use": "enc", "n": "AQAB", "e": "AQAB"}),
        json!({"kty": "RSA", "n": "AQAB", "e": "AQAB"}),
        json!({"kty": "RSA", "kid": "weak", "use": "sig", "n": "AQAB", "e": "AQAB"}),
        json!({"kty": "RSA", "kid": "wrap", "key_ops": ["wrapKey"], "n": "AQAB", "e": "AQAB"}),
    ]);
    let twice = keys["keys"][0].clone();
    keys["keys"].as_array_mut().unwrap().push(twice);
    login.server.reset().await;
    let (_, tokens) = mock_public_login(&crate::util::oauth_provider_nonce(STATE), json!({})).await;
    let token = reqwest::Client::new()
        .post(format!("{}/token", tokens.uri()))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    for (at, body) in [("/token", token), ("/jwks", keys)] {
        wiremock::Mock::given(path(at))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(body))
            .mount(&login.server)
            .await;
    }
    login.browser().await.unwrap();
}

/// The login refusing the gateway, say because it no longer knows the client,
/// is no refusal of the person: "access denied" would send them to the operator
/// of the wrong thing.
#[tokio::test]
async fn a_login_that_refuses_the_gateway_does_not_deny_the_person() {
    for status in [400, 401, 403] {
        let login = Login::answering(json!({})).await;
        wiremock::Mock::given(wiremock::matchers::path("/token"))
            .respond_with(
                wiremock::ResponseTemplate::new(status)
                    .set_body_json(json!({"error": "invalid_client"})),
            )
            .with_priority(1)
            .mount(&login.server)
            .await;
        assert_eq!(login.oauth("lab").await["error"], "server_error");
    }
}

/// Nor is a key the login has not published yet, however often it is asked for.
#[tokio::test]
async fn an_unpublished_key_does_not_deny_the_person() {
    let login = Login::answering(json!({})).await;
    let mut keys = crate::authelia::tests::test_jwks();
    keys["keys"][0]["kid"] = json!("another");
    wiremock::Mock::given(wiremock::matchers::path("/jwks"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(keys))
        .with_priority(1)
        .mount(&login.server)
        .await;
    for _ in 0..2 {
        assert_eq!(login.oauth("lab").await["error"], "server_error");
    }
}

/// Anyone can start a sign-in, so why one failed at the login is for the log.
#[tokio::test]
async fn trouble_at_the_login_is_not_explained_to_the_public() {
    use wiremock::matchers::path;
    for broken in ["/token", "/jwks"] {
        let (discovered, server) = mock_public_login("nonce", json!({})).await;
        wiremock::Mock::given(path(broken))
            .respond_with(wiremock::ResponseTemplate::new(500))
            .with_priority(1)
            .mount(&server)
            .await;
        let error = OidcProvider::discovered(discovered)
            .exchange_code("code", "verifier", "nonce")
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "the sign-in service cannot be used right now; try again later",
            "{broken}"
        );
    }
}

struct Login {
    state: AuthState,
    server: MockServer,
    gate: Arc<Gate>,
}

impl Login {
    /// A gateway for `corp.example` with one administrator, whose login answers
    /// with a valid token for `teammate@corp.example` changed by `claims`.
    async fn answering(claims: serde_json::Value) -> Self {
        let (discovered, server) =
            mock_public_login(&crate::util::oauth_provider_nonce(STATE), claims).await;
        let base = test_auth_state_with_registered_client().await;
        let mut config = (*base.config).clone();
        config.google = GoogleConfig::default();
        config.inbound_provider = Some(InboundProviderKind::Oidc);
        config.oidc = Some(OidcConfig {
            issuer_url: Url::parse(PUBLIC_LOGIN_ISSUER).unwrap(),
            client_id: "client-id".into(),
        });
        config.admin_emails = vec!["admin@corp.example".into()];
        config.allowed_email_domains = vec!["corp.example".into()];
        Self::with_config(&base, config, discovered, server).await
    }

    /// Finish an MCP client's sign-in; the query of its redirect.
    async fn oauth(&self, scope: &str) -> std::collections::HashMap<String, String> {
        self.state
            .store
            .insert_authorization_request(AuthorizationRequestRow {
                state: STATE.into(),
                client_id: "client".into(),
                redirect_uri: "http://127.0.0.1:7777/callback".into(),
                client_state: "client-state".into(),
                native_poll_token_hash: None,
                resource: "https://lab.example.com/mcp".into(),
                scope: scope.into(),
                provider_code_verifier: "upstream-verifier".into(),
                code_challenge: {
                    use base64::Engine;
                    base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .encode(Sha256::digest(b"downstream-verifier"))
                },
                code_challenge_method: "S256".into(),
                created_at: now_unix(),
                expires_at: now_unix() + 300,
            })
            .await
            .unwrap();
        let response = self.callback().await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        Url::parse(response.headers()[header::LOCATION].to_str().unwrap())
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    /// Finish a browser sign-in; the session cookie, if there is one.
    async fn browser(&self) -> Result<String, StatusCode> {
        self.state
            .store
            .insert_browser_login_state(BrowserLoginStateRow {
                state: STATE.into(),
                return_to: "/probe".into(),
                provider_code_verifier: "upstream-verifier".into(),
                created_at: now_unix(),
                expires_at: now_unix() + 300,
            })
            .await
            .unwrap();
        let response = self.callback().await;
        match response.headers().get(header::SET_COOKIE) {
            Some(cookie) => Ok(cookie.to_str().unwrap().split(';').next().unwrap().into()),
            None => Err(response.status()),
        }
    }

    async fn callback(&self) -> axum::response::Response {
        let path = match self.state.inbound_provider.kind() {
            InboundProviderKind::Authelia => "/auth/oidc/callback",
            _ => "/login",
        };
        router(self.state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "{path}?state={STATE}&code=login-code&response_type=code"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn post_token(&self, form: &str) -> (StatusCode, Vec<u8>) {
        let response = router(self.state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/token")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(form.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        (status, body.to_vec())
    }

    async fn redeem(&self, code: &str) -> TokenResponse {
        let (status, body) = self
            .post_token(&format!(
                "grant_type=authorization_code&code={code}&client_id=client&redirect_uri=http://127.0.0.1:7777/callback&code_verifier=downstream-verifier"
            ))
            .await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_slice(&body).unwrap()
    }

    async fn refresh(&self, token: &str) -> (StatusCode, Vec<u8>) {
        self.post_token(&format!(
            "grant_type=refresh_token&refresh_token={token}&client_id=client"
        ))
        .await
    }

    /// What the gateway makes of a credential: the identity behind it.
    async fn identity(&self, name: header::HeaderName, value: &str) -> (StatusCode, String) {
        let response = principal_link_app(
            AuthLayer::from_state(Arc::new(self.state.clone())).with_allow_session_cookie(true),
        )
        .oneshot(
            Request::builder()
                .uri("/probe")
                .header(name, value)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    /// The same database under another access policy.
    async fn reconfigured(&self, change: impl FnOnce(&mut AuthConfig)) -> Self {
        let (discovered, server) =
            mock_public_login(&crate::util::oauth_provider_nonce(STATE), json!({})).await;
        let mut config = (*self.state.config).clone();
        change(&mut config);
        Self::with_config(&self.state, config, discovered, server).await
    }

    async fn with_config(
        base: &AuthState,
        config: AuthConfig,
        discovered: crate::authelia::AutheliaProvider,
        server: MockServer,
    ) -> Self {
        let provider = InboundProviderRuntime::Oidc(Box::new(OidcProvider::discovered(discovered)));
        let state = with_provider(base, config, "oidc", provider).await;
        let gate = Arc::new(Gate::default());
        assert!(state.set_sign_in_gate(gate.clone()));
        Self {
            state,
            server,
            gate,
        }
    }
}

async fn with_provider(
    base: &AuthState,
    config: AuthConfig,
    kind: &str,
    provider: InboundProviderRuntime,
) -> AuthState {
    let generation = base
        .store
        .activate_inbound_provider(kind, PUBLIC_LOGIN_ISSUER, "test", now_unix())
        .await
        .unwrap()
        .generation;
    AuthState::for_tests_with_provider(
        config,
        base.store.clone(),
        (*base.signing_keys).clone(),
        provider,
        generation,
    )
}

#[tokio::test]
async fn a_teammate_signs_in_and_every_credential_names_the_same_identity() {
    let login = Login::answering(json!({})).await;
    let expected = format!("external|{PUBLIC_LOGIN_ISSUER}|{SUBJECT}");

    let redirect = login.oauth("lab").await;
    let token = login.redeem(&redirect["code"]).await;
    let bearer = format!("Bearer {}", token.access_token);
    assert_eq!(
        login.identity(header::AUTHORIZATION, &bearer).await,
        (StatusCode::OK, expected.clone())
    );

    let cookie = login.browser().await.unwrap();
    assert_eq!(
        login.identity(header::COOKIE, &cookie).await,
        (StatusCode::OK, expected)
    );

    // The same signed token means nothing once another issuer is selected.
    let elsewhere = login
        .reconfigured(|config| {
            config.oidc.as_mut().unwrap().issuer_url =
                Url::parse("https://other.example.test").unwrap();
        })
        .await;
    assert_eq!(
        elsewhere.identity(header::AUTHORIZATION, &bearer).await.0,
        StatusCode::UNAUTHORIZED
    );
}

/// The login takes public clients: it wants the client id in the form and there
/// is no secret to send.
#[tokio::test]
async fn the_code_exchange_identifies_a_public_client_in_the_body() {
    let login = Login::answering(json!({})).await;
    login.oauth("lab").await;
    let requests = login.server.received_requests().await.unwrap();
    let exchange = requests
        .iter()
        .find(|request| request.url.path() == "/token")
        .unwrap();
    let form: std::collections::HashMap<_, _> = url::form_urlencoded::parse(&exchange.body)
        .into_owned()
        .collect();
    assert_eq!(form["client_id"], "client-id");
    assert_eq!(form["code_verifier"], "upstream-verifier");
    assert_eq!(form["redirect_uri"], "https://lab.example.com/login");
    assert!(!form.contains_key("client_secret"));
    assert!(!exchange.headers.contains_key("authorization"));
}

/// Anyone can have an account at the login, so everything but a verified
/// company address has to be turned away, for both kinds of sign-in.
#[tokio::test]
async fn only_a_verified_company_address_gets_in() {
    for (who, claims) in [
        ("a customer", json!({"email": "customer@mail.example"})),
        ("a lookalike", json!({"email": "x@evilcorp.example"})),
        ("a subdomain", json!({"email": "x@mail.corp.example"})),
        (
            "a parent domain",
            json!({"email": "corp.example@mail.example"}),
        ),
        (
            "two at signs",
            json!({"email": "x@mail.example@corp.example"}),
        ),
        ("a space", json!({"email": "x@mail.example x@corp.example"})),
        ("an unverified address", json!({"email_verified": false})),
        ("no verified claim", json!({"email_verified": null})),
        ("a text verified claim", json!({"email_verified": "true"})),
        ("no address", json!({"email": null})),
        ("an empty address", json!({"email": ""})),
        ("no name part", json!({"email": "@corp.example"})),
        (
            "another issuer",
            json!({"iss": "https://evil.example.test"}),
        ),
        ("another client", json!({"aud": "someone-else"})),
        ("another sign-in", json!({"nonce": "stolen"})),
        ("no nonce", json!({"nonce": null})),
        ("an old sign-in", json!({"exp": now_unix() - 3600})),
        (
            "an unverified admin",
            json!({"email": "admin@corp.example", "email_verified": false}),
        ),
    ] {
        let login = Login::answering(claims).await;
        let redirect = login.oauth("lab").await;
        assert!(!redirect.contains_key("code"), "{who} got a code");
        // A person who is refused need not try again. A token that cannot
        // be read as one for this gateway now is the login's mistake.
        let mistakes = ["a text verified claim", "another client", "an old sign-in"];
        let error = if mistakes.contains(&who) {
            "server_error"
        } else {
            "access_denied"
        };
        assert_eq!(redirect["error"], error, "{who}");
        login.browser().await.expect_err(who);
        assert_eq!(
            login
                .state
                .store
                .current_verified_inbound_email(PUBLIC_LOGIN_ISSUER, SUBJECT)
                .await
                .unwrap(),
            None,
            "{who} was recorded as verified"
        );
    }
}

/// Labby's own credentials are filed where a person's are: by the subject.
#[tokio::test]
async fn a_subject_labby_uses_itself_never_gets_in() {
    for subject in [
        "gateway",
        "static-bearer",
        "bootstrap-owner",
        "unix-peer:uid=0:gid=0",
        "team:one",
    ] {
        let login = Login::answering(json!({"sub": subject})).await;
        login.refuses().await;
        let known = login.state.store.known_inbound_identities().await.unwrap();
        assert!(known.is_empty(), "{subject} was recorded as verified");
    }
    let login = Login::answering(json!({"sub": "gateway-fan"})).await;
    assert!(login.oauth("lab").await.contains_key("code"));
    login.browser().await.unwrap();
}

#[tokio::test]
async fn without_a_company_domain_only_listed_people_get_in() {
    let login = Login::answering(json!({})).await;
    let mut config = (*login.state.config).clone();
    config.allowed_email_domains.clear();
    login.set(config.clone()).await.refuses().await;

    login
        .state
        .store
        .add_allowed_user("teammate@corp.example", "admin", "member", now_unix())
        .await
        .unwrap();
    assert!(
        login
            .set(config)
            .await
            .oauth("lab")
            .await
            .contains_key("code")
    );
}

/// Even a policy that ended up empty must not mean "everyone".
#[tokio::test]
async fn an_empty_policy_admits_nobody() {
    let login = Login::answering(json!({})).await;
    let mut config = (*login.state.config).clone();
    config.allowed_email_domains.clear();
    config.admin_emails.clear();
    login.set(config).await.refuses().await;
}

impl Login {
    async fn set(&self, config: AuthConfig) -> Self {
        self.reconfigured(|current| *current = config).await
    }

    async fn refuses(&self) {
        assert_eq!(self.oauth("lab").await["error"], "access_denied");
        self.browser().await.unwrap_err();
    }
}

#[tokio::test]
async fn a_company_address_is_no_reason_to_hand_out_admin_scope() {
    let teammate = Login::answering(json!({})).await;
    assert_eq!(teammate.oauth("lab:admin").await["error"], "access_denied");
    assert_eq!(
        teammate.oauth("lab lab:admin").await["error"],
        "access_denied"
    );
    let admin = Login::answering(json!({"email": "Admin@corp.example"})).await;
    assert!(admin.oauth("lab:admin").await.contains_key("code"));
}

/// The rule does not depend on which login vouches for the person.
#[tokio::test]
async fn an_authelia_teammate_is_refused_admin_scope_too() {
    let login = authelia_login().await;
    for scope in ["lab:admin", "lab lab:admin"] {
        assert_eq!(login.oauth(scope).await["error"], "access_denied");
    }
    let code = login.oauth("lab").await["code"].clone();
    let member = login.redeem(&code).await.refresh_token.unwrap();
    assert_eq!(login.refresh(&member).await.0, StatusCode::OK);
    login
        .state
        .store
        .upsert_refresh_token(RefreshTokenRow {
            refresh_token: "admin-refresh".into(),
            client_id: "client".into(),
            subject: SUBJECT.into(),
            resource: "https://lab.example.com/mcp".into(),
            scope: "lab lab:admin".into(),
            provider_refresh_token: None,
            created_at: now_unix(),
            expires_at: now_unix() + 3600,
        })
        .await
        .unwrap();
    assert_ne!(login.refresh("admin-refresh").await.0, StatusCode::OK);
}

/// Where anyone can have an account, the configured administrators are the only
/// ones with an admin scope, and they keep it through every step.
#[tokio::test]
async fn at_an_open_login_admin_scope_is_for_configured_administrators() {
    use std::sync::atomic::Ordering::Relaxed;
    let durable = Login::answering(json!({})).await;
    durable.gate.administrator.store(true, Relaxed);
    assert_eq!(durable.oauth("lab:admin").await["error"], "access_denied");

    let admin = Login::answering(json!({"email": "Admin@corp.example"})).await;
    let code = admin.oauth("lab lab:admin").await["code"].clone();
    let first = admin.redeem(&code).await;
    assert_eq!(first.scope, "lab lab:admin");
    let (status, body) = admin.refresh(&first.refresh_token.unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    let second: TokenResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(second.scope, "lab lab:admin");
}

/// Somebody the product made a platform administrator is one at the
/// organization's own login, until the product says otherwise.
#[tokio::test]
async fn a_durable_administrator_holds_admin_scope_until_it_is_revoked() {
    use std::sync::atomic::Ordering::Relaxed;
    let login = authelia_login().await;
    assert!(login.state.set_sign_in_gate(login.gate.clone()));
    login.gate.administrator.store(true, Relaxed);
    let code = login.oauth("lab lab:admin").await["code"].clone();
    let first = login.redeem(&code).await.refresh_token.unwrap();
    let (status, body) = login.refresh(&first).await;
    assert_eq!(status, StatusCode::OK);
    let second: TokenResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(second.scope, "lab lab:admin");
    login.gate.administrator.store(false, Relaxed);
    let (status, _) = login.refresh(&second.refresh_token.unwrap()).await;
    assert_ne!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_sign_in_renews_by_itself_until_the_person_loses_access() {
    let login = Login::answering(json!({})).await;
    let code = login.oauth("lab").await["code"].clone();
    let first = login.redeem(&code).await.refresh_token.unwrap();
    let (status, body) = login.refresh(&first).await;
    assert_eq!(status, StatusCode::OK);
    let second = serde_json::from_slice::<TokenResponse>(&body)
        .unwrap()
        .refresh_token
        .unwrap();
    // Renewal is a local decision: the login has no refresh token to give.
    let exchanges = login.server.received_requests().await.unwrap();
    assert_eq!(
        exchanges
            .iter()
            .filter(|request| request.url.path() == "/token")
            .count(),
        1
    );

    let cookie = login.browser().await.unwrap();
    let closed = login
        .reconfigured(|config| config.allowed_email_domains.clear())
        .await;
    assert_ne!(closed.refresh(&second).await.0, StatusCode::OK);
    assert_eq!(
        closed.identity(header::COOKIE, &cookie).await.0,
        StatusCode::UNAUTHORIZED
    );
}

/// Someone who stops being an administrator keeps no admin scope through the
/// tokens they already hold.
#[tokio::test]
async fn renewal_drops_admin_scope_from_a_former_admin() {
    let login = Login::answering(json!({"email": "admin@corp.example"})).await;
    let code = login.oauth("lab:admin").await["code"].clone();
    let first = login.redeem(&code).await.refresh_token.unwrap();
    let demoted = login
        .reconfigured(|config| config.admin_emails = vec!["other@corp.example".into()])
        .await;
    assert_ne!(demoted.refresh(&first).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_sign_in_ends_when_the_login_has_not_been_asked_for_too_long() {
    let login = Login::answering(json!({})).await;
    let ttl = i64::try_from(login.state.config.refresh_token_ttl.as_secs()).unwrap();
    login
        .state
        .store
        .upsert_bound_verified_inbound_identity(
            SUBJECT,
            "teammate@corp.example",
            now_unix() - ttl - 1,
            login.state.inbound_provider_binding(),
        )
        .await
        .unwrap();
    login
        .state
        .store
        .upsert_refresh_token(RefreshTokenRow {
            refresh_token: "old-refresh".into(),
            client_id: "client".into(),
            subject: SUBJECT.into(),
            resource: "https://lab.example.com/mcp".into(),
            scope: "lab".into(),
            provider_refresh_token: None,
            created_at: now_unix(),
            expires_at: now_unix() + 3600,
        })
        .await
        .unwrap();
    assert_ne!(login.refresh("old-refresh").await.0, StatusCode::OK);
}

#[derive(Default)]
struct Gate {
    refuses: std::sync::Mutex<Option<AuthError>>,
    asked: std::sync::Mutex<Vec<(crate::PrincipalLink, String)>>,
    administrator: std::sync::atomic::AtomicBool,
}

impl SignInGate for Gate {
    fn admit<'a>(
        &'a self,
        identity: &'a crate::VerifiedIdentity,
        email: &'a str,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), AuthError>> + Send + 'a>> {
        self.asked
            .lock()
            .unwrap()
            .push((identity.principal_link().clone(), email.to_owned()));
        let refusal = self.refuses.lock().unwrap().clone();
        Box::pin(async move { refusal.map_or(Ok(()), Err) })
    }

    fn is_administrator<'a>(
        &'a self,
        _identity: &'a crate::VerifiedIdentity,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<bool, AuthError>> + Send + 'a>> {
        let answer = self
            .administrator
            .load(std::sync::atomic::Ordering::Relaxed);
        Box::pin(async move { Ok(answer) })
    }
}

fn no() -> AuthError {
    AuthError::AuthFailed("the gate says no".into())
}

fn cannot_tell() -> AuthError {
    AuthError::Server("the gate cannot tell".into())
}

impl Gate {
    fn answers(&self, refusal: Option<AuthError>) {
        *self.refuses.lock().unwrap() = refusal;
    }
}

/// Suspended people are known only behind the gate, so a gateway that forgot to
/// install it must not take that for "nobody is suspended".
#[tokio::test]
async fn without_a_gate_nobody_gets_in() {
    let mut login = Login::answering(json!({})).await;
    let provider = (*login.state.inbound_provider).clone();
    let config = (*login.state.config).clone();
    let code = login.oauth("lab").await["code"].clone();
    let token = login.redeem(&code).await.refresh_token.unwrap();
    login.state = with_provider(&login.state, config, "oidc", provider).await;
    assert_eq!(login.oauth("lab").await["error"], "server_error");
    login.browser().await.unwrap_err();
    assert_ne!(login.refresh(&token).await.0, StatusCode::OK);
}

/// The same gateway with Authelia as its login, and no gate yet.
async fn authelia_login() -> Login {
    let mut login = Login::answering(json!({})).await;
    let (authelia, server) =
        mock_public_login(&crate::util::oauth_provider_nonce(STATE), json!({})).await;
    let mut config = (*login.state.config).clone();
    config.inbound_provider = Some(InboundProviderKind::Authelia);
    config.oidc = None;
    config.authelia = Some(crate::config::AutheliaConfig {
        issuer_url: Url::parse(PUBLIC_LOGIN_ISSUER).unwrap(),
        client_id: "client-id".into(),
        client_secret: "secret".into(),
        trusted_private_origin: None,
        ca_certificate_path: None,
    });
    let provider = InboundProviderRuntime::Authelia(Box::new(authelia));
    login.state = with_provider(&login.state, config, "authelia", provider).await;
    login.server = server;
    login
}

/// Authelia is the organization's own, so people get in there without the gate.
/// With one, it hears of them like of everybody else, and somebody it refuses
/// does not get in.
#[tokio::test]
async fn an_authelia_sign_in_asks_the_gate_but_does_not_need_it() {
    let login = authelia_login().await;
    assert!(login.oauth("lab").await.contains_key("code"));
    login.browser().await.unwrap();
    assert!(login.state.set_sign_in_gate(login.gate.clone()));
    login.browser().await.unwrap();
    login.gate.answers(Some(no()));
    login.browser().await.unwrap_err();
    let link = crate::PrincipalLink::External {
        issuer: PUBLIC_LOGIN_ISSUER.into(),
        subject: SUBJECT.into(),
    };
    let asked = login.gate.asked.lock().unwrap();
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(|(who, _)| *who == link), "{asked:?}");
}

#[tokio::test]
async fn the_gate_is_asked_about_both_kinds_of_sign_in() {
    let login = Login::answering(json!({})).await;
    let gate = &login.gate;
    assert!(login.oauth("lab").await.contains_key("code"));
    login.browser().await.unwrap();
    let teammate = (
        crate::PrincipalLink::External {
            issuer: PUBLIC_LOGIN_ISSUER.into(),
            subject: SUBJECT.into(),
        },
        "teammate@corp.example".to_owned(),
    );
    assert_eq!(*gate.asked.lock().unwrap(), [teammate.clone(), teammate]);
}

#[tokio::test]
async fn a_sign_in_the_gate_refuses_leaves_nothing_behind() {
    let login = Login::answering(json!({})).await;
    let gate = &login.gate;
    gate.answers(Some(no()));
    let redirect = login.oauth("lab").await;
    assert_eq!(redirect["error"], "access_denied");
    assert!(!redirect.contains_key("code"));
    login.browser().await.unwrap_err();
    assert_eq!(gate.asked.lock().unwrap().len(), 2);
    assert_eq!(
        login
            .state
            .store
            .current_verified_inbound_email(PUBLIC_LOGIN_ISSUER, SUBJECT)
            .await
            .unwrap(),
        None
    );
}

/// "Not now" is not "no": a client gives up on the one and retries the other.
#[tokio::test]
async fn a_gate_that_cannot_tell_is_a_server_error_not_a_refusal() {
    let login = Login::answering(json!({})).await;
    login.gate.answers(Some(cannot_tell()));
    assert_eq!(login.oauth("lab").await["error"], "server_error");
    assert_eq!(
        login.browser().await.unwrap_err(),
        cannot_tell().status(),
        "a browser hears the same"
    );
}

/// Someone the operator suspended must not live on through renewals. The login
/// itself knows nothing about it.
#[tokio::test]
async fn renewal_asks_the_gate_again() {
    let login = Login::answering(json!({})).await;
    let gate = &login.gate;
    let code = login.oauth("lab").await["code"].clone();
    let first = login.redeem(&code).await.refresh_token.unwrap();

    gate.answers(Some(cannot_tell()));
    assert_ne!(login.refresh(&first).await.0, StatusCode::OK);
    gate.answers(None);
    let (status, body) = login.refresh(&first).await;
    assert_eq!(status, StatusCode::OK, "an outage must not end a sign-in");
    let second = serde_json::from_slice::<TokenResponse>(&body)
        .unwrap()
        .refresh_token
        .unwrap();

    gate.answers(Some(no()));
    // The answer kept for a repeated request is no way around it either.
    assert_ne!(login.refresh(&first).await.0, StatusCode::OK);
    gate.answers(None);
    assert_ne!(login.refresh(&second).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_refused_renewal_ends_the_sign_in() {
    let login = Login::answering(json!({})).await;
    let gate = &login.gate;
    let code = login.oauth("lab").await["code"].clone();
    let token = login.redeem(&code).await.refresh_token.unwrap();
    let cookie = login.browser().await.unwrap();
    gate.answers(Some(no()));
    assert_ne!(login.refresh(&token).await.0, StatusCode::OK);
    gate.answers(None);
    assert_ne!(login.refresh(&token).await.0, StatusCode::OK);
    assert_eq!(
        login.identity(header::COOKIE, &cookie).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_gate_never_hears_about_people_the_policy_turned_away() {
    let login = Login::answering(json!({"email": "customer@mail.example"})).await;
    let gate = &login.gate;
    login.refuses().await;
    assert!(gate.asked.lock().unwrap().is_empty());
}

/// The offline command names the login people will arrive from before the
/// gateway has started with it.
#[tokio::test]
async fn the_configured_issuer_is_the_one_identities_carry() {
    let login = Login::answering(json!({})).await;
    assert_eq!(
        login.state.config.inbound_issuer().unwrap(),
        login.state.inbound_provider.issuer()
    );
    let with_path = config(&[(
        "LAB_OIDC_ISSUER_URL",
        "https://login.example.test/realms/a/",
    )]);
    assert_eq!(
        with_path.unwrap().inbound_issuer().unwrap(),
        "https://login.example.test/realms/a"
    );
}
